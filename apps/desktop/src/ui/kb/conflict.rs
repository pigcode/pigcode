//! Keep the text visible while the user decides what to do. Build the
//! comparison only on request, from the current editor (which can change
//! after a failed save), and never act on a superseded comparison.
use std::{collections::BTreeMap, rc::Rc};

use rune::{El, col, icon, row, text};
use serde_json::Value;

use super::state::{KbConflictState, KbManageModal, KbTabState};
use crate::{
    state::DesktopState,
    ui::{
        icons,
        settings::{pill_primary_btn, pill_secondary_btn},
        theme::PigcodeTheme,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Copy,
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    id: String,
    path: String,
    local: (u64, u64),
    remote: u64,
    hash: String,
    properties: Rc<BTreeMap<String, Value>>,
    patch: Rc<str>,
    choice: Choice,
}

impl KbConflictState {
    pub(super) fn current(&self) -> bool {
        self.detail.current_revision >= self.notified_revision
    }
}

impl Review {
    fn new(tab: &KbTabState, conflict: &KbConflictState) -> Self {
        let remote = &conflict.detail.remote_note;
        let (mut patch, _, _) = pigcode_kb::unified_diff(
            "远端正文",
            &remote.body,
            "本地正文",
            &tab.editor.current_body_markdown(),
            3,
        );
        for (key, value) in &tab.pending_properties {
            let old = remote.properties.get(key).unwrap_or(&Value::Null);
            if old != value {
                let display = |val: &Value| {
                    if val.is_null() {
                        "未设置".into()
                    } else {
                        val.to_string()
                    }
                };
                patch.push_str(&format!(
                    "@@ 属性 · {key} @@\n-{}\n+{}\n",
                    display(old),
                    display(value)
                ));
            }
        }
        Self {
            id: tab.id.clone(),
            path: tab.rel_path.clone(),
            local: (tab.editor.structure_version, tab.editor.doc.version()),
            remote: conflict.detail.current_revision,
            hash: remote.content_sha256.clone(),
            properties: Rc::new(tab.pending_properties.clone()),
            patch: patch.into(),
            choice: Choice::Copy,
        }
    }

    fn valid(&self, tab: &KbTabState) -> bool {
        self.id == tab.id
            && self.path == tab.rel_path
            && self.local == (tab.editor.structure_version, tab.editor.doc.version())
            && *self.properties == tab.pending_properties
            && !tab.has_property_draft()
            && tab.upload.is_none()
            && !tab.source_missing
            && tab.save_in_flight_seq.is_none()
            && tab.conflict.as_ref().is_some_and(|c| {
                c.current()
                    && c.detail.current_revision == self.remote
                    && c.detail.remote_note.content_sha256 == self.hash
            })
    }

    fn apply(&self, s: &mut DesktopState) {
        s.kb.manage_modal = None;
        if !s.kb_prepare_note_save(&self.id) {
            return;
        }
        if !s.kb.focused_tab().is_some_and(|t| self.valid(t)) {
            s.show_toast("内容有更新，已保留本地修改，请重新查看差异");
            return;
        }
        match self.choice {
            Choice::Copy => s.kb_save_copy(&self.id),
            Choice::Local => s.kb_resolve_conflict_keep_local(&self.id),
            Choice::Remote => s.kb_resolve_conflict_use_remote(&self.id),
        }
    }
}

impl DesktopState {
    fn kb_review_conflict(&mut self, pane: usize, id: &str) {
        self.kb_focus_pane(pane);
        if !self.kb_prepare_note_save(id) {
            return;
        }
        let Some(tab) = self.kb.focused_tab().filter(|t| t.id == id) else {
            return;
        };
        let Some(conflict) = &tab.conflict else {
            return;
        };
        if tab.save_in_flight_seq.is_some() || tab.upload.is_some() {
            self.show_toast("请等待当前写入完成");
            return;
        }
        if tab.source_missing || !conflict.current() {
            self.show_toast("远端内容有变化，可先另存副本保留本地修改");
            return;
        }
        self.kb.manage_modal = Some(KbManageModal::ResolveConflict(Box::new(Review::new(
            tab, conflict,
        ))));
    }
}

pub(super) fn banner(tab: &KbTabState, pane: usize, width: f32, t: &PigcodeTheme) -> El {
    let id = &tab.id;
    let review = id.clone();
    let copy = id.clone();
    let saving = tab.save_in_flight_seq.is_some();
    let ready = !tab.source_missing && tab.conflict.as_ref().is_some_and(|c| c.current());
    let title = if saving {
        "正在保存副本…"
    } else if tab.source_missing {
        "原文件已移动或删除"
    } else if !ready {
        "远端已更新"
    } else if width < 475. {
        "版本冲突"
    } else {
        "版本冲突，已保留本地修改"
    };
    row()
        .key(format!("kb-conflict-banner-{id}"))
        .role("alert")
        .label(title)
        .w_full()
        .h(42.)
        .center_y()
        .px(if width < 400. { 8. } else { 14. })
        .gap(6.)
        .fill(t.warning.alpha(if t.dark { 0.13 } else { 0.09 }))
        .child(
            icon(&icons::ALERT_CIRCLE, 14.)
                .color(t.warning)
                .a11y_hidden(),
        )
        .child(
            text(title)
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .truncate(),
        )
        .children((!saving && ready).then(|| {
            pill_secondary_btn(
                format!("kb-conflict-review-{id}"),
                "查看差异",
                None,
                false,
                t,
                move |s| s.kb_review_conflict(pane, &review),
            )
            .h(27.)
        }))
        .children((!saving).then(|| {
            pill_primary_btn(
                format!("kb-conflict-save-copy-{id}"),
                "另存副本",
                t,
                move |s| {
                    s.kb_focus_pane(pane);
                    s.kb_save_copy(&copy);
                },
            )
            .h(27.)
        }))
}

pub(super) fn dialog(review: Review, height: f32, t: &PigcodeTheme) -> El {
    let mut options = row().w_full().center_y().gap(4.);
    for (key, label, choice) in [
        ("kb-conflict-copy", "两份都保留", Choice::Copy),
        ("kb-conflict-local", "保留本地", Choice::Local),
        ("kb-conflict-remote", "采用远端", Choice::Remote),
    ] {
        let selected = review.choice == choice;
        options = options.child(super::chrome::control(
            rune::el()
                .key(key)
                .role("button")
                .label(label)
                .checked(selected)
                .h(30.)
                .grow(1.)
                .center()
                .child(text(label).font(t.ty_caption).color(if selected {
                    t.text_primary
                } else {
                    t.text_secondary
                }))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    if let Some(KbManageModal::ResolveConflict(view)) = &mut s.kb.manage_modal {
                        view.choice = choice;
                    }
                    tx.instant();
                }),
            selected,
            t,
        ));
    }
    let (apply, explanation) = match review.choice {
        Choice::Copy => ("另存副本", "原笔记保留远端版本，本地修改另存为一篇新笔记。"),
        Choice::Local => ("覆盖远端", "将本地修改写入原笔记，覆盖远端正文。"),
        Choice::Remote => (
            "放弃本地修改",
            "将丢弃这篇笔记尚未保存的修改，使用远端版本。",
        ),
    };
    col()
        .w_full()
        .gap(12.)
        .child(
            text("处理版本冲突")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            text(review.path.clone())
                .font(t.ty_ui_medium)
                .color(t.text_body)
                .truncate()
                .help(&review.path),
        )
        .child(
            text(format!("− 远端版本 {}　+ 本地修改", review.remote))
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .child(
            super::diff::preview(
                format!("kb-diff-conflict-{}-{}", review.id, review.remote),
                &review.patch,
                t,
            )
            .max_h((height - 330.).clamp(64., 300.)),
        )
        .child(options)
        .child(
            text(explanation)
                .font(t.ty_caption)
                .color(if review.choice == Choice::Copy {
                    t.text_secondary
                } else {
                    t.danger
                })
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(8.)
                .center_y()
                .justify_end()
                .pt(5.)
                .child(
                    pill_secondary_btn("kb-conflict-cancel", "取消", None, false, t, |s| {
                        s.kb.manage_modal = None
                    })
                    .focusable(true)
                    .on_mount(|_: &mut DesktopState, tx| tx.focus("kb-conflict-cancel", false)),
                )
                .child(pill_primary_btn("kb-conflict-apply", apply, t, move |s| {
                    review.apply(s)
                })),
        )
}
