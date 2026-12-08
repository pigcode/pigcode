//! Zero-FFmpeg browser demo recording (pure-Rust animated GIF89a + Chromium WebM VP8)
//! with optional synthetic cursor overlay, click ripples, and scripted demo DSL.
//!
//! Commercial-safe: uses only MIT/Apache-2.0 `gif` + `image` crates already present in the
//! workspace lockfile, plus Chromium's built-in royalty-free VP8 `MediaRecorder` when `"webm"`
//! is requested.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use image::GenericImageView as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::runner::{
    BrowserAction, BrowserApprovalGate, BrowserBatchRequest, BrowserRunner,
    validate_workspace_write_path,
};

/// Output video/animation format for browser recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RecordingFormat {
    #[default]
    Gif,
    Webm,
}

/// One raw PNG frame captured during a recording session with optional synthetic pointer metadata.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub png_bytes: Vec<u8>,
    pub delay_ms: u32,
    pub cursor: Option<[f64; 2]>,
    pub clicked: bool,
}

/// Active per-tab recording session collecting frames until `stop` / `export` or `cancel`.
#[derive(Debug, Clone)]
pub struct ActiveRecording {
    pub tab_id: String,
    pub format: RecordingFormat,
    pub fps: u8,
    pub show_cursor: bool,
    pub max_width: u32,
    pub started_at: String,
    pub frames: Vec<CapturedFrame>,
    pub last_cursor: Option<[f64; 2]>,
}

impl ActiveRecording {
    #[must_use]
    pub fn new(
        tab_id: impl Into<String>,
        format: RecordingFormat,
        fps: u8,
        show_cursor: bool,
        max_width: u32,
    ) -> Self {
        Self {
            tab_id: tab_id.into(),
            format,
            fps: fps.clamp(1, 15),
            show_cursor,
            max_width: max_width.clamp(320, 1440),
            started_at: chrono::Utc::now().to_rfc3339(),
            frames: Vec::new(),
            last_cursor: None,
        }
    }

    pub fn push_frame(
        &mut self,
        png_bytes: Vec<u8>,
        delay_ms: u32,
        cursor: Option<[f64; 2]>,
        clicked: bool,
    ) {
        if self.frames.len() >= 180 {
            return;
        }
        if let Some(pt) = cursor {
            self.last_cursor = Some(pt);
        }
        self.frames.push(CapturedFrame {
            png_bytes,
            delay_ms: delay_ms.clamp(40, 5_000),
            cursor: cursor.or(self.last_cursor),
            clicked,
        });
    }

    #[must_use]
    pub fn status_json(&self) -> Value {
        json!({
            "recording": true,
            "tabId": self.tab_id,
            "format": self.format,
            "fps": self.fps,
            "showCursor": self.show_cursor,
            "frameCount": self.frames.len(),
            "startedAt": self.started_at,
        })
    }
}

/// Declarative demo step for one-shot scripted recording (`browser_record_demo`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RecordingScriptStep {
    Wait {
        #[serde(default = "default_step_ms")]
        ms: u64,
    },
    Move {
        x: f64,
        y: f64,
        #[serde(default = "default_step_ms")]
        duration_ms: u64,
    },
    Click {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
    },
    Type {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    Scroll {
        #[serde(default)]
        delta_x: f64,
        #[serde(default = "default_scroll_y")]
        delta_y: f64,
    },
    Drag {
        start: [f64; 2],
        end: [f64; 2],
    },
    WaitFor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default = "default_wait_for_ms")]
        timeout_ms: u64,
    },
}

const fn default_step_ms() -> u64 {
    350
}

const fn default_scroll_y() -> f64 {
    240.0
}

const fn default_wait_for_ms() -> u64 {
    4_000
}

