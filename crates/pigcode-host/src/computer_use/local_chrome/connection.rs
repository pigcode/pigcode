//! The Host chooses the executable or endpoint. Tool callers can select a source,
//! but cannot supply a CDP address, executable, profile directory or launch flags.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pigcode_browser_engine::{SiteAccessDecision, SitePolicy};
use serde::Deserialize;
use tokio::sync::oneshot;
use tokio_tungstenite::{connect_async_with_config, tungstenite::protocol::WebSocketConfig};
use url::Url;

use super::{CDP_TIMEOUT, ChromeSocket, connect_loopback, devtools_endpoint, valid_browser_path};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    #[default]
    LocalChrome,
    ManagedChrome,
    RemoteCdp,
}

impl Source {
    pub(super) fn prefix(self) -> &'static str {
        match self {
            Self::LocalChrome => "local-chrome-",
            Self::ManagedChrome => "managed-chrome-",
            Self::RemoteCdp => "remote-cdp-",
        }
    }
}
pub(crate) fn is_grant(id: &str) -> bool {
    [
        Source::LocalChrome,
        Source::ManagedChrome,
        Source::RemoteCdp,
    ]
    .iter()
    .any(|s| id.starts_with(s.prefix()))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Preferences {
    managed_chrome_binary: String,
    remote_cdp_url: String,
}

pub(super) enum ConnectionPlan {
    Local,
    Managed { binary: PathBuf, url: Url },
    Remote { endpoint: Url },
}

impl ConnectionPlan {
    pub(super) fn new(
        source: Source,
        initial_url: Option<&str>,
        profile: &Path,
        policy: &SitePolicy,
    ) -> Result<Self, String> {
        if source != Source::ManagedChrome && initial_url.is_some() {
            return Err("只有托管 Chrome 可以指定启动网址".into());
        }
        if source == Source::LocalChrome {
            return Ok(Self::Local);
        }
        let prefs: Preferences = match std::fs::read(profile.join("browser-settings.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "浏览器连接配置无效")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Preferences::default(),
            Err(_) => return Err("宿主无法读取浏览器连接配置".into()),
        };
        match source {
            Source::ManagedChrome => {
                let raw = initial_url.ok_or("托管 Chrome 需要指定 HTTP(S) 启动网址")?;
                let url = Url::parse(raw).map_err(|_| "无效的托管 Chrome 启动网址")?;
                if !matches!(url.scheme(), "http" | "https")
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || matches!(
                        policy.evaluate_url(raw).map_err(|e| e.to_string())?,
                        SiteAccessDecision::Deny { .. }
                    )
                {
                    return Err("站点规则不允许此启动网址".into());
                }
                Ok(Self::Managed {
                    binary: chrome_binary(&prefs.managed_chrome_binary)?,
                    url,
                })
            }
            Source::RemoteCdp => Ok(Self::Remote {
                endpoint: pigcode_browser_engine::profile::remote_cdp_endpoint(
                    &prefs.remote_cdp_url,
                )?,
            }),
            Source::LocalChrome => unreachable!(),
        }
    }
    pub(super) fn consent(&self) -> String {
        match self {
        Self::Local=>"允许 Pigcode 连接本机 Chrome 并显示可选标签页。若 Chrome 弹出连接确认，请按需允许。".into(),
        Self::Managed{url,..}=>format!("允许宿主用独立临时配置启动 Chrome、打开 {} 并显示标签页选择器？本次授权结束后将关闭该实例。",url.origin().ascii_serialization()),
        Self::Remote{endpoint}=>format!("允许宿主连接已配置的浏览器 {} 并显示可选标签页？选择后仅授权该页和当前站点。",endpoint.origin().ascii_serialization()),
    }
    }

    pub(super) async fn connect(
        self,
        profile: &Path,
    ) -> Result<(ChromeSocket, Option<oneshot::Sender<()>>), String> {
        match self {
            Self::Local => Ok((super::connect().await?, None)),
            Self::Remote { endpoint } => Ok((
                tokio::time::timeout(CDP_TIMEOUT, remote_socket(endpoint))
                    .await
                    .map_err(|_| "远端 CDP 连接超时")??,
                None,
            )),
            Self::Managed { binary, url } => {
                let parent = profile.join("managed-chrome");
                std::fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
                let directory = tempfile::Builder::new()
                    .prefix("run-")
                    .tempdir_in(parent)
                    .map_err(|e| e.to_string())?;
                let path = directory.path().to_owned();
                let mut child = tokio::process::Command::new(binary)
                    .arg(format!("--user-data-dir={}", path.display()))
                    .args([
                        "--remote-debugging-address=127.0.0.1",
                        "--remote-debugging-port=0",
                        "--no-first-run",
                        "--no-default-browser-check",
                    ])
                    .arg(url.as_str())
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .spawn()
                    .map_err(|e| format!("托管 Chrome 启动失败：{e}"))?;
                // The watcher owns the private directory until our child has exited, even if the caller cancels during startup.
                let (lease, mut end) = oneshot::channel();
                let (exited, mut closed) = oneshot::channel();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = child.wait() => {}
                        _ = &mut end => {
                            if tokio::time::timeout(Duration::from_secs(2), child.wait()).await.is_err() {
                                drop(child.kill().await);
                            }
                        }
                    }
                    let path = directory.keep();
                    for attempt in 0..50 {
                        match tokio::fs::remove_dir_all(&path).await {
                            Ok(()) => break,
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                            Err(e)
                                if attempt < 49
                                    && matches!(
                                        e.kind(),
                                        std::io::ErrorKind::PermissionDenied
                                            | std::io::ErrorKind::DirectoryNotEmpty
                                    ) =>
                            {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                            Err(e) => {
                                tracing::warn!(kind=?e.kind(),"managed Chrome temporary profile cleanup failed");
                                break;
                            }
                        }
                    }
                    if exited.send(()).is_err() {
                        tracing::trace!("managed Chrome startup observer released");
                    }
                });
                let startup = async {
                    loop {
                        if let Some((port, path)) = devtools_endpoint(&path)
                            && let Ok(socket) = connect_loopback(port, &path).await
                        {
                            return Ok(socket);
                        }
                        tokio::select! {
                            _ = &mut closed => return Err("托管 Chrome 在就绪前退出".to_owned()),
                            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                        }
                    }
                };
                let socket = tokio::time::timeout(Duration::from_secs(45), startup)
                    .await
                    .map_err(|_| "托管 Chrome 启动超时")??;
                Ok((socket, Some(lease)))
            }
        }
    }
}

