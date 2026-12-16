//! Gate 1 PoC: Chinese IME + rich Composer (`TextEdit` pills + `@`/`/` `PopupList` + Preedit guards).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use pigcode_protocol::{
    DESKTOP_MAX_IMAGE_BYTES, MAX_MESSAGE_ATTACHMENTS, McpServerEntry, McpServerScope,
    McpServerSource, McpTransport, SkillRef, SkillSource, SkillSummary,
};
use rune::{Key, KeyEvent, TextEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    Mention,
    Command,
    Skill,
    Mcp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveTrigger {
    pub kind: TriggerKind,
    /// Byte range from the trigger char (`@`, `/`, `$`, `¥`, or `￥`) to the current caret.
    pub range: Range<usize>,
    pub query: String,
}

#[derive(Debug, Clone)]
pub struct CandidateItem {
    pub id: String,
    pub label: String,
    /// Optional muted type prefix rendered directly before `display_body` (unused in ZCode MentionPanel; always `None`).
    #[allow(dead_code)]
    pub prefix: Option<String>,
    /// Primary label body rendered in `text_primary` / medium weight (e.g. `computer-use`, `$computer-use`, `/plan`).
    pub display_body: String,
    pub insert_text: String,
    pub description: String,
    #[allow(dead_code)]
    pub badge: Option<String>,
    pub kind: TriggerKind,
    /// Stable section identifier (`"commands"` / `"skills"` / `"mcps"` / `"files"` / `"sessions"`).
    pub section_id: &'static str,
    /// Localized Chinese section header (`"命令"` / `"技能"` / `"MCP"` / `"文件"` / `"会话"`).
    pub section_title: &'static str,
    /// Optional subtle weak status tag (e.g. `Some("未启用")` when a skill's built-in MCP or an MCP entry is disabled).
    pub disabled_hint: Option<String>,
}

/// Removable MCP server reference staged inline or in the fallback composer strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpChipRef {
    pub id: String,
    pub name: String,
    pub display_label: String,
}

/// Type alias matching the ZCode alignment design doc naming.
#[allow(dead_code)]
pub type McpCapabilityRef = McpChipRef;

/// Subagent preset or target Agent candidate selectable via `@` MentionPanel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentMentionCandidate {
    /// Stable candidate key (e.g. `"profile:reviewer"` or `"agent:claude"`).
    pub id: String,
    /// Display & trigger name (e.g. `"Reviewer"`, `"Explore"`, `"Claude Code"`, `"Codex"`).
    pub name: String,
    /// Concise Chinese description shown in the MentionPanel row.
    pub description: String,
    /// When backed by a `SubagentProfile`, its preset name (`profile` arg to `delegate_task`).
    pub profile_name: Option<String>,
    /// Target Agent family ID (`claude`, `codex`, `opencode`, `antigravity`, ...).
    pub target_agent_id: Option<String>,
    /// Target Agent instance ID.
    pub target_instance_id: Option<String>,
    /// Optional target model ID override.
    pub target_model_id: Option<String>,
    /// Isolation mode (`"shared"` or `"worktree"`).
    pub isolation: Option<String>,
    /// Whether read-only (`plan_mode = true`) is enforced.
    pub read_only: bool,
}

/// Lossless snapshot of a composer draft (including inline Rune pills and metadata)
/// used to restore the editor cleanly if a confirmation bar is cancelled.
#[derive(Debug, Clone)]
pub struct ComposerDraftSnapshot {
    pub edit: TextEdit,
    pub pending_images: Vec<ComposerImageDraft>,
    pub pending_skills: Vec<SkillRef>,
    pub pending_mcps: Vec<McpChipRef>,
    pub pending_kb_mentions: Vec<KbMentionRef>,
    pub inline_skill_meta: HashMap<String, SkillRef>,
    pub inline_mcp_meta: HashMap<String, McpChipRef>,
    pub inline_subagent_meta: HashMap<String, SubagentMentionCandidate>,
    pub wrapped: bool,
}

/// Preview / serialized payload extracted from `ComposerState` for submission or pre-send validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerSubmissionPayload {
    pub raw_body: String,
    pub body: String,
    pub mention_pills: Vec<String>,
    pub skill_refs: Vec<SkillRef>,
    pub mcp_refs: Vec<McpChipRef>,
    pub subagent_refs: Vec<SubagentMentionCandidate>,
}

/// Kind of Knowledge Base `@` mention chip staged inside the Homepage Composer (Slice 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KbMentionKind {
    Kb,
    Note,
    Folder,
    Tag,
    Type,
}

impl KbMentionKind {
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Kb => "@kb:",
            Self::Note => "@note:",
            Self::Folder => "@folder:",
            Self::Tag => "@tag:",
            Self::Type => "@type:",
        }
    }

    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Kb => "知识库",
            Self::Note => "笔记",
            Self::Folder => "目录",
            Self::Tag => "标签",
            Self::Type => "类型",
        }
    }
}

/// Removable Knowledge Base `@` reference chip (`@kb:`, `@note:`, `@folder:`, `@tag:`, `@type:`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KbMentionRef {
    pub anchor: Option<String>,
    pub host_id: String,
    pub note_key: Option<String>,
    pub content_sha256: Option<String>,
    /// Unique stable ID (e.g. `kb:<kb_id>`, `note:<kb_id>:<rel_path>`, `folder:<kb_id>:<dir>`, ...).
    pub id: String,
    pub kind: KbMentionKind,
    pub kb_id: String,
    pub kb_name: String,
    /// Target identifier (KB name, note `rel_path`, folder prefix, `#tag`, or type slug).
    pub target: String,
    /// Concise human display label rendered after the muted prefix.
    pub display_label: String,
    /// Secondary subtitle displayed inside the `@` completion popup.
    pub description: String,
}

