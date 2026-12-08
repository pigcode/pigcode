//! Run-scoped grants for a user-selected tab in local, managed or configured remote Chrome.

use std::collections::HashMap;
use std::io::Read as _;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use pigcode_browser_engine::{
    ActiveRecording, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
    BrowserBatchReport, BrowserBatchRequest, BrowserElementQuery, BrowserRunner, CdpSession,
    CdpTransport, ConsoleDiagnostic, DiagnosticsDelta, DownloadEntry, NetworkRequestEntry,
    PrunedAxNode, RecordingFormat, RecordingScriptStep, SiteAccessDecision, SitePolicy,
    encode_recording_to_file, record_scripted_demo,
};
use pigcode_computer_use::KillSwitch;
use pigcode_protocol::{QuestionItem, QuestionOption, RunId, RunStatus, ThreadId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::{Origin, Url};

use super::HostApprovalGate;
use crate::agents::adapter::{CancelController, CancelSignal};
use crate::storage::StorageHandle;

mod connection;
pub(super) use connection::{Source, is_grant};
const CHROME_GUIDANCE: &str = "请在本机 Chrome 144 或更新版本打开 chrome://inspect/#remote-debugging，启用远程调试并允许此次连接。";
const CHROME_CONSENT: Duration = Duration::from_secs(90);
const CDP_TIMEOUT: Duration = Duration::from_secs(10);
const CHROME_STARTUP: Duration = Duration::from_secs(45);

type ChromeSocket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

#[derive(Clone, PartialEq, Eq)]
struct RunOwner {
    thread: ThreadId,
    run: RunId,
}

impl RunOwner {
    fn from_args(thread: &str, run: &str) -> Self {
        Self {
            thread: ThreadId(thread.to_owned()),
            run: RunId(run.to_owned()),
        }
    }

    async fn active(&self, storage: &StorageHandle) -> bool {
        if self.thread.0.is_empty() || self.run.0.is_empty() {
            return false;
        }
        storage.get_run(self.run.clone()).await.is_ok_and(|record| {
            record.is_some_and(|record| {
                record.thread_id == self.thread
                    && matches!(
                        record.status,
                        RunStatus::Running | RunStatus::WaitingApproval | RunStatus::WaitingInput
                    )
            })
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TargetInfo {
    target_id: String,
    #[serde(rename = "type")]
    kind: String,
    title: String,
    url: String,
    subtype: Option<String>,
}

impl TargetInfo {
    fn eligible_url(&self, policy: &SitePolicy) -> Option<Url> {
        if self.kind != "page" || self.subtype.is_some() {
            return None;
        }
        let url = Url::parse(&self.url).ok()?;
        (matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && !matches!(
                policy.evaluate_url(url.as_str()).ok()?,
                SiteAccessDecision::Deny { .. }
            ))
        .then_some(url)
    }
}

/// Tracks grants by opaque MCP handle. A grant stays with the run that obtained it.
pub(super) struct LocalChromeTabs {
    tabs: Mutex<HashMap<String, Arc<LocalChromeTab>>>,
    picker: Mutex<()>,
    profile_dir: PathBuf,
    storage: StorageHandle,
}

impl LocalChromeTabs {
    pub(super) fn new(storage: StorageHandle, profile_dir: PathBuf) -> Self {
        Self {
            tabs: Mutex::new(HashMap::new()),
            picker: Mutex::new(()),
            profile_dir,
            storage,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn attach(
        &self,
        thread_id: &str,
        run_id: &str,
        source: Source,
        initial_url: Option<&str>,
        policy: Arc<std::sync::RwLock<SitePolicy>>,
        approval: &Arc<HostApprovalGate>,
        kill_switch: &KillSwitch,
    ) -> Result<Value, String> {
        let owner = RunOwner::from_args(thread_id, run_id);
        if !owner.active(&self.storage).await {
            return Err("请为 Chrome 接入指定当前进行中的 chat 运行".to_owned());
        }
        let _picker = self
            .picker
            .try_lock()
            .map_err(|_| "已有 Chrome 标签页选择请求在进行".to_owned())?;
        let initial_policy = policy.read().unwrap_or_else(|p| p.into_inner()).clone();
        let plan = connection::ConnectionPlan::new(
            source,
            initial_url,
            &self.profile_dir,
            &initial_policy,
        )?;
        let id = format!("{}{}", source.prefix(), uuid::Uuid::new_v4().simple());
        if approval
            .request_approval(BrowserApprovalPrompt {
                thread_id: thread_id.to_owned(),
                run_id: run_id.to_owned(),
                tab_id: id.clone(),
                action_kind: "browser_attach_chrome".to_owned(),
                origin: None,
                can_persist: false,
                hard_high_risk: true,
                reason: plan.consent(),
            })
            .await?
            != BrowserApprovalOutcome::Allow
            || kill_switch.is_tripped()
            || !owner.active(&self.storage).await
        {
            return Err("Chrome 连接未获授权".to_owned());
        }

        let (mut socket, managed_lease) = plan.connect(&self.profile_dir).await?;
        let wait = if source == Source::ManagedChrome {
            CHROME_STARTUP
        } else {
            CHROME_CONSENT
        };
        let list = async {
            loop {
                let listed =
                    browser_command(&mut socket, "Target.getTargets", json!({}), wait).await?;
                if source != Source::ManagedChrome
                    || listed["targetInfos"].as_array().is_some_and(|ts| {
                        ts.iter().any(|t| {
                            t["type"] == "page"
                                && t["url"]
                                    .as_str()
                                    .and_then(|s| Url::parse(s).ok())
                                    .is_some_and(|u| matches!(u.scheme(), "http" | "https"))
                        })
                    })
                {
                    return Ok::<Value, String>(listed);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let mut listed = tokio::time::timeout(wait, list)
            .await
            .map_err(|_| "托管 Chrome 的起始页面尚未就绪")??;
        let entries: Vec<TargetInfo> = serde_json::from_value(listed["targetInfos"].take())
            .map_err(|_| "Chrome 未返回可选择的标签页列表".to_owned())?;
        let policy_snapshot = policy.read().unwrap_or_else(|p| p.into_inner()).clone();
        let targets = entries
            .into_iter()
            .filter_map(|target| {
                let url = target.eligible_url(&policy_snapshot)?;
                Some((target, url))
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Err("此浏览器没有符合当前站点规则的 HTTP(S) 标签页".to_owned());
        }
        let (selected, approved_url) = select_tab(approval, &owner, &id, source, &targets).await?;
        if kill_switch.is_tripped() {
            return Err("全局急停已激活，已中止 Chrome 标签页接入".to_owned());
        }
        if !owner.active(&self.storage).await {
            return Err("运行已结束，Chrome 标签页授权已失效".to_owned());
        }
        let target_id = &selected.target_id;
        if self
            .tabs
            .lock()
            .await
            .values()
            .any(|tab| tab.target_id == *target_id && !tab.stop.is_cancelled())
        {
            return Err("所选标签页已有有效授权，请使用原授权或结束该授权".into());
        }
        let mut live = browser_command(
            &mut socket,
            "Target.getTargetInfo",
            json!({ "targetId": target_id }),
            CDP_TIMEOUT,
        )
        .await?;
        let live: TargetInfo = serde_json::from_value(live["targetInfo"].take())
            .map_err(|_| "无法核实选中的 Chrome 标签页".to_owned())?;
        let latest_policy = policy.read().unwrap_or_else(|p| p.into_inner()).clone();
        if live.target_id != *target_id
            || live.eligible_url(&latest_policy).as_ref() != Some(approved_url)
        {
            return Err("选择期间 Chrome 标签页已变化，请重新选择".to_owned());
        }
        let attachment = browser_command(
            &mut socket,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            CDP_TIMEOUT,
        )
        .await?;
        let session = attachment["sessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "Chrome 没有建立所选标签页的调试会话".to_owned())?
            .to_owned();

        let (stop, stop_signal) = CancelSignal::channel();
        let (sender, receiver) = mpsc::channel(16);
        let cdp = Arc::new(CdpSession::new(Arc::new(ChromeTransport {
            sender,
            stop: stop_signal.clone(),
        })));
        let origin = approved_url.origin();
        let ks_check = kill_switch.clone();
        let tab = Arc::new(LocalChromeTab {
            target_id: target_id.clone(),
            source,
            owner: owner.clone(),
            origin: origin.ascii_serialization(),
            title: display_text(&live.title, 120),
            runner: BrowserRunner::new_with_shared_policy(
                Arc::clone(&cdp),
                Arc::clone(&policy),
                Arc::clone(approval) as Arc<dyn BrowserApprovalGate>,
            )
            .with_kill_switch_check(Arc::new(move || ks_check.is_tripped()))
            .for_local_chrome(approved_url, live.title),
            cdp,
            stop: stop.clone(),
            awaiting_human: Mutex::new(false),
        });
        drop(tokio::spawn(
            ChromeBridge {
                managed_lease,
                socket,
                receiver,
                cdp: Arc::downgrade(&tab.cdp),
                session,
                origin,
                owner: owner.clone(),
                storage: self.storage.clone(),
                stop,
                stop_signal,
                run_cancel: approval.cancel.clone(),
            }
            .run(),
        ));
        tab.initialize(approved_url).await?;
        let mut tabs = self.tabs.lock().await;
        if approval.cancel.is_cancelled() || tab.stop.is_cancelled() {
            return Err("Chrome 标签页连接已断开".to_owned());
        }
        tabs.retain(|_, previous| !previous.stop.is_cancelled());
        let output = json!({
            "tabId": id, "source": tab.source, "title": tab.title, "origin": tab.origin,
        });
        tabs.insert(id, tab);
        Ok(output)
    }

    pub(super) async fn find(
        &self,
        id: &str,
        thread: &str,
        run: &str,
    ) -> Result<Arc<LocalChromeTab>, String> {
        let tab = self
            .tabs
            .lock()
            .await
            .get(id)
            .cloned()
            .filter(|tab| tab.owner == RunOwner::from_args(thread, run) && !tab.stop.is_cancelled())
            .ok_or_else(|| "Chrome 标签页未授权或连接已失效，请重新选择".to_owned())?;
        if !tab.owner.active(&self.storage).await {
            tab.stop.cancel();
            return Err("运行已结束，Chrome 标签页授权已失效".to_owned());
        }
        Ok(tab)
    }

    pub(super) async fn list(&self, thread: &str, run: &str) -> Vec<Value> {
        let owner = RunOwner::from_args(thread, run);
        if !owner.active(&self.storage).await {
            return Vec::new();
        }
        let mut tabs = self.tabs.lock().await;
        tabs.retain(|_, tab| !tab.stop.is_cancelled());
        tabs.iter().filter(|(_, tab)| tab.owner == owner).map(|(id, tab)| {
            json!({ "tabId": id, "source": tab.source, "title": tab.title, "origin": tab.origin })
        }).collect()
    }

    pub(super) async fn detach(&self, id: &str, thread: &str, run: &str) -> Result<(), String> {
        let tab = self.find(id, thread, run).await?;
        tab.stop.cancel();
        self.tabs.lock().await.remove(id);
        Ok(())
    }

    pub(super) async fn shutdown(&self) {
        let mut tabs = self.tabs.lock().await;
        for (_, tab) in tabs.drain() {
            tab.stop.cancel();
        }
    }
}

pub(super) struct LocalChromeTab {
    target_id: String,
    source: Source,
    owner: RunOwner,
    origin: String,
    title: String,
    cdp: Arc<CdpSession>,
    runner: BrowserRunner,
    stop: CancelController,
    awaiting_human: Mutex<bool>,
}

impl LocalChromeTab {
    async fn initialize(&self, approved_url: &Url) -> Result<(), String> {
        self.cdp
            .call_with_timeout("Page.enable", json!({}), CHROME_STARTUP)
            .await
            .map_err(|err| err.to_string())?;
        // A newly launched Chrome advertises the requested URL before its first
        // document commits. Only wait out that initial empty document; any
        // committed URL other than the approved one requires another choice.
        let verify = async {
            loop {
                let tree = self
                    .cdp
                    .call("Page.getFrameTree", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                let frame = &tree["frameTree"]["frame"];
                let actual = frame["url"].as_str().ok_or("Chrome 未提供主文档地址")?;
                let fragment = frame["urlFragment"].as_str().unwrap_or_default();
                if Url::parse(&format!("{actual}{fragment}")).ok().as_ref() == Some(approved_url) {
                    return Ok(());
                }
                if !matches!(actual, "" | "about:blank" | ":") {
                    return Err("接入期间 Chrome 页面已经变化，请重新选择".to_owned());
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(4), verify)
            .await
            .map_err(|_| "Chrome 尚未提交用户选择的页面，请重新选择")??;
        self.cdp
            .call("Network.enable", json!({}))
            .await
            .map_err(|err| err.to_string())?;
        self.cdp
            .call("Runtime.enable", json!({}))
            .await
            .map_err(|err| err.to_string())?;
        // Drop diagnostics buffered before tab authorization.
        drop(self.cdp.drain_diagnostics_delta());
        Ok(())
    }

    pub(super) async fn run(
        &self,
        request: BrowserBatchRequest,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<BrowserBatchReport, String> {
        let mut paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页正在等待人工接管或已失效".to_owned());
        }
        let report = self.runner.run_batch_with_approval(request, approval).await;
        *paused = report.awaiting_human;
        Ok(report)
    }

    pub(super) async fn handoff(
        &self,
        approval: &HostApprovalGate,
        id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let mut paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        *paused = true;
        self.cdp.invalidate_observations();
        let resumed = approval
            .request_human_takeover(&self.owner.thread, &self.owner.run, id, reason)
            .await?;
        if resumed && !self.stop.is_cancelled() {
            *paused = false;
            Ok(true)
        } else {
            self.stop.cancel();
            Ok(false)
        }
    }

    pub(super) async fn diagnostics(&self) -> Result<DiagnosticsDelta, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner.enforce_live_document_not_denied().await?;
        Ok(self.cdp.drain_diagnostics_delta())
    }

    pub(super) async fn console_messages(
        &self,
        only_errors: bool,
        pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Result<Vec<ConsoleDiagnostic>, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner.enforce_live_document_not_denied().await?;
        Ok(self
            .runner
            .query_console_messages(only_errors, pattern, limit, clear))
    }

    pub(super) async fn network_requests(
        &self,
        only_errors: bool,
        url_pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Result<Vec<NetworkRequestEntry>, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner.enforce_live_document_not_denied().await?;
        Ok(self
            .runner
            .query_network_requests(only_errors, url_pattern, limit, clear))
    }

    pub(super) async fn find_elements(
        &self,
        tab_id: &str,
        query: &str,
        max_results: usize,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Vec<PrunedAxNode>, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_find",
                approval,
            )
            .await?;
        self.runner
            .find_elements(query, max_results, &self.owner.thread.0, &self.owner.run.0)
            .await
    }

    pub(super) async fn extract_page_text(
        &self,
        tab_id: &str,
        max_chars: usize,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Value, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_get_text",
                approval,
            )
            .await?;
        self.runner.extract_page_text(max_chars).await
    }

    pub(super) async fn query_elements(
        &self,
        tab_id: &str,
        query: BrowserElementQuery,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Value, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_query",
                approval,
            )
            .await?;
        self.runner.query_elements(query).await
    }

    pub(super) async fn element_info_at(
        &self,
        tab_id: &str,
        x: f64,
        y: f64,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Value, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_element_info",
                approval,
            )
            .await?;
        self.runner.element_info_at(x, y).await
    }

    pub(super) async fn list_downloads(&self) -> Result<Vec<DownloadEntry>, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner.enforce_live_document_not_denied().await?;
        Ok(self.runner.list_downloads())
    }

    pub(super) async fn download_media(
        &self,
        tab_id: &str,
        ref_id: Option<&str>,
        url: Option<&str>,
        save_to: &str,
        workspace_root: &std::path::Path,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Value, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_download_media",
                approval,
            )
            .await?;
        self.runner
            .download_media(
                ref_id,
                url,
                save_to,
                workspace_root,
                &self.owner.thread.0,
                &self.owner.run.0,
            )
            .await
    }

    pub(super) async fn upload_image_bytes(
        &self,
        ref_id: &str,
        image_bytes: &[u8],
        filename: &str,
        tab_id: &str,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<String, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .upload_image_bytes(
                ref_id,
                image_bytes,
                filename,
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                approval,
            )
            .await
    }

    pub(super) async fn insert_text_isolated(
        &self,
        tab_id: &str,
        text: &str,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<(), String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_clipboard_paste",
                approval,
            )
            .await?;
        self.runner.insert_text_isolated(text).await
    }

    pub(super) async fn capture_png_bytes(
        &self,
        tab_id: &str,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Vec<u8>, String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可观察".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_recording",
                approval,
            )
            .await?;
        self.runner.capture_png_bytes().await
    }

    pub(super) async fn encode_recording_to_file(
        &self,
        tab_id: &str,
        session: &mut ActiveRecording,
        output_path: &Path,
        workspace_root: &Path,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<(PathBuf, RecordingFormat, usize), String> {
        let paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页当前不可录屏".to_owned());
        }
        self.runner
            .enforce_live_document_policy(
                &self.owner.thread.0,
                &self.owner.run.0,
                tab_id,
                "browser_recording",
                approval,
            )
            .await?;
        let png = self.runner.capture_png_bytes().await?;
        session.push_frame(png, 250, None, false);
        encode_recording_to_file(&self.runner, session, output_path, workspace_root).await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn record_scripted_demo(
        &self,
        id: &str,
        steps: &[RecordingScriptStep],
        format: RecordingFormat,
        fps: u8,
        show_cursor: bool,
        max_width: u32,
        output_path: &Path,
        workspace_root: &Path,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<Value, String> {
        let mut paused = self
            .awaiting_human
            .try_lock()
            .map_err(|_| "所选 Chrome 标签页正忙".to_owned())?;
        if *paused || self.stop.is_cancelled() {
            return Err("所选 Chrome 标签页正在等待人工接管或已失效".to_owned());
        }
        let result = record_scripted_demo(
            &self.runner,
            id,
            &self.owner.thread.0,
            &self.owner.run.0,
            steps,
            format,
            fps,
            show_cursor,
            max_width,
            output_path,
            workspace_root,
            approval,
        )
        .await;
        if let Err(ref msg) = result
            && msg.contains("人工接管")
        {
            *paused = true;
        }
        result
    }
}

impl Drop for LocalChromeTab {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

async fn select_tab<'a>(
    approval: &HostApprovalGate,
    owner: &RunOwner,
    grant: &str,
    source: Source,
    targets: &'a [(TargetInfo, Url)],
) -> Result<&'a (TargetInfo, Url), String> {
    let question_id = format!("select_{grant}");
    let labels: Vec<_> = targets
        .iter()
        .enumerate()
        .map(|(index, (target, url))| {
            let title = display_text(&target.title, 100);
            let title = if title.trim().is_empty() {
                "无标题"
            } else {
                &title
            };
            QuestionOption {
                label: format!("{} · {title}", index + 1),
                description: Some(format!(
                    "{}{}",
                    url.origin().ascii_serialization(),
                    display_text(url.path(), 120)
                )),
            }
        })
        .collect();
    let mut options = labels.clone();
    options.push(QuestionOption {
        label: "取消接入".to_owned(),
        description: None,
    });
    let question = QuestionItem {
        id: question_id.clone(),
        header: Some(
            match source {
                Source::LocalChrome => "本机 Chrome 标签页",
                Source::ManagedChrome => "托管 Chrome 标签页",
                Source::RemoteCdp => "远端浏览器标签页",
            }
            .to_owned(),
        ),
        question: "请选择允许此 chat 运行观察和操作的 Chrome 标签页。授权限于该标签页的当前站点。"
            .to_owned(),
        multi_select: false,
        options,
    };
    let answer = approval
        .approvals
        .request_host_private_question(&owner.thread, &owner.run, question, &approval.cancel)
        .await
        .map_err(|err| err.to_string())?;
    if let [answer] = answer.answers.as_slice()
        && answer.question_id == question_id
        && answer.custom_text.is_none()
        && let [label] = answer.selected.as_slice()
        && let Some(index) = labels.iter().position(|option| option.label == *label)
    {
        return Ok(&targets[index]);
    }
    Err("没有获准接入的 Chrome 标签页".to_owned())
}

fn display_text(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect()
}

/// Returns `true` when any local Chromium-family user data directory exposes a live
/// `DevToolsActivePort` file (Chrome 144+ `chrome://inspect/#remote-debugging` enabled).
#[must_use]
pub fn has_local_chrome_devtools_port() -> bool {
    chrome_data_dirs()
        .into_iter()
        .any(|dir| devtools_endpoint(&dir).is_some())
}

fn chrome_data_dirs() -> Vec<PathBuf> {
    if let Some(path) =
        std::env::var_os("PIGCODE_CHROME_USER_DATA_DIR").filter(|path| !path.is_empty())
    {
        return vec![PathBuf::from(path)];
    }
    #[cfg(target_os = "macos")]
    {
        let Some(home) = std::env::home_dir() else {
            return Vec::new();
        };
        let app_sup = home.join("Library/Application Support");
        [
            "Google/Chrome",
            "Google/Chrome Canary",
            "Google/Chrome Beta",
            "Chromium",
            "Microsoft Edge",
            "BraveSoftware/Brave-Browser",
            "Arc/User Data",
            "Vivaldi",
        ]
        .into_iter()
        .map(|rel| app_sup.join(rel))
        .collect()
    }
    #[cfg(target_os = "windows")]
    {
        let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
            return Vec::new();
        };
        [
            "Google/Chrome/User Data",
            "Google/Chrome SxS/User Data",
            "Google/Chrome Beta/User Data",
            "Chromium/User Data",
            "Microsoft/Edge/User Data",
            "BraveSoftware/Brave-Browser/User Data",
            "Vivaldi/User Data",
        ]
        .into_iter()
        .map(|rel| local.join(rel))
        .collect()
    }
    #[cfg(target_os = "linux")]
    {
        let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        else {
            return Vec::new();
        };
        [
            "google-chrome",
            "google-chrome-beta",
            "google-chrome-unstable",
            "chromium",
            "microsoft-edge",
            "BraveSoftware/Brave-Browser",
            "vivaldi",
        ]
        .into_iter()
        .map(|rel| config.join(rel))
        .collect()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    Vec::new()
}

fn devtools_endpoint(dir: &std::path::Path) -> Option<(u16, String)> {
    let path = dir.join("DevToolsActivePort");
    let metadata = std::fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > 512 {
        return None;
    }
    let mut contents = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(513)
        .read_to_string(&mut contents)
        .ok()?;
    let mut lines = contents.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    (port != 0 && valid_browser_path(path) && contents.len() <= 512)
        .then(|| (port, path.to_owned()))
}

fn valid_browser_path(path: &str) -> bool {
    path == "/devtools/browser"
        || path
            .strip_prefix("/devtools/browser/")
            .is_some_and(|token| {
                !token.is_empty()
                    && token.len() <= 128
                    && token
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
}

async fn connect() -> Result<ChromeSocket, String> {
    let endpoints: Vec<(u16, String)> = chrome_data_dirs()
        .into_iter()
        .filter_map(|p| devtools_endpoint(&p))
        .collect();
    if endpoints.is_empty() {
        return Err(CHROME_GUIDANCE.to_owned());
    }
    let mut last_err = format!("未能连接本机 Chrome。{CHROME_GUIDANCE}");
    for (port, path) in endpoints {
        match connect_loopback(port, &path).await {
            Ok(socket) => return Ok(socket),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

async fn connect_loopback(port: u16, path: &str) -> Result<ChromeSocket, String> {
    let connect = async {
        let stream = TcpStream::connect(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|err| err.to_string())?;
        let config = WebSocketConfig::default().max_message_size(Some(16 * 1024 * 1024));
        let (socket, _) = client_async_with_config(
            format!("ws://127.0.0.1:{port}{path}"),
            tokio_tungstenite::MaybeTlsStream::Plain(stream),
            Some(config),
        )
        .await
        .map_err(|err| err.to_string())?;
        Ok::<_, String>(socket)
    };
    tokio::time::timeout(CHROME_CONSENT, connect)
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| format!("未能连接本机 Chrome。{CHROME_GUIDANCE}"))
}

async fn browser_command(
    socket: &mut ChromeSocket,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let command = async {
        // Root commands run sequentially before the page-only bridge is installed.
        socket
            .send(Message::Text(
                json!({ "id": 1, "method": method, "params": params })
                    .to_string()
                    .into(),
            ))
            .await
            .map_err(|_| "Chrome 已关闭调试连接".to_owned())?;
        while let Some(Ok(message)) = socket.next().await {
            if let Message::Text(text) = message
                && let Ok(mut message) = serde_json::from_str::<Value>(&text)
                && message["id"] == 1
                && message.get("sessionId").is_none()
            {
                if message.get("error").is_some() {
                    return Err(format!("Chrome 未批准或无法完成 {method} 请求"));
                }
                return Ok(message["result"].take());
            }
        }
        Err(format!("Chrome 连接已关闭。{CHROME_GUIDANCE}"))
    };
    tokio::time::timeout(timeout, command)
        .await
        .map_err(|_| format!("等待 Chrome 响应超时。{CHROME_GUIDANCE}"))?
}

struct ChromeTransport {
    sender: mpsc::Sender<Vec<u8>>,
    stop: CancelSignal,
}

impl CdpTransport for ChromeTransport {
    fn send_cdp_json(&self, message: &[u8]) -> Result<(), String> {
        if self.stop.is_cancelled() {
            return Err("本机 Chrome 标签页连接已断开".to_owned());
        }
        self.sender
            .try_send(message.to_vec())
            .map_err(|_| "本机 Chrome 标签页连接不可用".to_owned())
    }
}

struct ChromeBridge {
    managed_lease: Option<tokio::sync::oneshot::Sender<()>>,
    socket: ChromeSocket,
    receiver: mpsc::Receiver<Vec<u8>>,
    cdp: Weak<CdpSession>,
    session: String,
    origin: Origin,
    owner: RunOwner,
    storage: StorageHandle,
    stop: CancelController,
    stop_signal: CancelSignal,
    run_cancel: CancelSignal,
}

impl ChromeBridge {
    async fn run(mut self) {
        let mut check_run = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                biased;
                () = self.stop_signal.cancelled() => break,
                () = self.run_cancel.cancelled() => break,
                _ = check_run.tick() => {
                    if !self.owner.active(&self.storage).await {
                        break;
                    }
                }
                incoming = self.socket.next() => {
                    match incoming {
                        Some(Ok(Message::Text(message))) => {
                            if !self.receive(&message) {
                                break;
                            }
                        }
                        None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                        _ => {}
                    }
                }
                Some(outgoing) = self.receiver.recv() => {
                    let Ok(mut command) = serde_json::from_slice::<Value>(&outgoing) else { break };
                    command["sessionId"] = json!(self.session);
                    let write = self.socket.send(Message::Text(command.to_string().into()));
                    if !matches!(tokio::time::timeout(CDP_TIMEOUT, write).await, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
        self.stop.cancel();
        if let Some(cdp) = self.cdp.upgrade() {
            cdp.handle_detached();
        }
        if self.managed_lease.is_some() {
            drop(
                tokio::time::timeout(
                    Duration::from_secs(1),
                    self.socket.send(Message::Text(
                        json!({"id": i32::MAX,"method":"Browser.close"})
                            .to_string()
                            .into(),
                    )),
                )
                .await,
            );
        }
        // Closing this socket detaches its sessions without closing Chrome's tab.
        drop(tokio::time::timeout(Duration::from_secs(1), self.socket.close(None)).await);
    }

    fn receive(&self, message: &str) -> bool {
        let Ok(mut message) = serde_json::from_str::<Value>(message) else {
            return false;
        };
        let session = message["sessionId"].as_str();
        let method = message["method"].as_str().unwrap_or_default();
        if session != Some(&self.session) {
            return method != "Target.detachedFromTarget"
                || message["params"]["sessionId"].as_str() != Some(&self.session);
        }
        let Some(cdp) = self.cdp.upgrade() else {
            return false;
        };
        if method == "Inspector.detached" {
            return false;
        }
        if method == "Page.frameNavigated" {
            let frame = &message["params"]["frame"];
            if frame.get("parentId").is_none()
                && !frame["url"]
                    .as_str()
                    .and_then(|url| Url::parse(url).ok())
                    .is_some_and(|url| {
                        matches!(url.scheme(), "http" | "https") && url.origin() == self.origin
                    })
            {
                return false;
            }
        }
        if let Some(id) = message["id"].as_i64().and_then(|id| i32::try_from(id).ok()) {
            if message.get("error").is_some() {
                cdp.handle_method_result(id, false, message["error"].take());
            } else {
                cdp.handle_method_result(id, true, message["result"].take());
            }
        } else if !method.is_empty() {
            cdp.handle_event(method.to_owned(), message["params"].take());
        }
        true
    }
}
