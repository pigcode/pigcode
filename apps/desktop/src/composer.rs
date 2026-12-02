//! Gate 1 PoC: Chinese IME + rich Composer (`TextEdit` pills + `@`/`/` `PopupList` + Preedit guards).

use std::ops::Range;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub id: u64,
    pub text: String,
    pub pills: Vec<String>,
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
    /// Dynamic `@` mention candidates synced from the active workspace's real file index.
    pub workspace_files: Vec<String>,
    /// Dynamic `@` mention candidates for recent sibling threads in the active project.
    pub project_threads: Vec<ThreadMentionRef>,
    /// Sticky multiline expansion matching `pigcode-electron/packages/ui-composer/src/composer-layout.ts`:
    /// once content wraps to 2+ lines or contains a newline/pill, stays expanded until emptied.
    pub wrapped: bool,
    /// Measured inner width of `composer_box` in logical pixels to prevent single-line crowding.
    pub last_box_width: f32,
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
            }],
            next_msg_id: 1,
            event_log: vec!["Composer 初始化完成（rich + pill + IME 保护就绪）".into()],
            submit_count: 0,
            blocked_during_preedit: 0,
            workspace_files: Vec::new(),
            project_threads: Vec::new(),
            wrapped: false,
            last_box_width: 580.0,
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

    /// Returns whether the composer has non-empty user text or inline `@` pills ready to send.
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.edit.text.trim().is_empty() || self.edit.pills().next().is_some()
    }

    /// Returns whether the composer card should render in two-row expanded layout (full-width
    /// editor above the bottom action bar) matching `pigcode-electron/packages/ui-composer/src/composer-layout.ts`.
    /// Stays expanded once wrapped until emptied, and automatically expands when the center column
    /// is too narrow for an uncrowded inline single-line layout.
    #[must_use]
    pub fn is_expanded(&self, tall: bool) -> bool {
        tall || self.wrapped
            || self.edit.pills().next().is_some()
            || self.edit.text.contains('\n')
            || (self.last_box_width > 0.0 && self.last_box_width < 660.0)
    }

    /// Updates sticky `wrapped` state from current editor text/pills (returns `true` if it changed).
    pub fn sync_wrap_state(&mut self) -> bool {
        let prev = self.wrapped;
        let is_empty = self.edit.text.is_empty() && self.edit.pills().next().is_none();
        if is_empty {
            self.wrapped = false;
        } else if self.edit.text.contains('\n') || self.edit.pills().next().is_some() {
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
        let is_empty = self.edit.text.is_empty() && self.edit.pills().next().is_none();
        if is_empty {
            self.wrapped = false;
        } else if line_height > 0.0 && height > line_height * 1.5 {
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
        if trimmed.is_empty() {
            return false;
        }
        let pills = self
            .edit
            .pills()
            .map(|(_, id)| id.to_owned())
            .collect::<Vec<_>>();
        let body = trimmed.to_owned();
        if body == "/clear" {
            self.messages.clear();
            self.edit.clear();
            self.push_log("执行 /clear");
            return true;
        }
        let id = self.next_msg_id;
        self.next_msg_id = self.next_msg_id.saturating_add(1);
        self.messages.push(SentMessage {
            id,
            text: body.clone(),
            pills: pills.clone(),
        });
        self.submit_count += 1;
        self.edit.clear();
        self.wrapped = false;
        self.popup_active = 0;
        self.popup_dismissed_at = None;
        self.push_log(format!(
            "已发送第 {} 条消息（{} 字符，{} 个引用）",
            self.submit_count,
            body.chars().count(),
            pills.len()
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
