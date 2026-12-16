//! Desktop-only onboarding. Preview never registers or creates anything.
//! Confirmation can only use the issuer's immutable, short-lived plan.
use super::{KbManagerError as Error, KnowledgeBaseManager};
use crate::git::normalize_git_path;
use pigcode_protocol::{DeviceId, kb::*};
use std::io::Read;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

const SAMPLE: &str = "小团队发布手册";
const ENTRY: &str = "从这里开始.md";
macro_rules! sample {
    ($($path:literal),+ $(,)?) => {
        &[$(($path,include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"),"/../../examples/knowledge-base/",$path)) as &[u8])),+]
    };
}
const FILES: &[(&str, &[u8])] = sample!(
    "从这里开始.md",
    "手册/发布检查清单.md",
    "复盘/草稿为什么消失了.md",
    "任务/复查深色模式.md",
    "任务/验证离线恢复.md",
    "任务/核对更新说明.md",
    ".pigcode-kb/manifest.json",
    ".pigcode-kb/views/release-board.json",
    ".pigcode-kb/templates/daily.md",
    ".pigcode-kb/templates/task.md",
    ".pigcode-kb/types/task.json",
);

struct Plan {
    owner: Option<DeviceId>,
    created: Instant,
    preview: KbSetupPlan,
    result: OnceCell<KbSetupResult>,
}

#[derive(Default)]
pub(super) struct Plans(Mutex<HashMap<String, Arc<Plan>>>);

fn changed() -> Error {
    Error::Conflict {
        message: "预览已过期或目录发生变化，请重新查看。".into(),
        detail: None,
    }
}
fn bad() -> Error {
    Error::InvalidParams("请在原主机核对目标后确认。".into())
}

fn example_parent(profile: &Path) -> Result<PathBuf, Error> {
    let base = profile
        .canonicalize()
        .map_err(|_| bad())?
        .join("knowledge-bases");
    if base
        .symlink_metadata()
        .is_ok_and(|m| !m.is_dir() || m.is_symlink())
    {
        return Err(changed());
    }
    Ok(base)
}

fn example(profile: &Path, request: KbSetupPreviewParams) -> Result<KbSetupPlan, Error> {
    let parent = example_parent(profile)?;
    let path = (1..=1000)
        .map(|i| {
            parent.join(if i == 1 {
                SAMPLE.to_owned()
            } else {
                format!("{SAMPLE}-{i}")
            })
        })
        .find(|p| {
            p.symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        })
        .ok_or_else(changed)?;
    Ok(KbSetupPlan {
        request,
        ticket: uuid::Uuid::new_v4().to_string(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        global_enabled: true,
        root_path: normalize_git_path(&path),
        notes: FILES
            .iter()
            .filter(|(n, _)| !n.starts_with('.'))
            .map(|(n, _)| (*n).into())
            .collect(),
        excerpt: String::from_utf8_lossy(FILES[0].1)
            .chars()
            .take(320)
            .collect(),
        more: false,
    })
}

/// An exclusive directory and create_new writes prevent two windows or a new
/// file from turning an example into an overwrite. Clean up only our own files.
fn copy_sample(profile: &Path, root: &str) -> Result<(), Error> {
    let base = example_parent(profile)?;
    let target = Path::new(root);
    if target.parent().map(normalize_git_path) != Some(normalize_git_path(&base)) {
        return Err(changed());
    }
    fs::create_dir_all(&base)
        .map_err(|_| Error::InvalidParams("无法创建示例目录，请检查写入权限。".into()))?;
    if base.canonicalize().ok().as_ref() != Some(&base) {
        return Err(changed());
    }
    fs::create_dir(target).map_err(|_| changed())?;
    let mut files = vec![];
    let mut dirs = vec![target.to_owned()];
    let mut write = || -> std::io::Result<()> {
        for (name, data) in FILES {
            let mut path = target.to_owned();
            for component in Path::new(name).parent().unwrap() {
                path.push(component);
                if !dirs.contains(&path) {
                    fs::create_dir(&path)?;
                    dirs.push(path.clone());
                }
            }
            let file = target.join(name);
            let mut f = fs::File::create_new(&file)?;
            files.push((file, *data));
            f.write_all(data)?;
        }
        Ok(())
    };
    if write().is_err() {
        let mut retained = false;
        for (file, bytes) in files {
            if !fs::read(&file).is_ok_and(|v| v == bytes) || fs::remove_file(&file).is_err() {
                retained = true;
            }
        }
        for d in dirs.into_iter().rev() {
            if fs::remove_dir(d).is_err() {
                retained = true;
            }
        }
        if retained {
            return Err(Error::Internal(format!(
                "示例未完整复制。已保留未能安全清理的内容，请检查 {root}。"
            )));
        }
        return Err(Error::Internal(
            "示例复制失败，请检查目标位置和剩余空间。".into(),
        ));
    }
    Ok(())
}

impl KnowledgeBaseManager {
    pub(crate) async fn setup_preview(
        &self,
        owner: Option<DeviceId>,
        request: KbSetupPreviewParams,
    ) -> Result<KbSetupPlan, Error> {
        if request.host_id != self.host_id() {
            return Err(bad());
        }
        let profile = self.inner.profile_dir.clone();
        let preview = match (&request.kind, &request.project_id) {
            (KbSetupKind::Example, None) => {
                tokio::task::spawn_blocking(move || example(&profile, request))
                    .await
                    .map_err(|_| bad())??
            }
            (KbSetupKind::ProjectDocs, Some(_)) => {
                self.docs_plan(request, uuid::Uuid::new_v4().to_string())
                    .await?
            }
            _ => return Err(bad()),
        };
        let mut plans = self
            .inner
            .setup
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        plans.retain(|_, p| p.created.elapsed() < Duration::from_secs(900));
        if plans.len() >= 64
            && let Some(old) = plans
                .iter()
                .min_by_key(|(_, p)| p.created)
                .map(|(k, _)| k.clone())
        {
            plans.remove(&old);
        }
        plans.insert(
            preview.ticket.clone(),
            Arc::new(Plan {
                owner,
                created: Instant::now(),
                preview: preview.clone(),
                result: OnceCell::new(),
            }),
        );
        Ok(preview)
    }
    pub(crate) async fn setup_confirm(
        &self,
        owner: Option<DeviceId>,
        p: KbSetupConfirmParams,
    ) -> Result<KbSetupResult, Error> {
        if p.host_id != self.host_id() || !p.confirm {
            return Err(bad());
        }
        let plan = self
            .inner
            .setup
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&p.ticket)
            .cloned()
            .filter(|p| p.owner == owner && p.created.elapsed() < Duration::from_secs(900))
            .ok_or_else(changed)?;
        let saved = plan
            .result
            .get_or_try_init(|| self.apply_setup(&plan.preview))
            .await?;
        let current = self.get_record_or_err(&saved.kb.id).await?;
        if Some(&current.root_path) != saved.kb.root_path.as_ref() {
            return Err(changed());
        }
        Ok(saved.clone())
    }

    async fn apply_setup(&self, p: &KbSetupPlan) -> Result<KbSetupResult, Error> {
        if let Some(project_id) = &p.request.project_id {
            if &self.docs_plan(p.request.clone(), p.ticket.clone()).await? != p {
                return Err(changed());
            }
            let registered = self
                .register_kb(KbRegisterParams {
                    name: Some(p.name.clone()),
                    root_path: p.root_path.clone(),
                    description: Some("项目 docs 目录。编辑将保存到原文件。".into()),
                    global_enabled: Some(false),
                    default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                    trash_retention_days: None,
                })
                .await?
                .kb;
            let mount = self
                .mount_project(KbMountProjectParams {
                    project_id: project_id.clone(),
                    kb_id: registered.id.clone(),
                    agent_policy_override: Some(KbAgentPolicy::ReadOnly),
                })
                .await;
            return match mount {
                Ok(m) => Ok(KbSetupResult {
                    kb: m.kb,
                    entry: p.notes.first().cloned(),
                }),
                Err(err) => {
                    self.unregister_kb(KbUnregisterParams {
                        kb_id: registered.id,
                        delete_files: false,
                        confirm_name: None,
                    })
                    .await?;
                    Err(err)
                }
            };
        }
        let root = p.root_path.clone();
        let profile = self.inner.profile_dir.clone();
        tokio::task::spawn_blocking(move || copy_sample(&profile, &root))
            .await
            .map_err(|_| changed())??;
        let kb = self
            .register_kb(KbRegisterParams {
                root_path: p.root_path.clone(),
                name: Some(p.name.clone()),
                description: Some("试用双链、发布看板和日记。可直接编辑这份独立副本。".into()),
                global_enabled: Some(true),
                default_agent_policy: Some(KbAgentPolicy::ReadOnly),
                trash_retention_days: None,
            })
            .await?
            .kb;
        Ok(KbSetupResult {
            kb,
            entry: Some(ENTRY.into()),
        })
    }
}

impl KnowledgeBaseManager {
    async fn docs_plan(
        &self,
        request: KbSetupPreviewParams,
        ticket: String,
    ) -> Result<KbSetupPlan, Error> {
        let project = self
            .storage()
            .get_project(request.project_id.clone().ok_or_else(bad)?)
            .await?
            .filter(|p| p.archived_at.is_none())
            .ok_or_else(bad)?;
        let root = PathBuf::from(project.root_path.ok_or_else(bad)?);
        let name = format!("{} · 文档", project.name);
        let plan = tokio::task::spawn_blocking(move || {
            let base = root.canonicalize().map_err(|_| bad())?;
            let docs = base.join("docs");
            if !docs
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && !m.is_symlink())
                || docs.canonicalize().ok().as_ref() != Some(&docs)
            {
                return Err(Error::InvalidParams(
                    "未找到可直接挂载的 docs 文件夹。请检查项目路径，或改用「挂载已有目录」。"
                        .into(),
                ));
            }
            let meta = pigcode_kb::MetaStore::meta_dir(&docs);
            for path in [&meta, &meta.join("manifest.json")] {
                if path.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
                    return Err(bad());
                }
            }
            let manifest =
                pigcode_kb::MetaStore::effective_manifest(&docs, &name).map_err(|_| {
                    Error::InvalidParams("无法读取现有知识库配置，请先检查 manifest.json。".into())
                })?;
            let (notes, more) = preview_names(&docs, &manifest.ignore_globs)?;
            let mut excerpt = String::new();
            if let Some(first) = notes.first() {
                let mut bytes = Vec::new();
                let (_, file) = crate::kb::path::resolve_confined_existing_path(&docs, first)
                    .map_err(|_| changed())?;
                fs::File::open(file)
                    .and_then(|f| f.take(2048).read_to_end(&mut bytes))
                    .map_err(|_| changed())?;
                excerpt = String::from_utf8_lossy(&bytes).chars().take(320).collect();
            }
            Ok(KbSetupPlan {
                request,
                ticket,
                root_path: normalize_git_path(&docs),
                name,
                global_enabled: false,
                notes,
                excerpt,
                more,
            })
        })
        .await
        .map_err(|_| bad())??;
        if self
            .storage()
            .get_knowledge_base_by_root_path(plan.root_path.clone())
            .await?
            .is_some()
        {
            return Err(Error::InvalidParams(
                "这个 docs 目录已经挂载。请在库名菜单中打开，或在设置中关联项目。".into(),
            ));
        }
        Ok(plan)
    }
}

/// A preview has a strict work bound even for very large or empty trees.
fn preview_names(root: &Path, ignore: &[String]) -> Result<(Vec<String>, bool), Error> {
    let mut work = vec![root.to_owned()];
    let mut paths = Vec::new();
    let mut budget = 1024;
    let mut more = false;
    'scan: while let Some(folder) = work.pop() {
        for entry in fs::read_dir(folder)
            .map_err(|_| Error::InvalidParams("无法浏览 docs 目录，请检查读取权限。".into()))?
        {
            if budget == 0 {
                more = true;
                break 'scan;
            }
            budget -= 1;
            let entry = entry.map_err(|_| changed())?;
            let path = entry.path();
            let Some(rel) = path
                .strip_prefix(root)
                .ok()
                .and_then(|p| p.to_str())
                .map(|p| p.replace('\\', "/"))
            else {
                continue;
            };
            if pigcode_kb::should_ignore_rel_path(&rel, ignore) {
                continue;
            }
            let kind = entry.file_type().map_err(|_| changed())?;
            if kind.is_dir() {
                work.push(path);
            } else if kind.is_file() && rel.to_ascii_lowercase().ends_with(".md") {
                paths.push(rel);
            }
        }
    }
    paths.sort_unstable_by(|a, b| {
        b.eq_ignore_ascii_case("README.md")
            .cmp(&a.eq_ignore_ascii_case("README.md"))
            .then(a.cmp(b))
    });
    more |= paths.len() > 8;
    paths.truncate(8);
    Ok((paths, more))
}
