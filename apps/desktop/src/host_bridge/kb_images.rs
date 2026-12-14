//! Image transfer is bound to the originating host. Keep disk IO and hashing
//! off the UI thread, and reject mixed revisions before warming the cache.
use super::{
    BASE64_STANDARD, BridgeEvent, KB_ASSET_MAX_CHUNK_BYTES, KbAssetReadChunkParams,
    KbAssetReadChunkResult, KbAssetSummary, KbId, RpcTarget, Uuid, shared,
};
use base64::Engine as _;
use pigcode_protocol::{
    DESKTOP_MAX_IMAGE_BYTES,
    kb::{KbAssetUploadChunkParams, KbAssetUploadChunkResult},
};
use rune::FileHandle;
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path, sync::Arc};

const MAX_PREVIEW: u64 = 24 * 1024 * 1024;

pub(super) async fn download(
    target: RpcTarget,
    kb_id: KbId,
    rel_path: String,
    cached: Option<String>,
) -> BridgeEvent {
    match fetch(&target, &kb_id, &rel_path, cached.as_deref()).await {
        Ok((asset, bytes)) => BridgeEvent::KbAssetLoaded {
            kb_id,
            asset,
            not_modified: bytes.is_none(),
            bytes,
        },
        Err(error) => BridgeEvent::KbAssetFailed {
            kb_id,
            rel_path,
            error,
        },
    }
}

async fn fetch(
    target: &RpcTarget,
    kb: &KbId,
    path: &str,
    cached: Option<&str>,
) -> Result<(KbAssetSummary, Option<Arc<[u8]>>), String> {
    let mut bytes = Vec::new();
    let mut expected: Option<KbAssetSummary> = None;
    loop {
        let offset = bytes.len() as u64;
        let params = KbAssetReadChunkParams {
            kb_id: kb.clone(),
            rel_path: path.into(),
            offset,
            max_bytes: u32::try_from(KB_ASSET_MAX_CHUNK_BYTES).ok(),
            if_none_match_sha256: if offset == 0 {
                cached.map(str::to_owned)
            } else {
                None
            },
        };
        let chunk: KbAssetReadChunkResult = target
            .call_typed(shared::KB_ASSET_READ_CHUNK, Some(&params))
            .await?;
        let asset = &chunk.asset;
        if asset.byte_size > MAX_PREVIEW {
            return Err("图片超过 24 MB 预览上限".into());
        }
        if asset.rel_path != path || expected.as_ref().is_some_and(|first| first != asset) {
            return Err("传输时图片已变更，请重新加载".into());
        }
        if chunk.not_modified {
            if offset == 0 && cached.is_some_and(|sha| sha.eq_ignore_ascii_case(&asset.sha256)) {
                return Ok((chunk.asset, None));
            }
            return Err("无法确认本地图片是否为最新版本".into());
        }
        let raw = BASE64_STANDARD
            .decode(chunk.data_base64)
            .map_err(|_| "图片解码失败")?;
        let end = offset + raw.len() as u64;
        if raw.len() > KB_ASSET_MAX_CHUNK_BYTES
            || raw.len() != chunk.chunk_bytes as usize
            || chunk.offset != offset
            || end > asset.byte_size
            || chunk.has_more != (end < asset.byte_size)
            || (chunk.has_more && (raw.is_empty() || chunk.next_offset != Some(end)))
        {
            return Err("图片分块不完整，请重试".into());
        }
        bytes.extend_from_slice(&raw);
        if !chunk.has_more {
            if !asset
                .sha256
                .eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(&bytes)))
            {
                return Err("图片内容校验失败，请重试".into());
            }
            return Ok((chunk.asset, Some(Arc::from(bytes))));
        }
        expected.get_or_insert(chunk.asset);
    }
}

struct Prepared {
    name: String,
    mime: &'static str,
    bytes: Arc<[u8]>,
    hash: String,
}
fn prepare(handle: FileHandle) -> Result<Prepared, String> {
    let mut bytes = Vec::new();
    handle
        .reader()
        .and_then(|r| {
            r.take((DESKTOP_MAX_IMAGE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| "无法读取这张图片")?;
    let (mime, _, _) = crate::composer::validate_and_sniff_image(&bytes)?;
    let stem = Path::new(handle.name())
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = stem
        .chars()
        .filter(|ch| {
            !ch.is_control()
                && !matches!(
                    ch,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '[' | ']'
                )
        })
        .take(65)
        .collect::<String>();
    let stem = stem.trim().trim_matches('.').trim();
    let ext = match mime {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    };
    let name = format!("{}.{ext}", if stem.is_empty() { "图片" } else { stem });
    let hash = format!("{:x}", Sha256::digest(&bytes));
    Ok(Prepared {
        name,
        mime,
        bytes: Arc::from(bytes),
        hash,
    })
}

pub(super) async fn upload(
    target: &RpcTarget,
    kb: &KbId,
    file: FileHandle,
) -> Result<(KbAssetSummary, Arc<[u8]>), String> {
    let img = tokio::task::spawn_blocking(move || prepare(file))
        .await
        .map_err(|_| "读取图片失败")??;
    let id = format!("img_{}", Uuid::new_v4().simple());
    let mut received = 0;
    for bytes in img.bytes.chunks(KB_ASSET_MAX_CHUNK_BYTES) {
        let end = received + bytes.len();
        let last = end == img.bytes.len();
        let params = KbAssetUploadChunkParams {
            kb_id: kb.clone(),
            upload_id: id.clone(),
            file_name: img.name.clone(),
            mime_type: img.mime.into(),
            total_bytes: img.bytes.len() as u64,
            offset: received as u64,
            data_base64: BASE64_STANDARD.encode(bytes),
            sha256: img.hash.clone(),
            is_final: last,
        };
        let reply: KbAssetUploadChunkResult = target
            .call_typed(shared::KB_ASSET_UPLOAD_CHUNK, Some(&params))
            .await?;
        if reply.upload_id != id || reply.bytes_received != end as u64 || reply.completed != last {
            return Err("主机未确认完整的图片数据".into());
        }
        if last {
            let asset = reply.asset.ok_or("缺少图片路径")?;
            if asset.byte_size != end as u64
                || !asset.sha256.eq_ignore_ascii_case(&img.hash)
                || pigcode_kb::normalize_user_rel_path(&asset.rel_path).is_err()
                || asset.rel_path.contains(['[', ']', '|', '#'])
            {
                return Err("无法核对图片内容或链接路径，请检查资源目录".into());
            }
            return Ok((asset, img.bytes));
        }
        received = end;
    }
    Err("图片为空".into())
}
