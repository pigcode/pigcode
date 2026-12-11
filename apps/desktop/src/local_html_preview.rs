//! Loopback-only (`127.0.0.1:0`) static HTTP preview server for opening workspace `.html` files
//! inside Pigcode's built-in CEF browser.
//!
//! Security & compatibility design:
//! - Pigcode's CEF `SitePolicy` intentionally blocks `file://` navigations so untrusted AI Agents
//!   cannot read arbitrary host files. Serving local HTML files over a token-gated loopback HTTP
//!   endpoint keeps that security boundary intact while enabling relative CSS/JS, ES modules, and
//!   `fetch()` assets inside the workspace.
//! - Every request must match the random per-session 128-bit path token and resolve (after
//!   `std::fs::canonicalize`) strictly inside the active workspace root directory.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub struct LocalHtmlPreviewServer {
    addr: SocketAddr,
    token: String,
    root: Arc<PathBuf>,
    stop: Arc<AtomicBool>,
}

impl LocalHtmlPreviewServer {
    /// Starts a lazy loopback static file server anchored to `initial_root`.
    pub fn start(initial_root: &Path) -> Result<Self, String> {
        let canonical_root = std::fs::canonicalize(initial_root)
            .map_err(|err| format!("无法解析工作区目录：{err}"))?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("无法启动本地 HTML 预览服务：{e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("无法获取本地预览服务地址：{e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("配置本地预览服务失败：{e}"))?;

        let token = uuid::Uuid::new_v4().simple().to_string();
        let root = Arc::new(canonical_root);
        let stop = Arc::new(AtomicBool::new(false));

        let srv_root = Arc::clone(&root);
        let srv_stop = Arc::clone(&stop);
        let srv_token = token.clone();
        std::thread::Builder::new()
            .name("pigcode-local-html-preview".to_owned())
            .spawn(move || {
                while !srv_stop.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let root_snap = Arc::clone(&srv_root);
                            let tok = srv_token.clone();
                            drop(
                                std::thread::Builder::new()
                                    .name("pigcode-local-html-req".to_owned())
                                    .spawn(move || handle_connection(stream, &root_snap, &tok)),
                            );
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("启动本地 HTML 预览线程失败：{e}"))?;

        Ok(Self {
            addr,
            token,
            root,
            stop,
        })
    }

    /// Builds the loopback HTTP URL for a file in this server's immutable workspace root.
    pub fn url_for_workspace_file(
        &self,
        workspace_root: &Path,
        rel_path: &str,
    ) -> Result<String, String> {
        let canonical_root = std::fs::canonicalize(workspace_root)
            .map_err(|e| format!("无法解析工作区目录：{e}"))?;
        if canonical_root != *self.root {
            return Err("HTML 预览服务属于另一个工作区".into());
        }
        let candidate = canonical_root.join(rel_path);
        let canonical_file =
            std::fs::canonicalize(&candidate).map_err(|e| format!("无法定位 HTML 文件：{e}"))?;
        if !canonical_file.starts_with(&canonical_root) || !canonical_file.is_file() {
            return Err("拒绝预览工作区目录之外的文件".to_owned());
        }

        let normalized_rel = canonical_file
            .strip_prefix(&canonical_root)
            .map_err(|_| "文件路径超出工作区范围".to_owned())?;
        let encoded_segments: Vec<String> = normalized_rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(percent_encode_segment(&seg.to_string_lossy())),
                _ => None,
            })
            .collect();
        if encoded_segments.is_empty() {
            return Err("无效的 HTML 文件路径".to_owned());
        }
        Ok(format!(
            "http://127.0.0.1:{}/{}/{}",
            self.addr.port(),
            self.token,
            encoded_segments.join("/")
        ))
    }
}

impl Drop for LocalHtmlPreviewServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn handle_connection(mut stream: TcpStream, root: &Path, expected_token: &str) {
    drop(stream.set_nonblocking(false));
    drop(stream.set_read_timeout(Some(Duration::from_secs(2))));
    drop(stream.set_write_timeout(Some(Duration::from_secs(2))));

    let mut req_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while req_buf.len() < MAX_REQUEST_BYTES {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                req_buf.extend_from_slice(&chunk[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return,
        }
    }
    let Ok(req_text) = std::str::from_utf8(&req_buf) else {
        write_status(&mut stream, 400, "Bad Request", b"Bad Request");
        return;
    };
    let Some(first_line) = req_text.lines().next() else {
        return;
    };
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        write_status(
            &mut stream,
            405,
            "Method Not Allowed",
            b"Method Not Allowed",
        );
        return;
    }

