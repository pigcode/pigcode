//! Gate 1 PoC: Chinese IME + rich Composer (`TextEdit` pills + `@`/`/` `PopupList` + Preedit guards).

use std::ops::Range;

use rune::{Align, Color, El, Key, KeyEvent, Side, TextEdit, Tx, col, el, row, text};
use rune_kit::{
    Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, PopupItem, PopupList, TextArea,
};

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
    pub id: &'static str,
    pub label: &'static str,
    pub insert_text: &'static str,
    pub description: &'static str,
    pub kind: TriggerKind,
}

const FILE_CANDIDATES: &[CandidateItem] = &[
    CandidateItem {
        id: "file:crates/pigcode-host/src/lib.rs",
        label: "@crates/pigcode-host/src/lib.rs",
        insert_text: "@pigcode-host/lib.rs",
        description: "无界面宿主内核",
        kind: TriggerKind::Mention,
    },
    CandidateItem {
        id: "file:crates/pigcode-terminal/src/lib.rs",
        label: "@crates/pigcode-terminal/src/lib.rs",
        insert_text: "@pigcode-terminal/lib.rs",
        description: "PTY 与 alacritty_terminal 网格引擎",
        kind: TriggerKind::Mention,
    },
    CandidateItem {
        id: "file:apps/desktop/src/composer.rs",
        label: "@apps/desktop/src/composer.rs",
        insert_text: "@desktop/composer.rs",
        description: "中文 IME 与 Composer 交互",
        kind: TriggerKind::Mention,
    },
    CandidateItem {
        id: "file:apps/desktop/src/terminal_view.rs",
        label: "@apps/desktop/src/terminal_view.rs",
        insert_text: "@desktop/terminal_view.rs",
        description: "Rune GridRow 终端渲染器",
        kind: TriggerKind::Mention,
    },
    CandidateItem {
        id: "file:Cargo.toml",
        label: "@Cargo.toml",
        insert_text: "@Cargo.toml",
        description: "Workspace 根配置与 Rune Patch 锁定",
        kind: TriggerKind::Mention,
    },
];

