//! Clipboard, drop and picker images share one paste operation. Nothing is
//! inserted into the Markdown until the host acknowledges the real filename.
use super::{
    chrome,
    state::{KbTabKind, KbTabState},
};
use crate::{
    composer::path_looks_like_image,
    host_bridge::BridgeCommand,
    state::{DesktopState, PrimaryNav},
    ui::{icons, settings::quiet_text_btn, theme::PigcodeTheme},
};
use pigcode_kb::{DocSelection, ViewMode};
use pigcode_protocol::kb::KbId;
use rune::{ClipboardContent, El, FileDialogOptions, FileHandle, Tx, icon, row, text};
use sha2::{Digest, Sha256};

pub(super) struct ImageInsert {
    selection: DocSelection,
    body: [u8; 32],
    count: usize,
    markdown: Option<String>,
    confirm: bool,
}

fn selection(tab: &KbTabState) -> DocSelection {
    tab.editor
        .selection
        .unwrap_or_else(|| DocSelection::collapsed(tab.editor.doc.last_pos()))
}

fn writable(tab: &KbTabState) -> bool {
    tab.kind == KbTabKind::Note
        && tab.editor.view_mode != ViewMode::Reading
        && tab.editor.active_edit.preedit().is_none()
        && tab.editor.active_table_cell.is_none()
        && !tab.source_missing
        && tab.conflict.is_none()
        && tab.pending_rename.is_none()
}

impl DesktopState {
    pub(super) fn kb_pick_images(&mut self, pane: usize, tx: &mut Tx) {
        self.kb.pane_more_menu_open = None;
        self.kb_focus_pane(pane);
        let Some(id) = self.kb.pane_active_tab(pane).map(|tab| tab.id.clone()) else {
            return;
        };
        let options = FileDialogOptions {
            title: "选择要插入笔记的图片".into(),
            ..Default::default()
        }
        .filter("图片", &["png", "jpg", "jpeg", "webp", "gif"]);
        tx.pick_files(
            options,
            move |s: &mut DesktopState, result, tx| match result {
                Ok(Some(handles)) => s.kb_insert_images(&id, handles, tx),
                Ok(None) => {}
                Err(reason) => s.show_toast(format!("无法打开图片选择器，{reason}")),
            },
        );
    }
    pub(crate) fn kb_paste_images(&mut self, content: &ClipboardContent, tx: &mut Tx) -> bool {
        if self.nav != PrimaryNav::KnowledgeBase
            || self.kb.settings_open
            || self.kb.has_open_overlay()
            || self.palette.open
        {
            return false;
        }
        let Some(tab) = self.kb.focused_tab().filter(|t| t.kind == KbTabKind::Note) else {
            return false;
        };
        let id = tab.id.clone();
        let files = if !content.files().is_empty() {
            content
                .files()
                .iter()
                .filter(|p| path_looks_like_image(p))
                .map(FileHandle::from_path)
                .collect::<Vec<_>>()
        } else if let Some(image) = content.image() {
            let name = chrono::Local::now()
                .format("粘贴图片 %Y-%m-%d %H-%M-%S.png")
                .to_string();
            vec![FileHandle::from_bytes(name, image.png().to_vec())]
        } else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        self.kb_insert_images(&id, files, tx);
        true
    }

    pub(super) fn kb_insert_images(&mut self, id: &str, files: Vec<FileHandle>, tx: &mut Tx) {
        if files.is_empty() {
            self.show_toast("请选择 PNG、JPEG、WebP 或 GIF 图片");
            return;
        }
        let Some(tab) = self.kb.tab_by_id(id) else {
            self.show_toast("原笔记已关闭，未插入图片");
            return;
        };
        if !writable(tab) {
            self.show_toast("请先返回可编辑的笔记正文，再插入图片");
            return;
        }
        if tab.upload.is_some() {
            self.show_toast("请先完成上一次图片插入");
            return;
        }
        if !self.live_mode {
            self.show_toast("连接主机后即可插入图片");
            return;
        }
        if self.kb_editor_sync_active_to_doc(id) {
            self.kb_mark_tab_dirty(id);
        }
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        tab.upload = Some(Box::new(ImageInsert {
            selection: selection(tab),
            body: Sha256::digest(tab.editor.doc.body_markdown()).into(),
            count: files.len(),
            markdown: None,
            confirm: false,
        }));
        let command = BridgeCommand::KbInsertImages {
            host_id: tab.host_id.clone(),
            kb_id: tab.kb_id.clone(),
            tab_id: id.to_owned(),
            files,
        };
        self.send_bridge(command);
        tx.instant();
    }

