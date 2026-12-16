//! Position-aware edits to an existing Markdown manual. Never resolve a
//! heading by text alone, nor serialize the rest of the file through YAML.
use crate::{
    BlockKind, EngineError, NoteDetail, index::sha256_hex, parse_body_blocks, passage::heading,
    unified_diff,
};
use std::{ops::Range, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualSection {
    pub id: String,
    pub headings: Vec<String>,
    pub line: u32,
    pub context: String,
    /// Only the prose before the next heading. A child owns its own content.
    body: Range<usize>,
}

impl NoteDetail {
    pub fn manual_sections(&self) -> Vec<ManualSection> {
        let Some(prefix) = self.content.strip_suffix(&self.body) else {
            return Vec::new();
        };
        let mut at = prefix.len();
        let mut line = 1 + prefix.matches('\n').count() as u32;
        let mut path = Vec::<(u8, String)>::new();
        let mut out = Vec::<ManualSection>::new();
        for block in parse_body_blocks(&self.body) {
            let end = (at + block.raw.len() + 1).min(self.content.len());
            if let Some((level, title)) = heading(&block) {
                if let Some(previous) = out.last_mut() {
                    previous.body.end = at;
                }
                path.retain(|(parent, _)| *parent < level);
                path.push((level, title.to_owned()));
                let key = format!(
                    "{}\0{}\0{}\0{}",
                    self.note_key, self.revision, self.content_sha256, at
                );
                out.push(ManualSection {
                    id: sha256_hex(key.as_bytes()),
                    headings: path.iter().map(|(_, title)| title.clone()).collect(),
                    line,
                    context: String::new(),
                    body: end..self.content.len(),
                });
            }
            at = end;
            line += 1 + block.raw.matches('\n').count() as u32;
        }
        for section in &mut out {
            section.context = self.content[section.body.clone()]
                .trim()
                .chars()
                .take(144)
                .collect();
        }
        out
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ManualEdit<'a> {
    Append(&'a str),
    Replace(&'a str),
    /// Only an explicit user choice permits an append outside an identified section.
    End,
}

#[derive(Debug, Clone)]
pub struct ManualPlan {
    rel_path: String,
    note_key: String,
    revision: i64,
    before: String,
    after: Arc<str>,
}

fn invalid(message: &str) -> EngineError {
    EngineError::InvalidQuery(message.into())
}
fn changed() -> EngineError {
    invalid("原手册或章节已变化，请重新选择目标并核对差异。")
}

impl ManualPlan {
    fn new(note: &NoteDetail, next: String) -> Result<Self, EngineError> {
        if next == note.content {
            return Err(invalid("本次编辑没有产生变化。"));
        }
        Ok(Self {
            rel_path: note.rel_path.clone(),
            note_key: note.note_key.clone(),
            revision: note.revision,
            before: note.content_sha256.clone(),
            after: next.into(),
        })
    }
    pub fn content(&self) -> &str {
        &self.after
    }
    fn check(&self, note: &NoteDetail) -> Result<(), EngineError> {
        if note.note_key != self.note_key
            || note.rel_path != self.rel_path
            || note.revision != self.revision
            || note.content_sha256 != self.before
        {
            return Err(changed());
        }
        Ok(())
    }
    pub fn diff(&self, note: &NoteDetail) -> Result<(String, usize, usize), EngineError> {
        self.check(note)?;
        Ok(unified_diff(
            "原手册",
            &note.content,
            "更新后",
            &self.after,
            3,
        ))
    }
}

fn unfinished(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::CodeFence { closed: false, .. }
            | BlockKind::MermaidBlock { closed: false, .. }
            | BlockKind::MathBlock { closed: false, .. }
    )
}

impl NoteDetail {
    pub fn review_section(
        &self,
        edit: ManualEdit<'_>,
        text: &str,
    ) -> Result<ManualPlan, EngineError> {
        let input = text
            .trim_matches(['\r', '\n'])
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if input.trim().is_empty() || input.contains('\0') {
            return Err(invalid("请填写有效的更新内容。"));
        }
        for block in parse_body_blocks(&input) {
            if heading(&block).is_some() {
                return Err(invalid(
                    "请将更新中的标题改为加粗的文字，避免改变手册的章节层级。",
                ));
            }
            if unfinished(&block.kind) {
                return Err(invalid("请先闭合代码块或公式，避免影响后续章节。"));
            }
        }
        let nl = if self.content.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let input = input.replace('\n', nl);
        let range = match edit {
            ManualEdit::End => self.content.len()..self.content.len(),
            ManualEdit::Append(id) | ManualEdit::Replace(id) => {
                self.manual_sections()
                    .into_iter()
                    .find(|s| s.id == id)
                    .ok_or_else(changed)?
                    .body
            }
        };
        let mut output = self.content.clone();
        let old = &self.content[range.clone()];
        if matches!(edit, ManualEdit::Replace(_)) && !old.trim().is_empty() {
            let content = old.trim_matches(['\n', '\r']);
            let start = range.start + old.len() - old.trim_start_matches(['\r', '\n']).len();
            output.replace_range(start..start + content.len(), &input);
        } else {
            let prefix = &self.content[..range.end];
            if range.end == self.content.len()
                && parse_body_blocks(&self.body)
                    .iter()
                    .any(|b| unfinished(&b.kind))
            {
                return Err(invalid("原文末尾有未闭合的代码块或公式，请先修复手册。"));
            }
            let mut insert = String::new();
            if !prefix.is_empty() && !prefix.ends_with(nl) {
                insert.push_str(nl);
            }
            if !prefix.is_empty() && !prefix.strip_suffix(nl).is_some_and(|s| s.ends_with(nl)) {
                insert.push_str(nl);
            }
            insert.push_str(&input);
            if range.end < self.content.len() {
                insert.push_str(nl);
                // Preserve whether the next heading had a blank line before it.
                if prefix.strip_suffix(nl).is_some_and(|s| s.ends_with(nl)) {
                    insert.push_str(nl);
                }
            } else if prefix.ends_with('\n') {
                insert.push_str(nl);
            }
            output.insert_str(range.end, &insert);
        }
        // A document consisting only of a closing YAML fence can acquire its
        // first newline here. Check the actual YAML, not the body's offset.
        let old = crate::extract_frontmatter(&self.content);
        let new = crate::extract_frontmatter(&output);
        if old
            .as_ref()
            .map(|f| f.frontmatter.raw.trim_end_matches('\r'))
            != new
                .as_ref()
                .map(|f| f.frontmatter.raw.trim_end_matches('\r'))
        {
            return Err(invalid("本次操作不能改变手册的属性区。"));
        }
        ManualPlan::new(self, output)
    }
}

mod receipts;
pub use receipts::{ManualReceipt, ManualSaved, ManualWrite};

/// These labels are ordinary Markdown, not a stored permission or approval.
/// Only a contiguous group immediately following a passage can describe it.
pub(crate) fn supporting_field(raw: &str) -> bool {
    ["- 适用版本　", "- 依据　", "- 复测步骤　"]
        .iter()
        .any(|p| raw.starts_with(p))
}

/// Resolve metadata from verified bytes on every citation. The version on
/// one section must never leak into another, or be sent as extra model input.
pub fn passage_context(body: &str, index: u32) -> Option<(bool, Option<String>)> {
    let blocks = parse_body_blocks(body);
    let i = index as usize;
    let block = blocks.get(i)?;
    let conclusion = !supporting_field(&block.raw);
    let start = if conclusion {
        if !matches!(
            block.kind,
            BlockKind::Paragraph | BlockKind::ListItem { .. }
        ) {
            return None;
        }
        if !blocks.get(i + 1)?.raw.trim().is_empty() {
            return None;
        }
        i + 2
    } else {
        let mut at = i;
        while at > 0 && supporting_field(&blocks[at - 1].raw) {
            at -= 1;
        }
        at
    };
    let fields = blocks.get(start..)?;
    if !supporting_field(&fields.first()?.raw) {
        return None;
    }
    let version = fields
        .iter()
        .take_while(|b| supporting_field(&b.raw))
        .find_map(|b| b.raw.strip_prefix("- 适用版本　"))
        .map(|s| s.trim().chars().take(96).collect::<String>())
        .filter(|s| !s.is_empty());
    Some((conclusion, version))
}
