//! Fixed local reader for Apple Silicon. Network access exists only in the
//! separately confirmed installer. No prompt, thread or note is passed to it.
use super::{Arc, KbAskModel, NAME, Path, State, UNAVAILABLE};
use ring::digest;
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    process::Stdio,
    sync::Mutex,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::Semaphore};

const ARCHIVE: &str = "https://github.com/ggml-org/llama.cpp/releases/download/b13369/llama-b13369-bin-macos-arm64.tar.gz";
const MODEL: &str = "https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/a06e946bb6b655725eafa393f4a9745d460374c9/Qwen3-4B-Instruct-2507-Q4_K_M.gguf";
const MODEL_HASH: &str = "3605803b982cb64aead44f6c1b2ae36e3acdb41d8e46c8a94c6533bc4c67e597";
const ARCHIVE_HASH: &str = "8267fa536fe66fcb01a02e8c4c74906fae68849470e568aeea141162c156624f";
const WEIGHTS: u64 = 2_497_281_120;
const PROGRAM: u64 = 17_629_524;
const TOTAL: u64 = WEIGHTS + PROGRAM;
const RUNNER: &str = "llama-completion";
const PACKAGE: &str = "kb-ask/qwen3-4b-2507-b13369";
const CHECKSUMS: &str = include_str!("runtime.sha256");
const POLICY: &str = include_str!("reader.sb");
const INVALID: &str = "本地问答文件不完整或校验失败，请重新安装。";
const FAILED: &str = "本地推理未完成，原文仍可查看。";
const RESTORE_FAILED: &str =
    "模型安装未完成，旧目录恢复失败。原文件仍在 kb-ask 下的 .previous- 备份目录中。";
const GRAMMAR: &str = r#"root ::= [^\n\r]{1,130}"#;

/// The identity of the complete, verified package. Any update (including
/// replacing a file with the same length and mtime) invalidates the cache.
#[derive(PartialEq, Eq)]
struct Stamp(Vec<(u64, u64, u64, i64, i64)>);

#[derive(Default)]
struct Progress {
    staging: Option<PathBuf>,
    failure: Option<&'static str>,
}

pub(crate) struct Reader {
    dir: PathBuf,
    progress: Mutex<Progress>,
    verified: Arc<Mutex<Option<Stamp>>>,
    slot: Semaphore,
}

fn manifest() -> impl Iterator<Item = (&'static str, &'static str)> {
    CHECKSUMS.lines().filter_map(|line| line.split_once("  "))
}

fn stamp(dir: &Path) -> io::Result<Stamp> {
    let bin = dir.join("bin");
    for d in [dir, &bin] {
        if !d.symlink_metadata()?.is_dir() {
            return Err(io::Error::other("invalid directory"));
        }
    }
    if fs::read_dir(&bin)?.count() != manifest().count() {
        return Err(io::Error::other("unexpected runtime file"));
    }
    let mut files = Vec::new();
    for file in manifest()
        .map(|(_, name)| bin.join(name))
        .chain([dir.join("model.gguf")])
    {
        let m = file.symlink_metadata()?;
        if !m.is_file() {
            return Err(io::Error::other("not a regular file"));
        }
        files.push((m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()));
    }
    Ok(Stamp(files))
}

fn verify(path: &Path, expected: &str) -> io::Result<()> {
    let mut file = fs::File::open(path)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 256 * 1024];
    loop {
        let size = file.read(&mut buf)?;
        if size == 0 {
            break;
        }
        hash.update(&buf[..size]);
    }
    if hex::encode(hash.finish().as_ref()) != expected {
        return Err(io::Error::other("invalid hash"));
    }
    Ok(())
}

fn verified(dir: &Path, cache: &Mutex<Option<Stamp>>) -> io::Result<()> {
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = stamp(dir)?;
    if cache.as_ref() == Some(&before) {
        return Ok(());
    }
    for (digest, name) in manifest() {
        verify(&dir.join("bin").join(name), digest)?;
    }
    verify(&dir.join("model.gguf"), MODEL_HASH)?;
    if before != stamp(dir)? {
        return Err(io::Error::other("contents changed"));
    }
    *cache = Some(before);
    Ok(())
}

impl Reader {
    pub fn new(profile: &Path) -> Arc<Self> {
        Arc::new(Self {
            dir: profile.join(PACKAGE),
            progress: Mutex::default(),
            verified: Arc::default(),
            slot: Semaphore::new(1),
        })
    }

    async fn valid(&self) -> bool {
        let dir = self.dir.clone();
        let cache = Arc::clone(&self.verified);
        tokio::task::spawn_blocking(move || verified(&dir, &cache))
            .await
            .is_ok_and(|r| r.is_ok())
    }

