//! Gate 1 PoC: Chinese IME + rich Composer (`TextEdit` pills + `@`/`/` `PopupList` + Preedit guards).

use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use pigcode_protocol::{DESKTOP_MAX_IMAGE_BYTES, MAX_MESSAGE_ATTACHMENTS};
use rune::{Key, KeyEvent, TextEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Mention,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTrigger {
    pub kind: TriggerKind,
    /// Byte range from the trigger char (`@` or `/`) to the current caret.
    pub range: Range<usize>,
    pub query: String,
}

#[derive(Debug, Clone)]
pub struct CandidateItem {
    pub id: String,
    pub label: String,
    pub insert_text: String,
    pub description: String,
    pub badge: Option<String>,
    pub kind: TriggerKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMentionRef {
    pub id: String,
    pub title: String,
    pub project_id: String,
}

struct StaticCandidate {
    id: &'static str,
    label: &'static str,
    insert_text: &'static str,
    description: &'static str,
    badge: Option<&'static str>,
    kind: TriggerKind,
}

impl StaticCandidate {
    fn to_item(&self) -> CandidateItem {
        CandidateItem {
            id: self.id.to_owned(),
            label: self.label.to_owned(),
            insert_text: self.insert_text.to_owned(),
            description: self.description.to_owned(),
            badge: self.badge.map(str::to_owned),
            kind: self.kind,
        }
    }
}

const FILE_CANDIDATES: &[StaticCandidate] = &[
    StaticCandidate {
        id: "file:crates/pigcode-host/src/lib.rs",
        label: "@crates/pigcode-host/src/lib.rs",
        insert_text: "@pigcode-host/lib.rs",
        description: "无界面宿主内核",
        badge: Some("文件"),
        kind: TriggerKind::Mention,
    },
    StaticCandidate {
        id: "file:crates/pigcode-terminal/src/lib.rs",
        label: "@crates/pigcode-terminal/src/lib.rs",
        insert_text: "@pigcode-terminal/lib.rs",
        description: "PTY 与 alacritty_terminal 网格引擎",
        badge: Some("文件"),
        kind: TriggerKind::Mention,
    },
    StaticCandidate {
        id: "file:apps/desktop/src/composer.rs",
        label: "@apps/desktop/src/composer.rs",
        insert_text: "@desktop/composer.rs",
        description: "中文 IME 与 Composer 交互",
        badge: Some("文件"),
        kind: TriggerKind::Mention,
    },
    StaticCandidate {
        id: "file:apps/desktop/src/terminal_view.rs",
        label: "@apps/desktop/src/terminal_view.rs",
        insert_text: "@desktop/terminal_view.rs",
        description: "Rune GridRow 终端渲染器",
        badge: Some("文件"),
        kind: TriggerKind::Mention,
    },
    StaticCandidate {
        id: "file:Cargo.toml",
        label: "@Cargo.toml",
        insert_text: "@Cargo.toml",
        description: "Workspace 根配置与 Rune Patch 锁定",
        badge: Some("文件"),
        kind: TriggerKind::Mention,
    },
];

const COMMAND_CANDIDATES: &[StaticCandidate] = &[
    StaticCandidate {
        id: "cmd:plan",
        label: "/plan",
        insert_text: "/plan ",
        description: "切换计划模式，或在后方输入任务以计划模式执行",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:checkpoint",
        label: "/checkpoint",
        insert_text: "/checkpoint ",
        description: "创建工作区检查点（可附带标签）",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:diff",
        label: "/diff",
        insert_text: "/diff",
        description: "打开右侧工作台「改动」标签页审查代码变更",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:files",
        label: "/files",
        insert_text: "/files",
        description: "打开右侧工作台「文件」标签页浏览工作区",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:terminal",
        label: "/terminal",
        insert_text: "/terminal",
        description: "打开新的嵌入式 PTY 终端标签页",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:review",
        label: "/review",
        insert_text: "/review ",
        description: "审阅当前会话或分支的代码变更",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:clear",
        label: "/clear",
        insert_text: "/clear",
        description: "开启新会话或清空当前演示消息",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
];

/// Parses a built-in leading `/` slash command into `(command_lowercase, trimmed_args)`.
#[must_use]
pub fn parse_slash_command(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let cmd = parts.next()?.to_ascii_lowercase();
    let args = parts.next().map(str::trim).unwrap_or_default().to_owned();
    Some((cmd, args))
}

/// Local pending image attachment staged in the desktop composer before upload.
#[derive(Clone, PartialEq, Eq)]
pub struct ComposerImageDraft {
    pub local_id: u64,
    pub file_name: String,
    pub mime_type: String,
    pub bytes: Arc<[u8]>,
    pub size_bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl fmt::Debug for ComposerImageDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComposerImageDraft")
            .field("local_id", &self.local_id)
            .field("file_name", &self.file_name)
            .field("mime_type", &self.mime_type)
            .field("size_bytes", &self.size_bytes)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// Validates image size (`<= DESKTOP_MAX_IMAGE_BYTES`) and sniffs magic bytes + dimensions for
/// `PNG`, `JPEG`, `WebP`, and `GIF`.
pub fn validate_and_sniff_image(
    bytes: &[u8],
) -> Result<(&'static str, Option<u32>, Option<u32>), &'static str> {
    if bytes.is_empty() {
        return Err("仅支持 PNG、JPEG、WebP 或 GIF 图片");
    }
    if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
        return Err("图片超过 10 MB 大小限制");
    }
    // PNG: 8-byte signature + IHDR chunk (width/height at bytes 16..24).
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w == 0 || h == 0 {
            return Err("仅支持 PNG、JPEG、WebP 或 GIF 图片");
        }
        return Ok(("image/png", Some(w), Some(h)));
    }
    // GIF: GIF87a / GIF89a + logical screen width/height LE u16 at 6..10.
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        if w == 0 || h == 0 {
            return Err("仅支持 PNG、JPEG、WebP 或 GIF 图片");
        }
        return Ok(("image/gif", Some(w), Some(h)));
    }
    // WebP: RIFF <size> WEBP + VP8 / VP8L / VP8X chunk.
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let (w, h) = sniff_webp_dimensions(bytes);
        return Ok(("image/webp", w, h));
    }
    // JPEG: SOI (FF D8) + marker prefix (FF).
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        let (w, h) = sniff_jpeg_dimensions(bytes);
        return Ok(("image/jpeg", w, h));
    }
    Err("仅支持 PNG、JPEG、WebP 或 GIF 图片")
}

