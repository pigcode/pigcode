//! A single replaceable pending snapshot avoids both a network-dependent
//! save queue and an unbounded backlog of plaintext copies when typing.
use super::Document;
use crate::host_bridge::{BridgeEvent, UiEmitter};
use pigcode_host::crypto::MasterKey;
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex, mpsc},
    thread,
};

const AAD: &[u8] = b"pigcode/kb-local/v1";
const FILE: &str = "kb-local.v1.sealed";
const INVALID: &str = "无法读取本机草稿，原文件已保留。请检查本机密钥或备份。";
const UNAVAILABLE: &str = "本机草稿暂时无法保存，内容仍在当前会话中。";
type Latest = Arc<Mutex<Option<(u64, Document)>>>;

pub(super) struct Writer {
    latest: Latest,
    notify: Option<mpsc::SyncSender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Writer {
    pub(super) fn enqueue(&self, seq: u64, doc: Document) -> Result<(), &'static str> {
        *self.latest.lock().map_err(|_| UNAVAILABLE)? = Some((seq, doc));
        match self.notify.as_ref().ok_or(UNAVAILABLE)?.try_send(()) {
            Ok(()) | Err(mpsc::TrySendError::Full(())) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(())) => Err(UNAVAILABLE),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.notify.take();
        if let Some(worker) = self.worker.take() {
            drop(worker.join());
        }
    }
}

fn read(dir: &Path, key: &MasterKey) -> Result<Document, &'static str> {
    let encoded = match fs::read_to_string(dir.join(FILE)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
        Err(_) => return Err(INVALID),
    };
    let raw = key
        .unseal_bytes_with_aad(&encoded, AAD)
        .map_err(|_| INVALID)?;
    let doc: Document = serde_json::from_slice(&raw).map_err(|_| INVALID)?;
    if doc.version != 1 {
        return Err(INVALID);
    }
    Ok(doc)
}

fn replace(dir: &Path, key: &MasterKey, doc: &Document) -> io::Result<()> {
    let raw = serde_json::to_vec(doc)?;
    let sealed = key
        .seal_bytes_with_aad(&raw, AAD)
        .map_err(|_| io::Error::other("local encryption failed"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(".kb-local-")
        .tempfile_in(dir)?;
    temp.write_all(sealed.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(FILE)).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn open(dir: &Path, events: UiEmitter) -> Result<(Document, Writer), &'static str> {
    let key = MasterKey::load_or_create(dir).map_err(|_| INVALID)?;
    let doc = read(dir, &key)?;
    let dir = dir.to_owned();
    let latest: Latest = Default::default();
    let inbox = latest.clone();
    let (notify, rx) = mpsc::sync_channel(1);
    let worker = thread::Builder::new()
        .name("kb-private-writer".to_owned())
        .spawn(move || {
            while rx.recv().is_ok() {
                let job = inbox
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some((seq, snapshot)) = job {
                    let success = replace(&dir, &key, &snapshot).is_ok();
                    events.send(BridgeEvent::KbLocalWritten {
                        seq,
                        success,
                        autosave: snapshot.autosave,
                    });
                }
            }
        })
        .map_err(|_| UNAVAILABLE)?;
    Ok((
        doc,
        Writer {
            latest,
            notify: Some(notify),
            worker: Some(worker),
        },
    ))
}