fn chrome_binary(configured: &str) -> Result<PathBuf, String> {
    if !configured.trim().is_empty() {
        let path = PathBuf::from(configured.trim());
        return (path.is_absolute() && path.is_file())
            .then_some(path)
            .ok_or_else(|| "托管 Chrome 可执行文件必须是有效的绝对路径".into());
    }
    #[cfg(target_os = "macos")]
    let candidates: Vec<PathBuf> = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Google Chrome Canary.app/Contents/MacOS/Google Chrome Canary",
        "/Applications/Google Chrome Beta.app/Contents/MacOS/Google Chrome Beta",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Arc.app/Contents/MacOS/Arc",
        "/Applications/Vivaldi.app/Contents/MacOS/Vivaldi",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    #[cfg(windows)]
    let candidates: Vec<PathBuf> = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .flat_map(|dir| {
            let base = PathBuf::from(dir);
            [
                base.join("Google/Chrome/Application/chrome.exe"),
                base.join("Google/Chrome SxS/Application/chrome.exe"),
                base.join("Chromium/Application/chrome.exe"),
                base.join("Microsoft/Edge/Application/msedge.exe"),
                base.join("BraveSoftware/Brave-Browser/Application/brave.exe"),
                base.join("Vivaldi/Application/vivaldi.exe"),
            ]
        })
        .collect();
    #[cfg(not(any(windows, target_os = "macos")))]
    let candidates: Vec<PathBuf> = [
        "/usr/bin/google-chrome-stable",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge-stable",
        "/usr/bin/microsoft-edge",
        "/usr/bin/brave-browser",
        "/usr/bin/vivaldi",
        "/snap/bin/chromium",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect();
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| "请在「桌面与浏览器」设置中指定 Chrome 可执行文件".into())
}