impl KbMentionRef {
    pub(crate) fn wire(&self) -> pigcode_protocol::KbTurnRef {
        use pigcode_protocol::KbReferenceKind as K;
        pigcode_protocol::KbTurnRef {
            host_id: pigcode_protocol::HostId(self.host_id.clone()),
            kb_id: pigcode_protocol::KbId(self.kb_id.clone()),
            kind: match self.kind {
                KbMentionKind::Kb => K::Kb,
                KbMentionKind::Note => K::Note,
                KbMentionKind::Folder => K::Folder,
                KbMentionKind::Tag => K::Tag,
                KbMentionKind::Type => K::Type,
            },
            value: self.target.clone(),
            note_key: self.note_key.clone(),
            content_sha256: self.content_sha256.clone(),
            anchor: self.anchor.clone(),
        }
    }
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
        let (section_id, section_title) = match self.kind {
            TriggerKind::Mention => ("files", "文件"),
            TriggerKind::Command => ("commands", "命令"),
            TriggerKind::Skill => ("skills", "技能"),
            TriggerKind::Mcp => ("mcps", "MCP"),
        };
        CandidateItem {
            id: self.id.to_owned(),
            label: self.label.to_owned(),
            prefix: None,
            display_body: self.label.to_owned(),
            insert_text: self.insert_text.to_owned(),
            description: self.description.to_owned(),
            badge: self.badge.map(str::to_owned),
            kind: self.kind,
            section_id,
            section_title,
            disabled_hint: None,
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
        description: "切换计划模式，或在后方输入内容以计划模式执行",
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
        id: "cmd:compact",
        label: "/compact",
        insert_text: "/compact ",
        description: "调用 Agent 原生压缩整理上下文（Claude 支持附带保留重点）",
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
        id: "cmd:computer",
        label: "/computer",
        insert_text: "/computer ",
        description: "打开桌面控制设置，或在后方输入指令调用 computer-use 控制桌面应用",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:browser",
        label: "/browser",
        insert_text: "/browser ",
        description: "打开「内置浏览器」页签，或在后方输入网址/指令调用 CEF Browser Use",
        badge: Some("命令"),
        kind: TriggerKind::Command,
    },
    StaticCandidate {
        id: "cmd:chrome",
        label: "/chrome",
        insert_text: "/chrome ",
        description: "查看本机 Chrome 144+ 远程调试状态，或附着控制已打开的本机 Chrome 标签页",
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
        let w =
            1 + (u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16));
        let h =
            1 + (u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16));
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
    pub kb_mentions: Vec<KbMentionRef>,
    pub id: u64,
    pub text: String,
    pub pills: Vec<String>,
    pub attachments: Vec<ComposerImageDraft>,
    pub skill_refs: Vec<SkillRef>,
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
    /// Pending Skills explicitly attached via legacy/programmatic fallback (sent in `skill_refs`).
    pub pending_skills: Vec<SkillRef>,
    /// Metadata for inline `skill:<id>` pills embedded directly inside `self.edit`.
    pub inline_skill_meta: HashMap<String, SkillRef>,
    /// Available enabled Skills hydrated for the active host/project.
    pub available_skills: Vec<SkillSummary>,
    /// Pending MCP servers explicitly staged via legacy/programmatic fallback.
    pub pending_mcps: Vec<McpChipRef>,
    /// Metadata for inline `mcp:<id>` pills embedded directly inside `self.edit`.
    pub inline_mcp_meta: HashMap<String, McpChipRef>,
    /// Available MCP servers hydrated for the active host/project.
    pub available_mcps: Vec<McpServerEntry>,
    /// Metadata for inline `subagent:<id>` pills embedded directly inside `self.edit`.
    pub inline_subagent_meta: HashMap<String, SubagentMentionCandidate>,
    /// Available `@Subagent` candidates (enabled presets + available target Agents).
    pub available_subagents: Vec<SubagentMentionCandidate>,
    /// Pending Knowledge Base `@` mention chips (`@kb:` / `@note:` / `@folder:` / `@tag:` / `@type:`).
    pub pending_kb_mentions: Vec<KbMentionRef>,
    /// Available Knowledge Base `@` mention candidates hydrated for visible same-host KBs.
    pub available_kb_mentions: Vec<KbMentionRef>,
    /// Authoritative matches only for this exact active trigger.
    pub queried_kb_mentions: Option<(String, Vec<KbMentionRef>)>,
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
    /// Whether `last_box_width` reflects an actual laid-out `composer_box` rect (rather than the initial default).
    pub box_width_measured: bool,
    /// Measured width of `new-thread-composer-frame` in logical pixels so `@`/`/`/`$` popups align 1:1.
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
                kb_mentions: Vec::new(),
                id: 0,
                text: "欢迎体验 Pigcode Rust + Rune 门禁 PoC。请在此用中文拼音输入法测试预编辑、选词、回删、@ 引用、/ 命令及 ⇧↵ 换行。".into(),
                pills: Vec::new(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            }],
            next_msg_id: 1,
            event_log: vec!["Composer 初始化完成（rich + pill + IME 保护就绪）".into()],
            submit_count: 0,
            blocked_during_preedit: 0,
            pending_images: Vec::new(),
            next_image_id: 1,
            pending_skills: Vec::new(),
            inline_skill_meta: HashMap::new(),
            available_skills: Vec::new(),
            pending_mcps: Vec::new(),
            inline_mcp_meta: HashMap::new(),
            available_mcps: Vec::new(),
            inline_subagent_meta: HashMap::new(),
            available_subagents: default_subagent_mention_candidates(),
            pending_kb_mentions: Vec::new(),
            available_kb_mentions: Vec::new(),
            queried_kb_mentions: None,
            image_drop_hover: false,
            workspace_files: Vec::new(),
            project_threads: Vec::new(),
            wrapped: false,
            last_box_width: 580.0,
            box_width_measured: false,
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

    /// Appends a Skill chip to the pending skill list (deduplicating by Skill ID).
    pub fn push_pending_skill(&mut self, skill: SkillRef) -> bool {
        if self.pending_skills.iter().any(|s| s.id == skill.id) {
            return false;
        }
        self.pending_skills.push(skill);
        self.wrapped = true;
        true
    }

    pub fn remove_pending_skill(&mut self, skill_id: &str) -> bool {
        let before = self.pending_skills.len();
        self.pending_skills.retain(|s| s.id != skill_id);
        let removed = self.pending_skills.len() < before;
        if removed {
            self.sync_wrap_state();
        }
        removed
    }

    pub fn pop_last_pending_skill(&mut self) -> Option<SkillRef> {
        let popped = self.pending_skills.pop();
        if popped.is_some() {
            self.sync_wrap_state();
        }
        popped
    }

    /// Appends an MCP chip to the pending MCP list (deduplicating by ID or case-insensitive name).
    #[allow(dead_code)]
    pub fn push_pending_mcp(&mut self, mcp: McpChipRef) -> bool {
        if self
            .pending_mcps
            .iter()
            .any(|m| m.id == mcp.id || m.name.eq_ignore_ascii_case(&mcp.name))
        {
            return false;
        }
        self.pending_mcps.push(mcp);
        self.wrapped = true;
        true
    }

    pub fn remove_pending_mcp(&mut self, mcp_id: &str) -> bool {
        let before = self.pending_mcps.len();
        self.pending_mcps.retain(|m| m.id != mcp_id);
        let removed = self.pending_mcps.len() < before;
        if removed {
            self.sync_wrap_state();
        }
        removed
    }

    pub fn pop_last_pending_mcp(&mut self) -> Option<McpChipRef> {
        let popped = self.pending_mcps.pop();
        if popped.is_some() {
            self.sync_wrap_state();
        }
        popped
    }

    /// Appends a Knowledge Base `@` mention chip (deduplicating by stable ID).
    pub fn push_pending_kb_mention(&mut self, mention: KbMentionRef) -> bool {
        if self.pending_kb_mentions.iter().any(|m| m.id == mention.id) {
            return false;
        }
        self.pending_kb_mentions.push(mention);
        self.wrapped = true;
        true
    }

    pub fn remove_pending_kb_mention(&mut self, mention_id: &str) -> bool {
        let before = self.pending_kb_mentions.len();
        self.pending_kb_mentions.retain(|m| m.id != mention_id);
        let removed = self.pending_kb_mentions.len() < before;
        if removed {
            self.sync_wrap_state();
        }
        removed
    }

    pub fn pop_last_pending_kb_mention(&mut self) -> Option<KbMentionRef> {
        let popped = self.pending_kb_mentions.pop();
        if popped.is_some() {
            self.sync_wrap_state();
        }
        popped
    }

    /// Resolves the T3 hierarchical display body (`<pack>:<name>` or `<name>`) for a staged Skill chip.
    #[must_use]
    pub fn skill_chip_display_body(&self, skill_ref: &SkillRef) -> String {
        self.available_skills
            .iter()
            .find(|s| s.id == skill_ref.id || s.name.eq_ignore_ascii_case(&skill_ref.name))
            .map(format_skill_display_body)
            .unwrap_or_else(|| skill_ref.name.clone())
    }

    /// Captures a lossless snapshot of the current draft (text, Rune pills, metadata, images, chips).
    #[must_use]
    pub fn snapshot_draft(&self) -> ComposerDraftSnapshot {
        ComposerDraftSnapshot {
            edit: self.edit.clone(),
            pending_images: self.pending_images.clone(),
            pending_skills: self.pending_skills.clone(),
            pending_mcps: self.pending_mcps.clone(),
            pending_kb_mentions: self.pending_kb_mentions.clone(),
            inline_skill_meta: self.inline_skill_meta.clone(),
            inline_mcp_meta: self.inline_mcp_meta.clone(),
            inline_subagent_meta: self.inline_subagent_meta.clone(),
            wrapped: self.wrapped,
        }
    }

    /// Restores a previously captured [`ComposerDraftSnapshot`] cleanly into the editor.
    pub fn restore_draft(&mut self, snapshot: ComposerDraftSnapshot) {
        self.edit = snapshot.edit.rich();
        self.pending_images = snapshot.pending_images;
        self.pending_skills = snapshot.pending_skills;
        self.pending_mcps = snapshot.pending_mcps;
        self.pending_kb_mentions = snapshot.pending_kb_mentions;
        self.inline_skill_meta = snapshot.inline_skill_meta;
        self.inline_mcp_meta = snapshot.inline_mcp_meta;
        self.inline_subagent_meta = snapshot.inline_subagent_meta;
        self.wrapped = snapshot.wrapped;
        self.popup_active = 0;
        self.popup_dismissed_at = None;
        self.sync_after_change();
    }

    /// Clears all draft content (text, inline pills, metadata, images, and fallback chips).
    pub fn clear_draft(&mut self) {
        self.edit.clear();
        self.pending_images.clear();
        self.pending_skills.clear();
        self.pending_mcps.clear();
        self.pending_kb_mentions.clear();
        self.inline_skill_meta.clear();
        self.inline_mcp_meta.clear();
        self.inline_subagent_meta.clear();
        self.wrapped = false;
        self.popup_active = 0;
        self.popup_dismissed_at = None;
    }

    pub fn restore_turn(&mut self, text: &str, skills: &[SkillRef], references: Vec<KbMentionRef>) {
        let header = format_kb_mentions_instruction_prefix(&references);
        let text = text
            .strip_prefix(&header)
            .or_else(|| (text == header.trim_end()).then_some(""))
            .unwrap_or(text);
        self.restore_message_with_inline_skills(text, skills);
        self.pending_kb_mentions = references;
    }

    /// Restores a previously sent message body and its `skill_refs` back into the composer,
    /// converting any `$<name>` tokens back into inline Rune `skill:<id>` pills while keeping
    /// unmatched legacy `skill_refs` in `pending_skills`.
    pub fn restore_message_with_inline_skills(&mut self, body: &str, skill_refs: &[SkillRef]) {
        self.edit.clear();
        self.pending_skills.clear();
        self.inline_skill_meta.clear();
        self.pending_mcps.clear();
        self.pending_kb_mentions.clear();
        self.inline_mcp_meta.clear();
        self.inline_subagent_meta.clear();
        self.popup_active = 0;
        self.popup_dismissed_at = None;

        let (matches, matched_flags) = find_inline_skill_token_matches(body, skill_refs);
        if matches.is_empty() {
            self.edit.replace_text(body);
            self.edit.set_caret(self.edit.text.len());
            self.pending_skills = skill_refs.to_vec();
        } else {
            let mut cursor = 0usize;
            for m in matches {
                if m.full_range.start > cursor {
                    self.edit.insert(&body[cursor..m.full_range.start]);
                }
                let skill = &skill_refs[m.skill_index];
                let pill_id = format!("skill:{}", skill.id);
                let label = &body[m.name_range.clone()];
                self.inline_skill_meta
                    .insert(pill_id.clone(), skill.clone());
                self.edit.insert_pill(&pill_id, label);
                cursor = m.full_range.end;
            }
            if cursor < body.len() {
                self.edit.insert(&body[cursor..]);
            }
            self.edit.set_caret(self.edit.text.len());
            for (idx, skill) in skill_refs.iter().enumerate() {
                if !matched_flags[idx] {
                    self.pending_skills.push(skill.clone());
                }
            }
        }
        self.sync_after_change();
    }

    /// Serializes the current composer content without mutating state:
    /// - Expands inline `skill:*` pills to `$<name>` in `raw_body` and deduplicates into `skill_refs`
    ///   (merged with any fallback `pending_skills`).
    /// - Collects inline `mcp:*` pills into `mcp_refs` (merged with `pending_mcps`) and prepends
    ///   the structured `[MCP: ...]` instruction prefix in `body`.
    /// - Keeps `@file` / `@thread` mention pills verbatim in text and lists their IDs in `mention_pills`.
    /// - Returns `None` only when trimmed text, attachments, `skill_refs`, and `mcp_refs` are all empty.
    #[must_use]
    pub fn build_submission_payload(&self) -> Option<ComposerSubmissionPayload> {
        let mut serialized = String::with_capacity(self.edit.text.len() + 16);
        let mut mention_pills = Vec::new();
        let mut skill_refs: Vec<SkillRef> = Vec::new();
        let mut seen_skill_ids: HashSet<String> = HashSet::new();
        let mut mcp_refs: Vec<McpChipRef> = Vec::new();
        let mut seen_mcp_ids: HashSet<String> = HashSet::new();
        let mut subagent_refs: Vec<SubagentMentionCandidate> = Vec::new();
        let mut seen_subagent_ids: HashSet<String> = HashSet::new();
        let mut cursor = 0usize;

        for (range, id) in self.edit.pills() {
            if range.start > cursor && range.start <= self.edit.text.len() {
                serialized.push_str(&self.edit.text[cursor..range.start]);
            }
            let pill_label = &self.edit.text[range.clone()];
            if let Some(raw_id) = id.strip_prefix("skill:") {
                let skill_ref =
                    self.inline_skill_meta
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| SkillRef {
                            id: raw_id.to_owned(),
                            name: pill_label.to_owned(),
                        });
                if serialized
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$'))
                {
                    serialized.push(' ');
                }
                serialized.push('$');
                serialized.push_str(&skill_ref.name);
                if self.edit.text[range.end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                {
                    serialized.push(' ');
                }
                if seen_skill_ids.insert(skill_ref.id.clone()) {
                    skill_refs.push(skill_ref);
                }
            } else if let Some(raw_id) = id.strip_prefix("mcp:") {
                let mcp_ref = self
                    .inline_mcp_meta
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| McpChipRef {
                        id: raw_id.to_owned(),
                        name: pill_label.to_owned(),
                        display_label: pill_label.to_owned(),
                    });
                serialized.push_str(pill_label);
                if seen_mcp_ids.insert(mcp_ref.id.clone())
                    && !mcp_refs
                        .iter()
                        .any(|m| m.name.eq_ignore_ascii_case(&mcp_ref.name))
                {
                    mcp_refs.push(mcp_ref);
                }
            } else if let Some(raw_id) = id.strip_prefix("subagent:") {
                let sub_ref = self
                    .inline_subagent_meta
                    .get(id)
                    .cloned()
                    .or_else(|| {
                        self.available_subagents
                            .iter()
                            .find(|c| c.id == raw_id)
                            .cloned()
                    })
                    .unwrap_or_else(|| SubagentMentionCandidate {
                        id: raw_id.to_owned(),
                        name: pill_label.trim_start_matches('@').to_owned(),
                        description: String::new(),
                        profile_name: Some(pill_label.trim_start_matches('@').to_owned()),
                        target_agent_id: None,
                        target_instance_id: None,
                        target_model_id: None,
                        isolation: None,
                        read_only: false,
                    });
                serialized.push_str(pill_label);
                mention_pills.push(id.to_owned());
                if seen_subagent_ids.insert(sub_ref.id.clone()) {
                    subagent_refs.push(sub_ref);
                }
            } else {
                serialized.push_str(pill_label);
                mention_pills.push(id.to_owned());
            }
            cursor = range.end;
        }
        if cursor < self.edit.text.len() {
            serialized.push_str(&self.edit.text[cursor..]);
        }

        for skill in &self.pending_skills {
            if seen_skill_ids.insert(skill.id.clone()) {
                skill_refs.push(skill.clone());
            }
        }
        for mcp in &self.pending_mcps {
            if seen_mcp_ids.insert(mcp.id.clone())
                && !mcp_refs
                    .iter()
                    .any(|m| m.name.eq_ignore_ascii_case(&mcp.name))
            {
                mcp_refs.push(mcp.clone());
            }
        }

        let raw_body = serialized.trim().to_owned();
        if raw_body.is_empty()
            && self.pending_images.is_empty()
            && skill_refs.is_empty()
            && mcp_refs.is_empty()
            && self.pending_kb_mentions.is_empty()
        {
            return None;
        }

        let mut prefix = format_kb_mentions_instruction_prefix(&self.pending_kb_mentions);
        prefix.push_str(&format_mcp_instruction_prefix(&mcp_refs));
        let subagent_suffix = format_subagent_instruction_suffix(&subagent_refs);
        let mut body = if prefix.is_empty() {
            raw_body.clone()
        } else if raw_body.is_empty() {
            prefix.trim_end().to_owned()
        } else {
            format!("{prefix}{raw_body}")
        };
        if !subagent_suffix.is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(&subagent_suffix);
        }

        Some(ComposerSubmissionPayload {
            raw_body,
            body,
            mention_pills,
            skill_refs,
            mcp_refs,
            subagent_refs,
        })
    }

    /// Returns whether the composer has non-empty user text, inline pills, staged images, Skills, or MCPs.
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.edit.text.trim().is_empty()
            || self.edit.pills().next().is_some()
            || !self.pending_images.is_empty()
            || !self.pending_skills.is_empty()
            || !self.pending_mcps.is_empty()
            || !self.pending_kb_mentions.is_empty()
    }

    /// Returns whether the composer card should render in two-row expanded layout (full-width
    /// editor above the bottom action bar) matching `pigcode-electron/packages/ui-composer/src/composer-layout.ts`.
    /// Stays expanded once wrapped or holding images/skills/mcps until emptied, and automatically expands when
    /// the center column is too narrow for an uncrowded inline single-line layout.
    #[must_use]
    pub fn is_expanded(&self, tall: bool) -> bool {
        tall || self.wrapped
            || !self.pending_images.is_empty()
            || !self.pending_skills.is_empty()
            || !self.pending_mcps.is_empty()
            || !self.pending_kb_mentions.is_empty()
            || self.edit.pills().next().is_some()
            || self.edit.text.contains('\n')
            || (self.last_box_width > 0.0 && self.last_box_width < 660.0)
    }

    /// Updates sticky `wrapped` state from current editor text/pills/images/skills/mcps (returns `true` if changed).
    pub fn sync_wrap_state(&mut self) -> bool {
        let prev = self.wrapped;
        let is_empty = self.edit.text.is_empty()
            && self.edit.pills().next().is_none()
            && self.pending_images.is_empty()
            && self.pending_skills.is_empty()
            && self.pending_mcps.is_empty()
            && self.pending_kb_mentions.is_empty();
        if is_empty {
            self.wrapped = false;
        } else if !self.pending_images.is_empty()
            || !self.pending_skills.is_empty()
            || !self.pending_mcps.is_empty()
            || !self.pending_kb_mentions.is_empty()
            || self.edit.text.contains('\n')
            || self.edit.pills().next().is_some()
        {
            self.wrapped = true;
        } else {
            // Estimate inline text width against the compact editor slot (~box_width - 280px controls).
            let box_w = if self.last_box_width > 0.0 {
                self.last_box_width
            } else {
                724.0
            };
            let compact_budget = (box_w - 280.0).max(120.0);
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
            && self.pending_images.is_empty()
            && self.pending_skills.is_empty()
            && self.pending_mcps.is_empty()
            && self.pending_kb_mentions.is_empty();
        if is_empty {
            self.wrapped = false;
        } else if !self.pending_images.is_empty()
            || !self.pending_skills.is_empty()
            || !self.pending_mcps.is_empty()
            || !self.pending_kb_mentions.is_empty()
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
        // Locate the start of the active token after the nearest whitespace or CJK punctuation delimiter.
        let token_start = prefix
            .char_indices()
            .rev()
            .find(|(_, ch)| {
                ch.is_whitespace()
                    || matches!(
                        ch,
                        '，' | '。'
                            | '：'
                            | '（'
                            | '）'
                            | '('
                            | ')'
                            | '、'
                            | '；'
                            | ';'
                            | '【'
                            | '】'
                            | '['
                            | ']'
                    )
            })
            .map(|(idx, ch)| idx + ch.len_utf8())
            .unwrap_or(0);
        // A Chinese sentence can lead straight into a KB token. Only replace
        // the token itself when applying the suggestion, never the preceding text.
        let token_start = match prefix[token_start..].rsplit_once('@') {
            Some((before, query))
                if before.ends_with(|ch: char| !ch.is_ascii()) && has_kb_prefix(query) =>
            {
                token_start + before.len()
            }
            _ => token_start,
        };
        let quoted = quoted_note_start(prefix);
        let token_start = quoted.unwrap_or(token_start);
        let token = &prefix[token_start..];
        let trigger_ch = token.chars().next()?;
        let kind = match trigger_ch {
            '@' => TriggerKind::Mention,
            '/' => TriggerKind::Command,
            // macOS Chinese Pinyin Shift+4 emits halfwidth `¥` (`\u{00A5}`), fullwidth `￥` (`\u{FFE5}`),
            // or fullwidth `＄` (`\u{FF04}`); treat all uniformly as capability triggers while preserving guards.
            '$' | '\u{FF04}' | '\u{00A5}' | '\u{FFE5}' => TriggerKind::Skill,
            _ => return None,
        };

        // RFC 05 §3.3: `$` triggers ONLY at start of input or immediately after whitespace.
        if kind == TriggerKind::Skill && token_start > 0 {
            let prev = prefix[..token_start].chars().next_back()?;
            if !prev.is_whitespace() {
                return None;
            }
        }

        // Do not reopen a trigger the user explicitly dismissed with Escape at the same position.
        if self.popup_dismissed_at == Some(token_start) {
            return None;
        }

        // Do not trigger inside an existing pill.
        if self
            .edit
            .pills()
            .any(|(r, _)| r.start <= token_start && token_start < r.end)
        {
            return None;
        }

        let query = &token[trigger_ch.len_utf8()..];
        if quoted.is_none() && query.chars().any(char::is_whitespace) {
            return None;
        }

        // Anti-false-trigger guards for `$`: never trigger on digits (`$100`), shell punctuation
        // (`$(cmd)`, `${VAR}`, `$$`, `$?`), or uppercase shell env variables (`$HOME`, `$PATH`).
        if kind == TriggerKind::Skill && is_rejected_skill_query(query) {
            return None;
        }

        Some(ActiveTrigger {
            kind,
            range: token_start..caret,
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
                let mut out: Vec<CandidateItem> = Vec::new();
                for sub in self.available_subagents.iter().filter(|sub| {
                    q.is_empty()
                        || sub.name.to_lowercase().contains(&q)
                        || sub.id.to_lowercase().contains(&q)
                        || sub.description.to_lowercase().contains(&q)
                }) {
                    out.push(CandidateItem {
                        id: format!("subagent:{}", sub.id),
                        label: format!("@{}", sub.name),
                        prefix: None,
                        display_body: format!("@{}", sub.name),
                        insert_text: format!("@{}", sub.name),
                        description: sub.description.clone(),
                        badge: Some("子代理".into()),
                        kind: TriggerKind::Mention,
                        section_id: "subagents",
                        section_title: "子代理",
                        disabled_hint: None,
                    });
                }
                if !self.workspace_files.is_empty() {
                    out.extend(
                        self.workspace_files
                            .iter()
                            .filter(|p| q.is_empty() || p.to_lowercase().contains(&q))
                            .take(24)
                            .map(|path| CandidateItem {
                                id: format!("file:{path}"),
                                label: format!("@{path}"),
                                prefix: None,
                                display_body: format!("@{path}"),
                                insert_text: format!("@{path}"),
                                description: "工作区文件".into(),
                                badge: Some("文件".into()),
                                kind: TriggerKind::Mention,
                                section_id: "files",
                                section_title: "文件",
                                disabled_hint: None,
                            }),
                    );
                } else {
                    out.extend(
                        FILE_CANDIDATES
                            .iter()
                            .filter(|item| {
                                q.is_empty()
                                    || item.label.to_lowercase().contains(&q)
                                    || item.description.to_lowercase().contains(&q)
                            })
                            .map(StaticCandidate::to_item),
                    );
                }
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
                    let clean_title = th.title.trim_start_matches('@');
                    out.push(CandidateItem {
                        id: format!("thread:{}", th.id),
                        label: format!("@{clean_title}"),
                        prefix: None,
                        display_body: format!("@{clean_title}"),
                        insert_text: format!("@{clean_title}"),
                        description: "引用会话".into(),
                        badge: Some("会话".into()),
                        kind: TriggerKind::Mention,
                        section_id: "sessions",
                        section_title: "会话",
                        disabled_hint: None,
                    });
                }
                // Slice 6: Knowledge Base `@kb:` / `@note:` / `@folder:` / `@tag:` / `@type:` candidates.
                let lookup = self
                    .queried_kb_mentions
                    .as_ref()
                    .filter(|(input, _)| *input == q);
                if !self.available_kb_mentions.is_empty() || lookup.is_some() {
                    let kb_prefix_explicit = has_kb_prefix(&q);
                    let cached = self.available_kb_mentions.iter().filter(|m| {
                        if lookup.is_some() && m.kind == KbMentionKind::Note {
                            return false;
                        }
                        if q.is_empty() {
                            return true;
                        }
                        let full_token =
                            format!("{}{}", m.kind.prefix(), m.display_label).to_lowercase();
                        let no_at = full_token.trim_start_matches('@');
                        no_at.contains(&q)
                            || m.display_label.to_lowercase().contains(&q)
                            || m.target.to_lowercase().contains(&q)
                            || m.kb_name.to_lowercase().contains(&q)
                    });
                    let mut kb_items: Vec<CandidateItem> = lookup
                        .into_iter()
                        .flat_map(|(_, matches)| matches)
                        .chain(cached.take(18))
                        .filter(|m| !self.pending_kb_mentions.iter().any(|p| p.id == m.id))
                        .map(|m| CandidateItem {
                            id: format!("kbref:{}", m.id),
                            label: format!("{}{}", m.kind.prefix(), m.display_label),
                            prefix: Some(m.kind.prefix().to_owned()),
                            display_body: m.display_label.clone(),
                            insert_text: format!("{}{}", m.kind.prefix(), m.display_label),
                            description: m.description.clone(),
                            badge: Some(
                                match m.anchor.as_deref() {
                                    Some(a) if a.starts_with('#') => "章节",
                                    Some(_) => "段落",
                                    None => m.kind.badge(),
                                }
                                .to_owned(),
                            ),
                            kind: TriggerKind::Mention,
                            section_id: "kb",
                            section_title: "知识库",
                            disabled_hint: None,
                        })
                        .collect();
                    if kb_prefix_explicit {
                        // When the user explicitly typed `@note:`, `@kb:`, etc., prioritize KB hits at top!
                        kb_items.append(&mut out);
                        out = kb_items;
                    } else {
                        out.append(&mut kb_items);
                    }
                }
                out
            }
            TriggerKind::Command => {
                let mut matched: Vec<(u8, CandidateItem)> = COMMAND_CANDIDATES
                    .iter()
                    .filter_map(|item| {
                        if q.is_empty() {
                            return Some((0, item.to_item()));
                        }
                        let label_lower = item.label.to_lowercase();
                        let name_lower = label_lower.trim_start_matches('/');
                        if name_lower.starts_with(&q) || label_lower.starts_with(&q) {
                            Some((0, item.to_item()))
                        } else if label_lower.contains(&q) {
                            Some((1, item.to_item()))
                        } else if item.description.to_lowercase().contains(&q) {
                            Some((2, item.to_item()))
                        } else {
                            None
                        }
                    })
                    .collect();
                matched.sort_by_key(|(tier, _)| *tier);
                let mut out: Vec<CandidateItem> =
                    matched.into_iter().map(|(_, item)| item).collect();
                let mut cap_items = rank_capability_candidates(
                    &self.available_skills,
                    &self.pending_skills,
                    &self.available_mcps,
                    &self.pending_mcps,
                    &trigger.query,
                    true,
                    100usize.saturating_sub(out.len()),
                );
                out.append(&mut cap_items);
                // ZCode alignment (`chat.slash.subagents.title`): `/` also exposes Subagents so
                // users can summon `@Reviewer` / `@Explore` / `@Claude Code` via either `@` or `/`.
                for sub in self.available_subagents.iter().filter(|sub| {
                    q.is_empty()
                        || sub.name.to_lowercase().contains(&q)
                        || sub.id.to_lowercase().contains(&q)
                        || sub.description.to_lowercase().contains(&q)
                }) {
                    out.push(CandidateItem {
                        id: format!("subagent:{}", sub.id),
                        label: format!("@{}", sub.name),
                        prefix: None,
                        display_body: format!("@{}", sub.name),
                        insert_text: format!("@{}", sub.name),
                        description: sub.description.clone(),
                        badge: Some("子代理".into()),
                        kind: TriggerKind::Mention,
                        section_id: "subagents",
                        section_title: "子代理",
                        disabled_hint: None,
                    });
                }
                out
            }
            TriggerKind::Skill => rank_capability_candidates(
                &self.available_skills,
                &self.pending_skills,
                &self.available_mcps,
                &self.pending_mcps,
                &trigger.query,
                false,
                100,
            ),
            TriggerKind::Mcp => rank_mcp_candidates_with_prefix(
                &self.available_mcps,
                &self.pending_mcps,
                &trigger.query,
                100,
            ),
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
                if let Some(raw_kb_id) = item.id.strip_prefix("kbref:")
                    && let Some(mention) = self
                        .queried_kb_mentions
                        .iter()
                        .flat_map(|(_, matches)| matches)
                        .chain(&self.available_kb_mentions)
                        .find(|m| m.id == raw_kb_id)
                        .cloned()
                {
                    self.edit
                        .set_selection(trigger.range.start, trigger.range.end);
                    self.edit.insert("");
                    let label = format!("{}{}", mention.kind.prefix(), mention.display_label);
                    self.push_pending_kb_mention(mention);
                    self.push_log(format!("附加知识库引用芯片：{label}"));
                    None
                } else {
                    if let Some(raw_id) = item.id.strip_prefix("subagent:")
                        && let Some(cand) = self
                            .available_subagents
                            .iter()
                            .find(|s| s.id == raw_id)
                            .cloned()
                    {
                        self.inline_subagent_meta.insert(item.id.clone(), cand);
                    }
                    self.edit
                        .replace_with_pill(trigger.range, &item.id, &item.insert_text);
                    self.edit.insert(" ");
                    self.push_log(format!(
                        "插入{} Pill：{}",
                        if item.section_id == "subagents" {
                            "子代理"
                        } else {
                            "文件引用"
                        },
                        item.insert_text
                    ));
                    None
                }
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
            TriggerKind::Skill => {
                // Insert inline Rune pill (`skill:<id>`) directly in the text flow (ZERO stacked chip row!).
                let raw_id = item
                    .id
                    .strip_prefix("skill:")
                    .unwrap_or(&item.id)
                    .to_owned();
                let clean_name = item.insert_text.clone();
                let pill_id = format!("skill:{raw_id}");
                self.inline_skill_meta.insert(
                    pill_id.clone(),
                    SkillRef {
                        id: raw_id,
                        name: clean_name.clone(),
                    },
                );
                self.edit
                    .replace_with_pill(trigger.range, &pill_id, &clean_name);
                self.edit.insert(" ");
                self.push_log(format!("插入行内 Skill Pill：{clean_name}"));
                None
            }
            TriggerKind::Mcp => {
                // Insert inline Rune pill (`mcp:<id>`) directly in the text flow (ZERO stacked chip row!).
                let raw_id = item.id.strip_prefix("mcp:").unwrap_or(&item.id).to_owned();
                let name = item.insert_text.clone();
                let display_label = item.display_body.clone();
                let pill_id = format!("mcp:{raw_id}");
                self.inline_mcp_meta.insert(
                    pill_id.clone(),
                    McpChipRef {
                        id: raw_id,
                        name,
                        display_label: display_label.clone(),
                    },
                );
                self.edit
                    .replace_with_pill(trigger.range, &pill_id, &display_label);
                self.edit.insert(" ");
                self.push_log(format!("插入行内 MCP Pill：{display_label}"));
                None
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
        let Some(payload) = self.build_submission_payload() else {
            return false;
        };
        if payload.raw_body == "/clear"
            && self.pending_images.is_empty()
            && payload.skill_refs.is_empty()
            && payload.mcp_refs.is_empty()
            && payload.mention_pills.is_empty()
            && self.pending_kb_mentions.is_empty()
        {
            self.messages.clear();
            self.clear_draft();
            self.push_log("执行 /clear");
            return true;
        }
        let attachments = std::mem::take(&mut self.pending_images);
        let id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.saturating_add(1);
        let body = payload.body;
        let pills = payload.mention_pills;
        let skill_refs = payload.skill_refs;
        let mcp_refs = payload.mcp_refs;
        self.messages.push(SentMessage {
            kb_mentions: self.pending_kb_mentions.clone(),
            id,
            text: body.clone(),
            pills: pills.clone(),
            attachments: attachments.clone(),
            skill_refs: skill_refs.clone(),
        });
        self.submit_count += 1;
        self.clear_draft();
        self.push_log(format!(
            "已发送第 {} 条消息（{} 字符，{} 个引用，{} 张图片，{} 个技能，{} 个 MCP）",
            self.submit_count,
            body.chars().count(),
            pills.len(),
            attachments.len(),
            skill_refs.len(),
            mcp_refs.len(),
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
        let empty_skill_popup = trigger
            .as_ref()
            .is_some_and(|t| t.kind == TriggerKind::Skill)
            && candidates.is_empty();
        let popup_open = trigger.is_some() && !candidates.is_empty();

        if empty_skill_popup && ev.key == Key::Escape {
            if let Some(t) = trigger {
                self.popup_dismissed_at = Some(t.range.start);
                self.push_log("按 Esc 关闭补全弹窗");
            }
            return true;
        }

        if popup_open {
            let len = candidates.len();
            let cur = self.popup_active.min(len - 1);
            match ev.key {
                Key::Down => {
                    self.popup_active = (cur + 1) % len;
                    return true;
                }
                Key::Up => {
                    self.popup_active = (cur + len - 1) % len;
                    return true;
                }
                Key::Enter | Key::Tab if !ev.mods.shift && !ev.mods.cmd && !ev.mods.ctrl => {
                    let chosen = candidates[cur].id.clone();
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
            Key::Backspace
                if self.edit.text.is_empty()
                    && (!self.pending_kb_mentions.is_empty()
                        || !self.pending_mcps.is_empty()
                        || !self.pending_skills.is_empty())
                    && !ev.mods.cmd
                    && !ev.mods.ctrl
                    && !ev.mods.alt =>
            {
                if self.pop_last_pending_kb_mention().is_none()
                    && self.pop_last_pending_mcp().is_none()
                {
                    let _ = self.pop_last_pending_skill();
                }
                true
            }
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

/// Returns `true` when the text right after `$` looks like currency (`$100`), shell expansion
/// (`$(cmd)`, `${VAR}`, `$$`, `$?`), or an all-uppercase shell environment variable (`$HOME`).
#[must_use]
pub fn is_rejected_skill_query(query: &str) -> bool {
    let Some(first) = query.chars().next() else {
        return false;
    };
    if first.is_ascii_digit() {
        return true;
    }
    if matches!(
        first,
        '(' | '{'
            | '$'
            | '\u{FF04}'
            | '\u{00A5}'
            | '\u{FFE5}'
            | '?'
            | '!'
            | '#'
            | '*'
            | '@'
            | '\''
            | '"'
            | '\\'
            | '='
            | '['
            | ')'
            | '}'
            | ']'
            | '/'
            | '.'
            | ','
            | ':'
            | ';'
            | '+'
            | '~'
            | '`'
            | '|'
            | '&'
            | '<'
            | '>'
    ) {
        return true;
    }
    // Reject classic ALL_UPPERCASE shell environment variables like `$HOME`, `$PATH`, `$API_KEY`.
    query.len() >= 2
        && first.is_ascii_uppercase()
        && query
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Maps built-in automation skills (`computer-use` / `browser-use` and their legacy `pigcode-*`
/// names) to their required built-in MCP server ID and user-facing Chinese display title.
#[must_use]
pub fn required_builtin_mcp_for_skill(name_or_slug: &str) -> Option<(&'static str, &'static str)> {
    match name_or_slug.trim().to_ascii_lowercase().as_str() {
        "computer-use" | "pigcode-computer-use" => {
            Some(("builtin:computer-use", "桌面控制（computer-use）"))
        }
        "browser-use" | "pigcode-browser-use" => {
            Some(("builtin:browser-use", "浏览器控制（browser-use）"))
        }
        _ => None,
    }
}

/// Returns whether `id` is a user-toggleable built-in capability MCP server.
#[must_use]
pub fn is_toggleable_builtin_mcp(id: &str) -> bool {
    matches!(id, "builtin:computer-use" | "builtin:browser-use")
}

/// Returns the natural sort priority (`0..=2`) for Pigcode's official built-in managed skills
/// (`computer-use` → `browser-use` → `web-gui-tester`), or `None` for all other skills.
#[must_use]
fn official_builtin_skill_priority(skill: &SkillSummary) -> Option<u8> {
    if !matches!(skill.source, SkillSource::ManagedGlobal {}) {
        return None;
    }
    match skill.slug.to_ascii_lowercase().as_str() {
        "computer-use" => Some(0),
        "browser-use" => Some(1),
        "web-gui-tester" => Some(2),
        _ => None,
    }
}

/// Returns whether `skill` is one of Pigcode's official built-in managed skills
/// (`computer-use`, `browser-use`, `web-gui-tester`).
#[must_use]
pub fn is_official_builtin_skill(skill: &SkillSummary) -> bool {
    official_builtin_skill_priority(skill).is_some()
}

/// Returns a concise Chinese badge label for a Skill, displaying `"内置"` for official built-in
/// skills materialized into `ManagedGlobal`.
#[must_use]
pub fn skill_display_source_badge(skill: &SkillSummary) -> String {
    if is_official_builtin_skill(skill)
        || (matches!(skill.source, SkillSource::ManagedGlobal {})
            && matches!(
                skill.slug.to_ascii_lowercase().as_str(),
                "pigcode-computer-use" | "pigcode-browser-use"
            ))
    {
        return "内置".into();
    }
    skill_source_badge(&skill.source)
}

fn format_skill_candidate_description(skill: &SkillSummary) -> String {
    let source = skill_display_source_badge(skill);
    let desc = skill.description.trim();
    if desc.is_empty() {
        source
    } else {
        format!("{source} · {desc}")
    }
}

fn skill_disabled_mcp_hint(skill: &SkillSummary, mcps: &[McpServerEntry]) -> Option<String> {
    let (mcp_id, _) = required_builtin_mcp_for_skill(&skill.name)
        .or_else(|| required_builtin_mcp_for_skill(&skill.slug))?;
    mcps.iter()
        .find(|m| m.id == mcp_id)
        .is_some_and(|m| !m.enabled)
        .then(|| "未启用".to_owned())
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len()
        && input.is_char_boundary(prefix.len())
        && input[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn match_case_insensitive_prefix(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    if needle.is_ascii() {
        let len = needle.len();
        if haystack.len() >= len
            && haystack.is_char_boundary(len)
            && haystack[..len].eq_ignore_ascii_case(needle)
        {
            return Some(len);
        }
        return None;
    }
    let mut h_chars = haystack.char_indices();
    let mut consumed = 0usize;
    for n_ch in needle.chars() {
        let (idx, h_ch) = h_chars.next()?;
        if h_ch.to_lowercase().ne(n_ch.to_lowercase()) {
            return None;
        }
        consumed = idx + h_ch.len_utf8();
    }
    Some(consumed)
}

fn skill_ref_matches_token(skill: &SkillRef, token: &str) -> bool {
    let eq_alias = |candidate: &str| {
        let c = candidate.trim();
        if c.is_empty() {
            return false;
        }
        if c.eq_ignore_ascii_case(token) {
            return true;
        }
        if let Some(stripped) = strip_ascii_prefix_ignore_case(c, "pigcode-")
            && stripped.eq_ignore_ascii_case(token)
        {
            return true;
        }
        if let Some(stripped) = strip_ascii_prefix_ignore_case(token, "pigcode-")
            && stripped.eq_ignore_ascii_case(c)
        {
            return true;
        }
        false
    };
    eq_alias(&skill.name) || skill.id.rsplit(':').next().is_some_and(eq_alias)
}

/// Single matched `$<name>` token occurrence inside a user message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InlineSkillTokenMatch {
    /// Byte range in `body` covering `$<name>` (including the leading `$`).
    pub full_range: Range<usize>,
    /// Byte range in `body` covering `<name>` (excluding the leading `$`).
    pub name_range: Range<usize>,
    /// Index of the primary matched `SkillRef` in the input `skill_refs` slice.
    pub skill_index: usize,
}

/// Scans `body` for valid `$<name>` tokens matching any `SkillRef` in `skill_refs`
/// (case-insensitively matching `name`, slug derived from `id`, and legacy `pigcode-` equivalents).
///
/// Enforces identifier boundaries:
/// - Preceding char (if any) must NOT be ASCII alphanumeric, `_`, `-`, or `$`.
/// - Following char (if any) must NOT be ASCII alphanumeric, `_`, `-`.
///
/// CJK characters such as `使用` and `给我` are valid boundaries.
#[must_use]
pub(crate) fn find_inline_skill_token_matches(
    body: &str,
    skill_refs: &[SkillRef],
) -> (Vec<InlineSkillTokenMatch>, Vec<bool>) {
    let mut matched_flags = vec![false; skill_refs.len()];
    if body.is_empty() || skill_refs.is_empty() {
        return (Vec::new(), matched_flags);
    }

    let mut aliases: Vec<(String, usize)> = Vec::new();
    for (idx, skill) in skill_refs.iter().enumerate() {
        let mut push_alias = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            if !aliases
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(trimmed))
            {
                aliases.push((trimmed.to_owned(), idx));
            }
        };

        let name = skill.name.trim();
        push_alias(name);
        if let Some(stripped) = strip_ascii_prefix_ignore_case(name, "pigcode-") {
            push_alias(stripped);
        } else if !name.is_empty() {
            push_alias(&format!("pigcode-{name}"));
        }

        if let Some(id_slug) = skill.id.rsplit(':').next() {
            let slug = id_slug.trim();
            if !slug.is_empty() {
                push_alias(slug);
                if let Some(stripped) = strip_ascii_prefix_ignore_case(slug, "pigcode-") {
                    push_alias(stripped);
                } else {
                    push_alias(&format!("pigcode-{slug}"));
                }
            }
        }
    }

    // Longest alias first so e.g. `review-pr` always beats `review`.
    aliases.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(&b.1)));

    let mut matches = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let Some(ch) = body[pos..].chars().next() else {
            break;
        };
        if ch == '$' {
            let prev_ok = body[..pos]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '$'));
            if prev_ok {
                let after_dollar = pos + 1;
                let rest = &body[after_dollar..];
                let mut found = None;
                for (alias, skill_idx) in &aliases {
                    if let Some(matched_len) = match_case_insensitive_prefix(rest, alias) {
                        let end = after_dollar + matched_len;
                        let next_ok = body[end..]
                            .chars()
                            .next()
                            .is_none_or(|c| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'));
                        if next_ok {
                            found = Some((end, *skill_idx));
                            break;
                        }
                    }
                }
                if let Some((end, skill_idx)) = found {
                    let matched_token = &body[after_dollar..end];
                    for (idx, skill) in skill_refs.iter().enumerate() {
                        if skill_ref_matches_token(skill, matched_token) {
                            matched_flags[idx] = true;
                        }
                    }
                    matched_flags[skill_idx] = true;
                    matches.push(InlineSkillTokenMatch {
                        full_range: pos..end,
                        name_range: after_dollar..end,
                        skill_index: skill_idx,
                    });
                    pos = end;
                    continue;
                }
            }
        }
        pos += ch.len_utf8();
    }

    (matches, matched_flags)
}

/// Returns a concise Chinese badge label for a Skill's discovery source (RFC 05 §3.3).
#[must_use]
pub fn skill_source_badge(source: &SkillSource) -> String {
    match source {
        SkillSource::ProjectAgents { .. } | SkillSource::ProjectClaude { .. } => "项目".into(),
        SkillSource::ManagedGlobal {} => "全局".into(),
        SkillSource::ExternalUser { cli, .. } => match cli.to_ascii_lowercase().as_str() {
            "claude" => "Claude".into(),
            "claude-plugin" => "Claude 插件".into(),
            "codex" => "Codex".into(),
            "opencode" => "OpenCode".into(),
            "cursor" => "Cursor".into(),
            other if !other.is_empty() => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                    None => "外部".into(),
                }
            }
            _ => "外部".into(),
        },
        SkillSource::UniversalUser { .. } => "通用".into(),
    }
}

/// Returns the effective series/pack label for a capability when `pack` is non-empty and differs
/// from `name` (avoiding redundant `context7:context7`).
#[must_use]
pub fn effective_capability_pack<'a>(pack: Option<&'a str>, name: &str) -> Option<&'a str> {
    pack.map(str::trim)
        .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(name))
}

