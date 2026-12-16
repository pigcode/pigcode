//! On-demand columns for saved boards. Keep only the ordered note keys and
//! group counts between requests. No file bodies, search text or card copies
//! are persisted. The caller must restart from page one after index changes.
use super::*;
use crate::{KbEngine, ulid::generate_ulid};
use std::{collections::VecDeque, time::Instant};

pub struct BoardPage {
    pub source_count: usize,
    pub result: ViewQueryResult,
    /// One continuation per returned group. Empty groups have no cursor.
    pub cursors: Vec<Option<String>>,
}

#[derive(Default)]
pub(crate) struct BoardCache(VecDeque<Snapshot>);
struct Snapshot {
    token: String,
    request: String,
    revision: (u64, i64),
    last_read: Instant,
    source_count: usize,
    matched: usize,
    columns: Vec<Column>,
}
struct Column {
    header: ViewGroup,
    keys: Vec<String>,
}

fn invalid() -> EngineError {
    EngineError::InvalidQuery("看板内容或筛选已变化，请刷新后继续。".into())
}

fn revision(index: &KbIndex) -> Result<(u64, i64), EngineError> {
    Ok((
        index.conn().total_changes(),
        index
            .conn()
            .query_row("PRAGMA data_version", [], |r| r.get(0))?,
    ))
}

fn contains(value: &Value, text: &str) -> bool {
    match value {
        Value::String(s) => s.to_lowercase().contains(text),
        Value::Array(values) => values.iter().any(|v| contains(v, text)),
        Value::Null => false,
        Value::Bool(b) => {
            if *b { "是" } else { "否" }.contains(text) || b.to_string().contains(text)
        }
        other => other.to_string().to_lowercase().contains(text),
    }
}
fn matches(rec: &NoteViewRecord, text: &str, view: &DataViewDef) -> bool {
    text.is_empty()
        || rec.title.to_lowercase().contains(text)
        || rec.rel_path.to_lowercase().contains(text)
        || rec.tags.iter().any(|t| t.to_lowercase().contains(text))
        || rec.properties.values().any(|v| contains(v, text))
        || view
            .columns
            .iter()
            .filter(|col| col.starts_with('$'))
            .any(|col| rec.resolve_field(col).is_some_and(|v| contains(&v, text)))
}

impl Snapshot {
    fn prepare(
        index: &KbIndex,
        view: &DataViewDef,
        schemas: &[NoteTypeSchema],
        text: &str,
        request: String,
    ) -> Result<Self, EngineError> {
        let group = view
            .group_by
            .as_deref()
            .filter(|g| !g.trim().is_empty())
            .ok_or_else(invalid)?;
        let revision = revision(index)?;
        let used = |field: &str| {
            view_uses_field(view, field)
                || !text.is_empty() && view.columns.iter().any(|c| c == field)
        };
        let mut records = load_view_records(
            index,
            view,
            !text.is_empty() || used("$tags"),
            used("$backlink_count"),
            used("$outlink_count"),
            !text.is_empty() || view_uses_frontmatter_property(view),
            None,
        )?;
        let now = Utc::now();
        if let Some(rule) = &view.filter {
            records.retain(|r| eval_filter(r, rule, now));
        }
        let source_count = records.len();
        records.retain(|r| matches(r, text, view));
        sort_records(&mut records, view);
        let matched = records.len();
        let groups = build_groups(&records, group, view, schemas, 0..0);
        let mut keys: HashMap<String, Vec<String>> = HashMap::new();
        for r in records {
            keys.entry(group_key(&r, group))
                .or_default()
                .push(r.note_key);
        }
        let columns = groups
            .into_iter()
            .map(|header| Column {
                keys: keys.remove(&header.key).unwrap_or_default(),
                header,
            })
            .collect();
        Ok(Self {
            token: generate_ulid(),
            request,
            revision,
            last_read: Instant::now(),
            source_count,
            matched,
            columns,
        })
    }

