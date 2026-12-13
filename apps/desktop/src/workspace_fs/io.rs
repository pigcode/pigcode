//! Keep previews bounded and publish an edit only if the on-disk revision
//! still matches the one the user started editing.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const CONFLICT: &str = "磁盘上的文件已更新，未覆盖。请先复制草稿，再放弃修改并合并。";
const MISSING: &str = "原文件已移动或删除，草稿已保留。请先复制草稿。";

/// Read at most one extra byte to distinguish exact fits from truncated
/// previews, even if the file grows after reading its metadata.
pub(super) fn preview(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "只能预览普通文件",
        ));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    let rel = Path::new(path);
    if root.as_os_str().is_empty()
        || path.is_empty()
        || rel.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("文件不在当前工作区内".into());
    }
    let root = root.canonicalize().map_err(|_| "无法访问工作区目录")?;
    let target = root.join(rel).canonicalize().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            MISSING.to_string()
        } else {
            format!("无法访问文件：{e}")
        }
    })?;
    if !target.starts_with(&root) {
        return Err("文件位于工作区外，无法在此编辑".into());
    }
    Ok(target)
}

pub(super) fn save(root: &Path, rel: &str, draft: &super::FileDraft) -> Result<(), String> {
    let target = resolve(root, rel)?;
    if draft.source.as_ref() != Some(&target) {
        return Err(CONFLICT.into());
    }
    let original = draft.original.as_bytes();
    let check_revision = || {
        let meta = fs::metadata(&target).map_err(|_| MISSING.to_string())?;
        if !meta.is_file() || meta.len() != original.len() as u64 {
            return Err(CONFLICT.to_string());
        }
        if meta.permissions().readonly() {
            return Err("文件为只读，草稿已保留".into());
        }
        let contents = preview(&target, meta.len()).map_err(|e| format!("无法核对原文件：{e}"))?;
        if contents != original {
            return Err(CONFLICT.into());
        }
        Ok(meta.permissions())
    };
    let permissions = check_revision()?;
    let parent = target.parent().ok_or("无法确定文件所在目录")?;
    // Never use a write-to-target fallback: an interrupted write must leave
    // the old file intact. Publish to the resolved path to retain internal links.
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("无法创建临时文件：{e}"))?;
    staged
        .write_all(draft.edit.text.as_bytes())
        .and_then(|()| staged.as_file().set_permissions(permissions.clone()))
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|e| format!("写入临时文件失败，原文件未变：{e}"))?;
    if resolve(root, rel)? != target || permissions != check_revision()? {
        return Err(CONFLICT.into());
    }
    staged
        .persist(target)
        .map_err(|e| format!("保存失败，原文件未变：{}", e.error))?;
    Ok(())
}