    let path_only = raw_target.split(['?', '#']).next().unwrap_or("");
    if path_only == "/favicon.ico" {
        write_status(&mut stream, 204, "No Content", b"");
        return;
    }
    let trimmed = path_only.trim_start_matches('/');
    let Some((tok, rest)) = trimmed.split_once('/') else {
        write_status(&mut stream, 403, "Forbidden", b"Forbidden");
        return;
    };
    if !pigcode_browser_engine::constant_time_eq(tok, expected_token) {
        write_status(&mut stream, 403, "Forbidden", b"Forbidden");
        return;
    }

    let Some(rel_path) = decode_safe_rel_path(rest) else {
        write_status(&mut stream, 403, "Forbidden", b"Forbidden");
        return;
    };
    let candidate = root.join(rel_path);
    let Ok(canonical_file) = std::fs::canonicalize(&candidate) else {
        write_status(&mut stream, 404, "Not Found", b"Not Found");
        return;
    };
    if !canonical_file.starts_with(root) || !canonical_file.is_file() {
        write_status(&mut stream, 403, "Forbidden", b"Forbidden");
        return;
    }
    let Ok(meta) = std::fs::metadata(&canonical_file) else {
        write_status(&mut stream, 404, "Not Found", b"Not Found");
        return;
    };
    if meta.len() > MAX_FILE_BYTES {
        write_status(&mut stream, 413, "Payload Too Large", b"File Too Large");
        return;
    }
    let Ok(body) = std::fs::read(&canonical_file) else {
        write_status(&mut stream, 500, "Internal Server Error", b"Read Failed");
        return;
    };

    let content_type = mime_for_path(&canonical_file);
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if stream.write_all(header.as_bytes()).is_ok() && method == "GET" {
        drop(stream.write_all(&body));
    }
}

fn write_status(stream: &mut TcpStream, code: u16, reason: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if stream.write_all(header.as_bytes()).is_ok() {
        drop(stream.write_all(body));
    }
}

fn percent_encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for byte in seg.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn decode_safe_rel_path(encoded: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for raw_seg in encoded.split('/') {
        if raw_seg.is_empty() {
            continue;
        }
        let decoded = percent_decode_segment(raw_seg)?;
        if decoded.is_empty()
            || decoded == "."
            || decoded == ".."
            || decoded.contains('\0')
            || decoded.contains('/')
            || decoded.contains('\\')
        {
            return None;
        }
        out.push(decoded);
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

fn percent_decode_segment(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_get(addr: SocketAddr, target: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect");
        let req = format!("GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn preview_token_only_serves_its_original_workspace() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::write(first.path().join("index.html"), "first").unwrap();
        std::fs::write(second.path().join("index.html"), "second").unwrap();
        let server = LocalHtmlPreviewServer::start(first.path()).unwrap();
        let url = server
            .url_for_workspace_file(first.path(), "index.html")
            .unwrap();
        assert!(
            server
                .url_for_workspace_file(second.path(), "index.html")
                .is_err()
        );
        assert_eq!(
            server
                .url_for_workspace_file(first.path(), "index.html")
                .unwrap(),
            url
        );
    }

    #[test]
    fn serves_workspace_html_and_rejects_bad_token_or_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("project");
        let outside = tmp.path().join("secret.txt");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("demo page.html"), "<!doctype html><h1>Hello</h1>").unwrap();
        std::fs::write(&outside, "TOP_SECRET").unwrap();

        let srv = LocalHtmlPreviewServer::start(&ws).unwrap();
        let url = srv.url_for_workspace_file(&ws, "demo page.html").unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        let parsed = url::Url::parse(&url).unwrap();

        let ok_resp = http_get(srv.addr, parsed.path());
        assert!(ok_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{ok_resp}");
        assert!(ok_resp.contains("text/html; charset=utf-8"));
        assert!(ok_resp.ends_with("<h1>Hello</h1>"));

        // Wrong token rejected.
        let bad_tok = http_get(srv.addr, "/wrongtoken/demo%20page.html");
        assert!(
            bad_tok.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "{bad_tok}"
        );

        // Path traversal rejected.
        let trav = http_get(srv.addr, &format!("/{}/../secret.txt", srv.token));
        assert!(trav.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{trav}");

        // Browser automatic /favicon.ico request gets quiet 204 No Content (no red diagnostics dot).
        let fav = http_get(srv.addr, "/favicon.ico");
        assert!(fav.starts_with("HTTP/1.1 204 No Content\r\n"), "{fav}");
    }
}
