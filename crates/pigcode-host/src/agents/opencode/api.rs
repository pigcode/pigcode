use super::{AgentError, AgentLaunchConfig, ManagedChild, ProcessTreeRegistry, runtime};
use crate::capabilities::{open_http_response, send_http_once};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use hyper::{Method, StatusCode, body::Incoming};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::time::{sleep, timeout};
use url::Url;
use zeroize::Zeroizing;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

pub(super) fn problem(message: impl Into<String>) -> AgentError {
    AgentError::Protocol {
        code: None,
        message: message.into(),
    }
}

pub(super) fn unavailable(message: impl Into<String>) -> AgentError {
    AgentError::Unavailable {
        message: message.into(),
    }
}

pub(crate) fn validate_url(raw: &str) -> Result<Url, AgentError> {
    let url = Url::parse(raw.trim()).map_err(|_| invalid_url())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid_url());
    }
    Ok(url)
}
fn invalid_url() -> AgentError {
    AgentError::InvalidConfig {
        message: "服务地址需为 HTTP 或 HTTPS，不能包含密码、查询参数或片段".into(),
    }
}

pub(super) fn external(config: &AgentLaunchConfig) -> Option<&str> {
    config
        .extra
        .get("serverUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

pub(crate) fn check_version(version: &str) -> Result<bool, AgentError> {
    let v = version
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or_default();
    let mut parts = v.split('.').map(str::parse::<u32>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(1)), Some(Ok(minor)), Some(Ok(patch))) if (minor, patch) >= (14, 19) => Ok(false),
        (Some(Ok(2)), Some(Ok(minor)), Some(Ok(patch))) if (minor, patch) >= (0, 18) => Ok(true),
        _ => Err(unavailable(
            "需要 OpenCode 1.14.19 及以上的 1.x 或 2.0.18 及以上的 2.x",
        )),
    }
}

struct Client {
    base: Url,
    password: Zeroizing<String>,
}

pub(super) struct Service {
    client: Client,
    pub version: String,
    pub v2: bool,
    _process: Option<ManagedChild>,
}

fn check_status(status: StatusCode) -> Result<(), AgentError> {
    if status.is_success() {
        return Ok(());
    }
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err(AgentError::AuthRequired {
            message: "OpenCode 服务拒绝了当前密码".into(),
        });
    }
    Err(AgentError::Protocol {
        code: Some(i64::from(status.as_u16())),
        message: format!("OpenCode 服务返回 HTTP {}", status.as_u16()),
    })
}

impl Client {
    fn headers(&self) -> BTreeMap<String, String> {
        let mut headers = BTreeMap::from([("content-type".into(), "application/json".into())]);
        if !self.password.is_empty() {
            let token = Zeroizing::new(format!("opencode:{}", self.password.as_str()));
            headers.insert(
                "authorization".into(),
                format!("Basic {}", STANDARD.encode(token.as_bytes())),
            );
        }
        headers
    }
    fn url(&self, path: &str) -> Result<Url, AgentError> {
        let base = self.base.as_str().trim_end_matches('/');
        Url::parse(&format!("{base}{path}")).map_err(|_| invalid_url())
    }
    async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, AgentError> {
        let bytes = body.map(|v| Bytes::from(v.to_string()));
        let url = self.url(path)?;
        let headers = self.headers();
        let res = timeout(REQUEST_TIMEOUT, async {
            let mut delays = [100, 220, 450, 900].into_iter();
            loop {
                let response =
                    send_http_once(method.clone(), &url, &headers, bytes.clone(), MAX_RESPONSE)
                        .await?;
                // A newly started server may return 503 until its location is ready.
                // Never replay a session mutation or a submitted prompt.
                if method == Method::GET
                    && response.status == StatusCode::SERVICE_UNAVAILABLE
                    && let Some(wait) = delays.next()
                {
                    sleep(Duration::from_millis(wait)).await;
                    continue;
                }
                return Ok::<_, crate::capabilities::CapabilityInfraError>(response);
            }
        })
        .await
        .map_err(|_| AgentError::Timeout {
            message: "OpenCode 服务请求超时".into(),
        })?
        .map_err(|_| unavailable("无法连接 OpenCode 服务，请检查地址、网络和证书"))?;
        check_status(res.status)?;
        if res.body.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&res.body)
            .map_err(|_| problem("OpenCode 服务返回的内容不是有效的 JSON"))
    }
    async fn handshake(&self, expected: Option<bool>) -> Result<(String, bool), AgentError> {
        // A refused socket during cold start says nothing about the protocol
        // version. Never race a booting v2 server with a v1 health request.
        let info = match expected {
            Some(true) => self.json(Method::GET, "/api/info", None).await?,
            Some(false) => self.json(Method::GET, "/global/health", None).await?,
            None => match self.json(Method::GET, "/api/info", None).await {
                Ok(value) if value["version"].is_string() => value,
                Err(
                    err @ (AgentError::AuthRequired { .. }
                    | AgentError::Unavailable { .. }
                    | AgentError::Timeout { .. }),
                ) => return Err(err),
                _ => self.json(Method::GET, "/global/health", None).await?,
            },
        };
        let version = info["version"]
            .as_str()
            .ok_or_else(|| problem("无法确定 OpenCode 服务版本"))?;
        Ok((version.to_owned(), check_version(version)?))
    }
}

