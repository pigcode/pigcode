//! In-app quick capture. The destination is bound when the overlay opens,
//! so a suspended draft cannot silently switch libraries.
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
use pigcode_protocol::{
    HostId,
    kb::{KbId, KbNoteCreateParams, KbNoteDetail, KbSummary},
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
    target: Option<(HostId, KbId)>,
    body: TextEdit,
    title: TextEdit,
    trigger: Option<String>,
    choosing: bool,
    discard: bool,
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
                if parsed.first().is_some_and(|b| {
                    matches!(
                        b.kind,
                        pigcode_kb::BlockKind::ListItem { task: Some(_), .. }
                    )
                }) {
                    line.to_owned()
                } else {
                    format!("- [ ] {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn hide(&mut self) {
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
    pub(crate) fn kb_open_capture(&mut self, as_task: bool, tx: &mut Tx) {
        if !self.kb_feature_enabled() {
            return;
        }
        self.kb.pending_exit = None;
        if !self.kb.capture.has_draft() {
            let Some(lib) = self.kb.active_kb().or_else(|| self.kb.kbs.first()) else {
                self.open_kb_workspace();
                self.show_toast("请先新建或挂载一个知识库");
                return;
            };
            self.kb.capture = Capture {
                task: as_task,
                target: Some((lib.host_id.clone(), lib.id.clone())),
                ..Default::default()
            };
        }
        self.kb.capture.trigger = tx.focused().map(str::to_owned);
        self.kb.capture.open = true;
        tx.focus_when_shown("kb-capture-body", false);
        tx.instant();
    }
    pub(crate) fn kb_capture_key(&mut self, ev: &KeyEvent, primary: bool, tx: &mut Tx) -> bool {
        let d = &mut self.kb.capture;
        if d.body.preedit().is_some() || d.title.preedit().is_some() {
            return false;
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
        let Some(kb) = d.destination(self) else {
            self.kb.capture.error = Some("原知识库暂时不可用，请检查连接或重新选择".into());
            return;
        };
        let params = KbNoteCreateParams {
            kb_id: kb.id.clone(),
            rel_path: self.kb_next_note_path(&kb.id, folder(kb), &d.stem()),
            title: None,
            note_type: None,
            body: d.contents(),
            properties: None,
            tags: Vec::new(),
            aliases: Vec::new(),
            source: None,
        };
        let host_id = kb.host_id.clone();
        self.kb.capture.busy = true;
        self.kb.capture.error = None;
        self.kb.capture.choosing = false;
        self.send_bridge(BridgeCommand::KbCapture { host_id, params });
    }

    pub(super) fn kb_capture_finished(
        &mut self,
        id: &KbId,
        result: Result<Box<KbNoteDetail>, String>,
    ) {
        if !self.kb.capture.busy
            || self
                .kb
                .capture
                .target
                .as_ref()
                .is_none_or(|(_, target)| target != id)
        {
            return;
        }
        self.kb.capture.busy = false;
        let note = match result {
            Ok(note) => note,
            Err(err) => {
                self.kb.capture.error = Some(format!("未能保存，内容已保留。{err}"));
                return;
            }
        };
        self.kb.capture = Capture::default();
        let path = note.summary.rel_path;
        self.show_toast(format!("已保存到「{path}」"));
        self.kb_refresh_kb_contents(id);
        self.kb_refresh_visible_views(id);
    }
}

fn destination_picker(s: &DesktopState, t: &PigcodeTheme) -> El {
    let capture = &s.kb.capture;
    let mut list = col().w_full().max_h(135.).gap(2.).scroll(ScrollSpec {
        stick_bottom: false,
    });
    for (idx, kb) in s.kb.kbs.iter().enumerate() {
        let target = (kb.host_id.clone(), kb.id.clone());
        let selected = capture.target.as_ref() == Some(&target);
        let host = s
            .host_meta(&kb.host_id.0)
            .map(|h| h.name.as_str())
            .unwrap_or("主机");
        let label = format!("{} · {host}", kb.name);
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
                    s.kb.capture.target = Some(target.clone());
                    s.kb.capture.choosing = false;
                    s.kb.capture.error = None;
                    tx.focus("kb-capture-body", false);
                    tx.instant();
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
                    s.kb.capture.task = task;
                    s.kb.capture.error = None;
                    tx.focus("kb-capture-body", false);
                    tx.instant();
                }),
            selected,
            t,
        ));
    }
    header = header.child(el().grow(1.)).child(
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
        .on_input_change(|s: &mut DesktopState, _| s.kb.capture.error = None)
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
                text("丢弃这份尚未保存的内容？")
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
                |s| s.kb.capture = Capture::default(),
            ));
    } else {
        footer = footer
            .child(destination)
            .child(el().grow(1.))
            .children(d.has_draft().then(|| {
                toolbar_button("kb-capture-discard", "丢弃草稿", &icons::TRASH, false, t)
                    .on_press(|s: &mut DesktopState| s.kb.capture.discard = true)
            }))
            .child(pill_primary_btn(
                "kb-capture-save",
                if d.busy {
                    "保存中…"
                } else if cfg!(target_os = "macos") {
                    "保存  ⌘↵"
                } else {
                    "保存  Ctrl ↵"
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
        .children(d.error.as_ref().map(|e| {
            text(e.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere()
                .max_lines(2)
        }))
        .children(d.choosing.then(|| destination_picker(s, t)))
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(footer);
    let mut card = col()
        .key("kb-capture-card")
        .role("dialog")
        .label("快速记录")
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