/// Formats a Skill's primary T3 display body: `<pack>:<name>` when a distinct pack exists, else `<name>`.
#[must_use]
pub fn format_skill_display_body(skill: &SkillSummary) -> String {
    match effective_capability_pack(skill.pack.as_deref(), &skill.name) {
        Some(pack) => format!("{pack}:{}", skill.name),
        None => skill.name.clone(),
    }
}

/// Formats an MCP server's primary T3 display body: `<pack>:<name>` when a distinct pack exists, else `<name>`.
#[must_use]
pub fn format_mcp_display_body(entry: &McpServerEntry) -> String {
    match effective_capability_pack(entry.pack.as_deref(), &entry.name) {
        Some(pack) => format!("{pack}:{}", entry.name),
        None => entry.name.clone(),
    }
}

/// Formats the structured instruction prefix prepended to outgoing prompts when the user summoned
/// one or more MCP server chips.
#[must_use]
pub fn format_mcp_instruction_prefix(mcps: &[McpChipRef]) -> String {
    if mcps.is_empty() {
        return String::new();
    }
    let names: Vec<&str> = mcps.iter().map(|m| m.display_label.as_str()).collect();
    format!(
        "[MCP: {}] 请优先使用上述 MCP 服务器提供的工具。\n",
        names.join(", ")
    )
}

