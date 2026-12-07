//! Declarative Data View query engine (`table`, `card`, `board` layouts).
//!
//! Evaluates JSON AST `FilterExpr` (`and`/`or`/`not`, 12 comparators), all 10 `$` computed
//! meta fields, multi-key sorting, Board/Card grouping, and pagination over `KbIndex`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::EngineError;
use crate::index::KbIndex;
use crate::meta::{
    DataViewDef, FilterCmp, FilterExpr, FilterGroupOp, NoteTypeSchema, SortDir, SortRule,
    ViewLayout,
};
use crate::ulid::normalize_folder_prefix;

/// Query execution options (pagination + optional timestamp anchor for deterministic tests).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewQueryOptions {
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_view_limit")]
    pub limit: usize,
    #[serde(default)]
    pub now_override: Option<DateTime<Utc>>,
}

fn default_view_limit() -> usize {
    200
}

/// A single row returned by a Data View query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewRow {
    pub note_key: String,
    pub rel_path: String,
    pub title: String,
    pub note_type: Option<String>,
    pub folder: String,
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub word_count: i64,
    pub backlink_count: usize,
    pub outlink_count: usize,
    /// Frontmatter properties + requested `$` computed columns.
    pub fields: Map<String, Value>,
}

/// A grouped bucket for `board` (or grouped `table`/`card`) views.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewGroup {
    pub key: String,
    pub label: String,
    pub color: Option<String>,
    pub items: Vec<ViewRow>,
}

/// Complete query result for a Data View.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewQueryResult {
    pub slug: String,
    pub name: String,
    pub layout: ViewLayout,
    pub columns: Vec<String>,
    pub total_count: usize,
    pub offset: usize,
    pub limit: usize,
    pub rows: Vec<ViewRow>,
    pub groups: Vec<ViewGroup>,
}

struct NoteViewRecord {
    note_key: String,
    rel_path: String,
    title: String,
    note_type: Option<String>,
    folder: String,
    tags: Vec<String>,
    created_at: String,
    updated_at: String,
    word_count: i64,
    backlink_count: usize,
    outlink_count: usize,
    properties: Map<String, Value>,
}

impl NoteViewRecord {
    /// Resolves either a built-in `$` computed meta field or a frontmatter property.
    fn resolve_field(&self, field: &str) -> Option<Value> {
        match field {
            "$title" => Some(Value::String(self.title.clone())),
            "$path" => Some(Value::String(self.rel_path.clone())),
            "$folder" => Some(Value::String(self.folder.clone())),
            "$type" => self.note_type.clone().map(Value::String),
            "$tags" => Some(Value::Array(
                self.tags.iter().cloned().map(Value::String).collect(),
            )),
            "$created_at" => Some(Value::String(self.created_at.clone())),
            "$updated_at" => Some(Value::String(self.updated_at.clone())),
            "$word_count" => Some(Value::Number(self.word_count.into())),
            "$backlink_count" => Some(Value::Number((self.backlink_count as u64).into())),
            "$outlink_count" => Some(Value::Number((self.outlink_count as u64).into())),
            other => self.properties.get(other).cloned(),
        }
    }

    fn to_view_row(&self, columns: &[String]) -> ViewRow {
        let mut fields = self.properties.clone();
        for col in columns {
            if col.starts_with('$')
                && let Some(v) = self.resolve_field(col)
            {
                fields.insert(col.clone(), v);
            }
        }
        ViewRow {
            note_key: self.note_key.clone(),
            rel_path: self.rel_path.clone(),
            title: self.title.clone(),
            note_type: self.note_type.clone(),
            folder: self.folder.clone(),
            tags: self.tags.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            word_count: self.word_count,
            backlink_count: self.backlink_count,
            outlink_count: self.outlink_count,
            fields,
        }
    }
}