/// Encodes captured PNG frames into a real looping animated `GIF89a` byte buffer with optional
/// synthetic cursor pointer and click-ripple highlight drawn onto each frame.
pub fn encode_animated_gif(
    frames: &[CapturedFrame],
    show_cursor: bool,
    max_width: u32,
) -> Result<Vec<u8>, String> {
    if frames.is_empty() {
        return Err("没有可编码的录屏帧".to_owned());
    }
    let first = image::load_from_memory(&frames[0].png_bytes)
        .map_err(|e| format!("无法解码首帧 PNG：{e}"))?;
    let (orig_w, orig_h) = first.dimensions();
    let scale = if orig_w > max_width && orig_w > 0 {
        f64::from(max_width) / f64::from(orig_w)
    } else {
        1.0
    };
    let target_w = ((f64::from(orig_w) * scale).round() as u32).clamp(16, 1440) as u16;
    let target_h = ((f64::from(orig_h) * scale).round() as u32).clamp(16, 1440) as u16;

    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, target_w, target_h, &[])
            .map_err(|e| format!("初始化 GIF 编码器失败：{e}"))?;
        encoder
            .set_repeat(gif::Repeat::Infinite)
            .map_err(|e| format!("设置 GIF 循环失败：{e}"))?;

        for captured in frames {
            let decoded = image::load_from_memory(&captured.png_bytes)
                .map_err(|e| format!("解码录屏帧失败：{e}"))?;
            let mut rgba = if decoded.width() != u32::from(target_w)
                || decoded.height() != u32::from(target_h)
            {
                decoded
                    .resize_exact(
                        u32::from(target_w),
                        u32::from(target_h),
                        image::imageops::FilterType::Triangle,
                    )
                    .to_rgba8()
            } else {
                decoded.to_rgba8()
            };

            if show_cursor && let Some([cx, cy]) = captured.cursor {
                let px = (cx * scale).round() as i32;
                let py = (cy * scale).round() as i32;
                draw_synthetic_cursor(&mut rgba, px, py, captured.clicked);
            }

            let mut raw = rgba.into_raw();
            let mut frame = gif::Frame::from_rgba_speed(target_w, target_h, &mut raw, 10);
            // GIF delay unit is 10ms centiseconds.
            frame.delay = ((captured.delay_ms + 5) / 10).clamp(4, 500) as u16;
            encoder
                .write_frame(&frame)
                .map_err(|e| format!("写入 GIF 帧失败：{e}"))?;
        }
    }
    Ok(out)
}

/// Attempts zero-FFmpeg WebM (`video/webm;codecs=vp8`) encoding inside Chromium's isolated world
/// using `HTMLCanvasElement.captureStream` + `MediaRecorder`. Falls back cleanly to animated GIF
/// if the runtime does not expose `MediaRecorder` (e.g. minimal mock transport).
pub async fn encode_recording_to_file(
    runner: &BrowserRunner,
    recording: &ActiveRecording,
    output_path: &Path,
    workspace_root: &Path,
) -> Result<(PathBuf, RecordingFormat, usize), String> {
    let dest = validate_workspace_write_path(output_path, workspace_root)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建录屏输出目录：{e}"))?;
    }

    if recording.format == RecordingFormat::Webm
        && let Ok(webm_bytes) = try_encode_webm_in_chromium(runner, recording).await
    {
        std::fs::write(&dest, &webm_bytes).map_err(|e| format!("写入 WebM 文件失败：{e}"))?;
        return Ok((dest, RecordingFormat::Webm, webm_bytes.len()));
    }

    let final_candidate = if recording.format == RecordingFormat::Webm
        && output_path
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("webm"))
    {
        output_path.with_extension("gif")
    } else {
        output_path.to_path_buf()
    };
    let final_dest = validate_workspace_write_path(&final_candidate, workspace_root)?;
    let frames = recording.frames.clone();
    let show_cursor = recording.show_cursor;
    let max_width = recording.max_width;
    let gif_bytes =
        tokio::task::spawn_blocking(move || encode_animated_gif(&frames, show_cursor, max_width))
            .await
            .map_err(|e| format!("GIF 编码后台线程异常：{e}"))??;
    if let Some(parent) = final_dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建录屏输出目录：{e}"))?;
    }
    std::fs::write(&final_dest, &gif_bytes).map_err(|e| format!("写入 GIF 文件失败：{e}"))?;
    Ok((final_dest, RecordingFormat::Gif, gif_bytes.len()))
}

