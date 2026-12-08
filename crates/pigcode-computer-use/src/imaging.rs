//! Guarded screen-content imaging: privacy black-box redaction, exact proportional RGBA
//! downscaling, dirty-tile frame-diff computation, and byte-budget-enforced PNG encoding.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::geometry::{RectU32, fit_dimensions_within};

/// Safe long-edge pixel cap compatible with Claude standard/high-res, OpenAI, OpenCode & Gemini CLI.
pub const DEFAULT_MAX_LONG_EDGE: u32 = 1_568;

/// Hard per-screenshot raw byte ceiling (`1.5 MiB` -> ~`2.0 MiB` Base64).
pub const DEFAULT_MAX_IMAGE_BYTES: usize = 1_536 * 1024;

/// Hard per-`tools/call` outbound response ceiling (`4 MiB`), well below Agent `16 MiB` NDJSON limits.
pub const DEFAULT_MAX_TOOL_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Errors returned by image redaction, downscaling, or guarded encoding.
#[derive(Debug, Error)]
pub enum ImagingError {
    #[error("invalid RGBA buffer length {actual} for {width}x{height} image (expected {expected})")]
    InvalidBufferLength {
        width: u32,
        height: u32,
        expected: usize,
        actual: usize,
    },
    #[error("PNG encoding failed: {0}")]
    PngEncode(String),
    #[error("PNG decoding failed: {0}")]
    PngDecode(String),
    #[error("screenshot could not fit within byte budget ({budget} bytes) even after downscaling")]
    BudgetExceeded { budget: usize },
}

/// Encoded screenshot ready for MCP `ImageContent` and Host `AttachmentId` persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedScreenshot {
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
    pub bytes: Vec<u8>,
    pub sha256_hex: String,
}

impl EncodedScreenshot {
    /// Returns Base64 payload suitable for MCP `ImageContent.data`.
    #[must_use]
    pub fn to_base64(&self) -> String {
        BASE64_STANDARD.encode(&self.bytes)
    }
}

/// Paints solid opaque black (`#000000FF`) over all sensitive rectangles in-place
/// (third-party password managers on Windows, AX password input bounds on all platforms).
pub fn redact_rectangles_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rects: &[RectU32],
) -> Result<(), ImagingError> {
    validate_rgba_len(rgba.len(), width, height)?;
    let w = width as usize;
    let h = height as usize;

    for rect in rects {
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        let x0 = (rect.x as usize).min(w);
        let y0 = (rect.y as usize).min(h);
        let x1 = (rect.x.saturating_add(rect.width) as usize).min(w);
        let y1 = (rect.y.saturating_add(rect.height) as usize).min(h);
        for y in y0..y1 {
            let row_start = (y * w + x0) * 4;
            let row_end = (y * w + x1) * 4;
            for px in rgba[row_start..row_end].as_chunks_mut::<4>().0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }
    }
    Ok(())
}

/// Extracts a sub-rectangle from an RGBA buffer (used for full-resolution `zoom` ROI crops).
pub fn crop_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    rect: RectU32,
) -> Result<(Vec<u8>, u32, u32), ImagingError> {
    validate_rgba_len(rgba.len(), width, height)?;
    let x0 = rect.x.min(width.saturating_sub(1));
    let y0 = rect.y.min(height.saturating_sub(1));
    let cw = rect.width.min(width.saturating_sub(x0)).max(1);
    let ch = rect.height.min(height.saturating_sub(y0)).max(1);

    let mut out = Vec::with_capacity((cw as usize) * (ch as usize) * 4);
    let src_stride = (width as usize) * 4;
    let copy_len = (cw as usize) * 4;
    for row in 0..ch {
        let sy = (y0 + row) as usize;
        let start = sy * src_stride + (x0 as usize) * 4;
        out.extend_from_slice(&rgba[start..start + copy_len]);
    }
    Ok((out, cw, ch))
}

