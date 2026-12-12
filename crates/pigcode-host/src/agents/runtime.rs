//! Common process and in-flight turn ownership for native provider protocols.
use super::process_tree::{
    ProcessTreeRegistry, TrackedProcessRecord, capture_process_record, configure_isolated_command,
    kill_process_group, resolve_windows_shim_command,
};
use super::{AgentError, AgentLaunchConfig, CancelController, CancelSignal};
use pigcode_protocol::RunId;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::timeout;

pub(super) fn binary(config: &AgentLaunchConfig, default: &str) -> Result<PathBuf, AgentError> {
    let path = config
        .binary_path
        .as_deref()
        .unwrap_or_else(|| Path::new(default));
    super::acp::catalog::resolve_executable(path, config.effective_path.as_deref()).ok_or_else(
        || AgentError::Unavailable {
            message: format!("未在主机上找到 {default}，请检查安装或指定程序路径"),
        },
    )
}

pub(super) fn command(config: &AgentLaunchConfig, program: &Path, args: &[String]) -> Command {
    let args: Vec<_> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(program, &args);
    let mut cmd = Command::new(resolved.program);
    cmd.args(resolved.args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if let Some(path) = &config.effective_path {
        cmd.env("PATH", path);
    }
    for key in &config.env_remove {
        cmd.env_remove(key);
    }
    cmd.envs(&config.env);
    configure_isolated_command(&mut cmd);
    cmd
}

pub(super) async fn version(
    config: &AgentLaunchConfig,
    program: &Path,
) -> Result<String, AgentError> {
    let mut cmd = command(config, program, &["--version".into()]);
    let result = timeout(Duration::from_secs(6), cmd.output())
        .await
        .map_err(|_| AgentError::Timeout {
            message: "读取程序版本超时".into(),
        })?
        .map_err(|_| AgentError::Unavailable {
            message: "无法执行程序，请检查路径与运行权限".into(),
        })?;
    if !result.status.success() {
        return Err(AgentError::Unavailable {
            message: "程序版本检查失败".into(),
        });
    }
    let line = String::from_utf8_lossy(&result.stdout);
    let version = line
        .split_whitespace()
        .find(|s| {
            s.trim_start_matches('v')
                .starts_with(|c: char| c.is_ascii_digit())
        })
        .map(|s| s.trim_start_matches('v'))
        .filter(|s| s.len() <= 96)
        .ok_or_else(|| AgentError::Unavailable {
            message: "无法识别程序版本".into(),
        })?;
    Ok(version.to_owned())
}

pub(super) struct ManagedChild {
    pub child: Child,
    tracked: Option<(ProcessTreeRegistry, TrackedProcessRecord)>,
}

impl ManagedChild {
    pub fn spawn(
        mut cmd: Command,
        registry: Option<&ProcessTreeRegistry>,
        driver: &str,
        instance: Option<&str>,
    ) -> Result<Self, AgentError> {
        let child = cmd.spawn().map_err(|e| AgentError::Process {
            message: format!("启动 {driver} 失败 · {e}"),
        })?;
        let tracked = registry.and_then(|tree| {
            let record = capture_process_record(
                child.id()?,
                Some(driver.into()),
                Some(driver.into()),
                instance.map(str::to_owned),
                None,
            )?;
            if let Err(err) = tree.register_process(record.clone()) {
                tracing::warn!(%err,driver,"could not track agent process");
                return None;
            }
            Some((tree.clone(), record))
        });
        Ok(Self { child, tracked })
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        if let Some(pid) = self.child.id()
            && matches!(self.child.try_wait(), Ok(None))
        {
            kill_process_group(pid);
            let _result = self.child.start_kill();
        }
        if let Some((registry, r)) = &self.tracked {
            let _result = registry.unregister_process(r.pid, r.start_time_secs);
        }
    }
}

pub(super) struct Sessions<T>(Mutex<HashMap<String, Arc<Session<T>>>>);
impl<T> Default for Sessions<T> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}
pub(super) struct Session<T> {
    pub data: T,
    running: Mutex<Option<(RunId, CancelController)>>,
}
impl<T> Sessions<T> {
    pub fn insert(&self, id: String, data: T) {
        let session = Arc::new(Session {
            data,
            running: Mutex::new(None),
        });
        let old = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, session);
        if let Some(old) = old {
            old.stop(None);
        }
    }
    pub fn get(&self, id: &str) -> Result<Arc<Session<T>>, AgentError> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .cloned()
            .ok_or_else(|| AgentError::SessionNotFound {
                native_session_id: None,
                message: "此会话已释放，请重新连接".into(),
            })
    }
    pub fn interrupt(&self, id: &str, run: &RunId) {
        if let Ok(session) = self.get(id) {
            session.stop(Some(run));
        }
    }
    pub fn remove(&self, id: &str) {
        let removed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        if let Some(session) = removed {
            session.stop(None);
        }
    }
}

impl<T> Session<T> {
    pub fn begin(&self, id: &RunId) -> Result<TurnGuard<'_>, AgentError> {
        let mut current = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.is_some() {
            return Err(AgentError::Process {
                message: "此会话仍有运行中的请求".into(),
            });
        }
        let (controller, signal) = CancelSignal::channel();
        *current = Some((id.clone(), controller));
        Ok(TurnGuard {
            signal,
            running: &self.running,
        })
    }
    fn stop(&self, id: Option<&RunId>) {
        if let Some((run, token)) = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            && id.is_none_or(|expected| run == expected)
        {
            token.cancel();
        }
    }
}

pub(super) struct TurnGuard<'a> {
    pub signal: CancelSignal,
    running: &'a Mutex<Option<(RunId, CancelController)>>,
}
impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}