/// Marker prefix for structured `@Subagent` routing hints appended to outgoing prompts (hidden
/// cleanly from the human chat bubble in `ui/transcript.rs` while guiding the primary Agent).
pub const SUBAGENT_ROUTING_MARKER: &str = "[子代理委派指令]";

/// Default built-in `@Subagent` mention candidates before live host hydration completes.
#[must_use]
pub fn default_subagent_mention_candidates() -> Vec<SubagentMentionCandidate> {
    vec![
        SubagentMentionCandidate {
            id: "profile:explore".into(),
            name: "Explore".into(),
            description: "只读快速检索与代码库探索".into(),
            profile_name: Some("Explore".into()),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: Some("shared".into()),
            read_only: true,
        },
        SubagentMentionCandidate {
            id: "profile:reviewer".into(),
            name: "Reviewer".into(),
            description: "只读代码审查、缺陷排查与风险分析".into(),
            profile_name: Some("Reviewer".into()),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: Some("shared".into()),
            read_only: true,
        },
        SubagentMentionCandidate {
            id: "profile:general".into(),
            name: "General".into(),
            description: "通用工程子代理，默认在独立 Worktree 并行开发".into(),
            profile_name: Some("General".into()),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: Some("worktree".into()),
            read_only: false,
        },
    ]
}