    pub async fn status(&self) -> KbAskModel {
        let info = |state, message: &str, downloaded_bytes| KbAskModel {
            name: NAME.into(),
            state,
            message: message.into(),
            downloaded_bytes,
            total_bytes: TOTAL,
        };
        if !Path::new("/usr/bin/sandbox-exec").exists() {
            return info(State::Unsupported, "本机无法隔离推理进程，仅展示原文。", 0);
        }
        {
            let progress = self
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(stage) = &progress.staging {
                let size = |name: &str| fs::metadata(stage.join(name)).map_or(0, |m| m.len());
                return info(
                    State::Installing,
                    "正在下载并校验本地问答模型。",
                    (size("runtime.tgz") + size("model.gguf")).min(TOTAL),
                );
            }
            if let Some(error) = progress.failure {
                return info(State::Failed, error, 0);
            }
        }
        if !self.dir.exists() {
            return info(State::Missing, "尚未安装本地问答模型。", 0);
        }
        if self.valid().await {
            info(
                State::Ready,
                "只在当前主机处理，不联网，不接入会话或工具。",
                TOTAL,
            )
        } else {
            info(State::Failed, INVALID, 0)
        }
    }

    pub async fn install(self: &Arc<Self>) -> KbAskModel {
        let state = self.status().await;
        if !matches!(state.state, State::Missing | State::Failed) {
            return state;
        }
        let Some(parent) = self.dir.parent() else {
            return state;
        };
        let stage = fs::create_dir_all(parent).and_then(|_| tempfile::tempdir_in(parent));
        let Ok(stage) = stage else {
            return KbAskModel {
                state: State::Failed,
                message: "无法创建模型目录，请检查磁盘。".into(),
                ..state
            };
        };
        {
            let mut lock = self
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if lock.staging.is_some() {
                return KbAskModel {
                    state: State::Installing,
                    message: "正在准备本地问答模型。".into(),
                    ..state
                };
            }
            lock.staging = Some(stage.path().to_owned());
            lock.failure = None;
        }
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let done = this.download(stage).await;
            let mut lock = this
                .progress
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lock.staging = None;
            lock.failure = done.err().map(|error| {
                if error.to_string() == RESTORE_FAILED {
                    RESTORE_FAILED
                } else {
                    "安装未完成，请检查网络与剩余空间后重试。"
                }
            });
        });
        self.status().await
    }

    async fn download(&self, stage: tempfile::TempDir) -> io::Result<()> {
        for (url, filename, limit) in [
            (ARCHIVE, "runtime.tgz", PROGRAM),
            (MODEL, "model.gguf", WEIGHTS),
        ] {
            let status = Command::new("/usr/bin/curl")
                .env_clear()
                .current_dir(stage.path())
                .args([
                    "--disable",
                    "--fail",
                    "--silent",
                    "--location",
                    "--proto",
                    "=https",
                    "--max-time",
                    "1800",
                    "--connect-timeout",
                    "25",
                    "--retry",
                    "2",
                    "--max-filesize",
                    &limit.to_string(),
                    "--output",
                    filename,
                    url,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await?;
            if !status.success() {
                return Err(io::Error::other("download failed"));
            }
        }
        let target = self.dir.clone();
        tokio::task::spawn_blocking(move || install_package(stage, &target)).await?
    }

    pub async fn infer(&self, prompt: String) -> Result<String, &'static str> {
        let _permit = self
            .slot
            .try_acquire()
            .map_err(|_| "本机正在回答其他问题，请稍后重试。")?;
        if !self.valid().await {
            return Err(UNAVAILABLE);
        }
        let dir = self.dir.canonicalize().map_err(|_| INVALID)?;
        let bin = dir.join("bin");
        let runner = bin.join(RUNNER);
        let model = dir.join("model.gguf");
        let mut command = sandbox(&bin, &runner, &model);
        command
            .arg(&runner)
            .arg("-m")
            .arg(&model)
            .args([
                "--offline",
                "--device",
                "none",
                "-ngl",
                "0",
                "--no-perf",
                "--no-warmup",
                "--no-display-prompt",
                "--no-conversation",
                "--no-escape",
                "--simple-io",
                "--temp",
                "0",
                "--seed",
                "5",
                "-t",
                "5",
                "-c",
                "8192",
                "-n",
                "128",
                "--grammar",
                GRAMMAR,
                "-f",
                "/dev/stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(24), async move {
            let mut child = command.spawn()?;
            let mut input = child
                .stdin
                .take()
                .ok_or_else(|| io::Error::other("no stdin"))?;
            input.write_all(prompt.as_bytes()).await?;
            drop(input);
            child.wait_with_output().await
        })
        .await
        .map_err(|_| "本地问答超时，请减少所选资料后重试。")?
        .map_err(|_| FAILED)?;
        if !output.status.success() || output.stdout.len() > 2048 {
            return Err(FAILED);
        }
        let answer = String::from_utf8(output.stdout).map_err(|_| FAILED)?;
        Ok(answer
            .trim()
            .trim_end_matches("[end of text]")
            .trim()
            .to_owned())
    }
}