async fn try_encode_webm_in_chromium(
    runner: &BrowserRunner,
    recording: &ActiveRecording,
) -> Result<Vec<u8>, String> {
    if recording.frames.is_empty() {
        return Err("empty recording".into());
    }
    // Prepare compact JSON payload of frame data URLs + delays + cursor overlays,
    // staying comfortably under the 16 MiB IPC frame limit (auto-fallback to GIF if larger).
    const MAX_WEBM_IPC_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
    let mut payload_frames = Vec::with_capacity(recording.frames.len());
    let mut total_delay_ms: u64 = 0;
    for f in &recording.frames {
        total_delay_ms = total_delay_ms.saturating_add(u64::from(f.delay_ms.clamp(50, 2_000)));
        payload_frames.push(json!({
            "b64": base64::engine::general_purpose::STANDARD.encode(&f.png_bytes),
            "delay": f.delay_ms,
            "cursor": if recording.show_cursor { f.cursor } else { None },
            "clicked": f.clicked,
        }));
    }
    let payload_json = serde_json::to_string(&payload_frames).map_err(|e| e.to_string())?;
    if payload_json.len() > MAX_WEBM_IPC_PAYLOAD_BYTES {
        return Err("WebM 帧载荷超出单次 IPC 限制，将回退到 GIF 编码".into());
    }
    let fps = recording.fps.clamp(1, 15);
    let max_w = recording.max_width;
    let expr = format!(
        r#"(async (frames, fps, maxW) => {{
            if (typeof MediaRecorder === 'undefined' || !MediaRecorder.isTypeSupported('video/webm;codecs=vp8')) {{
                return {{ error: 'unsupported' }};
            }}
            const loadImg = (b64) => new Promise((resolve, reject) => {{
                const img = new Image();
                img.onload = () => resolve(img);
                img.onerror = reject;
                img.src = 'data:image/png;base64,' + b64;
            }});
            const first = await loadImg(frames[0].b64);
            const scale = first.width > maxW ? (maxW / first.width) : 1;
            const canvas = document.createElement('canvas');
            canvas.width = Math.max(16, Math.round(first.width * scale));
            canvas.height = Math.max(16, Math.round(first.height * scale));
            const ctx = canvas.getContext('2d');
            const stream = canvas.captureStream(fps);
            const rec = new MediaRecorder(stream, {{ mimeType: 'video/webm;codecs=vp8' }});
            const chunks = [];
            rec.ondataavailable = (ev) => {{ if (ev.data && ev.data.size > 0) chunks.push(ev.data); }};
            const done = new Promise((resolve) => {{ rec.onstop = resolve; }});
            rec.start();
            try {{
                for (const f of frames) {{
                    const img = await loadImg(f.b64);
                    ctx.clearRect(0, 0, canvas.width, canvas.height);
                    ctx.drawImage(img, 0, 0, canvas.width, canvas.height);
                    if (f.cursor) {{
                        const x = f.cursor[0] * scale, y = f.cursor[1] * scale;
                        if (f.clicked) {{
                            ctx.beginPath();
                            ctx.arc(x, y, 16, 0, Math.PI * 2);
                            ctx.strokeStyle = 'rgba(239, 68, 68, 0.85)';
                            ctx.lineWidth = 3;
                            ctx.stroke();
                        }}
                        ctx.beginPath();
                        ctx.arc(x, y, 6, 0, Math.PI * 2);
                        ctx.fillStyle = '#111827';
                        ctx.fill();
                        ctx.strokeStyle = '#FFFFFF';
                        ctx.lineWidth = 2;
                        ctx.stroke();
                    }}
                    await new Promise((r) => setTimeout(r, Math.max(50, Math.min(2000, f.delay || 160))));
                }}
            }} finally {{
                if (rec.state !== 'inactive') {{
                    rec.stop();
                }}
            }}
            await done;
            const blob = new Blob(chunks, {{ type: 'video/webm' }});
            const buf = new Uint8Array(await blob.arrayBuffer());
            if (buf.byteLength > 10 * 1024 * 1024) {{
                return {{ error: 'encoded WebM exceeds 10 MiB IPC budget' }};
            }}
            let bin = '';
            for (let i = 0; i < buf.length; i += 0x8000) {{
                bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
            }}
            return {{ base64: btoa(bin) }};
        }})({payload_json}, {fps}, {max_w})"#
    );
    let timeout = std::time::Duration::from_secs(((total_delay_ms / 1000) + 25).clamp(30, 180));
    let val = runner
        .eval_in_isolated_world_with_timeout("pigcode-webm-encoder", &expr, true, timeout)
        .await?;
    if let Some(err) = val.get("error").and_then(Value::as_str) {
        return Err(err.to_owned());
    }
    let b64 = val
        .get("base64")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("MediaRecorder returned empty WebM buffer")?;
    base64::engine::general_purpose::STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("WebM base64 decode failed: {e}"))
}

