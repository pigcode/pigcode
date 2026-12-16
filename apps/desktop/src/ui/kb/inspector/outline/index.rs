//! Cache only the hierarchy. Ordinary text changes can change Markdown
//! line numbers, so ask the document for those when rendering a visible hit.
use super::{KbTabState, entry};
use pigcode_kb::{BlockId, BlockKind, DocumentBuffer};
use std::{
    cell::RefCell,
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};

#[derive(Default)]
pub(in crate::ui::kb) struct OutlineCache {
    rows: RefCell<Option<(u64, Rc<OutlineRows>)>>,
    folded: HashSet<BlockId>,
    pub(super) hovered: Option<BlockId>,
    pub(super) focused: Option<BlockId>,
}

pub(super) struct OutlineRows {
    pub query: String,
    pub indices: Vec<usize>,
    pub moves: Vec<(bool, bool)>,
    pub keys: u64,
    pub built_at: u64,
    pub levels: Vec<u8>,
    pub has_children: Vec<bool>,
    pub nested: bool,
    parents: Vec<Option<usize>>,
}

impl OutlineRows {
    pub fn ancestors(&self, mut ord: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::from_fn(move || {
            ord = self.parents.get(ord).copied().flatten()?;
            Some(ord)
        })
    }

    pub fn path(&self, tab: &KbTabState, ord: usize) -> String {
        let mut titles = self
            .ancestors(ord)
            .map(|p| entry(tab, p).1)
            .collect::<Vec<_>>();
        titles.reverse();
        titles.join(" / ")
    }

    pub fn filtering(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn build(tab: &KbTabState, folded: &HashSet<BlockId>) -> Self {
        let editor = &tab.editor;
        let doc = &editor.doc;
        let headings = doc.heading_indices();
        let n = headings.len();
        let mut rows = Self {
            query: editor.outline_query.text.clone(),
            indices: Vec::with_capacity(n),
            moves: vec![(false, false); n],
            levels: vec![0; n],
            has_children: vec![false; n],
            nested: false,
            parents: vec![None; n],
            keys: 0,
            built_at: doc.version(),
        };
        let query = rows.query.to_lowercase();
        let terms = query.split_whitespace().collect::<Vec<_>>();
        // Markdown has at most six levels. Retain the path, not a copy
        // of every possible breadcrumb. A jump can skip heading levels.
        let mut stack = Vec::<(u8, usize)>::with_capacity(6);
        let mut hidden_at = None;
        for (ord, &i) in headings.iter().enumerate() {
            let block = &doc.blocks()[i];
            let BlockKind::Heading { level, .. } = block.kind else {
                continue;
            };
            while stack.last().is_some_and(|&(prev, _)| prev > level) {
                stack.pop();
            }
            if let Some(&(peer_level, peer)) = stack.last()
                && peer_level == level
            {
                rows.moves[ord].0 = true;
                rows.moves[peer].1 = true;
                stack.pop();
            }
            if let Some(&(_, parent)) = stack.last() {
                rows.nested = true;
                rows.parents[ord] = Some(parent);
                rows.levels[ord] = stack.len() as u8;
                rows.has_children[parent] = true;
            }
            if terms.is_empty() {
                if hidden_at.is_none_or(|depth| level <= depth) {
                    rows.indices.push(ord);
                    hidden_at = folded.contains(&block.id).then_some(level);
                }
            } else {
                // At least one word must be in this title. Looking up a
                // parent by itself should not return its whole subtree.
                let title = entry(tab, ord).1.to_lowercase();
                if terms.iter().any(|word| title.contains(word))
                    && terms.iter().all(|word| {
                        title.contains(word)
                            || rows
                                .ancestors(ord)
                                .any(|parent| entry(tab, parent).1.to_lowercase().contains(word))
                    })
                {
                    rows.indices.push(ord);
                }
            }
            stack.push((level, ord));
        }
        let mut digest = DefaultHasher::new();
        rows.indices.hash(&mut digest);
        rows.filtering().hash(&mut digest);
        rows.keys = digest.finish();
        rows
    }
}

impl OutlineCache {
    pub(super) fn rows(&self, tab: &KbTabState) -> Rc<OutlineRows> {
        let doc = &tab.editor.doc;
        let mut cache = self.rows.borrow_mut();
        if let Some((version, rows)) = cache.as_mut()
            && rows.query == tab.editor.outline_query.text
            && (*version == doc.version()
                || doc
                    .single_block_edit_since(*version)
                    .is_some_and(|i| !matches!(doc.blocks()[i].kind, BlockKind::Heading { .. })))
        {
            *version = doc.version();
            return rows.clone();
        }
        let rows = Rc::new(OutlineRows::build(tab, &self.folded));
        *cache = Some((doc.version(), rows.clone()));
        rows
    }

    /// A single display update can include many keyboard events. Advance
    /// only across a verified, consecutive body edit. If a heading changed
    /// or an edit was missed the old version stays invalid.
    pub(in crate::ui::kb) fn edited_block(
        &mut self,
        doc: &DocumentBuffer,
        previous: u64,
        index: usize,
    ) {
        if let Some((version, _)) = self.rows.get_mut()
            && *version == previous
            && !matches!(doc.blocks()[index].kind, BlockKind::Heading { .. })
        {
            *version = doc.version();
        }
    }

    /// A reparse can give the first changed block's ID to a different
    /// heading. Keep unrelated branches collapsed across moves and undo.
    pub(in crate::ui::kb) fn structure_changed(&mut self, doc: &DocumentBuffer, previous: u64) {
        self.hovered = None;
        self.focused = None;
        self.rows.get_mut().take();
        if self.folded.is_empty() {
            return;
        }
        if let Some((_, changed)) = doc.changed_blocks_since(previous) {
            self.folded
                .retain(|&id| doc.block_index(id).is_some_and(|i| !changed.contains(&i)));
        } else {
            self.folded.clear();
        }
    }

    pub(super) fn is_folded(&self, id: BlockId) -> bool {
        self.folded.contains(&id)
    }

    pub(super) fn toggle(&mut self, id: BlockId) {
        if !self.folded.remove(&id) {
            self.folded.insert(id);
        }
        self.rows.get_mut().take();
    }

    pub(super) fn fold_all(&mut self, doc: &DocumentBuffer, rows: &OutlineRows, fold: bool) {
        self.folded.clear();
        if fold {
            for (ord, &i) in doc.heading_indices().iter().enumerate() {
                if rows.has_children[ord] {
                    self.folded.insert(doc.blocks()[i].id);
                }
            }
        }
        self.rows.get_mut().take();
    }

    pub(super) fn expose(&mut self, doc: &DocumentBuffer, rows: &OutlineRows, ord: usize) {
        for parent in rows.ancestors(ord) {
            let id = doc.blocks()[doc.heading_indices()[parent]].id;
            if self.folded.remove(&id) {
                self.rows.get_mut().take();
            }
        }
    }
}
