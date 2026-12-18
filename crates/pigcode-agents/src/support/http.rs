//! Lightweight HTTP/1.1 + HTTPS (`hyper` + `tokio-rustls` + `webpki-roots`) client helper with
//! bounded response bodies, redirect downgrade protection, and cross-origin header stripping.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HeaderName, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

use super::ensure_rustls_ring_provider;

/// Error returned by the lightweight HTTP/1.1 client helper.
#[derive(Debug, Error)]
#[error("HTTP request error: {0}")]
pub struct HttpError(pub String);

/// Lightweight HTTP/1.1 response returned by [`send_http_request`] and [`send_http_once`].
#[derive(Debug, Clone)]
pub struct SimpleHttpResponse {
    pub status: StatusCode,
    pub headers: BTreeMap<String, String>,
    pub body: Bytes,
}

/// Executes a single HTTP/1.1 or HTTPS (rustls + webpki-roots) request with strict timeout and
/// maximum response size cap. Follows up to 5 HTTP redirects for `GET` requests while blocking
/// HTTPS→HTTP downgrades / non-HTTP(S) schemes and stripping sensitive headers across origin hops.
pub async fn send_http_request(
    method: Method,
    url_str: &str,
    headers: &BTreeMap<String, String>,
    body: Option<Bytes>,
    timeout: Duration,
    max_body_bytes: usize,
) -> Result<SimpleHttpResponse, HttpError> {
    let mut current_url =
        Url::parse(url_str).map_err(|err| HttpError(format!("invalid URL `{url_str}`: {err}")))?;
    let mut current_headers = headers.clone();

    tokio::time::timeout(timeout, async move {
        let max_redirects = if method == Method::GET { 5 } else { 0 };
        for hop in 0..=max_redirects {
            let resp = send_http_once(
                method.clone(),
                &current_url,
                &current_headers,
                body.clone(),
                max_body_bytes,
            )
            .await?;

            if matches!(
                resp.status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) && hop < max_redirects
                && let Some(loc) = resp.headers.get("location")
            {
                let next_url = resolve_redirect_target(&current_url, loc)?;
                if !same_http_origin(&current_url, &next_url) {
                    strip_headers_on_cross_origin_redirect(&mut current_headers);
                }
                current_url = next_url;
                continue;
            }

            return Ok(resp);
        }
        Err(HttpError("too many HTTP redirects".to_owned()))
    })
    .await
    .map_err(|_| {
        HttpError(format!(
            "HTTP request timed out after {}ms",
            timeout.as_millis()
        ))
    })?
}

/// Resolves a `Location` header against `current_url`, refusing non-HTTP(S) schemes and
/// HTTPS-to-HTTP downgrades.
pub fn resolve_redirect_target(current_url: &Url, location: &str) -> Result<Url, HttpError> {
    let next_url = current_url
        .join(location)
        .map_err(|err| HttpError(format!("invalid redirect location `{location}`: {err}")))?;
    let next_scheme = next_url.scheme();
    if next_scheme != "http" && next_scheme != "https" {
        return Err(HttpError(format!(
            "refusing redirect to unsupported URL scheme `{next_scheme}`"
        )));
    }
    if current_url.scheme() == "https" && next_scheme != "https" {
        return Err(HttpError(format!(
            "refusing insecure HTTPS-to-{next_scheme} redirect downgrade"
        )));
    }
    Ok(next_url)
}

/// Returns `true` when `a` and `b` share scheme, host, and effective port.
#[must_use]
pub fn same_http_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str()
            .zip(b.host_str())
            .is_some_and(|(ha, hb)| ha.eq_ignore_ascii_case(hb))
        && a.port_or_known_default() == b.port_or_known_default()
}

fn strip_headers_on_cross_origin_redirect(headers: &mut BTreeMap<String, String>) {
    // Drop authorization, proxy-authorization, cookies, API keys, and any other caller-supplied
    // custom headers on cross-origin redirects; preserve only benign negotiation headers.
    headers.retain(|name, _| {
        matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "accept" | "accept-encoding" | "accept-language" | "user-agent"
        )
    });
}