/// Runs a scripted demo sequence on `runner`, capturing frames between steps and exporting a GIF/WebM file.
#[allow(clippy::too_many_arguments)]
pub async fn record_scripted_demo(
    runner: &BrowserRunner,
    tab_id: &str,
    thread_id: &str,
    run_id: &str,
    steps: &[RecordingScriptStep],
    format: RecordingFormat,
    fps: u8,
    show_cursor: bool,
    max_width: u32,
    output_path: &Path,
    workspace_root: &Path,
    approval: &dyn BrowserApprovalGate,
) -> Result<Value, String> {
    validate_workspace_write_path(output_path, workspace_root)?;
    runner
        .enforce_live_document_policy(thread_id, run_id, tab_id, "browser_recording", approval)
        .await?;
    let mut rec = ActiveRecording::new(tab_id, format, fps, show_cursor, max_width);
    let base_delay = (1000u32 / u32::from(rec.fps)).max(80);
    let initial_png = runner.capture_png_bytes().await?;
    rec.push_frame(initial_png, base_delay, None, false);
    let check_report = |report: crate::runner::BrowserBatchReport| -> Result<(), String> {
        if report.awaiting_human {
            return Err("录屏步骤触发人工接管，已立即中止脚本录屏".to_owned());
        }
        if !report.completed {
            let reason = report
                .steps
                .iter()
                .rev()
                .find(|s| !s.ok)
                .map(|s| s.summary.clone())
                .unwrap_or_else(|| "录屏动作执行失败".to_owned());
            return Err(reason);
        }
        Ok(())
    };
    for step in steps.iter().take(60) {
        if runner.is_kill_switch_tripped() {
            return Err("全局急停已激活，已中止脚本录屏".to_owned());
        }
        let (cursor, clicked, delay_ms) = match step {
            RecordingScriptStep::Wait { ms } => {
                let d = (*ms).clamp(50, 5_000);
                let mut remaining = d;
                while remaining > 0 {
                    if runner.is_kill_switch_tripped() {
                        return Err("全局急停已激活，已中止脚本录屏".to_owned());
                    }
                    let slice = remaining.min(100);
                    tokio::time::sleep(std::time::Duration::from_millis(slice)).await;
                    remaining -= slice;
                }
                (rec.last_cursor, false, d as u32)
            }
            RecordingScriptStep::Move { x, y, duration_ms } => {
                let start = rec.last_cursor.unwrap_or([*x, *y]);
                let sub_steps = 3usize;
                let per_step = ((*duration_ms).clamp(90, 1500) / sub_steps as u64).max(40);
                for i in 1..=sub_steps {
                    if runner.is_kill_switch_tripped() {
                        return Err("全局急停已激活，已中止脚本录屏".to_owned());
                    }
                    let t = i as f64 / sub_steps as f64;
                    let cx = start[0] + (*x - start[0]) * t;
                    let cy = start[1] + (*y - start[1]) * t;
                    runner
                        .enforce_live_document_policy(
                            thread_id,
                            run_id,
                            tab_id,
                            "browser_recording",
                            approval,
                        )
                        .await?;
                    let png = runner.capture_png_bytes().await?;
                    rec.push_frame(png, per_step as u32, Some([cx, cy]), false);
                    tokio::time::sleep(std::time::Duration::from_millis(per_step)).await;
                }
                (Some([*x, *y]), false, base_delay)
            }
            RecordingScriptStep::Click { ref_id, x, y } => {
                let coord = x.zip(*y).map(|(px, py)| [px, py]);
                let report = runner
                    .run_batch_with_approval(
                        BrowserBatchRequest {
                            thread_id: thread_id.to_owned(),
                            run_id: run_id.to_owned(),
                            tab_id: tab_id.to_owned(),
                            stop_on_navigation: false,
                            workspace_root: Some(workspace_root.to_path_buf()),
                            actions: vec![BrowserAction::Click {
                                ref_id: ref_id.clone(),
                                coordinate: coord,
                                force: false,
                                pointer: Default::default(),
                            }],
                        },
                        approval,
                    )
                    .await;
                check_report(report)?;
                (coord.or(rec.last_cursor), true, base_delay.max(220))
            }
            RecordingScriptStep::Type {
                ref_id,
                text,
                press_enter,
            } => {
                let report = runner
                    .run_batch_with_approval(
                        BrowserBatchRequest {
                            thread_id: thread_id.to_owned(),
                            run_id: run_id.to_owned(),
                            tab_id: tab_id.to_owned(),
                            stop_on_navigation: false,
                            workspace_root: Some(workspace_root.to_path_buf()),
                            actions: vec![BrowserAction::Type {
                                ref_id: ref_id.clone(),
                                text: text.clone(),
                                press_enter: *press_enter,
                            }],
                        },
                        approval,
                    )
                    .await;
                check_report(report)?;
                (rec.last_cursor, false, base_delay.max(260))
            }
            RecordingScriptStep::Scroll { delta_x, delta_y } => {
                let report = runner
                    .run_batch_with_approval(
                        BrowserBatchRequest {
                            thread_id: thread_id.to_owned(),
                            run_id: run_id.to_owned(),
                            tab_id: tab_id.to_owned(),
                            stop_on_navigation: false,
                            workspace_root: Some(workspace_root.to_path_buf()),
                            actions: vec![BrowserAction::Scroll {
                                ref_id: None,
                                coordinate: rec.last_cursor,
                                delta_x: Some(*delta_x),
                                delta_y: Some(*delta_y),
                                direction: None,
                                amount: None,
                            }],
                        },
                        approval,
                    )
                    .await;
                check_report(report)?;
                (rec.last_cursor, false, base_delay.max(220))
            }
            RecordingScriptStep::Drag { start, end } => {
                let report = runner
                    .run_batch_with_approval(
                        BrowserBatchRequest {
                            thread_id: thread_id.to_owned(),
                            run_id: run_id.to_owned(),
                            tab_id: tab_id.to_owned(),
                            stop_on_navigation: false,
                            workspace_root: Some(workspace_root.to_path_buf()),
                            actions: vec![BrowserAction::Drag {
                                start: *start,
                                end: *end,
                            }],
                        },
                        approval,
                    )
                    .await;
                check_report(report)?;
                (Some(*end), true, base_delay.max(260))
            }
            RecordingScriptStep::WaitFor {
                text,
                selector,
                timeout_ms,
            } => {
                let report = runner
                    .run_batch_with_approval(
                        BrowserBatchRequest {
                            thread_id: thread_id.to_owned(),
                            run_id: run_id.to_owned(),
                            tab_id: tab_id.to_owned(),
                            stop_on_navigation: false,
                            workspace_root: Some(workspace_root.to_path_buf()),
                            actions: vec![BrowserAction::Wait {
                                text: text.clone(),
                                selector: selector.clone(),
                                selector_state: None,
                                url_pattern: None,
                                load_state: None,
                                duration_ms: None,
                                timeout_ms: *timeout_ms,
                            }],
                        },
                        approval,
                    )
                    .await;
                check_report(report)?;
                (rec.last_cursor, false, base_delay)
            }
        };
        runner
            .enforce_live_document_policy(thread_id, run_id, tab_id, "browser_recording", approval)
            .await?;
        let png = runner.capture_png_bytes().await?;
        rec.push_frame(png, delay_ms, cursor, clicked);
    }
    if runner.is_kill_switch_tripped() {
        return Err("全局急停已激活，已中止脚本录屏".to_owned());
    }
    runner
        .enforce_live_document_policy(thread_id, run_id, tab_id, "browser_recording", approval)
        .await?;
    let (saved_path, actual_format, bytes) =
        encode_recording_to_file(runner, &rec, output_path, workspace_root).await?;
    Ok(json!({
        "savedPath": saved_path.to_string_lossy(),
        "format": actual_format,
        "frameCount": rec.frames.len(),
        "bytes": bytes,
    }))
}