/// Formats a concise machine-actionable routing suffix when the user invoked one or more
/// `@Subagent` pills, enabling zero-probe direct `delegate_task` dispatch.
#[must_use]
pub fn format_subagent_instruction_suffix(subagents: &[SubagentMentionCandidate]) -> String {
    if subagents.is_empty() {
        return String::new();
    }
    let directives: Vec<String> = subagents
        .iter()
        .map(|s| {
            let mut args = Vec::new();
            if let Some(ref profile) = s.profile_name {
                args.push(format!("profile=\"{profile}\""));
            }
            if let Some(ref inst) = s.target_instance_id {
                args.push(format!("target_instance_id=\"{inst}\""));
            } else if let Some(ref agent) = s.target_agent_id {
                args.push(format!("target_agent_id=\"{agent}\""));
            }
            if let Some(ref model) = s.target_model_id {
                args.push(format!("model_id=\"{model}\""));
            }
            if let Some(ref iso) = s.isolation {
                args.push(format!("isolation=\"{iso}\""));
            }
            if s.read_only {
                args.push("plan_mode=true".into());
            }
            format!(
                "@{} -> delegate_task({}, mode=\"async\")",
                s.name,
                args.join(", ")
            )
        })
        .collect();
    format!(
        "{SUBAGENT_ROUTING_MARKER} 请直接调用委派工具执行（无需先调用 orchestrator_capabilities），随后立即结束本回合等待自动唤醒：{}",
        directives.join("；")
    )
}

/// Strips the hidden `[子代理委派指令]` routing suffix when displaying a user message bubble
/// so the human sees only what they actually typed.
#[must_use]
pub fn strip_subagent_routing_suffix(body: &str) -> &str {
    if let Some(idx) = body.find(SUBAGENT_ROUTING_MARKER) {
        body[..idx].trim_end()
    } else {
        body
    }
}

/// Formats staged Knowledge Base `@` reference chips into a concise structured instruction prefix
/// carrying explicit `kbId` and `relPath`/folder/tag/type hints so the Agent reads targeted context
/// via built-in KB tools without bloating the prompt with full Markdown bodies.
///
/// Values containing whitespace are double-quoted (`@note:"adr/My Spec.md"`) to match
/// `pigcode-host`'s `parse_kb_prompt_mentions` tokenizer 1:1.
#[must_use]
pub fn format_kb_mentions_instruction_prefix(mentions: &[KbMentionRef]) -> String {
    if mentions.is_empty() {
        return String::new();
    }
    let quote_token_val = |raw: &str| -> String {
        let trimmed = raw.trim();
        let needs_quote = trimmed.chars().any(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\''
                        | ','
                        | ';'
                        | ')'
                        | ']'
                        | '}'
                        | '!'
                        | '?'
                        | '。'
                        | '，'
                        | '；'
                        | '、'
                        | '）'
                        | '】'
                )
        });
        if !needs_quote {
            trimmed.to_owned()
        } else if !trimmed.contains('"') {
            format!("\"{trimmed}\"")
        } else if !trimmed.contains('\'') {
            format!("'{trimmed}'")
        } else {
            format!("\"{}\"", trimmed.replace('"', ""))
        }
    };
    let parts: Vec<String> = mentions
        .iter()
        .map(|m| match m.kind {
            KbMentionKind::Kb => format!(
                "@kb:{} (kbId={})",
                quote_token_val(&m.display_label),
                m.kb_id
            ),
            KbMentionKind::Note => format!(
                "@note:{} (kbId={}, relPath={})",
                quote_token_val(&m.target),
                m.kb_id,
                m.target
            ),
            KbMentionKind::Folder => format!(
                "@folder:{} (kbId={}, folderPrefix={})",
                quote_token_val(&m.target),
                m.kb_id,
                m.target
            ),
            KbMentionKind::Tag => {
                let tag_val = m.target.trim().trim_start_matches('#');
                format!("@tag:{} (kbId={})", quote_token_val(tag_val), m.kb_id)
            }
            KbMentionKind::Type => format!(
                "@type:{} (kbId={}, noteType={})",
                quote_token_val(&m.target),
                m.kb_id,
                m.target
            ),
        })
        .collect();
    format!(
        "[知识库引用: {}] 请使用内置知识库工具按需读取上述引用内容。\n",
        parts.join("; ")
    )
}

/// Returns a concise Chinese badge label for an MCP server's source.
#[must_use]
pub fn mcp_source_badge(source: &McpServerSource) -> String {
    match source {
        McpServerSource::Managed {} => "托管".into(),
        McpServerSource::ProjectFile { .. } => "项目 .mcp.json".into(),
        McpServerSource::ExternalCli { cli, .. } => match cli.to_ascii_lowercase().as_str() {
            "claude" => "Claude Code".into(),
            "claude-plugin" => "Claude 插件".into(),
            "codex" => "Codex".into(),
            "opencode" => "OpenCode".into(),
            "cursor" => "Cursor".into(),
            other if !other.is_empty() => other.to_owned(),
            _ => "外部 CLI".into(),
        },
        McpServerSource::Builtin {} => "内置".into(),
    }
}

/// Returns canonical precedence rank for an MCP server entry (smaller = higher priority).
#[must_use]
pub fn mcp_source_rank(entry: &McpServerEntry) -> u8 {
    match (&entry.source, &entry.scope) {
        (McpServerSource::Managed {}, McpServerScope::Project { .. }) => 0,
        (McpServerSource::Managed {}, McpServerScope::Global {}) => 1,
        (McpServerSource::ProjectFile { .. }, _) => 2,
        (McpServerSource::ExternalCli { cli, .. }, _)
            if cli.eq_ignore_ascii_case("claude-plugin") =>
        {
            4
        }
        (McpServerSource::ExternalCli { .. }, _) => 3,
        (McpServerSource::Builtin {}, _) => 5,
    }
}

/// Deduplicates MCP server entries by case-insensitive `name`, picking 1 primary winner per group
/// (preferring `enabled && shadowed_by.is_none()`, then `enabled`, then highest precedence).
#[must_use]
pub fn deduplicate_mcp_entries<'a>(
    entries: impl IntoIterator<Item = &'a McpServerEntry>,
) -> Vec<(&'a McpServerEntry, Vec<&'a McpServerEntry>)> {
    let mut groups: BTreeMap<String, Vec<(usize, &'a McpServerEntry)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for (idx, entry) in entries.into_iter().enumerate() {
        let key = entry.name.to_ascii_lowercase();
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push((idx, entry));
    }
    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut members) = groups.remove(&key) else {
            continue;
        };
        members.sort_by_key(|&(idx, e)| {
            (
                !(e.enabled && e.shadowed_by.is_none()),
                !e.enabled,
                mcp_source_rank(e),
                idx,
            )
        });
        let primary = members[0].1;
        let duplicates = members.into_iter().skip(1).map(|(_, e)| e).collect();
        out.push((primary, duplicates));
    }
    out
}

/// Deduplicates Skills by case-insensitive `name`, picking 1 primary winner per group
/// (preferring `enabled && shadowed_by.is_none()`, then `enabled`, then highest `skill_source_rank`).
#[must_use]
pub fn deduplicate_skill_entries<'a>(
    skills: impl IntoIterator<Item = &'a SkillSummary>,
) -> Vec<(&'a SkillSummary, Vec<&'a SkillSummary>)> {
    let mut groups: BTreeMap<String, Vec<(usize, &'a SkillSummary)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for (idx, skill) in skills.into_iter().enumerate() {
        let key = skill.name.to_ascii_lowercase();
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push((idx, skill));
    }
    let mut out = Vec::with_capacity(order.len());
    for key in order {
        let Some(mut members) = groups.remove(&key) else {
            continue;
        };
        members.sort_by_key(|&(idx, s)| {
            (
                !(s.enabled && s.shadowed_by.is_none()),
                !s.enabled,
                skill_source_rank(&s.source),
                idx,
            )
        });
        let primary = members[0].1;
        let duplicates = members.into_iter().skip(1).map(|(_, s)| s).collect();
        out.push((primary, duplicates));
    }
    out
}

/// Returns the 5-tier precedence rank of a Skill source (smaller = higher priority).
#[must_use]
pub fn skill_source_rank(source: &SkillSource) -> u8 {
    match source {
        SkillSource::ProjectAgents { .. } => 0,
        SkillSource::ProjectClaude { .. } => 1,
        SkillSource::ManagedGlobal {} => 2,
        SkillSource::ExternalUser { .. } => 3,
        SkillSource::UniversalUser { .. } => 4,
    }
}

/// Sort key keeping official built-in skills prioritized on tie scores while keeping matched series
/// (`pack`) grouped alphabetically and still preferring exact/prefix/boundary matches.
/// `(tier, type_order, builtin_priority, has_no_pack, pack_lower, secondary, scope_rank, name_lower)`
type CapabilityRankKey = (u8, u8, u8, bool, String, usize, u8, String);

#[allow(clippy::too_many_arguments)]
fn score_capability_match(
    q: &str,
    type_tag: &str,
    other_type_tag: &str,
    pack_lower: Option<&str>,
    name_lower: &str,
    slug_lower: &str,
    body_lower: &str,
    desc_lower: &str,
) -> Option<(u8, usize)> {
    let other_colon = format!("{other_type_tag}:");
    if q.starts_with(&other_colon) {
        return None;
    }

    let type_colon = format!("{type_tag}:");
    let (effective_q, forced_type_match) = if let Some(rest) = q.strip_prefix(&type_colon) {
        (rest, true)
    } else {
        (q, false)
    };

    if effective_q.is_empty() {
        return Some((0, 0));
    }

    let qualified_lower = format!("{type_tag}:{body_lower}");
    // Exact match on qualified label, body (`pack:name`), name, or slug.
    if qualified_lower == q
        || body_lower == effective_q
        || name_lower == effective_q
        || slug_lower == effective_q
    {
        return Some((0, 0));
    }

    // Series / pack match: keep all items in the same pack in the same tier so the entire series
    // stays grouped together alphabetically (e.g. `matt` -> all 38 `mattpocock-skills:*`, `omc` -> all `oh-my-claudecode:*`).
    if let Some(pack) = pack_lower {
        if pack == effective_q || pack.starts_with(effective_q) {
            return Some((1, 0));
        }
        if matches_acronym(pack, effective_q) || matches_word_boundary(pack, effective_q) {
            return Some((2, 0));
        }
        if pack.contains(effective_q) {
            return Some((3, 0));
        }
    }

    if body_lower.starts_with(effective_q)
        || qualified_lower.starts_with(q)
        || name_lower.starts_with(effective_q)
        || slug_lower.starts_with(effective_q)
    {
        return Some((1, 0));
    }
    if matches_word_boundary(name_lower, effective_q)
        || matches_word_boundary(slug_lower, effective_q)
    {
        return Some((2, 0));
    }
    if let Some(pos) = name_lower
        .find(effective_q)
        .or_else(|| slug_lower.find(effective_q))
        .or_else(|| body_lower.find(effective_q))
    {
        return Some((3, pos));
    }
    if let Some(span) = fuzzy_subsequence_span(name_lower, effective_q)
        .or_else(|| fuzzy_subsequence_span(slug_lower, effective_q))
    {
        return Some((4, span));
    }
    if desc_lower.starts_with(effective_q) {
        return Some((5, 0));
    }
    if matches_word_boundary(desc_lower, effective_q) {
        return Some((6, 0));
    }
    if let Some(pos) = desc_lower.find(effective_q) {
        return Some((7, pos));
    }
    // Typing the type keyword itself (e.g. `skill`, `mcp`, or prefix like `sk`) lists that capability type.
    if !forced_type_match && effective_q.len() >= 2 && type_colon.starts_with(effective_q) {
        return Some((2, 0));
    }
    None
}