/// Pure safe Rust bilinear/box RGBA resizer preserving exact target pixel dimensions.
pub fn downsample_rgba_exact(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, ImagingError> {
    validate_rgba_len(src.len(), src_w, src_h)?;
    let dw = dst_w.max(1);
    let dh = dst_h.max(1);
    if dw == src_w && dh == src_h {
        return Ok(src.to_vec());
    }

    let expected_dst = (dw as usize)
        .checked_mul(dh as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(ImagingError::InvalidBufferLength {
            width: dw,
            height: dh,
            expected: usize::MAX,
            actual: 0,
        })?;
    let mut dst = vec![0u8; expected_dst];
    let scale_x = f64::from(src_w) / f64::from(dw);
    let scale_y = f64::from(src_h) / f64::from(dh);

    for dy in 0..dh {
        let sy0 = ((f64::from(dy) * scale_y).floor() as u32).min(src_h - 1);
        let sy1 = (((f64::from(dy + 1) * scale_y).ceil() as u32).max(sy0 + 1)).min(src_h);
        for dx in 0..dw {
            let sx0 = ((f64::from(dx) * scale_x).floor() as u32).min(src_w - 1);
            let sx1 = (((f64::from(dx + 1) * scale_x).ceil() as u32).max(sx0 + 1)).min(src_w);

            let mut acc = [0u64; 4];
            let mut count = 0u64;
            for sy in sy0..sy1 {
                let row_off = (sy as usize) * (src_w as usize) * 4;
                for sx in sx0..sx1 {
                    let off = row_off + (sx as usize) * 4;
                    acc[0] += u64::from(src[off]);
                    acc[1] += u64::from(src[off + 1]);
                    acc[2] += u64::from(src[off + 2]);
                    acc[3] += u64::from(src[off + 3]);
                    count += 1;
                }
            }
            let out_off = ((dy as usize) * (dw as usize) + (dx as usize)) * 4;
            let div = count.max(1);
            dst[out_off] = (acc[0] / div) as u8;
            dst[out_off + 1] = (acc[1] / div) as u8;
            dst[out_off + 2] = (acc[2] / div) as u8;
            dst[out_off + 3] = (acc[3] / div) as u8;
        }
    }
    Ok(dst)
}

/// Computes changed tile rectangles between two same-sized RGBA frames (`tile_size` e.g. `64`).
/// Returns an empty `Vec` when both frames are byte-identical (allowing VLM / preview skip).
pub fn compute_dirty_tiles(
    prev: &[u8],
    curr: &[u8],
    width: u32,
    height: u32,
    tile_size: u32,
) -> Result<Vec<RectU32>, ImagingError> {
    validate_rgba_len(prev.len(), width, height)?;
    validate_rgba_len(curr.len(), width, height)?;
    if prev == curr {
        return Ok(Vec::new());
    }

    let step = tile_size.max(8);
    let stride = (width as usize) * 4;
    let mut dirty = Vec::new();

    let mut ty = 0;
    while ty < height {
        let th = step.min(height - ty);
        let mut tx = 0;
        while tx < width {
            let tw = step.min(width - tx);
            let mut changed = false;
            for row in 0..th {
                let off = ((ty + row) as usize) * stride + (tx as usize) * 4;
                let end = off + (tw as usize) * 4;
                if prev[off..end] != curr[off..end] {
                    changed = true;
                    break;
                }
            }
            if changed {
                dirty.push(RectU32::new(tx, ty, tw, th));
            }
            tx += step;
        }
        ty += step;
    }
    Ok(dirty)
}

/// Encodes an RGBA frame into fast lossless PNG while strictly enforcing `max_long_edge` and
/// `max_bytes` (iteratively scaling down by 0.8× if a noisy frame still exceeds `max_bytes`).
pub fn encode_screenshot_guarded(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_long_edge: u32,
    max_bytes: usize,
) -> Result<EncodedScreenshot, ImagingError> {
    validate_rgba_len(rgba.len(), width, height)?;

    let mut cur_cap = max_long_edge.max(64);
    for _ in 0..6 {
        let (dst_w, dst_h) = fit_dimensions_within(width, height, cur_cap);
        let scaled = downsample_rgba_exact(rgba, width, height, dst_w, dst_h)?;
        let encoded = encode_fast_png(&scaled, dst_w, dst_h)?;
        if encoded.len() <= max_bytes {
            let digest = Sha256::digest(&encoded);
            let sha256_hex = digest.iter().map(|b| format!("{b:02x}")).collect();
            return Ok(EncodedScreenshot {
                width: dst_w,
                height: dst_h,
                mime_type: "image/png".to_owned(),
                bytes: encoded,
                sha256_hex,
            });
        }
        cur_cap = ((f64::from(cur_cap)) * 0.8).round() as u32;
        if cur_cap < 128 {
            break;
        }
    }

    Err(ImagingError::BudgetExceeded { budget: max_bytes })
}

/// Decodes a PNG image buffer into tightly packed 8-bit `RGBA` pixels (`width * height * 4`).
///
/// Used by `pigcode-desktop` to stream live Computer Use preview screenshots onto `rune::Pixels`
/// without extra image-crate dependencies or `unsafe` code.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ImagingError> {
    const MAX_PNG_DECODE_DIM: u32 = 16_384;
    const MAX_PNG_DECODE_BYTES: usize = 64 * 1024 * 1024;

    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder
        .read_info()
        .map_err(|e| ImagingError::PngDecode(e.to_string()))?;
    let header = reader.info();
    if header.width == 0
        || header.height == 0
        || header.width > MAX_PNG_DECODE_DIM
        || header.height > MAX_PNG_DECODE_DIM
    {
        return Err(ImagingError::PngDecode(format!(
            "PNG dimensions {}x{} exceed safety cap ({MAX_PNG_DECODE_DIM})",
            header.width, header.height
        )));
    }
    let expanded_rgba_bytes = (header.width as usize)
        .checked_mul(header.height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ImagingError::PngDecode("PNG RGBA buffer size overflow".to_owned()))?;
    if expanded_rgba_bytes > MAX_PNG_DECODE_BYTES {
        return Err(ImagingError::PngDecode(format!(
            "PNG expanded RGBA buffer ({expanded_rgba_bytes} bytes) exceeds safety cap ({MAX_PNG_DECODE_BYTES} bytes)"
        )));
    }
    let output_size = reader
        .output_buffer_size()
        .ok_or_else(|| ImagingError::PngDecode("PNG output buffer size overflow".to_owned()))?;
    if output_size > MAX_PNG_DECODE_BYTES {
        return Err(ImagingError::PngDecode(format!(
            "PNG decoded buffer ({output_size} bytes) exceeds safety cap ({MAX_PNG_DECODE_BYTES} bytes)"
        )));
    }
    let mut buf = vec![0u8; output_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| ImagingError::PngDecode(e.to_string()))?;
    let bytes = &buf[..info.buffer_size()];
    let pixel_count = (info.width as usize)
        .checked_mul(info.height as usize)
        .ok_or_else(|| ImagingError::PngDecode("PNG dimensions overflow".to_owned()))?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => bytes.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for px in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => {
            return Err(ImagingError::PngDecode(format!(
                "unsupported decoded PNG color type: {other:?}"
            )));
        }
    };
    validate_rgba_len(rgba.len(), info.width, info.height)?;
    Ok((info.width, info.height, rgba))
}