    fn read(
        &self,
        index: &KbIndex,
        view: &DataViewDef,
        limit: usize,
        at: Option<(usize, usize)>,
    ) -> Result<BoardPage, EngineError> {
        if self.revision != revision(index)? {
            return Err(invalid());
        }
        let mut windows = vec![];
        if let Some((i, start)) = at {
            let column = self.columns.get(i).ok_or_else(invalid)?;
            if start >= column.keys.len() {
                return Err(invalid());
            }
            windows.push((i, start, (start + limit).min(column.keys.len())));
        } else {
            // Allocate the first window round-robin so a large first column
            // cannot keep small groups off screen. Redistribute unused slots.
            let mut left = limit.min(self.matched);
            let mut ends = vec![0; self.columns.len()];
            while left > 0 {
                for (i, c) in self.columns.iter().enumerate() {
                    if ends[i] < c.keys.len() {
                        ends[i] += 1;
                        left -= 1;
                    }
                    if left == 0 {
                        break;
                    }
                }
            }
            windows.extend(ends.into_iter().enumerate().map(|(i, end)| (i, 0, end)));
        }
        let ids = windows
            .iter()
            .flat_map(|&(i, start, end)| {
                self.columns[i].keys[start..end].iter().map(String::as_str)
            })
            .collect::<Vec<_>>();
        let mut data = if ids.is_empty() {
            vec![]
        } else {
            load_view_records(index, view, false, false, false, true, Some(&ids))?
        };
        if data.len() != ids.len() {
            return Err(invalid());
        }
        hydrate_view_records(index, &mut data, true, true, true, false)?;
        let mut indexed = data
            .into_iter()
            .map(|r| (r.note_key.clone(), r))
            .collect::<HashMap<_, _>>();
        let mut groups = Vec::new();
        let mut cursors = Vec::new();
        let mut rows = Vec::with_capacity(ids.len());
        for (i, start, end) in windows {
            let c = &self.columns[i];
            let mut header = c.header.clone();
            for key in &c.keys[start..end] {
                let row = indexed
                    .remove(key)
                    .ok_or_else(invalid)?
                    .to_view_row(&view.columns);
                header.items.push(row.clone());
                rows.push(row);
            }
            groups.push(header);
            cursors.push((end < c.keys.len()).then(|| format!("{}:{i}:{end}", self.token)));
        }
        Ok(BoardPage {
            source_count: self.source_count,
            cursors,
            result: ViewQueryResult {
                slug: view.slug.clone(),
                name: view.name.clone(),
                layout: view.layout,
                columns: view.columns.clone(),
                total_count: self.matched,
                offset: at.map_or(0, |(_, offset)| offset),
                limit,
                rows,
                groups,
            },
        })
    }
}

impl KbEngine {
    /// A fresh query always re-evaluates the full view. Cursors are valid only
    /// for this library, view definition, temporary filter and index revision.
    pub fn board_page(
        &mut self,
        view: &DataViewDef,
        text: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<BoardPage, EngineError> {
        if view.layout != ViewLayout::Board || text.chars().count() > 256 {
            return Err(invalid());
        }
        let text = text.trim().to_lowercase();
        let request = crate::index::sha256_hex(&serde_json::to_vec(&(view, &text))?);
        let limit = limit.clamp(1, 200);
        self.boards
            .0
            .retain(|s| s.last_read.elapsed().as_secs() < 900);
        if let Some(cursor) = cursor {
            let mut parts = cursor.split(':');
            let token = parts.next().ok_or_else(invalid)?;
            let i = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(invalid)?;
            let start = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(invalid)?;
            if parts.next().is_some() {
                return Err(invalid());
            }
            let pos = self
                .boards
                .0
                .iter()
                .position(|s| s.token == token && s.request == request)
                .ok_or_else(invalid)?;
            let mut snapshot = self.boards.0.remove(pos).ok_or_else(invalid)?;
            snapshot.last_read = Instant::now();
            let result = snapshot.read(self.index(), view, limit, Some((i, start)));
            self.boards.0.push_back(snapshot);
            return result;
        }
        let snapshot = Snapshot::prepare(self.index(), view, &self.list_types()?, &text, request)?;
        let page = snapshot.read(self.index(), view, limit, None)?;
        if page.cursors.iter().any(Option::is_some) {
            let cache = &mut self.boards.0;
            while !cache.is_empty()
                && (cache.len() >= 8
                    || cache.iter().map(|s| s.matched).sum::<usize>() + snapshot.matched > 100_000)
            {
                cache.pop_front();
            }
            cache.push_back(snapshot);
        }
        Ok(page)
    }
}