fn score_skill_candidates(
    skills: &[SkillSummary],
    pending: &[SkillRef],
    mcps: &[McpServerEntry],
    query: &str,
    slash_context: bool,
) -> Vec<(CapabilityRankKey, CandidateItem)> {
    let trimmed_q = query.trim();
    let q = trimmed_q
        .strip_prefix('$')
        .or_else(|| trimmed_q.strip_prefix('\u{FF04}'))
        .unwrap_or(trimmed_q)
        .to_ascii_lowercase();
    let pending_ids: HashSet<&str> = pending.iter().map(|p| p.id.as_str()).collect();
    let pending_names: HashSet<String> = pending
        .iter()
        .map(|p| p.name.to_ascii_lowercase())
        .collect();

    let active_skills: Vec<&SkillSummary> = skills
        .iter()
        .filter(|s| s.enabled && s.shadowed_by.is_none())
        .collect();
    let deduped = deduplicate_skill_entries(active_skills);

    let mut scored = Vec::new();
    for (skill, _) in deduped {
        let name_lower = skill.name.to_ascii_lowercase();
        if pending_ids.contains(skill.id.as_str()) || pending_names.contains(&name_lower) {
            continue;
        }
        let slug_lower = skill.slug.to_ascii_lowercase();
        let desc_lower = skill.description.to_ascii_lowercase();
        let clean_body = format_skill_display_body(skill);
        let body_lower = clean_body.to_ascii_lowercase();
        let pack_lower = effective_capability_pack(skill.pack.as_deref(), &skill.name)
            .map(str::to_ascii_lowercase);

        let Some((tier, secondary)) = score_capability_match(
            &q,
            "skill",
            "mcp",
            pack_lower.as_deref(),
            &name_lower,
            &slug_lower,
            &body_lower,
            &desc_lower,
        ) else {
            continue;
        };

        let scope_rank = skill_source_rank(&skill.source);
        let builtin_priority = official_builtin_skill_priority(skill).unwrap_or(u8::MAX);
        let has_no_pack = pack_lower.is_none();
        let pack_key = pack_lower.unwrap_or_default();
        let display_body = if slash_context {
            format!("${clean_body}")
        } else {
            clean_body
        };
        let label = display_body.clone();
        let item = CandidateItem {
            id: format!("skill:{}", skill.id),
            label,
            prefix: None,
            display_body,
            insert_text: skill.name.clone(),
            description: format_skill_candidate_description(skill),
            badge: Some(skill_display_source_badge(skill)),
            kind: TriggerKind::Skill,
            section_id: "skills",
            section_title: "技能",
            disabled_hint: skill_disabled_mcp_hint(skill, mcps),
        };
        scored.push((
            (
                tier,
                0u8,
                builtin_priority,
                has_no_pack,
                pack_key,
                secondary,
                scope_rank,
                name_lower,
            ),
            item,
        ));
    }
    scored
}

fn describe_mcp_entry(entry: &McpServerEntry) -> String {
    let source = mcp_source_badge(&entry.source);
    if entry.id == "builtin:computer-use" {
        return format!("{source} · 控制本机桌面应用与原生输入");
    }
    if entry.id == "builtin:browser-use" {
        return format!("{source} · 控制内置浏览器与网页标签");
    }
    match &entry.transport {
        McpTransport::Stdio { command, .. } => format!("{source} · Stdio ({command})"),
        McpTransport::Http { url, .. } => format!("{source} · HTTP ({url})"),
        McpTransport::Sse { url, .. } => format!("{source} · SSE ({url})"),
    }
}

fn score_mcp_candidates(
    mcps: &[McpServerEntry],
    pending: &[McpChipRef],
    query: &str,
) -> Vec<(CapabilityRankKey, CandidateItem)> {
    let q = query.trim().to_ascii_lowercase();
    let pending_ids: HashSet<&str> = pending.iter().map(|p| p.id.as_str()).collect();
    let pending_names: HashSet<String> = pending
        .iter()
        .map(|p| p.name.to_ascii_lowercase())
        .collect();

    let active_mcps: Vec<&McpServerEntry> = mcps
        .iter()
        .filter(|m| {
            (m.enabled || is_toggleable_builtin_mcp(&m.id))
                && m.shadowed_by.is_none()
                && m.id != "builtin:pigcode"
        })
        .collect();
    let deduped = deduplicate_mcp_entries(active_mcps);

    let mut scored = Vec::new();
    for (entry, _) in deduped {
        let name_lower = entry.name.to_ascii_lowercase();
        if pending_ids.contains(entry.id.as_str()) || pending_names.contains(&name_lower) {
            continue;
        }
        let display_body = format_mcp_display_body(entry);
        let body_lower = display_body.to_ascii_lowercase();
        let pack_lower = effective_capability_pack(entry.pack.as_deref(), &entry.name)
            .map(str::to_ascii_lowercase);
        let desc = describe_mcp_entry(entry);
        let desc_lower = desc.to_ascii_lowercase();

        let Some((tier, secondary)) = score_capability_match(
            &q,
            "mcp",
            "skill",
            pack_lower.as_deref(),
            &name_lower,
            &name_lower,
            &body_lower,
            &desc_lower,
        ) else {
            continue;
        };

        let scope_rank = mcp_source_rank(entry);
        let has_no_pack = pack_lower.is_none();
        let pack_key = pack_lower.unwrap_or_default();
        let label = display_body.clone();
        let item = CandidateItem {
            id: format!("mcp:{}", entry.id),
            label,
            prefix: None,
            display_body,
            insert_text: entry.name.clone(),
            description: desc,
            badge: Some(mcp_source_badge(&entry.source)),
            kind: TriggerKind::Mcp,
            section_id: "mcps",
            section_title: "MCP",
            disabled_hint: (!entry.enabled).then(|| "未启用".to_owned()),
        };
        scored.push((
            (
                tier,
                1u8,
                u8::MAX,
                has_no_pack,
                pack_key,
                secondary,
                scope_rank,
                name_lower,
            ),
            item,
        ));
    }
    scored
}

/// Ranks enabled, deduplicated Skills and MCP servers in strict ZCode section order
/// (`技能` → `MCP`), sorting within each section while never interleaving sections.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn rank_capability_candidates(
    skills: &[SkillSummary],
    pending_skills: &[SkillRef],
    mcps: &[McpServerEntry],
    pending_mcps: &[McpChipRef],
    query: &str,
    slash_context: bool,
    limit: usize,
) -> Vec<CandidateItem> {
    let mut skill_scored =
        score_skill_candidates(skills, pending_skills, mcps, query, slash_context);
    skill_scored.sort_by(|a, b| a.0.cmp(&b.0));

    let mut mcp_scored = score_mcp_candidates(mcps, pending_mcps, query);
    mcp_scored.sort_by(|a, b| a.0.cmp(&b.0));

    let (skill_take, mcp_take) = if skill_scored.len() + mcp_scored.len() <= limit {
        (skill_scored.len(), mcp_scored.len())
    } else if !skill_scored.is_empty() && !mcp_scored.is_empty() {
        let reserve_mcp = mcp_scored.len().min(20).min(limit / 2);
        let take_sk = skill_scored.len().min(limit.saturating_sub(reserve_mcp));
        let take_mcp = mcp_scored.len().min(limit.saturating_sub(take_sk));
        (take_sk, take_mcp)
    } else {
        (skill_scored.len().min(limit), mcp_scored.len().min(limit))
    };

    let mut out = Vec::with_capacity(skill_take + mcp_take);
    out.extend(
        skill_scored
            .into_iter()
            .take(skill_take)
            .map(|(_, item)| item),
    );
    out.extend(mcp_scored.into_iter().take(mcp_take).map(|(_, item)| item));
    out
}

/// Ranks enabled, deduplicated Skills matching `query` (capped at 100 items).
#[cfg(test)]
#[must_use]
pub fn rank_skill_candidates(
    skills: &[SkillSummary],
    pending: &[SkillRef],
    query: &str,
) -> Vec<CandidateItem> {
    let mut scored = score_skill_candidates(skills, pending, &[], query, false);
    scored.sort_by(|a, b| a.0.cmp(&b.0));
    scored.into_iter().take(100).map(|(_, item)| item).collect()
}

/// Ranks enabled, deduplicated MCP servers matching `query`.
#[must_use]
pub fn rank_mcp_candidates_with_prefix(
    mcps: &[McpServerEntry],
    pending: &[McpChipRef],
    query: &str,
    limit: usize,
) -> Vec<CandidateItem> {
    let mut scored = score_mcp_candidates(mcps, pending, query);
    scored.sort_by(|a, b| a.0.cmp(&b.0));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, item)| item)
        .collect()
}

/// Matches acronym abbreviations against hyphen/underscore/slash-delimited identifiers
/// (e.g. `"omc"` matches `"oh-my-claudecode"`).
fn matches_acronym(haystack: &str, needle: &str) -> bool {
    if needle.len() < 2 || !needle.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return false;
    }
    let initials: String = haystack
        .split(['-', '_', '/', '.', ' '])
        .filter_map(|seg| seg.chars().next())
        .collect();
    initials.starts_with(needle)
}

fn quoted_note_start(prefix: &str) -> Option<usize> {
    let (before, token) = prefix.rsplit_once('@')?;
    if before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    let (kind, name) = token.split_once(':')?;
    if !kind.eq_ignore_ascii_case("note") || name.contains('\n') {
        return None;
    }
    let opening = name.chars().next()?;
    let closing = match opening {
        '“' => '”',
        '‘' => '’',
        '"' | '\'' => opening,
        _ => return None,
    };
    let rest = &name[opening.len_utf8()..];
    if let Some((_, after)) = rest.split_once(closing)
        && !after.is_empty()
    {
        return None;
    }
    Some(before.len())
}

fn has_kb_prefix(query: &str) -> bool {
    query.split_once(':').is_some_and(|(kind, _)| {
        ["kb", "note", "folder", "tag", "type"]
            .iter()
            .any(|prefix| kind.eq_ignore_ascii_case(prefix))
    })
}

fn matches_word_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let bytes = haystack.as_bytes();
    for (idx, _) in haystack.match_indices(needle) {
        if idx == 0 {
            return true;
        }
        let prev = bytes[idx - 1];
        if matches!(prev, b'-' | b'_' | b' ' | b'/' | b'.') {
            return true;
        }
    }
    false
}