impl Service {
    pub async fn connect(
        config: &AgentLaunchConfig,
        cwd: &Path,
        tree: Option<&ProcessTreeRegistry>,
    ) -> Result<Self, AgentError> {
        let configured = config
            .env
            .get("OPENCODE_SERVER_PASSWORD")
            .filter(|s| !s.is_empty())
            .cloned();
        if let Some(raw) = external(config) {
            // An external service is never spawned, shut down, or sent a local ambient password.
            let client = Client {
                base: validate_url(raw)?,
                password: Zeroizing::new(configured.unwrap_or_default()),
            };
            let (version, v2) = client.handshake(None).await?;
            return Ok(Self {
                client,
                version,
                v2,
                _process: None,
            });
        }
        let binary = runtime::binary(config, "opencode")?;
        let expected = check_version(&runtime::version(config, &binary).await?)?;
        let password =
            Zeroizing::new(configured.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()));
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|l| l.local_addr())
            .map_err(|_| unavailable("无法为 OpenCode 分配本机端口"))?
            .port();
        let mut cmd = runtime::command(
            config,
            &binary,
            &[
                "serve".into(),
                "--hostname".into(),
                "127.0.0.1".into(),
                "--port".into(),
                port.to_string(),
            ],
        );
        cmd.current_dir(cwd)
            .stdout(Stdio::null())
            .env("OPENCODE_SERVER_PASSWORD", password.as_str())
            .env("OPENCODE_SERVER_USERNAME", "opencode")
            .env("OPENCODE_DISABLE_AUTOUPDATE", "true");
        let mut process =
            ManagedChild::spawn(cmd, tree, "opencode", config.instance_id.as_deref())?;
        let client = Client {
            base: validate_url(&format!("http://127.0.0.1:{port}"))?,
            password,
        };
        let (version, v2) = timeout(Duration::from_secs(25), async {
            loop {
                if !matches!(process.child.try_wait(), Ok(None)) {
                    return Err(unavailable("OpenCode 服务启动后退出，请检查主机配置"));
                }
                match client.handshake(Some(expected)).await {
                    Ok(status) => return Ok(status),
                    Err(AgentError::Unavailable { .. }) => sleep(Duration::from_millis(80)).await,
                    Err(e) => return Err(e),
                }
            }
        })
        .await
        .map_err(|_| AgentError::Timeout {
            message: "OpenCode 服务启动超时".into(),
        })??;
        if expected != v2 {
            return Err(problem("OpenCode 服务与已选程序的主版本不一致"));
        }
        Ok(Self {
            client,
            version,
            v2,
            _process: Some(process),
        })
    }

    pub fn location(&self, cwd: &Path) -> String {
        let name = if self.v2 {
            "location[directory]"
        } else {
            "directory"
        };
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair(name, &cwd.to_string_lossy())
            .finish()
    }
    pub async fn json(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, AgentError> {
        self.client.json(method, path, body).await
    }
    pub async fn events(&self, cwd: &Path) -> Result<Incoming, AgentError> {
        let path = if self.v2 {
            "/api/event".into()
        } else {
            format!("/event?{}", self.location(cwd))
        };
        let mut headers = self.client.headers();
        headers.insert("accept".into(), "text/event-stream".into());
        let response = timeout(
            REQUEST_TIMEOUT,
            open_http_response(Method::GET, &self.client.url(&path)?, &headers, None),
        )
        .await
        .map_err(|_| AgentError::Timeout {
            message: "订阅 OpenCode 事件超时".into(),
        })?
        .map_err(|_| unavailable("无法订阅 OpenCode 事件"))?;
        check_status(response.status())?;
        if !response
            .headers()
            .get("content-type")
            .and_then(|s| s.to_str().ok())
            .is_some_and(|s| s.starts_with("text/event-stream"))
        {
            return Err(problem("OpenCode 服务未提供事件流"));
        }
        Ok(response.into_body())
    }
}