fn sandbox(bin: &Path, runner: &Path, model: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.env_clear()
        .env("HOME", "/var/empty")
        .env("LANG", "en_US.UTF-8")
        .current_dir("/");
    for (key, path) in [("LIBS", bin), ("RUNNER", runner), ("MODEL", model)] {
        cmd.arg("-D").arg(format!("{key}={}", path.display()));
    }
    cmd.arg("-p").arg(POLICY);
    cmd
}

fn install_package(stage: tempfile::TempDir, target: &Path) -> io::Result<()> {
    let archive = stage.path().join("runtime.tgz");
    verify(&archive, ARCHIVE_HASH)?;
    let bin = stage.path().join("bin");
    fs::create_dir(&bin)?;
    // Never extract archive paths, scripts, servers, links or other tools.
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(fs::File::open(&archive)?));
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let name = entry
            .path()?
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .replace(".1.3.0.dylib", ".1.dylib")
            .replace(".1.2.0.dylib", ".1.dylib");
        let file = if name == "LICENSE" {
            stage.path().join("LICENSE")
        } else if manifest().any(|(_, n)| n == name) {
            bin.join(name)
        } else {
            continue;
        };
        let mut writer = fs::File::create_new(&file)?;
        io::copy(&mut entry, &mut writer)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o500))?;
    }
    fs::remove_file(archive)?;
    verified(stage.path(), &Mutex::default())?;
    let backup = target.with_file_name(format!(".previous-{}", uuid::Uuid::now_v7()));
    let previous = target.exists();
    if previous {
        fs::rename(target, &backup)?;
    }
    if let Err(e) = fs::rename(stage.path(), target) {
        if previous {
            fs::rename(backup, target).map_err(|_| io::Error::other(RESTORE_FAILED))?;
        }
        return Err(e);
    }
    // Preserve any existing, unverified installation for manual inspection.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn corrupt_package_is_not_executed_and_failed_install_keeps_previous_files() {
        let tmp = tempfile::tempdir().unwrap();
        let reader = Reader::new(tmp.path());
        let bin = reader.dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        for (_, file) in manifest() {
            fs::write(bin.join(file), "not a reader").unwrap();
        }
        fs::write(reader.dir.join("model.gguf"), "invalid weights").unwrap();
        assert_eq!(reader.status().await.state, State::Failed);
        assert_eq!(
            reader.infer("only this text".into()).await,
            Err(UNAVAILABLE)
        );
        let stage = tempfile::tempdir_in(tmp.path()).unwrap();
        fs::write(stage.path().join("runtime.tgz"), b"broken archive").unwrap();
        assert!(install_package(stage, &reader.dir).is_err());
        assert_eq!(
            fs::read_to_string(reader.dir.join("model.gguf")).unwrap(),
            "invalid weights"
        );
    }

    #[tokio::test]
    async fn reader_policy_denies_unselected_files_writes_network_and_subprocesses() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        let bin = path.join("bin");
        fs::create_dir(&bin).unwrap();
        let model = path.join("allowed");
        let other = path.join("previous-thread");
        fs::write(&model, "allowed").unwrap();
        fs::write(&other, "not selected").unwrap();
        let run = |program: &str, args: &[&str]| {
            let mut cmd = sandbox(&bin, Path::new(program), &model);
            cmd.arg(program).args(args).output()
        };
        let positive = run("/bin/cat", &[model.to_str().unwrap()]).await.unwrap();
        assert_eq!(positive.stdout, b"allowed");
        let read = run("/bin/cat", &[other.to_str().unwrap()]).await.unwrap();
        assert!(!read.status.success() && read.stdout.is_empty());
        let write = run("/usr/bin/touch", &[path.join("output").to_str().unwrap()])
            .await
            .unwrap();
        assert!(!write.status.success() && !path.join("output").exists());
        let child = run("/bin/sh", &["-c", "/usr/bin/true"]).await.unwrap();
        assert!(!child.status.success());
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let denied = run("/usr/bin/nc", &["-z", "-w", "1", "127.0.0.1", &port])
            .await
            .unwrap();
        assert!(!denied.status.success());
    }

    #[test]
    #[ignore = "requires the pinned archives in PIGCODE_ASK_TEST_ARTIFACTS"]
    fn verify_pinned_artifacts_and_install_in_isolated_profile() {
        let input = PathBuf::from(std::env::var_os("PIGCODE_ASK_TEST_ARTIFACTS").unwrap());
        let profile = PathBuf::from(std::env::var_os("PIGCODE_ASK_TEST_PROFILE").unwrap());
        let dir = profile.join(PACKAGE);
        let parent = dir.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        let tmp = tempfile::tempdir_in(parent).unwrap();
        fs::copy(input.join("mac.tgz"), tmp.path().join("runtime.tgz")).unwrap();
        fs::hard_link(input.join("model.gguf"), tmp.path().join("model.gguf")).unwrap();
        install_package(tmp, &dir).unwrap();
        verified(&dir, &Mutex::default()).unwrap();
    }
}