/// Executes a declarative `DataViewDef` query against `index`.
pub fn execute_data_view(
    index: &KbIndex,
    view: &DataViewDef,
    schemas: &[NoteTypeSchema],
    options: &ViewQueryOptions,
) -> Result<ViewQueryResult, EngineError> {
    let now = options.now_override.unwrap_or_else(Utc::now);
    let limit = if options.limit == 0 { 200 } else { options.limit };

    let records = load_view_records(index, view)?;

    // Apply declarative AST filter.
    let mut matched: Vec<NoteViewRecord> = records
        .into_iter()
        .filter(|rec| {
            view.filter
                .as_ref()
                .is_none_or(|expr| eval_filter(rec, expr, now))
        })
        .collect();

    // Multi-key sort.
    if !view.sort.is_empty() {
        matched.sort_by(|a, b| compare_records(a, b, &view.sort));
    } else {
        matched.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
    }

    let total_count = matched.len();
    let paged_slice: Vec<&NoteViewRecord> = matched
        .iter()
        .skip(options.offset)
        .take(limit)
        .collect();

    let rows: Vec<ViewRow> = paged_slice
        .iter()
        .map(|rec| rec.to_view_row(&view.columns))
        .collect();

    // Build groups when `group_by` is configured (e.g. Board layout).
    let groups = if let Some(ref group_field) = view.group_by {
        build_groups(&matched, group_field, view, schemas)
    } else {
        Vec::new()
    };

    Ok(ViewQueryResult {
        slug: view.slug.clone(),
        name: view.name.clone(),
        layout: view.layout,
        columns: view.columns.clone(),
        total_count,
        offset: options.offset,
        limit,
        rows,
        groups,
    })
}

fn load_view_records(
    index: &KbIndex,
    view: &DataViewDef,
) -> Result<Vec<NoteViewRecord>, EngineError> {
    // Load backlink and outlink counts in two fast aggregate queries.
    let mut backlink_counts: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = index.conn().prepare(
            "SELECT target_note_key, COUNT(*) FROM links WHERE target_note_key IS NOT NULL GROUP BY target_note_key",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows {
            let (k, c) = r?;
            backlink_counts.insert(k, c.max(0) as usize);
        }
    }
    let mut outlink_counts: HashMap<String, usize> = HashMap::new();
    {
        let mut stmt = index
            .conn()
            .prepare("SELECT source_note_key, COUNT(*) FROM links GROUP BY source_note_key")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for r in rows {
            let (k, c) = r?;
            outlink_counts.insert(k, c.max(0) as usize);
        }
    }

    // Load note tags in one query.
    let mut tags_by_note: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut stmt = index
            .conn()
            .prepare("SELECT note_key, tag FROM note_tags ORDER BY tag ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for r in rows {
            let (k, t) = r?;
            tags_by_note.entry(k).or_default().push(t);
        }
    }

    let folder_filter = match &view.source.folder_prefix {
        Some(fp) if !fp.trim().is_empty() => Some(normalize_folder_prefix(fp)?),
        _ => None,
    };

    let mut stmt = index.conn().prepare(
        "SELECT note_key, rel_path, folder, title, note_type, word_count,
                frontmatter_json, created_at, updated_at
         FROM notes",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;

    let mut records = Vec::new();
    for r in rows {
        let (
            note_key,
            rel_path,
            folder,
            title,
            note_type,
            word_count,
            fm_json,
            created_at,
            updated_at,
        ) = r?;

        // Source filter: noteTypes
        if !view.source.note_types.is_empty() {
            let matches_type = note_type
                .as_deref()
                .is_some_and(|nt| view.source.note_types.iter().any(|allowed| allowed == nt));
            if !matches_type {
                continue;
            }
        }

        // Source filter: folderPrefix
        if let Some(ref fp) = folder_filter
            && !fp.is_empty()
            && folder != *fp
            && !rel_path.starts_with(&format!("{fp}/"))
        {
            continue;
        }

        let tags = tags_by_note.remove(&note_key).unwrap_or_default();

        // Source filter: tags (AND semantics across required source tags)
        if !view.source.tags.is_empty() {
            let all_match = view.source.tags.iter().all(|req| {
                let clean = req.trim().trim_start_matches('#');
                tags.iter().any(|t| t == clean)
            });
            if !all_match {
                continue;
            }
        }

        let properties = fm_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();

        let backlink_count = backlink_counts.get(&note_key).copied().unwrap_or(0);
        let outlink_count = outlink_counts.get(&note_key).copied().unwrap_or(0);

        records.push(NoteViewRecord {
            note_key,
            rel_path,
            title,
            note_type,
            folder,
            tags,
            created_at,
            updated_at,
            word_count,
            backlink_count,
            outlink_count,
            properties,
        });
    }

    Ok(records)
}

