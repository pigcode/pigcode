//! Only locators and UI state cross the preferences boundary. Files and
//! named views are re-read through the host, including on "reopen closed".
use super::*;
use crate::ui::kb::state::Reference;
use pigcode_kb::ViewMode;
use pigcode_protocol::kb::KbViewLayout;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SavedTab {
    pub(super) host: HostId,
    pub(super) library: KbId,
    pinned: bool,
    page: Page,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Page {
    Note {
        key: String,
        path: String,
        mode: ViewMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_signature: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        search_reader: bool,
        y: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row: Option<ReadingRow>,
        expanded: bool,
        caret: Option<Caret>,
    },
    Graph,
    LinkCheck,
    Tasks,
    View {
        slug: Option<String>,
        layout: KbViewLayout,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReadingRow {
    revision: u64,
    block: usize,
    top: i32,
}

impl ReadingRow {
    fn capture(tab: &KbTabState) -> Option<Self> {
        let ed = &tab.editor;
        if ed.scroll_y_cell.get() <= 0. {
            return None;
        }
        let (bid, offset) = if let Some(pending) = ed.resume_row {
            pending
        } else {
            let bid = ed.doc.block_by_index(ed.first_visible_content())?.id;
            let rect = ed.block_rects.get(&bid)?;
            let offset = rect[1] - ed.viewport_rect[1];
            if offset + rect[3] < -3. || offset > ed.viewport_rect[3] {
                return None;
            }
            (bid, offset)
        };
        Some(Self {
            revision: tab.revision,
            block: ed.doc.block_index(bid)?,
            top: offset.round() as i32,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Caret {
    revision: u64,
    block: usize,
    byte: usize,
}

impl SavedTab {
    pub(super) fn capture(tab: &KbTabState) -> Self {
        let ed = &tab.editor;
        let page = match &tab.kind {
            KbTabKind::Note => Page::Note {
                key: tab.note_key.clone(),
                path: tab.rel_path.clone(),
                mode: ed.view_mode,
                preview: tab.chapter_preview().map(|p| p.ordinal),
                preview_signature: tab.chapter_preview().map(|p| p.signature),
                search_reader: matches!(tab.reference, Some(Reference::Search)),
                y: ed.scroll_y_cell.get().round() as u32,
                row: ReadingRow::capture(tab),
                expanded: ed.frontmatter_expanded,
                caret: ed
                    .active_block
                    .and_then(|id| ed.doc.block_index(id))
                    .map(|block| Caret {
                        revision: tab.revision,
                        block,
                        byte: ed.active_edit.focus,
                    }),
            },
            KbTabKind::GlobalGraph => Page::Graph,
            KbTabKind::LinkCheck => Page::LinkCheck,
            KbTabKind::Tasks => Page::Tasks,
            KbTabKind::DataView { slug } => Page::View {
                slug: slug.clone(),
                layout: tab
                    .data_view
                    .as_ref()
                    .map_or(KbViewLayout::Table, |v| v.view.layout),
            },
        };
        Self {
            host: tab.host_id.clone(),
            library: tab.kb_id.clone(),
            pinned: tab.pinned,
            page,
        }
    }

    pub(super) fn matches_note(&self, kb: &KbId, target: &str) -> bool {
        &self.library == kb && matches!(&self.page,Page::Note{path,..} if path==target)
    }
    pub(super) fn matches_view(&self, kb: &KbId, target: &str) -> bool {
        &self.library == kb && matches!(&self.page,Page::View{slug:Some(slug),..} if slug==target)
    }

    pub(super) fn available(&self, kb: &KbWorkspaceState) -> bool {
        kb.kb_by_id(&self.library)
            .is_some_and(|lib| lib.host_id == self.host)
    }

    pub(super) fn read(&self) -> Option<KbPageRead> {
        match &self.page {
            Page::Note { key, path, .. } => Some(KbPageRead::Note {
                path: path.clone(),
                key: key.starts_with("nt_").then(|| key.clone()),
            }),
            Page::View { slug: Some(id), .. } => Some(KbPageRead::View(id.clone())),
            Page::Graph | Page::LinkCheck | Page::Tasks | Page::View { slug: None, .. } => None,
        }
    }

    pub(super) fn build(
        self,
        s: &mut DesktopState,
        content: Option<KbPageContent>,
    ) -> Option<KbTabState> {
        let name =
            s.kb.kb_by_id(&self.library)
                .filter(|kb| kb.host_id == self.host)?
                .name
                .clone();
        let id = format!("kbtab-{}", s.kb.next_tab_seq);
        let mut tab = match (self.page, content) {
            (
                Page::Note {
                    key,
                    path,
                    mode,
                    preview,
                    preview_signature,
                    search_reader,
                    y,
                    row,
                    expanded,
                    caret,
                },
                Some(KbPageContent::Note(detail)),
            ) => {
                // Stable IDs may follow a rename, path identities may not.
                if (key.starts_with("nt_") && detail.summary.note_key != key)
                    || (!key.starts_with("nt_") && detail.summary.rel_path != path)
                {
                    return None;
                }
                let mut tab = KbTabState::from_detail(id, self.host, self.library, *detail);
                if let Some(ordinal) = preview.filter(|_| mode == ViewMode::Reading && !self.pinned)
                {
                    tab.mark_chapter(ordinal, preview_signature);
                } else if search_reader && mode == ViewMode::Reading && !self.pinned {
                    tab.reference = Some(Reference::Search);
                }
                let ed = &mut tab.editor;
                ed.view_mode = mode;
                ed.frontmatter_expanded = expanded;
                ed.scroll_y_cell.set(y as f32);
                if let Some(row) = row
                    && row.revision == tab.revision
                    && let Some(b) = ed.doc.block_by_index(row.block)
                {
                    ed.resume_row = Some((b.id, row.top as f32));
                }
                if let Some(c) = caret
                    && c.revision == tab.revision
                    && mode != ViewMode::Reading
                    && let Some(block) = ed.doc.block_by_index(c.block)
                {
                    let (bid, byte) = (block.id, c.byte.min(block.raw.len()));
                    ed.load_active_block_internal(bid, byte, byte);
                    // Restoring a tab must never steal keyboard focus.
                    ed.active_edit.focused = false;
                }
                tab
            }
            (Page::Tasks, None) => KbTabState::new_tasks(id, self.host, self.library),
            (Page::LinkCheck, None) => KbTabState::new_link_check(id, self.host, self.library),
            (Page::Graph, None) => KbTabState::new_global_graph(id, self.host, self.library, &name),
            (Page::View { slug, layout }, content) => {
                let mut view = match (&slug, content) {
                    (Some(slug), Some(KbPageContent::View(view))) if &view.slug == slug => *view,
                    (None, None) => s.kb_default_all_notes_view(&self.library),
                    _ => return None,
                };
                let saved = view.clone();
                view.layout = layout;
                if layout == KbViewLayout::Board && view.group_by.is_none() {
                    view.group_by = Some("$folder".into());
                }
                let mut tab = KbTabState::new_data_view(id, self.host, self.library, slug, view);
                if let Some(dv) = tab.data_view.as_mut() {
                    dv.saved_definition = saved;
                }
                tab
            }
            _ => return None,
        };
        s.kb.next_tab_seq = s.kb.next_tab_seq.saturating_add(1);
        tab.pinned = self.pinned;
        Some(tab)
    }
}