const COMMAND_CANDIDATES: &[CandidateItem] = &[
    CandidateItem {
        id: "cmd:review",
        label: "/review",
        insert_text: "/review ",
        description: "审阅当前分支代码变更",
        kind: TriggerKind::Command,
    },
    CandidateItem {
        id: "cmd:plan",
        label: "/plan",
        insert_text: "/plan ",
        description: "切换计划模式并拆解实现步骤",
        kind: TriggerKind::Command,
    },
    CandidateItem {
        id: "cmd:checkpoint",
        label: "/checkpoint",
        insert_text: "/checkpoint ",
        description: "创建或恢复工作区检查点",
        kind: TriggerKind::Command,
    },
    CandidateItem {
        id: "cmd:clear",
        label: "/clear",
        insert_text: "/clear",
        description: "清空当前演示消息记录",
        kind: TriggerKind::Command,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    pub text: String,
    pub pills: Vec<String>,
}

pub struct ComposerState {
    pub edit: TextEdit,
    pub popup_active: usize,
    pub popup_dismissed_at: Option<usize>,
    pub messages: Vec<SentMessage>,
    pub event_log: Vec<String>,
    pub submit_count: usize,
    pub blocked_during_preedit: usize,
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
                text: "欢迎体验 Pigcode Rust + Rune 门禁 PoC。请在此用中文拼音输入法测试预编辑、选词、回删、@ 引用、/ 命令及 ⇧↵ 换行。".into(),
                pills: Vec::new(),
            }],
            event_log: vec!["Composer 初始化完成（rich + pill + IME 保护就绪）".into()],
            submit_count: 0,
            blocked_during_preedit: 0,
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
        if self.edit.pills().any(|(r, _)| r.start <= trigger_pos && trigger_pos < r.end) {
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

    pub fn filtered_candidates(&self) -> Vec<&'static CandidateItem> {
        let Some(trigger) = self.active_trigger() else {
            return Vec::new();
        };
        let pool = match trigger.kind {
            TriggerKind::Mention => FILE_CANDIDATES,
            TriggerKind::Command => COMMAND_CANDIDATES,
        };
        let q = trigger.query.to_lowercase();
        if q.is_empty() {
            return pool.iter().collect();
        }
        pool.iter()
            .filter(|item| {
                item.label.to_lowercase().contains(&q)
                    || item.description.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn sync_after_change(&mut self) {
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
        let Some(trigger) = self.active_trigger() else {
            return false;
        };
        let candidates = self.filtered_candidates();
        let Some(item) = candidates.into_iter().find(|c| c.id == id) else {
            return false;
        };

        match item.kind {
            TriggerKind::Mention => {
                self.edit
                    .replace_with_pill(trigger.range, item.id, item.insert_text);
                self.edit.insert(" ");
                self.push_log(format!("插入文件引用 Pill：{}", item.insert_text));
            }
            TriggerKind::Command => {
                if item.id == "cmd:clear" {
                    self.messages.clear();
                    self.edit.clear();
                    self.push_log("执行命令 /clear：已清空消息列表");
                } else {
                    self.edit.set_selection(trigger.range.start, trigger.range.end);
                    self.edit.insert(item.insert_text);
                    self.push_log(format!("选择命令：{}", item.label));
                }
            }
        }
        self.popup_active = 0;
        self.popup_dismissed_at = None;
        true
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
        self.messages.push(SentMessage {
            text: body.clone(),
            pills: pills.clone(),
        });
        self.submit_count += 1;
        self.edit.clear();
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
                    let chosen = candidates[self.popup_active.min(candidates.len() - 1)].id;
                    self.apply_candidate(chosen);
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

pub fn build_composer_pane<S: 'static>(
    k: &Kit,
    state: &ComposerState,
    layer: &mut Vec<El>,
    get: fn(&mut S) -> &mut ComposerState,
    on_blur_to_terminal: fn(&mut S, &mut Tx),
) -> El {
    let preedit_info = state
        .edit
        .preedit()
        .map(|(text, cursor)| format!("组合中: \"{text}\" (cursor={cursor:?})"))
        .unwrap_or_else(|| "空闲 (无未上屏态)".into());
    let pills_count = state.edit.pills().count();
    let trigger = state.active_trigger();
    let candidates = state.filtered_candidates();
    let popup_open = trigger.is_some() && !candidates.is_empty() && !state.is_composing();

    // Header + live IME telemetry badges
    let header = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text("门禁 1：中文 IME 与 Composer")
                .font(k.ty.ui_medium)
                .color(k.c.text_base),
        )
        .child(
            Badge::new(if state.is_composing() {
                "IME Preedit"
            } else {
                "IME Idle"
            })
            .variant(if state.is_composing() {
                BadgeVariant::Accent
            } else {
                BadgeVariant::Subtle
            })
            .build(k),
        )
        .child(
            Badge::new(format!("Pills: {pills_count}"))
                .variant(BadgeVariant::Neutral)
                .build(k),
        )
        .child(el().grow(1.0))
        .child(
            Button::new("聚焦右侧终端")
                .control_size(ControlSize::Regular)
                .variant(ButtonVariant::Ghost)
                .on_press_tx(move |s: &mut S, tx| on_blur_to_terminal(s, tx))
                .build(k),
        );

    // Telemetry strip
    let telemetry = col()
        .key("ime_telemetry")
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .child(
            text(format!(
                "IME 状态: {preedit_info} · Caret: {} B · 拦截 Preedit: {} · 已发送: {}",
                state.edit.focus, state.blocked_during_preedit, state.submit_count
            ))
            .font(k.ty.ui_compact)
            .color(k.c.text_muted)
            .wrap()
            .w_full(),
        )
        .child(
            text(
                state
                    .event_log
                    .last()
                    .map(String::as_str)
                    .unwrap_or("等待输入…"),
            )
            .font(k.ty.ui_compact)
            .color(k.c.text_faint)
            .wrap()
            .w_full(),
        );

    // Conversation timeline
    let mut timeline = col()
        .key("message_list")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .gap(8.0)
        .padding(10.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .scroll(rune::ScrollSpec { stick_bottom: true });

    for (idx, msg) in state.messages.iter().enumerate() {
        let mut bubble = col()
            .key(format!("msg_{idx}"))
            .w_full()
            .padding(10.0)
            .gap(4.0)
            .radius(k.radius.md)
            .fill(k.c.layer_02)
            .child(
                text(msg.text.clone())
                    .font(k.ty.body)
                    .color(k.c.text_base)
                    .wrap()
                    .w_full(),
            );
        if !msg.pills.is_empty() {
            let mut pill_row = row().w_full().gap(6.0).flex_wrap();
            for pill in &msg.pills {
                pill_row = pill_row.child(
                    Badge::new(pill.clone())
                        .variant(BadgeVariant::Accent)
                        .build(k),
                );
            }
            bubble = bubble.child(pill_row);
        }
        timeline = timeline.child(bubble);
    }

    // Anchored @ / / completion PopupList
    let popup_items: Vec<PopupItem> = candidates
        .iter()
        .map(|item| PopupItem::new(item.id, item.label).description(item.description))
        .collect();

    PopupList::<S>::new("composer_popup", "composer_box")
        .anchored("composer_box", Side::Top, Align::Start, 6.0)
        .open(popup_open)
        .width(380.0)
        .max_height(200.0)
        .items(popup_items)
        .active(Some(state.popup_active))
        .on_active(move |s: &mut S, idx| {
            get(s).popup_active = idx;
        })
        .on_choose(move |s: &mut S, id, _tx| {
            get(s).apply_candidate(id);
        })
        .on_close(move |s: &mut S| {
            let c = get(s);
            if let Some(t) = c.active_trigger() {
                c.popup_dismissed_at = Some(t.range.start);
            }
        })
        .build(k, layer);

    let send_btn = Button::new("发送 ↵")
        .control_size(ControlSize::Regular)
        .variant(ButtonVariant::Contrast)
        .on_press(move |s: &mut S| {
            get(s).submit();
        })
        .build(k);

    let editor = TextArea::new(&state.edit)
        .plain()
        .label("中文 IME Composer 输入框")
        .placeholder("输入中文拼音、@ 引用文件、/ 触发命令；⇧↵ 换行，↵ 发送…")
        .auto_grow(2, 6)
        .width(None)
        .trailing(send_btn)
        .on_edit(move |s: &mut S| &mut get(s).edit)
        .on_key(move |s: &mut S, ev, _tx| get(s).handle_key(ev))
        .on_change(move |s: &mut S, _tx| get(s).sync_after_change())
        .build(k);

    let composer_box = col()
        .key("composer_box")
        .w_full()
        .radius(k.radius.lg)
        .fill(k.c.layer_02)
        .border(
            1.0,
            if state.edit.focused {
                k.c.border_focus
            } else {
                k.c.border_base
            },
        )
        .child(editor)
        .child(
            row()
                .w_full()
                .px(10.0)
                .pb(8.0)
                .gap(10.0)
                .center_y()
                .child(
                    text("提示：输入 @ 弹出文件引用，/ 弹出命令；Preedit 态下 ↵/Esc/↑↓ 不会误触发")
                        .font(k.ty.small)
                        .color(k.c.text_faint)
                        .wrap()
                        .w_full(),
                ),
        );

    col()
        .key("composer_pane")
        .grow(1.0)
        .shrink()
        .min_w(320.0)
        .h_full()
        .padding(14.0)
        .gap(10.0)
        .fill(k.c.bg_base)
        .child(header)
        .child(telemetry)
        .child(timeline)
        .child(composer_box)
        .child(
            el().h(0.0).fill(Color::TRANSPARENT),
        )
}