fn sniff_jpeg_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof && seg_len >= 7 {
            let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            if w > 0 && h > 0 {
                return (Some(w), Some(h));
            }
        }
        i += seg_len;
    }
    (None, None)
}

fn sniff_webp_dimensions(bytes: &[u8]) -> (Option<u32>, Option<u32>) {
    if bytes.len() >= 30 && &bytes[12..16] == b"VP8X" {
        let w = 1 + (u32::from(bytes[24])
            | (u32::from(bytes[25]) << 8)
            | (u32::from(bytes[26]) << 16));
        let h = 1 + (u32::from(bytes[27])
            | (u32::from(bytes[28]) << 8)
            | (u32::from(bytes[29]) << 16));
        return (Some(w), Some(h));
    }
    if bytes.len() >= 25 && &bytes[12..16] == b"VP8L" && bytes[20] == 0x2F {
        let b0 = u32::from(bytes[21]);
        let b1 = u32::from(bytes[22]);
        let b2 = u32::from(bytes[23]);
        let b3 = u32::from(bytes[24]);
        let w = 1 + (b0 | ((b1 & 0x3F) << 8));
        let h = 1 + (((b1 & 0xC0) >> 6) | (b2 << 2) | ((b3 & 0x0F) << 10));
        return (Some(w), Some(h));
    }
    if bytes.len() >= 30
        && &bytes[12..16] == b"VP8 "
        && bytes[23] == 0x9D
        && bytes[24] == 0x01
        && bytes[25] == 0x2A
    {
        let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
        let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
        if w > 0 && h > 0 {
            return (Some(w), Some(h));
        }
    }
    (None, None)
}