fn fuzzy_subsequence_span(haystack: &str, needle: &str) -> Option<usize> {
    let mut needle_chars = needle.chars();
    let first = needle_chars.next()?;
    let mut start = None;
    let mut current = Some(first);
    for (idx, ch) in haystack.char_indices() {
        if Some(ch) == current {
            if start.is_none() {
                start = Some(idx);
            }
            current = needle_chars.next();
            if current.is_none() {
                return start.map(|s| idx.saturating_sub(s));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use pigcode_protocol::{ProjectId, SkillScope, SkillSource, SkillSummary};

    use super::*;

    fn sample_skill(id: &str, name: &str, desc: &str, source: SkillSource) -> SkillSummary {
        let scope = match &source {
            SkillSource::ProjectAgents { .. } | SkillSource::ProjectClaude { .. } => {
                SkillScope::Project {
                    project_id: ProjectId("proj_1".into()),
                }
            }
            _ => SkillScope::Global {},
        };
        let editable = matches!(
            source,
            SkillSource::ManagedGlobal {} | SkillSource::ProjectAgents { .. }
        );
        SkillSummary {
            id: id.into(),
            name: name.into(),
            slug: name.into(),
            description: desc.into(),
            scope,
            source,
            pack: None,
            enabled: true,
            shadowed_by: None,
            diagnostic: None,
            file_count: 1,
            editable,
        }
    }

    #[test]
    fn chinese_kb_completion_keeps_the_text_before_the_mention() {
        let mut c = ComposerState::default();
        c.edit.replace_text("请看@note:部署");
        let trigger = c.active_trigger().unwrap();
        assert_eq!(trigger.kind, TriggerKind::Mention);
        assert_eq!(&c.edit.text[trigger.range], "@note:部署");
        c.edit.replace_text("mail@note:部署");
        assert!(c.active_trigger().is_none());
        c.edit.replace_text("请看@note:“手册/部署 说明.md”");
        let quoted = c.active_trigger().unwrap();
        assert_eq!(&c.edit.text[quoted.range], "@note:“手册/部署 说明.md”");
        c.edit
            .replace_text("请看@note:\"手册/部署 说明.md\" 其他内容");
        assert!(c.active_trigger().is_none());
    }

    #[test]
    fn dollar_trigger_boundaries_and_anti_false_triggers() {
        let mut c = ComposerState {
            available_skills: vec![sample_skill(
                "sk_1",
                "tdd-workflow",
                "Test-driven development",
                SkillSource::ManagedGlobal {},
            )],
            ..Default::default()
        };

        // Start of input
        c.edit.replace_text("$");
        let trig = c.active_trigger().expect("leading $ must trigger");
        assert_eq!(trig.kind, TriggerKind::Skill);
        assert_eq!(trig.query, "");

        // After whitespace
        c.edit.replace_text("请使用 $tdd");
        let trig = c.active_trigger().expect("whitespace + $ must trigger");
        assert_eq!(trig.kind, TriggerKind::Skill);
        assert_eq!(trig.query, "tdd");

        // Mid-word must NOT trigger
        c.edit.replace_text("foo$tdd");
        assert!(c.active_trigger().is_none(), "mid-word $ must not trigger");

        // After CJK punctuation without whitespace must NOT trigger (RFC 05 §3.3)
        c.edit.replace_text("你好，$tdd");
        assert!(
            c.active_trigger().is_none(),
            "$ after CJK comma without whitespace must not trigger"
        );

        // Currency digits must NOT trigger
        for false_case in ["$100", "价格 $50.00", "$0"] {
            c.edit.replace_text(false_case);
            assert!(
                c.active_trigger().is_none(),
                "{false_case} must not trigger skill popup"
            );
        }

        // Shell punctuation must NOT trigger
        for false_case in ["$(ls -la)", "${HOME}", "$$", "$?", "$!", "echo $(pwd)"] {
            c.edit.replace_text(false_case);
            assert!(
                c.active_trigger().is_none(),
                "{false_case} must not trigger skill popup"
            );
        }

        // Uppercase shell env vars must NOT trigger
        for false_case in ["$HOME", "$PATH", "check $OPENAI_API_KEY"] {
            c.edit.replace_text(false_case);
            assert!(
                c.active_trigger().is_none(),
                "{false_case} must not trigger skill popup"
            );
        }

        // Slash trigger surfaces built-in commands first, followed by `$skill` items (ZERO `/skill:` prefix).
        c.edit.replace_text("/plan");
        assert_eq!(c.active_trigger().unwrap().kind, TriggerKind::Command);
        let plan_cands = c.filtered_candidates();
        assert_eq!(plan_cands[0].kind, TriggerKind::Command);
        assert_eq!(plan_cands[0].label, "/plan");
        assert_eq!(plan_cands[0].section_id, "commands");

        c.edit.replace_text("/tdd");
        assert_eq!(c.active_trigger().unwrap().kind, TriggerKind::Command);
        let slash_skill_cands = c.filtered_candidates();
        assert_eq!(slash_skill_cands.len(), 1);
        assert_eq!(slash_skill_cands[0].kind, TriggerKind::Skill);
        assert_eq!(slash_skill_cands[0].prefix, None);
        assert_eq!(slash_skill_cands[0].display_body, "$tdd-workflow");
        assert_eq!(slash_skill_cands[0].section_id, "skills");
        assert_eq!(slash_skill_cands[0].section_title, "技能");
    }

    #[test]
    fn dollar_skill_ranking_prefers_name_then_description_then_scope() {
        let skills = vec![
            sample_skill(
                "sk_desc",
                "alpha-helper",
                "review pull request carefully",
                SkillSource::ProjectAgents { path: None },
            ),
            sample_skill(
                "sk_global_exact",
                "review",
                "Global review skill",
                SkillSource::ManagedGlobal {},
            ),
            sample_skill(
                "sk_proj_exact",
                "review",
                "Project review skill",
                SkillSource::ProjectAgents { path: None },
            ),
            sample_skill(
                "sk_prefix",
                "review-pr",
                "PR reviewer",
                SkillSource::ProjectAgents { path: None },
            ),
            sample_skill(
                "sk_boundary",
                "code-review",
                "Code review checklist",
                SkillSource::UniversalUser { path: None },
            ),
            {
                let mut disabled = sample_skill(
                    "sk_off",
                    "review-disabled",
                    "Disabled",
                    SkillSource::ManagedGlobal {},
                );
                disabled.enabled = false;
                disabled
            },
            {
                let mut shadowed = sample_skill(
                    "sk_shadow",
                    "review-shadowed",
                    "Shadowed",
                    SkillSource::UniversalUser { path: None },
                );
                shadowed.shadowed_by = Some("sk_proj_exact".into());
                shadowed
            },
        ];

        // Deduplication collapses same-name `"review"` to the higher-precedence Project winner.
        let ranked = rank_skill_candidates(&skills, &[], "review");
        let ids: Vec<&str> = ranked.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "skill:sk_proj_exact",
                "skill:sk_prefix",
                "skill:sk_boundary",
                "skill:sk_desc",
            ]
        );
    }

    #[test]
    fn selecting_skill_inserts_inline_pill_deletes_with_backspace_and_submits_dollar_syntax() {
        let mut c = ComposerState {
            available_skills: vec![sample_skill(
                "managed-global:computer-use",
                "computer-use",
                "控制本机桌面应用，支持虚拟鼠标指针与实时预览",
                SkillSource::ManagedGlobal {},
            )],
            ..Default::default()
        };

        // 1. Selecting from `$` inserts an inline Rune pill and leaves `pending_skills` empty.
        c.edit.replace_text("使用 $com");
        assert!(c.apply_candidate("skill:managed-global:computer-use"));
        assert!(
            c.pending_skills.is_empty(),
            "inline pill insertion must not populate legacy pending_skills chip row"
        );
        assert_eq!(c.edit.text, "使用 computer-use ");
        let pills: Vec<(Range<usize>, String)> =
            c.edit.pills().map(|(r, id)| (r, id.to_owned())).collect();
        assert_eq!(pills.len(), 1);
        assert_eq!(pills[0].1, "skill:managed-global:computer-use");
        assert_eq!(&c.edit.text[pills[0].0.clone()], "computer-use");

        // Typing trailing text stays strictly inline on the same line, and submit() serializes `$computer-use`.
        c.edit.insert("给我测试一下");
        assert_eq!(c.edit.text, "使用 computer-use 给我测试一下");
        assert!(c.submit());
        let sent = c.messages.last().unwrap();
        assert_eq!(sent.text, "使用 $computer-use 给我测试一下");
        assert!(sent.pills.is_empty());
        assert_eq!(
            sent.skill_refs,
            vec![SkillRef {
                id: "managed-global:computer-use".into(),
                name: "computer-use".into(),
            }]
        );

        // 2. Selecting from `/` also inserts an inline pill, and Backspace removes the pill atomically.
        c.edit.replace_text("/com");
        assert!(c.apply_candidate("skill:managed-global:computer-use"));
        assert!(c.pending_skills.is_empty());
        assert_eq!(c.edit.text, "computer-use ");
        assert_eq!(c.edit.pills().count(), 1);
        // Delete trailing space, then one Backspace atomically deletes the entire pill.
        let bs = KeyEvent {
            key: Key::Backspace,
            mods: rune::Mods::default(),
        };
        c.edit.key(&bs, None);
        assert_eq!(c.edit.text, "computer-use");
        assert_eq!(c.edit.pills().count(), 1);
        c.edit.key(&bs, None);
        assert_eq!(c.edit.text, "");
        assert_eq!(c.edit.pills().count(), 0);
        // Submitting after deleting the pill must be rejected as empty (zero leaked skill_refs).
        assert!(!c.submit());
    }

    #[test]
    fn fullwidth_yen_skill_trigger_guards_and_claude_plugin_badge() {
        let mut c = ComposerState {
            available_skills: vec![sample_skill(
                "sk_plugin",
                "tdd-workflow",
                "Plugin TDD workflow",
                SkillSource::ExternalUser {
                    cli: "claude-plugin".into(),
                    path: None,
                },
            )],
            ..Default::default()
        };

        // macOS Chinese IME Shift+4 (`￥`) triggers at start or after whitespace and ranks cleanly.
        c.edit.replace_text("￥");
        let t0 = c
            .active_trigger()
            .expect("leading fullwidth ￥ must trigger Skill");
        assert_eq!(t0.kind, TriggerKind::Skill);
        assert_eq!(t0.query, "");

        c.edit.replace_text("帮我审查 ￥tdd");
        let t1 = c
            .active_trigger()
            .expect("￥ after whitespace must trigger Skill");
        assert_eq!(t1.kind, TriggerKind::Skill);
        assert_eq!(t1.query, "tdd");
        let cands = c.filtered_candidates();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].badge.as_deref(), Some("Claude 插件"));
        assert_eq!(cands[0].description, "Claude 插件 · Plugin TDD workflow");

        // Selecting a candidate replaces the multi-byte `￥tdd` token with an inline Rune pill.
        assert!(c.apply_candidate("skill:sk_plugin"));
        assert_eq!(c.edit.text, "帮我审查 tdd-workflow ");
        assert!(c.pending_skills.is_empty());
        assert_eq!(c.edit.pills().count(), 1);

        // Currency (`￥100`), punctuation (`￥￥`, `￥(`), env vars (`￥HOME`), and mid-word must NOT trigger.
        for false_case in ["￥100", "价格 ￥99", "￥￥", "￥(x)", "￥HOME", "foo￥bar"] {
            c.edit.replace_text(false_case);
            assert!(
                c.active_trigger().is_none(),
                "{false_case} must not trigger skill popup"
            );
        }
    }

    #[test]
    fn halfwidth_yen_trigger_series_search_dedup_and_inline_mcp_submit() {
        let mut skills = Vec::new();
        for i in 0..38 {
            let mut s = sample_skill(
                &format!("sk_matt_{i:02}"),
                &format!("skill-{i:02}"),
                "Matt Pocock workflow",
                SkillSource::ExternalUser {
                    cli: "claude-plugin".into(),
                    path: None,
                },
            );
            s.pack = Some("mattpocock-skills".into());
            skills.push(s);
        }
        let mut omc = sample_skill(
            "sk_omc_auto",
            "autopilot",
            "Autonomous mode",
            SkillSource::ExternalUser {
                cli: "claude-plugin".into(),
                path: None,
            },
        );
        omc.pack = Some("oh-my-claudecode".into());
        skills.push(omc);

        let mcps = vec![
            McpServerEntry {
                id: "ext:claude:pencil".into(),
                name: "pencil".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: None,
                },
                pack: Some("claude".into()),
                transport: McpTransport::Stdio {
                    command: "pencil-mcp".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            McpServerEntry {
                id: "ext:opencode:pencil".into(),
                name: "pencil".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "opencode".into(),
                    path: None,
                },
                pack: Some("opencode".into()),
                transport: McpTransport::Stdio {
                    command: "pencil-mcp".into(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            McpServerEntry {
                id: "ext:plugin:context7".into(),
                name: "context7".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "claude-plugin".into(),
                    path: None,
                },
                pack: Some("context7".into()),
                transport: McpTransport::Http {
                    url: "https://mcp.context7.com".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
        ];

        let mut c = ComposerState {
            available_skills: skills,
            available_mcps: mcps,
            ..Default::default()
        };

        // 1. Halfwidth macOS Pinyin `¥` (U+00A5) triggers & rejects prices/punctuation/env vars.
        for bad in ["¥100", "价格 ¥88", "¥¥", "¥(x)", "¥HOME", "foo¥bar"] {
            c.edit.replace_text(bad);
            assert!(c.active_trigger().is_none(), "{bad} must not trigger");
        }
        c.edit.replace_text("请使用 ¥matt");
        let trig = c.active_trigger().expect("halfwidth ¥ must trigger");
        assert_eq!(trig.kind, TriggerKind::Skill);
        assert_eq!(trig.query, "matt");
        let matt_cands = c.filtered_candidates();
        assert_eq!(
            matt_cands.len(),
            38,
            "all 38 mattpocock-skills:* series items must appear without truncation"
        );
        assert_eq!(matt_cands[0].prefix, None);
        assert_eq!(matt_cands[0].display_body, "mattpocock-skills:skill-00");
        assert_eq!(matt_cands[37].display_body, "mattpocock-skills:skill-37");

        // Selecting replaces the 2-byte `¥matt` token with an inline skill pill.
        assert!(c.apply_candidate("skill:sk_matt_00"));
        assert_eq!(c.edit.text, "请使用 skill-00 ");
        assert!(c.pending_skills.is_empty());
        assert_eq!(c.edit.pills().count(), 1);

        // 2. `/` unified search lists series by acronym (`omc`) and deduplicated MCPs (`pencil`, `context7`).
        c.edit.clear();
        c.edit.replace_text("/omc");
        let omc_cands = c.filtered_candidates();
        assert_eq!(omc_cands.len(), 1);
        assert_eq!(omc_cands[0].prefix, None);
        assert_eq!(omc_cands[0].display_body, "$oh-my-claudecode:autopilot");

        c.edit.replace_text("/pencil");
        let pencil_cands = c.filtered_candidates();
        assert_eq!(
            pencil_cands.len(),
            1,
            "duplicate pencil MCPs across Claude + OpenCode must deduplicate to 1 candidate"
        );
        assert_eq!(pencil_cands[0].kind, TriggerKind::Mcp);
        assert_eq!(pencil_cands[0].prefix, None);
        assert_eq!(pencil_cands[0].display_body, "claude:pencil");

        // Pack equal to name (`context7`) omits redundant pack prefix.
        c.edit.replace_text("/context7");
        let ctx_cands = c.filtered_candidates();
        assert_eq!(ctx_cands.len(), 1);
        assert_eq!(ctx_cands[0].display_body, "context7");

        // 3. Selecting an MCP inserts an inline `mcp:` pill (leaving `pending_mcps` empty)
        //    and submit() prepends the MCP instruction line cleanly.
        c.edit.replace_text("帮我画原型 ¥pencil");
        assert!(c.apply_candidate("mcp:ext:claude:pencil"));
        assert_eq!(c.edit.text, "帮我画原型 claude:pencil ");
        assert!(c.pending_mcps.is_empty());
        assert_eq!(
            c.edit.pills().map(|(_, id)| id).collect::<Vec<_>>(),
            vec!["mcp:ext:claude:pencil"]
        );
        assert!(c.submit());
        assert!(c.pending_mcps.is_empty());
        let sent = &c.messages.last().unwrap().text;
        assert!(
            sent.starts_with("[MCP: claude:pencil] 请优先使用上述 MCP 服务器提供的工具。\n"),
            "submitted prompt must prepend MCP instruction, got: {sent:?}"
        );
        assert!(sent.contains("帮我画原型 claude:pencil"));
    }

    #[test]
    fn zcode_sections_order_clean_labels_circular_nav_and_disabled_mcp_hint() {
        let mut cu_mcp = McpServerEntry {
            id: "builtin:computer-use".into(),
            name: "computer-use".into(),
            scope: McpServerScope::Global {},
            source: McpServerSource::Builtin {},
            pack: None,
            transport: McpTransport::Http {
                url: "http://127.0.0.1:0/mcp/computer-use".into(),
                headers: BTreeMap::new(),
                secret_header_keys: Vec::new(),
            },
            enabled: false,
            agent_allowlist: Vec::new(),
            shadowed_by: None,
            last_probe: None,
        };
        let mut c = ComposerState {
            available_skills: vec![sample_skill(
                "managed-global:computer-use",
                "computer-use",
                "控制本机桌面应用，支持虚拟鼠标指针与实时预览",
                SkillSource::ManagedGlobal {},
            )],
            available_mcps: vec![cu_mcp.clone()],
            workspace_files: vec!["src/main.rs".into()],
            project_threads: vec![ThreadMentionRef {
                id: "th_1".into(),
                title: "重构面板".into(),
                project_id: "proj_1".into(),
            }],
            ..Default::default()
        };

        // 1. `/` section ordering: commands -> skills -> mcps; zero `skill:` / `/skill:` / `mcp:` prefixes.
        c.edit.replace_text("/");
        let slash_cands = c.filtered_candidates();
        let slash_sections: Vec<&str> = {
            let mut v = Vec::new();
            for item in &slash_cands {
                assert!(item.prefix.is_none(), "no legacy prefix allowed: {item:?}");
                assert!(
                    !item.display_body.contains("skill:") && !item.display_body.contains("mcp:"),
                    "clean display_body required: {:?}",
                    item.display_body
                );
                if v.last().copied() != Some(item.section_id) {
                    v.push(item.section_id);
                }
            }
            v
        };
        assert_eq!(
            slash_sections,
            vec!["commands", "skills", "mcps", "subagents"]
        );
        let slash_cu = slash_cands
            .iter()
            .find(|i| i.id == "skill:managed-global:computer-use")
            .expect("computer-use skill in `/`");
        assert_eq!(slash_cu.display_body, "$computer-use");
        assert_eq!(slash_cu.disabled_hint.as_deref(), Some("未启用"));
        assert!(slash_cu.description.starts_with("内置 · "));

        // 2. `$` section ordering: skills -> mcps; clean `computer-use` label & `未启用` hint when disabled.
        c.edit.replace_text("$");
        let dollar_cands = c.filtered_candidates();
        let dollar_sections: Vec<&str> = {
            let mut v = Vec::new();
            for item in &dollar_cands {
                assert!(item.prefix.is_none());
                if v.last().copied() != Some(item.section_id) {
                    v.push(item.section_id);
                }
            }
            v
        };
        assert_eq!(dollar_sections, vec!["skills", "mcps"]);
        assert_eq!(dollar_cands[0].display_body, "computer-use");
        assert_eq!(dollar_cands[0].disabled_hint.as_deref(), Some("未启用"));
        assert_eq!(dollar_cands[1].display_body, "computer-use");
        assert_eq!(dollar_cands[1].disabled_hint.as_deref(), Some("未启用"));

        // Circular Up/Down navigation wraps cleanly from first -> last and last -> first.
        let key_ev = |k: Key| KeyEvent {
            key: k,
            mods: rune::Mods::default(),
        };
        assert_eq!(c.popup_active, 0);
        assert!(c.handle_key(&key_ev(Key::Up)));
        assert_eq!(c.popup_active, dollar_cands.len() - 1);
        assert!(c.handle_key(&key_ev(Key::Down)));
        assert_eq!(c.popup_active, 0);

        // Enabling `builtin:computer-use` clears `disabled_hint` on both skill and MCP candidates.
        cu_mcp.enabled = true;
        c.available_mcps = vec![cu_mcp];
        let enabled_cands = c.filtered_candidates();
        assert!(enabled_cands.iter().all(|i| i.disabled_hint.is_none()));

        // 3. `@` section ordering: subagents -> files -> sessions.
        c.edit.replace_text("@");
        let mention_sections: Vec<&str> = {
            let mut v = Vec::new();
            for item in c.filtered_candidates() {
                if v.last().copied() != Some(item.section_id) {
                    v.push(item.section_id);
                }
            }
            v
        };
        assert_eq!(mention_sections, vec!["subagents", "files", "sessions"]);
    }

    #[test]
    fn adjacent_inline_skill_pills_duplicate_backspace_and_fullwidth_dollar() {
        let mut c = ComposerState {
            available_skills: vec![
                sample_skill(
                    "managed-global:computer-use",
                    "computer-use",
                    "桌面控制",
                    SkillSource::ManagedGlobal {},
                ),
                sample_skill(
                    "managed-global:browser-use",
                    "browser-use",
                    "浏览器控制",
                    SkillSource::ManagedGlobal {},
                ),
            ],
            ..Default::default()
        };

        // 1. Fullwidth dollar `＄` (\u{FF04}) triggers Skill and honors anti-false-trigger guards.
        c.edit.replace_text("使用 \u{FF04}com");
        let fw_trig = c.active_trigger().expect("fullwidth ＄ must trigger Skill");
        assert_eq!(fw_trig.kind, TriggerKind::Skill);
        assert_eq!(fw_trig.query, "com");
        for bad in ["\u{FF04}100", "\u{FF04}\u{FF04}", "\u{FF04}HOME"] {
            c.edit.replace_text(bad);
            assert!(
                c.active_trigger().is_none(),
                "{bad:?} must not trigger skill popup"
            );
        }

        // 2. Tightly adjacent inline pills (`[computer-use][browser-use]` with zero separating space)
        //    serialize with a separating space and round-trip cleanly into two inline pills.
        c.edit.clear();
        c.inline_skill_meta.insert(
            "skill:managed-global:computer-use".into(),
            SkillRef {
                id: "managed-global:computer-use".into(),
                name: "computer-use".into(),
            },
        );
        c.inline_skill_meta.insert(
            "skill:managed-global:browser-use".into(),
            SkillRef {
                id: "managed-global:browser-use".into(),
                name: "browser-use".into(),
            },
        );
        c.edit
            .insert_pill("skill:managed-global:computer-use", "computer-use");
        c.edit
            .insert_pill("skill:managed-global:browser-use", "browser-use");
        assert_eq!(c.edit.text, "computer-usebrowser-use");
        let payload = c
            .build_submission_payload()
            .expect("adjacent pills payload");
        assert_eq!(payload.body, "$computer-use $browser-use");
        assert_eq!(payload.skill_refs.len(), 2);

        // Restoring the serialized string reconstructs both inline pills with zero pending_skills.
        c.restore_message_with_inline_skills(&payload.body, &payload.skill_refs);
        assert!(c.pending_skills.is_empty());
        assert_eq!(c.edit.pills().count(), 2);

        // 3. Duplicate inline skill pill: deleting 1 keeps 1 SkillRef; deleting both leaves 0.
        let bs = KeyEvent {
            key: Key::Backspace,
            mods: rune::Mods::default(),
        };
        c.clear_draft();
        c.edit.replace_text("$com");
        assert!(c.apply_candidate("skill:managed-global:computer-use"));
        c.edit.insert("$com");
        assert!(c.apply_candidate("skill:managed-global:computer-use"));
        assert_eq!(c.edit.pills().count(), 2);
        let dup_payload = c.build_submission_payload().unwrap();
        assert_eq!(dup_payload.skill_refs.len(), 1);
        assert_eq!(dup_payload.body, "$computer-use $computer-use");

        // Remove trailing space + second pill -> 1 pill and 1 SkillRef remain.
        c.edit.key(&bs, None);
        c.edit.key(&bs, None);
        assert_eq!(c.edit.pills().count(), 1);
        let one_left = c.build_submission_payload().unwrap();
        assert_eq!(one_left.skill_refs.len(), 1);
        assert_eq!(one_left.body, "$computer-use");

        // Remove space + first pill -> 0 pills and empty submission rejected.
        c.edit.key(&bs, None);
        c.edit.key(&bs, None);
        assert_eq!(c.edit.pills().count(), 0);
        assert!(c.build_submission_payload().is_none());
    }

    #[test]
    fn empty_dollar_and_slash_skill_lists_prioritize_official_builtin_skills_first() {
        let mut codex_aaa = sample_skill(
            "ext:codex:aaa",
            "aaa",
            "External Codex skill that sorts first alphabetically",
            SkillSource::ExternalUser {
                cli: "codex".into(),
                path: None,
            },
        );
        codex_aaa.pack = Some("codex".into());

        let mut claude_aaa = sample_skill(
            "ext:claude:aaa-helper",
            "aaa-helper",
            "External Claude plugin skill",
            SkillSource::ExternalUser {
                cli: "claude-plugin".into(),
                path: None,
            },
        );
        claude_aaa.pack = Some("aaa-pack".into());

        let local_aaa = sample_skill(
            "managed-global:aaa-local",
            "aaa-local",
            "User managed global skill",
            SkillSource::ManagedGlobal {},
        );
        let tester = sample_skill(
            "managed-global:web-gui-tester",
            "web-gui-tester",
            "端到端 GUI 自动化测试专家",
            SkillSource::ManagedGlobal {},
        );
        let browser = sample_skill(
            "managed-global:browser-use",
            "browser-use",
            "控制内置浏览器与网页标签",
            SkillSource::ManagedGlobal {},
        );
        let computer = sample_skill(
            "managed-global:computer-use",
            "computer-use",
            "控制本机桌面应用，支持虚拟鼠标指针与实时预览",
            SkillSource::ManagedGlobal {},
        );

        let mut c = ComposerState {
            available_skills: vec![codex_aaa, claude_aaa, local_aaa, tester, browser, computer],
            ..Default::default()
        };

        // Empty `$` query lists `computer-use` -> `browser-use` -> `web-gui-tester` ahead of external packs.
        c.edit.replace_text("$");
        let dollar_ids: Vec<String> = c
            .filtered_candidates()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(
            dollar_ids,
            vec![
                "skill:managed-global:computer-use",
                "skill:managed-global:browser-use",
                "skill:managed-global:web-gui-tester",
                "skill:ext:claude:aaa-helper",
                "skill:ext:codex:aaa",
                "skill:managed-global:aaa-local",
            ]
        );

        // Empty `/` query also places official built-in skills first inside the `skills` section.
        c.edit.replace_text("/");
        let slash_skill_ids: Vec<String> = c
            .filtered_candidates()
            .into_iter()
            .filter(|item| item.section_id == "skills")
            .map(|item| item.id)
            .collect();
        assert_eq!(
            slash_skill_ids,
            vec![
                "skill:managed-global:computer-use",
                "skill:managed-global:browser-use",
                "skill:managed-global:web-gui-tester",
                "skill:ext:claude:aaa-helper",
                "skill:ext:codex:aaa",
                "skill:managed-global:aaa-local",
            ]
        );
    }
}
