//! In-app quick capture. The destination is bound when the overlay opens,
//! so a suspended draft cannot silently switch libraries.
mod drafts;
use super::chrome::{self, toolbar_button};
use crate::{
    host_bridge::BridgeCommand,
    state::DesktopState,
    ui::{
        icons,
        settings::{pill_primary_btn, quiet_text_btn},
        theme::PigcodeTheme,
    },
};
use drafts::drafts;
pub(super) use drafts::{draft_button, resume_button};
use pigcode_protocol::{
    HostId,
    kb::{KbCaptureParams, KbId, KbSummary},
};
use rune::{
    Color, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, hairline, icon, row, text,
};
use rune::{edit_access, text_input};

#[derive(Default)]
pub(crate) struct Capture {
    pub(crate) open: bool,
    pub(super) busy: bool,
    pub(super) error: Option<String>,
    task: bool,
    due_date: Option<String>,
    target: Option<(HostId, KbId)>,
    body: TextEdit,
    title: TextEdit,
    trigger: Option<String>,
    choosing: bool,
    discard: bool,
    restored: bool,
    // A content revision keeps its token through any number of reconnects.
    token: String,
    submitted: bool,
    waiting_for_disk: bool,
    first_submit: bool,
    direct_save: bool,
    browsing: bool,
}