/// Executes a single HTTP/1.1 request without following redirects and buffers up to
/// `max_body_bytes` of the response body.
pub async fn send_http_once(
    method: Method,
    url: &Url,
    headers: &BTreeMap<String, String>,
    body: Option<Bytes>,
    max_body_bytes: usize,
) -> Result<SimpleHttpResponse, HttpError> {
    let response = open_http_response(method, url, headers, body).await?;
    let status = response.status();
    let mut resp_headers = BTreeMap::new();
    for (k, v) in response.headers() {
        if let Ok(val) = v.to_str() {
            resp_headers.insert(k.as_str().to_ascii_lowercase(), val.to_owned());
        }
    }

    let mut body_stream = response.into_body();
    let mut buf = Vec::new();
    while let Some(frame_res) = body_stream.frame().await {
        let frame = frame_res.map_err(|err| HttpError(format!("read HTTP body: {err}")))?;
        if let Some(chunk) = frame.data_ref() {
            if buf.len().saturating_add(chunk.len()) > max_body_bytes {
                return Err(HttpError(format!(
                    "HTTP response exceeded maximum size of {max_body_bytes} bytes"
                )));
            }
            buf.extend_from_slice(chunk);
        }
    }

    Ok(SimpleHttpResponse {
        status,
        headers: resp_headers,
        body: Bytes::from(buf),
    })
}

/// Single request, no redirects. SSE users own the stream's lifetime and framing limits.
pub async fn open_http_response(
    method: Method,
    url: &Url,
    headers: &BTreeMap<String, String>,
    body: Option<Bytes>,
) -> Result<hyper::Response<Incoming>, HttpError> {
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(HttpError(format!(
            "unsupported URL scheme `{scheme}` (expected http or https)"
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| HttpError("URL missing host".to_owned()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| HttpError("URL missing port".to_owned()))?;

    let mut path_and_query = url.path().to_owned();
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if let Some(q) = url.query() {
        path_and_query.push('?');
        path_and_query.push_str(q);
    }

    let host_header = if (scheme == "http" && port == 80) || (scheme == "https" && port == 443) {
        host.to_owned()
    } else if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    let mut req_builder = Request::builder()
        .method(method)
        .uri(&path_and_query)
        .header("host", &host_header)
        .header(
            "user-agent",
            concat!("pigcode-host/", env!("CARGO_PKG_VERSION")),
        );

    for (k, v) in headers {
        let name = HeaderName::from_bytes(k.trim().as_bytes())
            .map_err(|err| HttpError(format!("invalid header name `{k}`: {err}")))?;
        let val = HeaderValue::from_str(v)
            .map_err(|err| HttpError(format!("invalid header value for `{k}`: {err}")))?;
        req_builder = req_builder.header(name, val);
    }

    let payload = body.unwrap_or_default();
    if !payload.is_empty() {
        req_builder = req_builder.header("content-length", payload.len().to_string());
    }
    let req = req_builder
        .body(Full::new(payload))
        .map_err(|err| HttpError(format!("build HTTP request: {err}")))?;

    let addr = format!("{host}:{port}");
    let tcp = TcpStream::connect(&addr)
        .await
        .map_err(|err| HttpError(format!("connect {addr}: {err}")))?;

    let response = if scheme == "https" {
        ensure_rustls_ring_provider();
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = rustls::ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(tls_cfg));
        let server_name = rustls::pki_types::ServerName::try_from(host.to_owned())
            .map_err(|err| HttpError(format!("invalid TLS host `{host}`: {err}")))?;
        let tls_stream = connector
            .connect(server_name, tcp)
            .await
            .map_err(|err| HttpError(format!("TLS handshake {addr}: {err}")))?;
        execute_hyper_h1(TokioIo::new(tls_stream), req).await?
    } else {
        execute_hyper_h1(TokioIo::new(tcp), req).await?
    };

    Ok(response)
}

async fn execute_hyper_h1<IO>(
    io: IO,
    req: Request<Full<Bytes>>,
) -> Result<hyper::Response<Incoming>, HttpError>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|err| HttpError(format!("HTTP/1.1 handshake: {err}")))?;
    tokio::spawn(async move {
        if let Err(err) = conn.await {
            tracing::debug!(error = %err, "HTTP/1.1 client connection closed");
        }
    });
    sender
        .send_request(req)
        .await
        .map_err(|err| HttpError(format!("HTTP request failed: {err}")))
}