/// Returns `true` when `path`'s extension is one of the supported raster image formats.
#[must_use]
pub fn path_looks_like_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif"
            )
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub id: u64,
    pub text: String,
    pub pills: Vec<String>,
    pub attachments: Vec<ComposerImageDraft>,
}

pub struct ComposerState {
    pub edit: TextEdit,
    pub popup_active: usize,
    pub popup_dismissed_at: Option<usize>,
    pub messages: Vec<SentMessage>,
    pub next_msg_id: u64,
    pub event_log: Vec<String>,
    pub submit_count: usize,
    pub blocked_during_preedit: usize,
    /// Pending local image attachments staged in the composer preview strip.
    pub pending_images: Vec<ComposerImageDraft>,
    pub next_image_id: u64,
    /// Whether the user is actively hovering dragged files over the composer drop target.
    pub image_drop_hover: bool,
    /// Dynamic `@` mention candidates synced from the active workspace's real file index.
    pub workspace_files: Vec<String>,
    /// Dynamic `@` mention candidates for recent sibling threads in the active project.
    pub project_threads: Vec<ThreadMentionRef>,
    /// Sticky multiline expansion matching `pigcode-electron/packages/ui-composer/src/composer-layout.ts`:
    /// once content wraps to 2+ lines or contains a newline/pill, stays expanded until emptied.
    pub wrapped: bool,
    /// Measured inner width of `composer_box` in logical pixels to prevent single-line crowding.
    pub last_box_width: f32,
    /// Measured width of `new-thread-composer-frame` in logical pixels so `@`/`/` popups align 1:1.
    pub last_new_thread_frame_width: f32,
}

impl Default for ComposerState {
    fn default() -> Self {
        let mut edit = TextEdit::new("").rich();
        edit.focused = true;
        Self {
            edit,
            popup_active: 0,
            popup_dismissed_at: None,
            messages: vec![SentMessage {
                id: 0,
                text: "欢迎体验 Pigcode Rust + Rune 门禁 PoC。请在此用中文拼音输入法测试预编辑、选词、回删、@ 引用、/ 命令及 ⇧↵ 换行。".into(),
                pills: Vec::new(),
                attachments: Vec::new(),
            }],
            next_msg_id: 1,
            event_log: vec!["Composer 初始化完成（rich + pill + IME 保护就绪）".into()],
            submit_count: 0,
            blocked_during_preedit: 0,
            pending_images: Vec::new(),
            next_image_id: 1,
            image_drop_hover: false,
            workspace_files: Vec::new(),
            project_threads: Vec::new(),
            wrapped: false,
            last_box_width: 580.0,
            last_new_thread_frame_width: 0.0,
        }
    }
}

impl ComposerState {
    pub fn push_log(&mut self, entry: impl Into<String>) {
        self.event_log.push(entry.into());
        if self.event_log.len() > 8 {
            let overflow = self.event_log.len() - 8;
            self.event_log.drain(0..overflow);
        }
    }

    pub fn is_composing(&self) -> bool {
        self.edit.preedit().is_some()
    }

