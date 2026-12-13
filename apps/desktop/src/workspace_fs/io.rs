//! Keep previews bounded and publish an edit only if the on-disk revision
//! still matches the one the user started editing.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

const CONFLICT: &str = "磁盘上的文件已更新，未覆盖。请先复制草稿，再放弃修改并合并。";
const MISSING: &str = "原文件已移动或删除，草稿已保留。请先复制草稿。";

/// Read at most one extra byte to distinguish exact fits from truncated
/// previews, even if the file grows after reading its metadata.
pub(super) fn preview(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "只能预览普通文件",
        ));
    }
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    let rel = Path::new(path);
    if root.as_os_str().is_empty()
        || path.is_empty()
        || rel.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("文件不在当前工作区内".into());
    }
    let root = root.canonicalize().map_err(|_| "无法访问工作区目录")?;
    let target = root.join(rel).canonicalize().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            MISSING.to_string()
        } else {
            format!("无法访问文件：{e}")
        }
    })?;
    if !target.starts_with(&root) {
        return Err("文件位于工作区外，无法在此编辑".into());
    }
    Ok(target)
}

/// A confirmation applies to this exact file, even if a different link
/// with the same name and contents appears before the user clicks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkedFile {
    device: u64,
    inode: u64,
}

fn linked_file(_meta: &fs::Metadata) -> Option<LinkedFile> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if _meta.nlink() > 1 {
            return Some(LinkedFile {
                device: _meta.dev(),
                inode: _meta.ino(),
            });
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct SaveError {
    pub message: String,
    pub linked_file: Option<LinkedFile>,
}

impl From<String> for SaveError {
    fn from(message: String) -> Self {
        Self {
            message,
            linked_file: None,
        }
    }
}

// Copy user metadata using the open file descriptors. Do not transfer system
// security labels, signatures or an unbounded macOS resource fork into memory.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn keep_user_metadata(original: &File, staged: &File) -> io::Result<()> {
    use xattr::FileExt;
    let names = match original.list_xattr() {
        Ok(names) => names,
        Err(e) if e.kind() == io::ErrorKind::Unsupported => return Ok(()),
        Err(e) => return Err(e),
    };
    for name in names {
        let bytes = name.as_encoded_bytes();
        #[cfg(target_os = "macos")]
        let keep = bytes.starts_with(b"com.apple.metadata:")
            || matches!(
                bytes,
                b"com.apple.FinderInfo" | b"com.apple.TextEncoding" | b"com.apple.quarantine"
            );
        #[cfg(target_os = "linux")]
        let keep = bytes.starts_with(b"user.");
        if keep && let Some(value) = original.get_xattr(&name)? {
            staged.set_xattr(&name, &value)?;
        }
    }
    Ok(())
}

fn checked_source(target: &Path, original: &[u8]) -> Result<(File, fs::Metadata), String> {
    // Do not open a FIFO or another special file if the path was replaced.
    if !fs::symlink_metadata(target)
        .map_err(|_| MISSING.to_string())?
        .is_file()
    {
        return Err(CONFLICT.to_owned());
    }
    let file = File::open(target).map_err(|e| format!("无法打开原文件：{e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法读取文件属性：{e}"))?;
    if !meta.is_file() || meta.len() != original.len() as u64 {
        return Err(CONFLICT.to_owned());
    }
    if meta.permissions().readonly() {
        return Err("文件为只读，草稿已保留".into());
    }
    let mut contents = Vec::with_capacity(original.len() + 1);
    (&file)
        .take(meta.len() + 1)
        .read_to_end(&mut contents)
        .map_err(|e| format!("无法核对原文件：{e}"))?;
    if contents != original {
        return Err(CONFLICT.to_owned());
    }
    Ok((file, meta))
}

pub(super) fn save(
    root: &Path,
    rel: &str,
    draft: &super::FileDraft,
    detach: Option<LinkedFile>,
) -> Result<(), SaveError> {
    let target = resolve(root, rel)?;
    if draft.source.as_ref() != Some(&target) {
        return Err(CONFLICT.to_owned().into());
    }
    let original = draft.original.as_bytes();
    let (source, before) = checked_source(&target, original)?;
    let links = linked_file(&before);
    if let Some(link) = links
        && Some(link) != detach
    {
        return Err(SaveError {
            message: "此文件有硬链接。单独保存后，其他路径仍保留原文。".into(),
            linked_file: Some(link),
        });
    }
    if detach != links {
        return Err(CONFLICT.to_owned().into());
    }
    let parent = target
        .parent()
        .ok_or_else(|| "无法确定文件所在目录".to_owned())?;
    // Never use a write-to-target fallback: an interrupted write must leave
    // the old file intact. Publish to the resolved path to retain internal links.
    let mut staged =
        tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("无法创建临时文件：{e}"))?;
    staged
        .write_all(draft.edit.text.as_bytes())
        .map_err(|e| format!("写入临时文件失败，原文件未变：{e}"))?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    keep_user_metadata(&source, staged.as_file())
        .map_err(|e| format!("无法保留文件属性，原文件未变：{e}"))?;
    drop(source);
    staged
        .as_file()
        .set_permissions(before.permissions())
        .and_then(|()| staged.as_file().sync_all())
        .map_err(|e| format!("写入临时文件失败，原文件未变：{e}"))?;
    if resolve(root, rel)? != target {
        return Err(CONFLICT.to_owned().into());
    }
    let (_, after) = checked_source(&target, original)?;
    if before.permissions() != after.permissions() || linked_file(&after) != links {
        return Err(CONFLICT.to_owned().into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Refuse to replace a different inode or discard a concurrent metadata edit.
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return Err(CONFLICT.to_owned().into());
        }
    }
    staged
        .persist(target)
        .map_err(|e| format!("保存失败，原文件未变：{}", e.error))?;
    Ok(())
}