fn encode_fast_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ImagingError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ImagingError::PngEncode(e.to_string()))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| ImagingError::PngEncode(e.to_string()))?;
    }
    Ok(out)
}

fn validate_rgba_len(actual: usize, width: u32, height: u32) -> Result<(), ImagingError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .unwrap_or(usize::MAX);
    if width == 0 || height == 0 || actual != expected {
        return Err(ImagingError::InvalidBufferLength {
            width,
            height,
            expected,
            actual,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_blacks_out_only_target_region() {
        let mut buf = vec![200u8; 8 * 8 * 4];
        redact_rectangles_rgba(&mut buf, 8, 8, &[RectU32::new(2, 2, 3, 3)]).expect("redact");

        // Pixel (0, 0) untouched.
        assert_eq!(&buf[0..4], &[200, 200, 200, 200]);
        // Pixel (3, 3) redacted to opaque black.
        let off = (3 * 8 + 3) * 4;
        assert_eq!(&buf[off..off + 4], &[0, 0, 0, 255]);
    }

    #[test]
    fn dirty_tiles_skip_identical_and_detect_single_changed_tile() {
        let prev = vec![10u8; 128 * 128 * 4];
        assert!(
            compute_dirty_tiles(&prev, &prev, 128, 128, 64)
                .expect("diff")
                .is_empty()
        );

        let mut curr = prev.clone();
        // Flip one pixel in bottom-right quadrant (90, 90).
        let off = (90 * 128 + 90) * 4;
        curr[off] = 250;
        let dirty = compute_dirty_tiles(&prev, &curr, 128, 128, 64).expect("diff");
        assert_eq!(dirty, vec![RectU32::new(64, 64, 64, 64)]);
    }

    #[test]
    fn guarded_png_enforces_long_edge_and_valid_png_signature() {
        let rgba = vec![42u8; 2000 * 1000 * 4];
        let encoded = encode_screenshot_guarded(&rgba, 2000, 1000, 1000, DEFAULT_MAX_IMAGE_BYTES)
            .expect("encode");
        assert_eq!((encoded.width, encoded.height), (1000, 500));
        assert_eq!(encoded.mime_type, "image/png");
        assert_eq!(&encoded.bytes[0..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(encoded.sha256_hex.len(), 64);

        let (dw, dh, decoded_rgba) = decode_png_to_rgba(&encoded.bytes).expect("decode png");
        assert_eq!((dw, dh), (1000, 500));
        assert_eq!(decoded_rgba.len(), 1000 * 500 * 4);
        assert_eq!(&decoded_rgba[0..4], &[42, 42, 42, 42]);
    }
}