    /// Validates and appends a pending image draft into the composer preview strip.
    pub fn push_image_bytes(
        &mut self,
        file_name: String,
        bytes: Arc<[u8]>,
    ) -> Result<ComposerImageDraft, &'static str> {
        if self.pending_images.len() >= MAX_MESSAGE_ATTACHMENTS {
            return Err("单条消息最多附加 6 张图片");
        }
        let (mime_type, width, height) = validate_and_sniff_image(&bytes)?;
        let local_id = self.next_image_id;
        self.next_image_id = self.next_image_id.saturating_add(1);
        let fallback_ext = match mime_type {
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            _ => "png",
        };
        let clean_name = file_name.trim();
        let final_name = if clean_name.is_empty() {
            format!("image-{local_id}.{fallback_ext}")
        } else {
            clean_name.to_owned()
        };
        let draft = ComposerImageDraft {
            local_id,
            file_name: final_name,
            mime_type: mime_type.to_owned(),
            size_bytes: bytes.len() as u64,
            bytes,
            width,
            height,
        };
        self.pending_images.push(draft.clone());
        self.wrapped = true;
        Ok(draft)
    }

    pub fn remove_pending_image(&mut self, local_id: u64) -> bool {
        let before = self.pending_images.len();
        self.pending_images.retain(|img| img.local_id != local_id);
        let removed = self.pending_images.len() < before;
        if removed {
            self.sync_wrap_state();
        }
        removed
    }

    /// Returns whether the composer has non-empty user text, inline `@` pills, or staged images.
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.edit.text.trim().is_empty()
            || self.edit.pills().next().is_some()
            || !self.pending_images.is_empty()
    }

    /// Returns whether the composer card should render in two-row expanded layout (full-width
    /// editor above the bottom action bar) matching `pigcode-electron/packages/ui-composer/src/composer-layout.ts`.
    /// Stays expanded once wrapped or holding images until emptied, and automatically expands when
    /// the center column is too narrow for an uncrowded inline single-line layout.
    #[must_use]
    pub fn is_expanded(&self, tall: bool) -> bool {
        tall || self.wrapped
            || !self.pending_images.is_empty()
            || self.edit.pills().next().is_some()
            || self.edit.text.contains('\n')
            || (self.last_box_width > 0.0 && self.last_box_width < 660.0)
    }

    /// Updates sticky `wrapped` state from current editor text/pills/images (returns `true` if changed).
    pub fn sync_wrap_state(&mut self) -> bool {
        let prev = self.wrapped;
        let is_empty = self.edit.text.is_empty()
            && self.edit.pills().next().is_none()
            && self.pending_images.is_empty();
        if is_empty {
            self.wrapped = false;
        } else if !self.pending_images.is_empty()
            || self.edit.text.contains('\n')
            || self.edit.pills().next().is_some()
        {
            self.wrapped = true;
        } else {
            // Estimate inline text width against the compact editor slot (~box_width - 280px controls).
            let compact_budget = (self.last_box_width - 280.0).max(120.0);
            let est_w: f32 = self
                .edit
                .text
                .chars()
                .map(|c| if c.is_ascii() { 8.0 } else { 15.0 })
                .sum();
            if est_w > compact_budget {
                self.wrapped = true;
            }
        }
        self.wrapped != prev
    }

    /// Observes measured editor height from Rune `on_layout` (`height > line * 1.5` matches Electron's
    /// `dom.scrollHeight - padding > line * 1.5`).
    pub fn observe_editor_height(&mut self, height: f32, line_height: f32) {
        let is_empty = self.edit.text.is_empty()
            && self.edit.pills().next().is_none()
            && self.pending_images.is_empty();
        if is_empty {
            self.wrapped = false;
        } else if !self.pending_images.is_empty()
            || (line_height > 0.0 && height > line_height * 1.5)
        {
            self.wrapped = true;
        }
    }

    pub fn active_trigger(&self) -> Option<ActiveTrigger> {
        let caret = self.edit.focus.min(self.edit.text.len());
        if !self.edit.text.is_char_boundary(caret) {
            return None;
        }
        let prefix = &self.edit.text[..caret];
        let trigger_pos = prefix.rfind(['@', '/'])?;
        let trigger_ch = prefix[trigger_pos..].chars().next()?;

        // Require trigger to appear at start of text or after whitespace / CJK punctuation.
        if trigger_pos > 0 {
            let prev = prefix[..trigger_pos].chars().next_back()?;
            if !prev.is_whitespace() && !matches!(prev, '，' | '。' | '：' | '（' | '(') {
                return None;
            }
        }

        // Do not reopen a trigger the user explicitly dismissed with Escape at the same position.
        if self.popup_dismissed_at == Some(trigger_pos) {
            return None;
        }

        // Do not trigger inside an existing pill.
        if self
            .edit
            .pills()
            .any(|(r, _)| r.start <= trigger_pos && trigger_pos < r.end)
        {
            return None;
        }

        let query = &prefix[trigger_pos + trigger_ch.len_utf8()..];
        if query.chars().any(char::is_whitespace) {
            return None;
        }

        let kind = match trigger_ch {
            '@' => TriggerKind::Mention,
            '/' => TriggerKind::Command,
            _ => return None,
        };

        Some(ActiveTrigger {
            kind,
            range: trigger_pos..caret,
            query: query.to_owned(),
        })
    }

    pub fn filtered_candidates(&self) -> Vec<CandidateItem> {
        let Some(trigger) = self.active_trigger() else {
            return Vec::new();
        };
        let q = trigger.query.to_lowercase();
        match trigger.kind {
            TriggerKind::Mention => {
                let mut out: Vec<CandidateItem> = if !self.workspace_files.is_empty() {
                    self.workspace_files
                        .iter()
                        .filter(|p| q.is_empty() || p.to_lowercase().contains(&q))
                        .take(24)
                        .map(|path| CandidateItem {
                            id: format!("file:{path}"),
                            label: format!("@{path}"),
                            insert_text: format!("@{path}"),
                            description: "工作区文件".into(),
                            badge: Some("文件".into()),
                            kind: TriggerKind::Mention,
                        })
                        .collect()
                } else {
                    FILE_CANDIDATES
                        .iter()
                        .filter(|item| {
                            q.is_empty()
                                || item.label.to_lowercase().contains(&q)
                                || item.description.to_lowercase().contains(&q)
                        })
                        .map(StaticCandidate::to_item)
                        .collect()
                };
                for th in self
                    .project_threads
                    .iter()
                    .filter(|th| {
                        q.is_empty()
                            || th.title.to_lowercase().contains(&q)
                            || th.id.to_lowercase().contains(&q)
                    })
                    .take(8)
                {
                    out.push(CandidateItem {
                        id: format!("thread:{}", th.id),
                        label: format!("@{}", th.title),
                        insert_text: format!("@{}", th.title),
                        description: "引用会话".into(),
                        badge: Some("会话".into()),
                        kind: TriggerKind::Mention,
                    });
                }
                out
            }
            TriggerKind::Command => COMMAND_CANDIDATES
                .iter()
                .filter(|item| {
                    q.is_empty()
                        || item.label.to_lowercase().contains(&q)
                        || item.description.to_lowercase().contains(&q)
                })
                .map(StaticCandidate::to_item)
                .collect(),
        }
    }

    pub fn sync_after_change(&mut self) {
        self.sync_wrap_state();
        if self.active_trigger().is_none() {
            self.popup_active = 0;
            if self.popup_dismissed_at.is_some() {
                let caret = self.edit.focus.min(self.edit.text.len());
                if self.popup_dismissed_at.is_some_and(|p| caret <= p) {
                    self.popup_dismissed_at = None;
                }
            }
            return;
        }
        let len = self.filtered_candidates().len();
        if len == 0 {
            self.popup_active = 0;
        } else if self.popup_active >= len {
            self.popup_active = len - 1;
        }
    }

    pub fn apply_candidate(&mut self, id: &str) -> bool {
        self.apply_candidate_detail(id).is_some()
    }

    pub fn apply_candidate_detail(&mut self, id: &str) -> Option<CandidateItem> {
        let trigger = self.active_trigger()?;
        let candidates = self.filtered_candidates();
        let item = candidates.into_iter().find(|c| c.id == id)?;

        let dismiss_at = match item.kind {
            TriggerKind::Mention => {
                self.edit
                    .replace_with_pill(trigger.range, &item.id, &item.insert_text);
                self.edit.insert(" ");
                self.push_log(format!("插入文件引用 Pill：{}", item.insert_text));
                None
            }
            TriggerKind::Command => {
                self.edit
                    .set_selection(trigger.range.start, trigger.range.end);
                self.edit.insert(&item.insert_text);
                self.push_log(format!("选择命令：{}", item.label));
                // Zero-arg slash commands (no trailing space) would otherwise keep `active_trigger()`
                // active at `trigger.range.start`, trapping subsequent Enter presses in the popup.
                (!item.insert_text.ends_with(' ')).then_some(trigger.range.start)
            }
        };
        self.popup_active = 0;
        self.popup_dismissed_at = dismiss_at;
        self.sync_wrap_state();
        Some(item)
    }

    pub fn submit(&mut self) -> bool {
        if self.is_composing() {
            self.blocked_during_preedit += 1;
            self.push_log("拦截提交：IME 预编辑态未上屏");
            return false;
        }
        let trimmed = self.edit.text.trim();
        if trimmed.is_empty() && self.pending_images.is_empty() {
            return false;
        }
        let pills = self
            .edit
            .pills()
            .map(|(_, id)| id.to_owned())
            .collect::<Vec<_>>();
        let body = trimmed.to_owned();
        if body == "/clear" && self.pending_images.is_empty() {
            self.messages.clear();
            self.edit.clear();
            self.push_log("执行 /clear");
            return true;
        }
        let attachments = std::mem::take(&mut self.pending_images);
        let id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.saturating_add(1);
        self.messages.push(SentMessage {
            id,
            text: body.clone(),
            pills: pills.clone(),
            attachments: attachments.clone(),
        });
        self.submit_count += 1;
        self.edit.clear();
        self.wrapped = false;
        self.popup_active = 0;
        self.popup_dismissed_at = None;
        self.push_log(format!(
            "已发送第 {} 条消息（{} 字符，{} 个引用，{} 张图片）",
            self.submit_count,
            body.chars().count(),
            pills.len(),
            attachments.len()
        ));
        true
    }

    /// Handle keys inside the Composer `TextArea` before default editing runs.
    /// Returns `true` when the key was consumed.
    pub fn handle_key(&mut self, ev: &KeyEvent) -> bool {
        // Hard guard: never steal navigation/enter/escape while an IME composition (Preedit) is open.
        if self.is_composing() {
            if matches!(
                ev.key,
                Key::Enter | Key::Escape | Key::Up | Key::Down | Key::Tab
            ) {
                self.blocked_during_preedit += 1;
                self.push_log(format!("Preedit 保护：保留 {:?} 给输入法", ev.key));
                return true;
            }
            return false;
        }

        let trigger = self.active_trigger();
        let candidates = self.filtered_candidates();
        let popup_open = trigger.is_some() && !candidates.is_empty();

        if popup_open {
            match ev.key {
                Key::Down => {
                    self.popup_active = (self.popup_active + 1) % candidates.len();
                    return true;
                }
                Key::Up => {
                    self.popup_active = if self.popup_active == 0 {
                        candidates.len() - 1
                    } else {
                        self.popup_active - 1
                    };
                    return true;
                }
                Key::Enter | Key::Tab if !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl => {
                    let chosen = candidates[self.popup_active.min(candidates.len() - 1)]
                        .id
                        .clone();
                    self.apply_candidate(&chosen);
                    return true;
                }
                Key::Escape => {
                    if let Some(t) = trigger {
                        self.popup_dismissed_at = Some(t.range.start);
                        self.push_log("按 Esc 关闭补全弹窗");
                    }
                    return true;
                }
                _ => {}
            }
        }

        match ev.key {
            Key::Enter => {
                if ev.mods.shift {
                    // Shift+Enter inserts a newline instead of submitting.
                    self.edit.insert("\n");
                    self.wrapped = true;
                    self.push_log("⇧↵ 插入换行");
                    true
                } else if ev.mods.cmd || ev.mods.ctrl || (!ev.mods.alt && !ev.mods.shift) {
                    self.submit();
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}