fn eval_filter(rec: &NoteViewRecord, expr: &FilterExpr, now: DateTime<Utc>) -> bool {
    match expr {
        FilterExpr::Group(group) => match group.op {
            FilterGroupOp::And => group.conditions.iter().all(|c| eval_filter(rec, c, now)),
            FilterGroupOp::Or => {
                group.conditions.is_empty()
                    || group.conditions.iter().any(|c| eval_filter(rec, c, now))
            }
        },
        FilterExpr::Not(neg) => !eval_filter(rec, &neg.condition, now),
        FilterExpr::Condition(cond) => {
            let actual = rec.resolve_field(&cond.field);
            eval_comparator(actual.as_ref(), cond.cmp, cond.value.as_ref(), now)
        }
    }
}

fn eval_comparator(
    actual: Option<&Value>,
    cmp: FilterCmp,
    expected: Option<&Value>,
    now: DateTime<Utc>,
) -> bool {
    match cmp {
        FilterCmp::IsEmpty => is_value_empty(actual),
        FilterCmp::IsNotEmpty => !is_value_empty(actual),
        FilterCmp::Eq => match (actual, expected) {
            (Some(a), Some(e)) => values_equal(a, e),
            (None, None) | (Some(Value::Null), None) | (None, Some(Value::Null)) => true,
            _ => false,
        },
        FilterCmp::Neq => !eval_comparator(actual, FilterCmp::Eq, expected, now),
        FilterCmp::Gt => compare_opt_values(actual, expected) == Some(Ordering::Greater),
        FilterCmp::Gte => matches!(
            compare_opt_values(actual, expected),
            Some(Ordering::Greater | Ordering::Equal)
        ),
        FilterCmp::Lt => compare_opt_values(actual, expected) == Some(Ordering::Less),
        FilterCmp::Lte => matches!(
            compare_opt_values(actual, expected),
            Some(Ordering::Less | Ordering::Equal)
        ),
        FilterCmp::Contains => {
            let (Some(a), Some(e)) = (actual, expected) else {
                return false;
            };
            match a {
                Value::String(s) => e
                    .as_str()
                    .is_some_and(|needle| s.to_lowercase().contains(&needle.to_lowercase())),
                Value::Array(arr) => arr.iter().any(|item| values_equal(item, e)),
                _ => false,
            }
        }
        FilterCmp::StartsWith => {
            let (Some(Value::String(s)), Some(Value::String(prefix))) = (actual, expected) else {
                return false;
            };
            s.to_lowercase().starts_with(&prefix.to_lowercase())
        }
        FilterCmp::In => {
            let (Some(a), Some(Value::Array(list))) = (actual, expected) else {
                return false;
            };
            match a {
                Value::Array(arr) => arr.iter().any(|x| list.iter().any(|y| values_equal(x, y))),
                other => list.iter().any(|y| values_equal(other, y)),
            }
        }
        FilterCmp::WithinDays => {
            let Some(days) = expected.and_then(Value::as_f64) else {
                return false;
            };
            let Some(ts) = actual.and_then(parse_value_datetime) else {
                return false;
            };
            let cutoff = now - Duration::seconds((days * 86_400.0) as i64);
            ts >= cutoff && ts <= now + Duration::days(1)
        }
    }
}

