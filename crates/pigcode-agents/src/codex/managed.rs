//! A private, versioned Codex installation shared by managed accounts on one host.
//! Catalog reads and account creation never start a download. Only the interactive
//! login task calls ensure_installed, and cancellation drops the staging directory.
use std::env::consts::{ARCH, EXE_SUFFIX, OS};
use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use http_body_util::BodyExt;
use hyper::{Method, StatusCode};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::support::fs::ensure_private_dir;
use crate::support::http::{open_http_response, resolve_redirect_target};

const VERSION: &str = "0.166.0";
const MAX_EXPANDED_BYTES: u64 = 1 << 30;
const MAX_FILES: usize = 2048;
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy)]
struct Release {
    target: &'static str,
    bytes: u64,
    sha256: &'static str,
}

// Official openai/codex rust-v0.166.0 codex-package release assets.
// Never accept a download URL, checksum, or executable path from the client.
fn release() -> Option<Release> {
    let (target, bytes, sha256) = match (OS, ARCH) {
        ("macos", "aarch64") => (
            "aarch64-apple-darwin",
            165951869,
            "55a440cb579f970abe7c79ab181e54b0ea4c419be99f333bbd868eebac9c21f0",
        ),
        ("macos", "x86_64") => (
            "x86_64-apple-darwin",
            180076524,
            "1cb65690230be5982c654ba2655e3a3b594dce9c55b780e78bfdfeff829d7ad9",
        ),
        ("linux", "aarch64") => (
            "aarch64-unknown-linux-musl",
            187370368,
            "7821b77dda2e6283fb1f63f3165177a271da8833e857cf673c6ca1c9db3bfcc6",
        ),
        ("linux", "x86_64") => (
            "x86_64-unknown-linux-musl",
            199694962,
            "1d44b28bc4ac9937d7d3532264baa68a507ce364956a0d4ebb856f331cdee254",
        ),
        ("windows", "aarch64") => (
            "aarch64-pc-windows-msvc",
            187024318,
            "9383152a72f97bb5dd148493c8214e4fed38d805aa2c3297cb3739f7f130becf",
        ),
        ("windows", "x86_64") => (
            "x86_64-pc-windows-msvc",
            202589789,
            "d559bb88e74d471265857b93b7f19bc250dae527673b9191b33534478093f6bc",
        ),
        _ => return None,
    };
    Some(Release {
        target,
        bytes,
        sha256,
    })
}

#[must_use]
pub fn supported() -> bool {
    release().is_some()
}

fn runtime(profile: &Path, release: Release) -> PathBuf {
    profile
        .join("tools/codex")
        .join(format!("{VERSION}-{}", release.target))
}

fn entrypoint() -> String {
    format!("bin/codex{EXE_SUFFIX}")
}

#[must_use]
pub fn binary(profile: &Path) -> Option<PathBuf> {
    Some(runtime(profile, release()?).join(entrypoint()))
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn validate(dir: &Path, release: Release) -> io::Result<()> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("codex-package.json"))?)?;
    if manifest["layoutVersion"] != 1
        || manifest["variant"] != "codex"
        || manifest["version"] != VERSION
        || manifest["target"] != release.target
        || manifest["entrypoint"] != entrypoint()
        || dir.is_symlink()
        || dir.join("bin").is_symlink()
    {
        return Err(invalid("Codex 安装包与此主机不匹配"));
    }
    for name in [
        "bin/codex",
        "bin/codex-code-mode-host",
        "bin/codex-exec-server",
        "codex-path/rg",
    ] {
        let meta = fs::symlink_metadata(dir.join(format!("{name}{EXE_SUFFIX}")))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(invalid("Codex 安装文件不完整"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 == 0 {
                return Err(invalid("Codex 程序没有执行权限"));
            }
        }
    }
    Ok(())
}

fn check_hash(release: Release, bytes: u64, digest: Sha256) -> io::Result<()> {
    if bytes != release.bytes || hex::encode(digest.finalize()) != release.sha256 {
        return Err(invalid("Codex 安装包校验未通过，已停止安装"));
    }
    Ok(())
}

async fn fetch(release: Release, dest: &Path) -> io::Result<()> {
    let mut url = Url::parse(&format!(
        "https://github.com/openai/codex/releases/download/rust-v{VERSION}/codex-package-{}.tar.gz",
        release.target
    ))
    .map_err(io::Error::other)?;
    for _ in 0..=5 {
        let response = open_http_response(Method::GET, &url, &Default::default(), None)
            .await
            .map_err(|_| io::Error::other("无法连接 Codex 发布服务器"))?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| invalid("下载重定向缺少目标"))?;
            url = resolve_redirect_target(&url, location)
                .map_err(|_| invalid("已拒绝不安全的下载重定向"))?;
            continue;
        }
        if response.status() != StatusCode::OK {
            return Err(io::Error::other(format!(
                "下载 Codex 失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        let mut total: u64 = 0;
        let mut digest = Sha256::new();
        let mut file =
            tokio::io::BufWriter::with_capacity(256 * 1024, tokio::fs::File::create(dest).await?);
        let mut body = response.into_body();
        while let Some(frame) = body.frame().await {
            let Ok(data) = frame
                .map_err(|_| io::Error::other("下载 Codex 时连接中断"))?
                .into_data()
            else {
                continue;
            };
            total += data.len() as u64;
            if total > release.bytes {
                return Err(invalid("Codex 下载大小超过限制"));
            }
            digest.update(&data);
            file.write_all(&data).await?;
        }
        file.flush().await?;
        return check_hash(release, total, digest);
    }
    Err(invalid("下载 Codex 时重定向过多"))
}

fn unpack(reader: impl Read, destination: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(reader));
    let mut budget = MAX_EXPANDED_BYTES;
    for (index, item) in archive.entries()?.enumerate() {
        let mut item = item?;
        let kind = item.header().entry_type();
        if index >= MAX_FILES
            || !(kind.is_file() || kind.is_dir())
            || item
                .path()?
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(invalid("Codex 安装包内含不支持的条目"));
        }
        budget = budget
            .checked_sub(item.size())
            .ok_or_else(|| invalid("Codex 安装包解压大小超过限制"))?;
        if !item.unpack_in(destination)? {
            return Err(invalid("Codex 安装路径无效"));
        }
    }
    Ok(())
}