impl Capture {
    pub(super) fn has_draft(&self) -> bool {
        !self.body.text.trim().is_empty()
            || !self.title.text.trim().is_empty()
            || self.body.preedit().is_some()
            || self.title.preedit().is_some()
    }
    fn destination<'a>(&self, s: &'a DesktopState) -> Option<&'a KbSummary> {
        let (host, id) = self.target.as_ref()?;
        s.kb.kbs.iter().find(|k| &k.id == id && &k.host_id == host)
    }
    fn stem(&self) -> String {
        let title = self.title.text.trim();
        let fallback = self
            .body
            .text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default();
        let value = if title.is_empty() {
            let fallback = fallback.trim_start_matches(['#', '-', '>', '*', '+', ' ']);
            ["[ ] ", "[x] ", "[X] "]
                .into_iter()
                .find_map(|prefix| fallback.strip_prefix(prefix))
                .unwrap_or(fallback)
        } else {
            title
        };
        let value = value.strip_suffix(".md").unwrap_or(value);
        let stem = value
            .chars()
            .filter(|ch| {
                !ch.is_control()
                    && !matches!(
                        ch,
                        '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '[' | ']'
                    )
            })
            .take(48)
            .collect::<String>();
        let clean = stem.trim().trim_matches('.').trim();
        if clean.is_empty() {
            chrono::Local::now()
                .format("速记 %Y-%m-%d %H-%M")
                .to_string()
        } else {
            clean.to_owned()
        }
    }
    fn contents(&self) -> String {
        if !self.task {
            return self.body.text.clone();
        }
        self.body
            .text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|line| {
                let parsed = pigcode_kb::parse_body_blocks(line);
                let task = if parsed.first().is_some_and(|b| {
                    matches!(
                        b.kind,
                        pigcode_kb::BlockKind::ListItem { task: Some(_), .. }
                    )
                }) {
                    line.to_owned()
                } else {
                    format!("- [ ] {line}")
                };
                let Some(due) = self.due_date.as_deref() else {
                    return task;
                };
                let label = pigcode_kb::parser::split_trailing_block_id(&task)
                    .map_or(task.as_str(), |(s, _)| s);
                if pigcode_kb::tasks::split_deadline(label).1.is_some() {
                    task
                } else {
                    pigcode_kb::tasks::with_task_date(&task, Some(due))
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn hide(&mut self) {
        if self.title.preedit().is_some() || self.body.preedit().is_some() {
            self.error = Some("请先完成输入法选词。".into());
            return;
        }
        if self.busy {
            return;
        }
        self.open = false;
        self.choosing = false;
        self.discard = false;
        self.error = None;
        if !self.has_draft() {
            *self = Self::default();
        }
    }
}

fn folder(kb: &KbSummary) -> &str {
    match &kb.manifest {
        Some(m) if !m.inbox.enabled => "",
        Some(m) => m.inbox.dir.trim().trim_matches('/'),
        None => "inbox",
    }
}

impl DesktopState {
    pub(super) fn kb_active_capture_draft(&self) -> Option<&super::local::Draft> {
        let kb = self.kb.active_kb()?;
        self.kb.local.draft(&kb.host_id, &kb.id)
    }

    fn kb_snapshot_capture(&mut self) {
        self.kb_store_capture(None);
    }
    fn kb_store_capture(&mut self, prior: Option<(HostId, KbId)>) {
        let d = &self.kb.capture;
        let Some((host, kb)) = d.target.clone() else {
            return;
        };
        if d.title.preedit().is_some() || d.body.preedit().is_some() || d.busy {
            return;
        }
        if d.has_draft() {
            let library = d
                .destination(self)
                .map(|k| k.name.clone())
                .or_else(|| self.kb.local.draft(&host, &kb).map(|d| d.library.clone()))
                .unwrap_or_default();
            self.kb.local.place(
                super::local::Draft {
                    host,
                    kb,
                    library,
                    token: d.token.clone(),
                    submitted: d.submitted,
                    title: d.title.text.clone(),
                    body: d.body.text.clone(),
                    task: d.task,
                    due_date: d.due_date.clone(),
                    anchor: d.body.anchor,
                    focus: d.body.focus,
                },
                prior,
            );
        } else {
            self.kb.local.remove(&host, &kb);
        }
    }
    pub(super) fn kb_blocked_capture_exit(&mut self, tx: &mut Tx) -> bool {
        let d = &self.kb.capture;
        let local = &self.kb.local;
        let mut reason = None;
        if d.busy {
            reason = Some("快速记录正在保存，请稍后退出。");
        } else if d.body.preedit().is_some() || d.title.preedit().is_some() {
            reason = Some("请先完成输入法选词，再关闭窗口。");
        } else if !local.drafts().is_empty()
            && (!local.autosave() || (!local.durable() && !local.saving()))
        {
            reason = Some(if local.autosave() {
                "本机草稿尚未保存。请重试，或将内容保存为笔记再退出。"
            } else {
                "已关闭自动保存。退出前请将草稿保存为笔记或丢弃。"
            });
            if !d.has_draft()
                && let Some(draft) = local.drafts().last()
            {
                self.kb_show_capture((draft.host.clone(), draft.kb.clone()), false, tx);
            }
        }
        if let Some(reason) = reason {
            self.kb.capture.open = true;
            self.kb.capture.error = Some(reason.into());
            tx.focus_when_shown("kb-capture-body", false);
            return true;
        }
        false
    }
    pub(super) fn kb_set_capture_date(&mut self, due: Option<String>) {
        if !self.kb.capture.open || !self.kb.capture.task || self.kb.capture.busy {
            return;
        }
        self.kb.capture.due_date = due;
        self.kb_capture_changed();
    }
    fn kb_capture_changed(&mut self) {
        self.kb_record_input();
        let d = &mut self.kb.capture;
        if d.busy || d.body.preedit().is_some() || d.title.preedit().is_some() {
            return;
        }
        if let Some((host, kb)) = d.target.as_ref()
            && self.kb.local.draft(host, kb).is_none_or(|prior| {
                prior.title != d.title.text
                    || prior.body != d.body.text
                    || prior.task != d.task
                    || prior.due_date != d.due_date
            })
        {
            d.error = None;
            d.restored = false;
            d.token = uuid::Uuid::new_v4().to_string();
            d.submitted = false;
        }
        self.kb_snapshot_capture();
    }

    fn kb_discard_capture(&mut self) {
        let local = &mut self.kb.local;
        if local.autosave() && local.can_write() {
            self.kb.capture.busy = true;
            local.discard(&self.kb.capture.token);
            self.kb_dispatch_capture();
            return;
        }
        if let Some((host, kb)) = &self.kb.capture.target {
            self.kb.local.remove(host, kb);
        }
        self.kb.capture = Capture::default();
    }

    pub(crate) fn kb_open_capture(&mut self, as_task: bool, tx: &mut Tx) {
        if !self.kb_feature_enabled() {
            return;
        }
        self.kb.pending_exit = None;
        let Some(lib) = self.kb.active_kb().or_else(|| self.kb.kbs.first()) else {
            if !self.kb.local.drafts().is_empty() {
                self.kb_open_drafts(tx);
            } else {
                self.open_kb_workspace();
                self.show_toast("请先新建或挂载一个知识库");
            }
            return;
        };
        self.kb_show_capture((lib.host_id.clone(), lib.id.clone()), as_task, tx);
    }

    pub(super) fn kb_open_drafts(&mut self, tx: &mut Tx) {
        if self.kb.capture.busy {
            return;
        }
        self.kb.pending_exit = None;
        self.kb.capture = Capture {
            open: true,
            browsing: true,
            trigger: tx.focused().map(str::to_owned),
            ..Default::default()
        };
        tx.instant();
    }
    fn kb_move_capture(&mut self, target: (HostId, KbId), tx: &mut Tx) {
        if self.kb.capture.busy {
            return;
        }
        self.kb.capture.choosing = false;
        if self.kb.capture.target.as_ref() != Some(&target) {
            if !self.kb.capture.has_draft() {
                self.kb_show_capture(target, self.kb.capture.task, tx);
                return;
            }
            if self.kb.local.draft(&target.0, &target.1).is_some() {
                self.kb.capture.error =
                    Some("目标库已有草稿。请先在「本机草稿」里处理那份记录。".into());
                return;
            }
            if self.kb.capture.title.preedit().is_some() || self.kb.capture.body.preedit().is_some()
            {
                self.kb.capture.error = Some("请先完成输入法选词。".into());
                return;
            }
            let prior = self.kb.capture.target.replace(target);
            self.kb.capture.token = uuid::Uuid::new_v4().to_string();
            self.kb.capture.submitted = false;
            self.kb.capture.error = None;
            self.kb_store_capture(prior);
        }
        tx.focus("kb-capture-body", false);
        tx.instant();
    }

    pub(super) fn kb_show_capture(&mut self, target: (HostId, KbId), as_task: bool, tx: &mut Tx) {
        if self.kb.capture.busy {
            return;
        }
        let trigger = if self.kb.capture.open {
            self.kb.capture.trigger.clone()
        } else {
            tx.focused().map(str::to_owned)
        };
        let mut d = Capture {
            task: as_task,
            token: uuid::Uuid::new_v4().to_string(),
            target: Some(target.clone()),
            ..Default::default()
        };
        if let Some(draft) = self.kb.local.draft(&target.0, &target.1) {
            d.token = draft.token.clone();
            d.submitted = draft.submitted;
            d.task = draft.task;
            d.due_date = draft.due_date.clone();
            d.title.replace_text(draft.title.clone());
            d.body.replace_text(draft.body.clone());
            d.body.anchor = pigcode_kb::clamp_to_char_boundary(
                &d.body.text,
                draft.anchor.min(d.body.text.len()),
            );
            d.body.focus = pigcode_kb::clamp_to_char_boundary(
                &d.body.text,
                draft.focus.min(d.body.text.len()),
            );
            d.restored = self.kb.local.recovered(&draft.token);
        }
        self.kb.capture = d;
        self.kb.capture.trigger = trigger;
        self.kb.capture.open = true;
        tx.focus_when_shown("kb-capture-body", false);
        tx.instant();
    }
    pub(crate) fn kb_capture_key(&mut self, ev: &KeyEvent, primary: bool, tx: &mut Tx) -> bool {
        let d = &mut self.kb.capture;
        if d.body.preedit().is_some() || d.title.preedit().is_some() {
            return false;
        }
        if d.busy {
            return true;
        }
        if ev.key == Key::Escape {
            if d.choosing {
                d.choosing = false;
            } else if d.discard {
                d.discard = false;
            } else {
                d.hide();
            }
            tx.instant();
            return true;
        }
        if d.browsing {
            return false;
        }
        if primary && matches!(ev.key, Key::Enter | Key::Command('s' | 'S')) {
            self.kb_save_capture();
            tx.instant();
            return true;
        }
        if primary && matches!(ev.key, Key::Command('w' | 'W')) {
            d.hide();
            tx.instant();
            return true;
        }
        false
    }
    fn kb_save_capture(&mut self) {
        let d = &self.kb.capture;
        if !d.open
            || d.busy
            || d.discard
            || d.body.preedit().is_some()
            || d.title.preedit().is_some()
        {
            return;
        }
        if d.body.text.trim().is_empty() {
            self.kb.capture.error = Some("请输入要保存的内容".into());
            return;
        }
        if d.destination(self).is_none() {
            self.kb.capture.error = Some("原知识库暂时不可用，请检查连接或重新选择".into());
            return;
        }
        // If an earlier write failed, the user can explicitly choose the
        // direct action shown alongside its warning. A new failure must not
        // silently bypass the local commit barrier.
        self.kb.capture.first_submit = !d.submitted;
        self.kb.capture.direct_save = self.kb.local.error.is_some();
        self.kb.capture.submitted = true;
        // The submission token must reach disk before the note can exist.
        self.kb_snapshot_capture();
        let d = &mut self.kb.capture;
        d.busy = true;
        d.waiting_for_disk = true;
        d.error = None;
        d.choosing = false;
        self.kb_dispatch_capture();
    }

    pub(super) fn kb_dispatch_capture(&mut self) {
        let d = &self.kb.capture;
        if self.kb.local.saving() {
            return;
        }
        if d.busy && d.discard {
            if self.kb.local.durable() {
                self.kb.capture = Capture::default();
            } else {
                let d = &mut self.kb.capture;
                d.busy = false;
                d.discard = false;
                d.error = Some("丢弃失败，已保留原草稿。请检查可用空间后再试。".into());
            }
            return;
        }
        if !d.waiting_for_disk {
            return;
        }
        if self.kb.local.autosave() && !self.kb.local.durable() && !d.direct_save {
            let d = &mut self.kb.capture;
            d.busy = false;
            d.waiting_for_disk = false;
            d.submitted = !d.first_submit;
            d.error = Some("尚未提交。请先重试本机保存，或选择直接存入知识库。".into());
            return;
        }
        let Some(kb) = d.destination(self) else {
            let d = &mut self.kb.capture;
            d.busy = false;
            d.waiting_for_disk = false;
            d.error = Some("原知识库暂时不可用，草稿仍保留。".into());
            return;
        };
        let stem = d.stem();
        let command = BridgeCommand::KbCapture {
            host_id: kb.host_id.clone(),
            legacy_path: d
                .first_submit
                .then(|| self.kb_next_note_path(&kb.id, folder(kb), &stem)),
            params: KbCaptureParams {
                kb_id: kb.id.clone(),
                capture_id: d.token.clone(),
                stem: Some(stem),
                body: Some(d.contents()),
            },
        };
        self.kb.capture.waiting_for_disk = false;
        self.send_bridge(command);
    }

    pub(super) fn kb_check_receipts(&self, host: &HostId) {
        for draft in self
            .kb
            .local
            .drafts()
            .iter()
            .filter(|d| d.submitted && &d.host == host)
        {
            if !self
                .kb
                .kbs
                .iter()
                .any(|k| k.id == draft.kb && k.host_id == draft.host)
            {
                continue;
            }
            self.send_bridge(BridgeCommand::KbCapture {
                host_id: host.clone(),
                legacy_path: None,
                params: KbCaptureParams {
                    kb_id: draft.kb.clone(),
                    capture_id: draft.token.clone(),
                    stem: None,
                    body: None,
                },
            });
        }
    }

    pub(super) fn kb_capture_finished(
        &mut self,
        host: &HostId,
        id: &KbId,
        token: &str,
        probe: bool,
        result: Result<Option<String>, String>,
    ) {
        if self
            .kb
            .local
            .draft(host, id)
            .is_none_or(|draft| draft.token != token)
        {
            return;
        }
        let current = self.kb.capture.token == token
            && self
                .kb
                .capture
                .target
                .as_ref()
                .is_some_and(|(h, k)| h == host && k == id);
        if probe && current && (self.kb.capture.busy || self.kb.capture.open) {
            return;
        }
        let path = match result {
            Ok(Some(path)) => path,
            _ if probe => return,
            other => {
                if current {
                    let d = &mut self.kb.capture;
                    d.busy = false;
                    d.error = Some(format!(
                        "未能确认保存，已保留内容。{}",
                        other.err().unwrap_or_default()
                    ));
                }
                return;
            }
        };
        let path = if self
            .kb
            .active_kb()
            .is_some_and(|k| &k.id == id && &k.host_id == host)
        {
            path
        } else if let Some(library) = self
            .kb
            .local
            .draft(host, id)
            .map(|d| d.library.as_str())
            .filter(|s| !s.is_empty())
        {
            format!("{library} / {path}")
        } else {
            path
        };
        self.kb.local.remove(host, id);
        if current {
            self.kb.capture = Capture::default();
        }
        self.show_toast(if probe {
            format!("已确认上次的记录保存在「{path}」")
        } else {
            format!("已保存到「{path}」")
        });
        self.kb_refresh_kb_contents(id);
        self.kb_refresh_visible_views(id);
    }
}

fn destination_picker(s: &DesktopState, t: &PigcodeTheme) -> El {
    let capture = &s.kb.capture;
    let mut list = col()
        .key("kb-capture-destinations")
        .w_full()
        .max_h(135.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (idx, kb) in s.kb.kbs.iter().enumerate() {
        let target = (kb.host_id.clone(), kb.id.clone());
        let selected = capture.target.as_ref() == Some(&target);
        let host = s
            .host_meta(&kb.host_id.0)
            .map(|h| h.name.as_str())
            .unwrap_or("主机");
        let label = if !selected && s.kb.local.draft(&kb.host_id, &kb.id).is_some() {
            format!("{} · {host} · 已有草稿", kb.name)
        } else {
            format!("{} · {host}", kb.name)
        };
        list = list.child(chrome::control(
            row()
                .w_full()
                .h(30.)
                .key(format!("kb-capture-target-{idx}"))
                .role("button")
                .checked(selected)
                .label(label.clone())
                .px(8.)
                .center_y()
                .gap(6.)
                .child(
                    icon(&super::ICON_BOOK_OPEN, 13.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(label)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.)
                        .min_w(0.),
                )
                .children(selected.then(|| {
                    icon(&icons::CHECK, 13.)
                        .color(t.text_secondary)
                        .a11y_hidden()
                }))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb_move_capture(target.clone(), tx);
                }),
            selected,
            t,
        ));
    }
    list
}

pub(crate) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let d = &s.kb.capture;
    if !d.open {
        return;
    }
    if d.browsing {
        drafts(s, t, layer);
        return;
    }
    let dest = d.destination(s);
    let folder_name = dest.map_or("", folder);
    let root = if folder_name.is_empty() {
        "根目录"
    } else {
        folder_name
    };
    let target = dest.map_or_else(
        || "重新选择知识库".into(),
        |kb| {
            let host = s
                .host_meta(&kb.host_id.0)
                .filter(|h| !h.is_local)
                .map(|h| format!("{} / ", h.name))
                .unwrap_or_default();
            format!("{host}{} / {root}", kb.name)
        },
    );
    let mut header = row().w_full().gap(4.).center_y().child(
        text("快速记录")
            .font(t.ty_ui_semibold)
            .color(t.text_primary)
            .mr(8.),
    );
    for (task, label, key) in [(false, "笔记", "note"), (true, "待办", "task")] {
        let selected = task == d.task;
        header = header.child(chrome::control(
            el().key(format!("kb-capture-{key}"))
                .role("button")
                .checked(selected)
                .label(label)
                .h(27.)
                .px(11.)
                .center()
                .child(text(label).font(t.ty_caption).color(if selected {
                    t.text_primary
                } else {
                    t.text_secondary
                }))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    if s.kb.capture.busy {
                        return;
                    }
                    s.kb.capture.task = task;
                    s.kb_capture_changed();
                    tx.focus("kb-capture-body", false);
                    tx.instant();
                }),
            selected,
            t,
        ));
    }
    header = header.child(el().grow(1.));
    if d.body.preedit().is_some() || d.title.preedit().is_some() {
        header = header.child(
            text("等待输入法确认")
                .key("kb-capture-composing")
                .font(t.ty_small)
                .color(t.text_secondary),
        );
    } else if d.busy && d.discard {
        header = header.child(
            text("正在移除草稿…")
                .font(t.ty_small)
                .color(t.text_secondary),
        );
    } else if d.busy && !d.waiting_for_disk {
        header = header.child(
            text("提交中…")
                .key("kb-capture-submitting")
                .font(t.ty_small)
                .color(t.text_secondary),
        );
    }
    if !s.kb.local.autosave() && !d.busy {
        header = header.child(
            text("仅保留至本次退出")
                .key("kb-capture-session-only")
                .font(t.ty_small)
                .color(t.text_secondary),
        );
    } else if d.has_draft() && !d.busy && (s.kb.local.durable() || s.kb.local.saving()) {
        let (key, status) = if s.kb.local.saving() {
            ("kb-capture-saving", "正在保存草稿…")
        } else if d.restored {
            ("kb-capture-saved", "已恢复本机草稿")
        } else {
            ("kb-capture-saved", "草稿已保存在本机")
        };
        header = header.child(
            text(status)
                .key(key)
                .font(t.ty_small)
                .color(t.text_secondary)
                .shrink()
                .min_w(0.)
                .truncate(),
        );
    }
    header = header.child(
        toolbar_button(
            "kb-capture-close",
            "收起并保留草稿",
            &icons::CLOSE,
            false,
            t,
        )
        .on_press(|s: &mut DesktopState| s.kb.capture.hide()),
    );
    let title = text_input(&d.title, t.ty_ui_semibold)
        .single_line()
        .w_full()
        .key("kb-capture-title")
        .label("文件标题")
        .placeholder("标题（可选，默认取第一行）", t.text_muted)
        .color(t.text_primary)
        .caret(t.text_primary, t.selection_bg)
        .on_edit(edit_access(|s: &mut DesktopState| &mut s.kb.capture.title))
        .on_input_change(|s: &mut DesktopState, _| s.kb_capture_changed())
        .on_input_key(|s: &mut DesktopState, ev, tx| {
            if ev.key == Key::Enter && s.kb.capture.title.preedit().is_none() {
                tx.focus("kb-capture-body", false);
                true
            } else {
                false
            }
        });
    let body = text_input(&d.body, t.ty_ui)
        .w_full()
        .min_h(140.)
        .wrap_anywhere()
        .label("快速记录正文")
        .placeholder(
            if d.task {
                "一行一项，保存为 Markdown 复选框…"
            } else {
                "记下想法、链接或一段 Markdown…"
            },
            t.text_muted,
        )
        .color(t.text_primary)
        .caret(t.text_primary, t.selection_bg)
        .on_edit(edit_access(|s: &mut DesktopState| &mut s.kb.capture.body))
        .on_input_change(|s: &mut DesktopState, _| s.kb_capture_changed())
        .on_input_selection(|s: &mut DesktopState, _| s.kb_capture_changed())
        .key("kb-capture-body")
        .autofocus();
    let destination = chrome::control(
        row()
            .key("kb-capture-destination")
            .role("button")
            .label(format!("保存位置 {target}"))
            .help(target.clone())
            .min_w(0.)
            .shrink()
            .h(29.)
            .center_y()
            .gap(6.)
            .px(5.)
            .child(
                icon(&icons::FOLDER, 13.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(target)
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .min_w(0.)
                    .shrink()
                    .truncate(),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 11.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .on_press_tx(|s: &mut DesktopState, tx| {
                s.kb.capture.choosing = !s.kb.capture.choosing;
                tx.instant();
            }),
        d.choosing,
        t,
    );
    let mut footer = row().w_full().gap(6.).center_y();
    if d.discard {
        footer = footer
            .child(
                text("丢弃这份草稿？")
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.)
                    .min_w(0.)
                    .shrink(),
            )
            .child(quiet_text_btn(
                "kb-capture-keep",
                "继续写",
                t.text_secondary,
                t,
                |s| s.kb.capture.discard = false,
            ))
            .child(quiet_text_btn(
                "kb-capture-confirm",
                "丢弃草稿",
                t.danger,
                t,
                |s| s.kb_discard_capture(),
            ));
    } else {
        footer = footer
            .child(destination)
            .child(el().grow(1.))
            .children(
                d.task
                    .then(|| super::deadline::capture_button(d.due_date.clone(), t)),
            )
            .children(d.has_draft().then(|| {
                toolbar_button("kb-capture-discard", "丢弃草稿", &icons::TRASH, false, t)
                    .on_press(|s: &mut DesktopState| s.kb.capture.discard = true)
            }))
            .child(pill_primary_btn(
                "kb-capture-save",
                if d.busy {
                    "保存中…"
                } else if s.kb.local.error.is_some() {
                    "直接存入知识库"
                } else if cfg!(target_os = "macos") {
                    "存入知识库  ⌘↵"
                } else {
                    "存入知识库  Ctrl ↵"
                },
                t,
                |s| s.kb_save_capture(),
            ));
    }
    let inner = col()
        .w_full()
        .padding(18.)
        .gap(12.)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(el().w_full().h(29.).center_y().child(title))
        .child(
            col()
                .key("kb-capture-viewport")
                .w_full()
                .h(144.)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(body),
        )
        .children(s.kb.local.error.map(|error| {
            row()
                .key("kb-capture-storage-error")
                .w_full()
                .center_y()
                .gap(8.)
                .child(
                    text(error)
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap_anywhere()
                        .grow(1.)
                        .shrink()
                        .min_w(0.),
                )
                .children(s.kb.local.can_write().then(|| {
                    quiet_text_btn("kb-capture-retry", "重试", t.text_secondary, t, |s| {
                        s.kb.capture.error = None;
                        s.kb.local.retry();
                    })
                }))
        }))
        .children(d.error.as_ref().map(|e| {
            text(e.clone())
                .key("kb-capture-error")
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere()
                .max_lines(2)
        }))
        .children(d.choosing.then(|| destination_picker(s, t)))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer);
    mount_card(s, t, layer, "kb-capture-card", "快速记录", inner);
}

fn mount_card(
    s: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    key: &'static str,
    label: &'static str,
    inner: El,
) {
    let d = &s.kb.capture;
    let mut card = col()
        .key(key)
        .role("dialog")
        .label(label)
        .w(536.)
        .max_w(536.)
        .shrink()
        .min_h(0.)
        .radius(14.)
        .clip_rounded(14.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_ambient)
        .box_shadow(t.overlay_shadow_key)
        .modal(true, |s: &mut DesktopState| s.kb.capture.hide())
        .on_key_preview(|s: &mut DesktopState, ev, tx| {
            s.kb_capture_key(
                ev,
                if cfg!(target_os = "macos") {
                    ev.mods.cmd
                } else {
                    ev.mods.ctrl
                },
                tx,
            )
        })
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(if d.busy {
            inner.inert().opacity(0.7)
        } else {
            inner
        });
    if let Some(trigger) = &d.trigger {
        card = card.focus_return(trigger.clone());
    }
    layer.push(
        el().key("kb-capture-scrim")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.46 } else { 0.18 }))
            .on_press(|s: &mut DesktopState| s.kb.capture.hide())
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-capture-layer")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .padding(26.)
            .center()
            .child(card),
    );
}
