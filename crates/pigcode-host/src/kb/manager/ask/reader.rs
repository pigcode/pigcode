//! One offline, tool-free reader. The executable, model and arguments are not
//! selectable by an RPC caller. There is no fallback to a normal coding agent.
use pigcode_protocol::{KbAskModel, KbAskModelState as State};
use std::{path::Path, sync::Arc};

pub(super) const NAME: &str = "Qwen3 4B Instruct · Q4_K_M";
pub(super) const UNAVAILABLE: &str = "当前主机未启用隔离问答，可以查看原文资料。";

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "local.rs"]
mod local;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) use local::Reader;

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub(super) struct Reader;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
impl Reader {
    pub fn new(_profile: &Path) -> Arc<Self> {
        Arc::new(Self)
    }
    pub async fn status(&self) -> KbAskModel {
        KbAskModel {
            name: NAME.into(),
            state: State::Unsupported,
            message: "此主机暂不支持隔离推理，可直接查看检索资料。".into(),
            downloaded_bytes: 0,
            total_bytes: 0,
        }
    }
    pub async fn install(self: &Arc<Self>) -> KbAskModel {
        self.status().await
    }
    pub async fn infer(&self, _prompt: String) -> Result<String, &'static str> {
        Err(UNAVAILABLE)
    }
}