fn is_value_empty(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(m)) => m.is_empty(),
        _ => false,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            na.as_f64()
                .zip(nb.as_f64())
                .is_some_and(|(fa, fb)| (fa - fb).abs() < f64::EPSILON)
        }
        (Value::String(sa), Value::String(sb)) => sa == sb,
        (Value::Bool(ba), Value::Bool(bb)) => ba == bb,
        _ => a == b,
    }
}

fn compare_opt_values(a: Option<&Value>, b: Option<&Value>) -> Option<Ordering> {
    let (Some(a), Some(b)) = (a, b) else {
        return None;
    };
    if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
        return fa.partial_cmp(&fb);
    }
    if let (Some(da), Some(db)) = (parse_value_datetime(a), parse_value_datetime(b)) {
        return Some(da.cmp(&db));
    }
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) {
        return Some(sa.to_lowercase().cmp(&sb.to_lowercase()));
    }
    if let (Some(ba), Some(bb)) = (a.as_bool(), b.as_bool()) {
        return Some(ba.cmp(&bb));
    }
    None
}

fn parse_value_datetime(v: &Value) -> Option<DateTime<Utc>> {
    let s = v.as_str()?.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|ndt| ndt.and_utc());
    }
    None
}

fn compare_records(a: &NoteViewRecord, b: &NoteViewRecord, rules: &[SortRule]) -> Ordering {
    for rule in rules {
        let va = a.resolve_field(&rule.field);
        let vb = b.resolve_field(&rule.field);
        let ord = match (va.as_ref(), vb.as_ref()) {
            (None | Some(Value::Null), None | Some(Value::Null)) => Ordering::Equal,
            (None | Some(Value::Null), Some(_)) => Ordering::Greater, // nulls always last
            (Some(_), None | Some(Value::Null)) => Ordering::Less,
            (Some(xa), Some(xb)) => {
                let base = compare_opt_values(Some(xa), Some(xb))
                    .unwrap_or_else(|| xa.to_string().cmp(&xb.to_string()));
                match rule.dir {
                    SortDir::Asc => base,
                    SortDir::Desc => base.reverse(),
                }
            }
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.rel_path.cmp(&b.rel_path)
}

fn build_groups(
    records: &[NoteViewRecord],
    group_field: &str,
    view: &DataViewDef,
    schemas: &[NoteTypeSchema],
) -> Vec<ViewGroup> {
    // If grouping by a `select` field on a single source NoteType, pre-seed columns in schema order.
    let mut ordered_keys: Vec<(String, String, Option<String>)> = Vec::new();
    let mut buckets: BTreeMap<String, Vec<ViewRow>> = BTreeMap::new();

    if view.source.note_types.len() == 1
        && let Some(schema) = schemas.iter().find(|s| s.slug == view.source.note_types[0])
        && let Some(field) = schema.fields.iter().find(|f| f.key == group_field)
    {
        for opt in &field.options {
            ordered_keys.push((opt.value.clone(), opt.label.clone(), opt.color.clone()));
            buckets.entry(opt.value.clone()).or_default();
        }
    }

    for rec in records {
        let key = match rec.resolve_field(group_field) {
            Some(Value::String(s)) if !s.trim().is_empty() => s,
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::Bool(b)) => b.to_string(),
            _ => "(uncategorized)".to_string(),
        };
        buckets
            .entry(key)
            .or_default()
            .push(rec.to_view_row(&view.columns));
    }

    let mut groups = Vec::new();
    for (k, label, color) in ordered_keys {
        let items = buckets.remove(&k).unwrap_or_default();
        groups.push(ViewGroup {
            key: k,
            label,
            color,
            items,
        });
    }
    for (k, items) in buckets {
        let label = if k == "(uncategorized)" {
            "未分类".to_string()
        } else {
            k.clone()
        };
        groups.push(ViewGroup {
            key: k,
            label,
            color: None,
            items,
        });
    }
    groups
}