async fn remote_socket(mut endpoint: Url) -> Result<ChromeSocket, String> {
    if matches!(endpoint.scheme(), "http" | "https") {
        let prefix = endpoint
            .path()
            .trim_end_matches('/')
            .strip_suffix("/json/version")
            .unwrap_or(endpoint.path().trim_end_matches('/'))
            .to_owned();
        endpoint.set_path(&format!("{prefix}/json/version"));
        let response = crate::capabilities::send_http_once(
            hyper::Method::GET,
            &endpoint,
            &BTreeMap::new(),
            None,
            32 * 1024,
        )
        .await
        .map_err(|_| "远端浏览器发现请求失败")?;
        if !response.status.is_success() {
            return Err(format!("远端浏览器发现返回 HTTP {}", response.status));
        }
        #[derive(Deserialize)]
        struct Version {
            #[serde(rename = "webSocketDebuggerUrl")]
            ws: String,
        }
        let version: Version =
            serde_json::from_slice(&response.body).map_err(|_| "远端没有提供浏览器 WebSocket")?;
        let advertised = Url::parse(&version.ws).map_err(|_| "远端浏览器 WebSocket 格式无效")?;
        let (_, id) = advertised
            .path()
            .rsplit_once("/devtools/browser")
            .ok_or("远端没有提供浏览器级端点")?;
        let path = format!("/devtools/browser{id}");
        if !matches!(advertised.scheme(), "ws" | "wss") || !valid_browser_path(&path) {
            return Err("远端没有提供有效的浏览器级端点".into());
        }
        let scheme = if endpoint.scheme() == "https" {
            "wss"
        } else {
            "ws"
        };
        endpoint
            .set_scheme(scheme)
            .map_err(|()| "无法转换 CDP 地址")?;
        endpoint.set_path(&format!("{prefix}{path}"));
    }
    let config = WebSocketConfig::default().max_message_size(Some(16 * 1024 * 1024));
    let (socket, _) = connect_async_with_config(endpoint.as_str(), Some(config), true)
        .await
        .map_err(|_| "无法连接用户配置的 CDP 浏览器端点")?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn discovery_uses_only_the_configured_authority_and_proxy_prefix() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = Url::parse(&format!(
            "http://{}/chrome?workspace=qa",
            server.local_addr().unwrap()
        ))
        .unwrap();
        let serve = tokio::spawn(async move {
            let (mut http, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(http.read_u8().await.unwrap());
            }
            assert!(request.starts_with(b"GET /chrome/json/version?workspace=qa "));
            let body =
                r#"{"webSocketDebuggerUrl":"ws://other.invalid:1/devtools/browser/test-id"}"#;
            http.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
            drop(http);
            let (ws, _) = server.accept().await.unwrap();
            let expected = b"GET /chrome/devtools/browser/test-id?workspace=qa ";
            let mut prefix = vec![0u8; expected.len()];
            tokio::time::timeout(Duration::from_secs(2), async {
                while ws.peek(&mut prefix).await.unwrap() < expected.len() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(&prefix, expected);
            let _socket = tokio_tungstenite::accept_async(ws).await.unwrap();
        });
        let _socket = tokio::time::timeout(Duration::from_secs(3), remote_socket(endpoint))
            .await
            .unwrap()
            .unwrap();
        serve.await.unwrap();
    }

    #[test]
    fn external_targets_are_host_configured_and_start_urls_are_managed_only() {
        let dir = tempfile::tempdir().unwrap();
        let p = SitePolicy::default();
        assert!(ConnectionPlan::new(Source::RemoteCdp, None, dir.path(), &p).is_err());
        assert!(
            ConnectionPlan::new(
                Source::LocalChrome,
                Some("https://example.test"),
                dir.path(),
                &p
            )
            .is_err()
        );
        assert!(
            ConnectionPlan::new(
                Source::ManagedChrome,
                Some("file:///tmp/example"),
                dir.path(),
                &p
            )
            .is_err()
        );
        for endpoint in [
            "ws://example.test/devtools/page/id",
            "http://u:p@example.test",
            "file:///tmp/cdp",
            "https://example.test/#fragment",
        ] {
            assert!(pigcode_browser_engine::profile::remote_cdp_endpoint(endpoint).is_err());
        }
    }
}