// The blocking extractor owns staging until it finishes. If a login was
// cancelled in the meantime, dropping its result cannot promote a partial tree.
async fn promote(staging: tempfile::TempDir, dest: &Path, release: Release) -> io::Result<()> {
    let stage = tokio::task::spawn_blocking(move || -> io::Result<_> {
        let dir = staging.path().join("runtime");
        fs::create_dir(&dir)?;
        unpack(
            io::BufReader::new(fs::File::open(staging.path().join("package.tar.gz"))?),
            &dir,
        )?;
        validate(&dir, release)?;
        fs::write(dir.join(".package-sha256"), release.sha256)?;
        Ok(staging)
    })
    .await
    .map_err(io::Error::other)??;
    fs::rename(stage.path().join("runtime"), dest)
}

pub(super) fn installed_binary(profile: &Path) -> io::Result<PathBuf> {
    let release = release().ok_or_else(|| invalid("此主机暂不支持托管 Codex"))?;
    let dir = runtime(profile, release);
    validate(&dir, release)?;
    if fs::read_to_string(dir.join(".package-sha256"))? != release.sha256 {
        return Err(invalid("托管 Codex 的安装记录不匹配"));
    }
    Ok(dir.join(entrypoint()))
}

pub async fn ensure_installed(profile: &Path) -> io::Result<()> {
    let release = release().ok_or_else(|| invalid("此主机暂不支持托管 Codex"))?;
    let _exclusive = INSTALL.lock().await;
    let dest = runtime(profile, release);
    if dest.try_exists()? {
        installed_binary(profile)?;
        return Ok(());
    }
    let parent = profile.join("tools/codex");
    ensure_private_dir(&parent).map_err(io::Error::other)?;
    let staging = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(parent)?;
    tokio::time::timeout(
        Duration::from_secs(600),
        fetch(release, &staging.path().join("package.tar.gz")),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "下载 Codex 超时"))??;
    promote(staging, &dest, release).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wrong_checksum_length_or_link_must_not_install() {
        let mut hash = Sha256::new();
        hash.update(b"sample");
        let release = Release {
            target: "test",
            bytes: 6,
            sha256: "invalid",
        };
        assert!(check_hash(release, 6, hash.clone()).is_err());
        assert!(check_hash(release, 5, hash).is_err());
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            Default::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        tar.append_link(&mut header, "bin/codex", "../../outside")
            .unwrap();
        let data = tar.into_inner().unwrap().finish().unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(unpack(data.as_slice(), dir.path()).is_err());
        assert!(!dir.path().join("bin/codex").exists());
    }

    #[tokio::test]
    #[ignore = "downloads the pinned OpenAI distribution into a temporary profile"]
    async fn official_codex_installs_once_and_reports_its_pinned_version() {
        let home = tempfile::tempdir().unwrap();
        let profile = home.path();
        let (a, b) = tokio::join!(ensure_installed(profile), ensure_installed(profile));
        a.unwrap();
        b.unwrap();
        let cli = installed_binary(profile).unwrap();
        assert_eq!(binary(profile).as_ref(), Some(&cli));
        let out = tokio::process::Command::new(&cli)
            .env_clear()
            .env("HOME", profile)
            .env("CODEX_HOME", profile)
            .arg("--version")
            .output()
            .await
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            super::super::parse_codex_version_output(&String::from_utf8_lossy(&out.stdout))
                .as_deref(),
            Some(VERSION)
        );
        let config = crate::AgentLaunchConfig {
            binary_path: Some(PathBuf::from("not-the-managed-cli")),
            profile_dir: Some(profile.to_path_buf()),
            extra: serde_json::json!({"driverKind":"codex","setupMode":"managed"}),
            env: [
                ("CODEX_HOME".into(), profile.to_string_lossy().to_string()),
                ("HOME".into(), profile.to_string_lossy().to_string()),
            ]
            .into(),
            env_remove: vec![
                "OPENAI_API_KEY".into(),
                "CODEX_API_KEY".into(),
                "OPENAI_BASE_URL".into(),
            ],
            ..Default::default()
        };
        let snapshot = super::super::probe_codex_app_server(
            &super::super::resolve_codex_binary(&config).unwrap().path,
            &config,
            Duration::from_secs(25),
        )
        .await
        .unwrap();
        assert!(!snapshot.auth.unwrap().logged_in);
        fs::remove_file(
            cli.parent()
                .unwrap()
                .parent()
                .unwrap()
                .join(".package-sha256"),
        )
        .unwrap();
        assert!(super::super::resolve_codex_binary(&config).is_err());
    }
}