fn draw_synthetic_cursor(img: &mut image::RgbaImage, cx: i32, cy: i32, clicked: bool) {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let plot = |img: &mut image::RgbaImage, x: i32, y: i32, color: [u8; 4]| {
        if (0..w).contains(&x) && (0..h).contains(&y) {
            img.put_pixel(x as u32, y as u32, image::Rgba(color));
        }
    };
    if clicked {
        // Red click ripple ring (radius 14..16).
        for dy in -16..=16 {
            for dx in -16..=16 {
                let d2 = dx * dx + dy * dy;
                if (190..=265).contains(&d2) {
                    plot(img, cx + dx, cy + dy, [239, 68, 68, 255]);
                }
            }
        }
    }
    // Crisp dark pointer dot with white halo ring.
    for dy in -7..=7 {
        for dx in -7..=7 {
            let d2 = dx * dx + dy * dy;
            if d2 <= 25 {
                plot(img, cx + dx, cy + dy, [17, 24, 39, 255]);
            } else if d2 <= 49 {
                plot(img, cx + dx, cy + dy, [255, 255, 255, 255]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut img = image::RgbaImage::new(w, h);
        for p in img.pixels_mut() {
            *p = image::Rgba(rgba);
        }
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    #[test]
    fn encodes_valid_animated_gif89a_with_synthetic_cursor_and_ripple() {
        let frames = vec![
            CapturedFrame {
                png_bytes: solid_png(120, 80, [245, 247, 250, 255]),
                delay_ms: 150,
                cursor: Some([30.0, 40.0]),
                clicked: false,
            },
            CapturedFrame {
                png_bytes: solid_png(120, 80, [220, 235, 255, 255]),
                delay_ms: 200,
                cursor: Some([60.0, 40.0]),
                clicked: true,
            },
        ];
        let bytes = encode_animated_gif(&frames, true, 120).expect("gif encoded");
        assert!(bytes.starts_with(b"GIF89a"));
        assert!(bytes.len() > 64);
    }
}