    pub(super) fn kb_images_uploaded(
        &mut self,
        id: &str,
        kb: &KbId,
        paths: Vec<String>,
        error: Option<String>,
    ) {
        let Some(tab) = self.kb.tab_by_id_mut(id).filter(|t| &t.kb_id == kb) else {
            return;
        };
        let Some(upload) = tab.upload.as_mut().filter(|u| u.markdown.is_none()) else {
            return;
        };
        if paths.is_empty() {
            tab.upload = None;
        } else {
            upload.count = paths.len();
            upload.markdown = Some(
                paths
                    .iter()
                    .map(|p| format!("![[{p}]]"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            self.kb_note_index_changed(kb, true);
        }
        if let Some(e) = error {
            self.kb.pending_exit = None;
            self.show_toast(if paths.is_empty() {
                format!("图片未插入，{e}")
            } else {
                format!("部分图片未插入，{e}")
            });
        }
    }

    pub(super) fn kb_poll_images(&mut self, tx: &mut Tx) -> bool {
        let ready: Vec<_> = self
            .kb
            .tabs
            .iter()
            .filter(|t| {
                t.upload
                    .as_ref()
                    .is_some_and(|up| up.markdown.is_some() && !up.confirm)
            })
            .map(|t| t.id.clone())
            .collect();
        for id in &ready {
            self.kb_apply_image(id, false, tx);
        }
        !ready.is_empty()
    }

    fn kb_apply_image(&mut self, id: &str, manual: bool, tx: &mut Tx) {
        let pane = self.kb.active_pane;
        let foreground = self.nav == PrimaryNav::KnowledgeBase
            && !self.kb.settings_open
            && !self.kb.has_open_overlay()
            && !self.palette.open
            && self.kb.focused_tab().is_some_and(|t| t.id == id)
            && (manual
                || tx.focused().is_none_or(|key| {
                    key == "kb-workspace-root"
                        || key.starts_with(&format!("kb-p{pane}-{id}-input-"))
                }));
        if self.kb_editor_sync_active_to_doc(id) {
            self.kb_mark_tab_dirty(id);
        }
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(upload) = tab.upload.as_ref() else {
            return;
        };
        let Some(markdown) = upload.markdown.as_deref() else {
            return;
        };
        let current = selection(tab);
        let same = current == upload.selection
            && <[u8; 32]>::from(Sha256::digest(tab.editor.doc.body_markdown())) == upload.body;
        if !writable(tab) || (!manual && !same) {
            if let Some(up) = tab.upload.as_mut() {
                up.confirm = true;
            }
            self.kb.pending_exit = None;
            if manual {
                self.show_toast("请先回到可编辑的正文位置");
            }
            return;
        }
        let sel = current;
        let ed = &mut tab.editor;
        let Some((from, to)) = ed.doc.normalize_selection(sel) else {
            return;
        };
        let before = if from.utf8_offset > 0 { "\n" } else { "" };
        let after = if ed
            .doc
            .block(to.block_id)
            .is_some_and(|b| to.utf8_offset < b.raw.len())
        {
            "\n"
        } else {
            "\n\n"
        };
        let insert = format!("{before}{markdown}{after}");
        let Ok(pos) = ed.doc.replace_selection(sel, &insert) else {
            if let Some(up) = tab.upload.as_mut() {
                up.confirm = true;
            }
            self.kb.pending_exit = None;
            return;
        };
        ed.bump_structure();
        ed.load_active_block_internal(pos.block_id, pos.utf8_offset, pos.utf8_offset);
        ed.active_edit.focused = foreground;
        ed.popup_armed = false;
        tab.upload = None;
        self.kb_mark_tab_dirty(id);
        if foreground {
            let key = super::editor::active_input_key(pane, id, pos.block_id);
            tx.focus_when_shown(key, false);
            tx.scroll_into_view_in(
                format!("kb-p{pane}-{id}-viewport"),
                super::editor::block_row_key(pane, id, pos.block_id),
            );
        }
        tx.instant();
    }
}

pub(super) fn status(tab: &KbTabState, pane: usize, t: &PigcodeTheme) -> Option<El> {
    let upload = tab.upload.as_ref()?;
    let name = if upload.confirm {
        format!("{} 张图片已保存，正文位置已改变", upload.count)
    } else {
        format!("正在插入 {} 张图片…", upload.count)
    };
    let mut bar = row()
        .key(format!("kb-image-status-p{pane}"))
        .w_full()
        .min_h(36.)
        .px(14.)
        .gap(7.)
        .center_y()
        .child(
            icon(&icons::FILE_IMAGE, 14.)
                .color(t.text_secondary)
                .a11y_hidden(),
        )
        .child(
            text(name)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.)
                .min_w(0.)
                .shrink()
                .wrap_anywhere(),
        );
    if upload.confirm {
        let id = tab.id.clone();
        let cancel = id.clone();
        bar = bar
            .child(quiet_text_btn(
                format!("kb-image-cancel-p{pane}"),
                "仅保留文件",
                t.text_secondary,
                t,
                move |s| {
                    if let Some(t) = s.kb.tab_by_id_mut(&cancel) {
                        t.upload = None;
                    }
                },
            ))
            .child(chrome::control(
                rune::el()
                    .key(format!("kb-image-insert-p{pane}"))
                    .role("button")
                    .label("在当前光标处插入图片")
                    .px(8.)
                    .h(28.)
                    .center()
                    .child(text("插入此处").font(t.ty_caption).color(t.text_primary))
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_focus_pane(pane);
                        s.kb_apply_image(&id, true, tx);
                    }),
                false,
                t,
            ));
    }
    Some(bar)
}
