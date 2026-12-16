//! Pure-Rust lossless YAML frontmatter parser/writer and strong-typed `NoteTypeSchema`
//! soft validator.
//!
//! Untouched fields, unknown custom keys, key ordering, blank lines, and user comments
//! roundtrip verbatim byte-for-byte.

use chrono::{DateTime, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::meta::{FieldKind, NoteTypeSchema};
use crate::parser::extract_frontmatter;

/// Internal system metadata keys excluded from user-facing property counts and disclosures.
pub const INTERNAL_FRONTMATTER_KEYS: &[&str] =
    &["id", "created_at", "updated_at", "source", "title"];

/// Returns `true` if `key` is internal system metadata (`id`, `created_at`, `updated_at`,
/// `source`, or legacy `title`) rather than a user-facing frontmatter property.
#[must_use]
pub fn is_internal_frontmatter_key(key: &str) -> bool {
    INTERNAL_FRONTMATTER_KEYS.contains(&key)
}

/// Counts user-visible properties in a parsed frontmatter map, excluding internal system metadata
/// (`id`, `created_at`, `updated_at`, `source`, `title`).
///
/// UIs can combine `user_property_count(fm) == 0` with `note_type.is_none()` and
/// `diagnostics.is_empty()` to keep plain notes completely free of property chrome.
#[must_use]
pub fn user_property_count(fm: &Map<String, Value>) -> usize {
    fm.keys()
        .filter(|k| !is_internal_frontmatter_key(k.as_str()))
        .count()
}

/// Provenance metadata written when distilling a session/run into a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteSource {
    #[serde(default)]
    pub host_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub selected_seq: Option<u64>,
    #[serde(default)]
    pub final_seq: Option<u64>,
    #[serde(default)]
    pub item_seqs: Vec<u64>,
    #[serde(default)]
    pub partial: Option<bool>,
}

/// Source-preserving entry inside a parsed YAML frontmatter block.
#[derive(Debug, Clone, PartialEq)]
pub enum YamlEntry {
    /// Blank line or `# comment` line preserved verbatim.
    RawLine(String),
    /// Top-level `key: value` entry preserving original lines until modified.
    Field {
        key: String,
        raw_lines: Vec<String>,
        value: Value,
        dirty: bool,
    },
}

/// Lossless in-memory representation of a Markdown note's YAML frontmatter.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct YamlFrontmatter {
    pub entries: Vec<YamlEntry>,
    pub close_delimiter: String,
}

impl YamlFrontmatter {
    /// Creates an empty frontmatter block using standard `---` delimiters.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            close_delimiter: "---".to_string(),
        }
    }

    /// Parses the inner YAML text (between `---` and `---`/`...`) losslessly.
    pub fn parse_yaml(yaml: &str) -> Self {
        Self::parse_yaml_with_close(yaml, "---")
    }

    pub fn parse_yaml_with_close(yaml: &str, close_delimiter: &str) -> Self {
        if yaml.is_empty() {
            return Self {
                entries: Vec::new(),
                close_delimiter: close_delimiter.to_string(),
            };
        }

        let raw_lines: Vec<&str> = yaml.split('\n').collect();
        let mut entries = Vec::new();
        let mut i = 0usize;

        while i < raw_lines.len() {
            let line = raw_lines[i];
            let trimmed = strip_cr(line).trim();

            if trimmed.is_empty() || trimmed.starts_with('#') {
                entries.push(YamlEntry::RawLine(line.to_string()));
                i += 1;
                continue;
            }

            // Top-level `key: ...` (indent == 0)
            if !line.starts_with(' ')
                && !line.starts_with('\t')
                && let Some((key, rest)) = split_yaml_key_value(strip_cr(line))
            {
                let start = i;
                i += 1;
                // Collect continuation lines (indented lines, or blank lines followed by indented lines).
                let mut end = i;
                while i < raw_lines.len() {
                    let next = strip_cr(raw_lines[i]);
                    if next.starts_with(' ') || next.starts_with('\t') {
                        i += 1;
                        end = i;
                    } else if next.trim().is_empty() {
                        // Look ahead: only attach blank lines if followed by an indented continuation.
                        let mut look = i + 1;
                        while look < raw_lines.len() && strip_cr(raw_lines[look]).trim().is_empty()
                        {
                            look += 1;
                        }
                        if look < raw_lines.len()
                            && (raw_lines[look].starts_with(' ')
                                || raw_lines[look].starts_with('\t'))
                        {
                            i += 1;
                            end = i;
                        } else {
                            break;
                        }
                    } else if next.trim_start().starts_with("- ") || next.trim() == "-" {
                        // YAML allows zero-indented block sequence items directly under a key.
                        i += 1;
                        end = i;
                    } else {
                        break;
                    }
                }

                let field_lines: Vec<String> = raw_lines[start..end]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                let value = parse_field_value(rest, &raw_lines[start + 1..end]);
                entries.push(YamlEntry::Field {
                    key: key.to_string(),
                    raw_lines: field_lines,
                    value,
                    dirty: false,
                });
                continue;
            }

            // Preserve any unparseable top-level line verbatim rather than dropping user data.
            entries.push(YamlEntry::RawLine(line.to_string()));
            i += 1;
        }

        Self {
            entries,
            close_delimiter: close_delimiter.to_string(),
        }
    }

    /// Parses optional frontmatter from a full Markdown document, returning
    /// `(frontmatter, separator_after_close, body_slice)`.
    pub fn split_markdown(markdown: &str) -> (Option<Self>, String, &str) {
        let Some(extracted) = extract_frontmatter(markdown) else {
            return (None, String::new(), markdown);
        };
        let close_delim = extracted
            .frontmatter
            .raw
            .rsplit('\n')
            .next()
            .unwrap_or("---")
            .to_string();
        let fm = Self::parse_yaml_with_close(&extracted.frontmatter.yaml, &close_delim);
        (
            Some(fm),
            extracted.separator,
            &markdown[extracted.body_start..],
        )
    }

    /// Reconstructs a full Markdown document from optional frontmatter, separator, and body.
    pub fn compose_markdown(fm: Option<&Self>, separator: &str, body: &str) -> String {
        match fm {
            None => body.to_string(),
            Some(fm) => {
                let mut out = fm.to_fenced_string();
                let sep = if separator.is_empty() && !body.is_empty() {
                    "\n"
                } else {
                    separator
                };
                out.push_str(sep);
                out.push_str(body);
                out
            }
        }
    }

    /// Serializes inner YAML content (preserving untouched lines and comments verbatim).
    pub fn to_yaml_string(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for entry in &self.entries {
            match entry {
                YamlEntry::RawLine(l) => lines.push(l.clone()),
                YamlEntry::Field {
                    key,
                    raw_lines,
                    value,
                    dirty,
                } => {
                    if !dirty && !raw_lines.is_empty() {
                        lines.extend(raw_lines.iter().cloned());
                    } else {
                        let mut changed = format_yaml_field(key, value, 0);
                        // Keep the original separator and comment. A quoted '#'
                        // is part of the scalar, not a comment delimiter.
                        if let Some(original) = raw_lines.first()
                            && let Some((_, rest)) = split_yaml_key_value(strip_cr(original))
                            && let Some(suffix) = rest.get(strip_inline_comment(rest).len()..)
                            && suffix.trim_start().starts_with('#')
                        {
                            if suffix.starts_with('#') {
                                changed[0].push(' ');
                            }
                            changed[0].push_str(suffix);
                        }
                        lines.extend(changed);
                    }
                }
            }
        }
        lines.join("\n")
    }

    /// Serializes full fenced `---\n...\n---` block (without trailing separator).
    pub fn to_fenced_string(&self) -> String {
        let yaml = self.to_yaml_string();
        let close = if self.close_delimiter.is_empty() {
            "---"
        } else {
            &self.close_delimiter
        };
        if yaml.is_empty() {
            format!("---\n{close}")
        } else {
            format!("---\n{yaml}\n{close}")
        }
    }

    /// Returns the parsed JSON value for `key` if present.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find_map(|e| match e {
            YamlEntry::Field { key: k, value, .. } if k == key => Some(value),
            _ => None,
        })
    }

    /// Sets `key = value` in place (preserving key order) or appends at end if absent.
    pub fn set(&mut self, key: impl Into<String>, value: Value) {
        let key = key.into();
        for entry in &mut self.entries {
            if let YamlEntry::Field {
                key: k,
                value: existing,
                dirty,
                ..
            } = entry
                && k == &key
            {
                if *existing != value {
                    *existing = value;
                    *dirty = true;
                }
                return;
            }
        }
        self.entries.push(YamlEntry::Field {
            key,
            raw_lines: Vec::new(),
            value,
            dirty: true,
        });
    }

    /// Inserts `id` near the top (after leading comments, before existing fields) if absent,
    /// or updates it in place if already present.
    pub fn ensure_id(&mut self, id: &str) {
        if self
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        {
            return;
        }
        for entry in &mut self.entries {
            if let YamlEntry::Field {
                key, value, dirty, ..
            } = entry
                && key == "id"
            {
                *value = Value::String(id.to_string());
                *dirty = true;
                return;
            }
        }
        let insert_idx = self
            .entries
            .iter()
            .position(|e| matches!(e, YamlEntry::Field { .. }))
            .unwrap_or(self.entries.len());
        self.entries.insert(
            insert_idx,
            YamlEntry::Field {
                key: "id".to_string(),
                raw_lines: Vec::new(),
                value: Value::String(id.to_string()),
                dirty: true,
            },
        );
    }

    /// Removes `key` if present. Returns `true` if a field was removed.
    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.entries.len();
        self.entries
            .retain(|e| !matches!(e, YamlEntry::Field { key: k, .. } if k == key));
        self.entries.len() != before
    }

    /// Applies a JSON object patch (keys with `Value::Null` remove or set null based on `remove_nulls`).
    pub fn apply_patch(&mut self, patch: &Map<String, Value>, remove_nulls: bool) {
        for (k, v) in patch {
            if remove_nulls && v.is_null() {
                self.remove(k);
            } else {
                self.set(k.clone(), v.clone());
            }
        }
    }

    /// Exports all parsed fields as a JSON object map.
    pub fn to_json_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        for entry in &self.entries {
            if let YamlEntry::Field { key, value, .. } = entry {
                map.insert(key.clone(), value.clone());
            }
        }
        map
    }

    /// Returns ordered top-level field keys.
    pub fn keys(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter_map(|e| match e {
                YamlEntry::Field { key, .. } => Some(key.as_str()),
                YamlEntry::RawLine(_) => None,
            })
            .collect()
    }

    pub fn id(&self) -> Option<&str> {
        self.get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn note_type(&self) -> Option<&str> {
        self.get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn title(&self) -> Option<&str> {
        self.get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn created_at(&self) -> Option<&str> {
        self.get("created_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn updated_at(&self) -> Option<&str> {
        self.get("updated_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn aliases(&self) -> Vec<String> {
        extract_string_list(self.get("aliases"))
    }

    pub fn tags(&self) -> Vec<String> {
        extract_string_list(self.get("tags"))
            .into_iter()
            .map(|t| t.trim_start_matches('#').to_string())
            .filter(|t| !t.is_empty())
            .collect()
    }

    pub fn source(&self) -> Option<NoteSource> {
        let val = self.get("source")?;
        serde_json::from_value(val.clone()).ok()
    }

    /// Counts user-visible frontmatter fields, excluding internal system metadata
    /// (`id`, `created_at`, `updated_at`, `source`, `title`).
    #[must_use]
    pub fn user_property_count(&self) -> usize {
        self.keys()
            .into_iter()
            .filter(|k| !is_internal_frontmatter_key(k))
            .count()
    }
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.trim().to_string()],
        _ => Vec::new(),
    }
}

/// Diagnostic kind produced by soft `NoteTypeSchema` validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    MissingRequired,
    TypeMismatch,
    UnknownOption,
    BrokenRelation,
}

/// Non-blocking soft validation warning for a single note property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PropertyDiagnostic {
    pub field: String,
    pub kind: DiagnosticKind,
    pub message: String,
    #[serde(default)]
    pub suggested_fix: Option<String>,
}

/// Validates a note's parsed frontmatter against a `NoteTypeSchema` using **Soft Validation**:
/// never rejects opening and never mutates or drops unknown properties.
pub fn validate_note_properties<F>(
    fm: Option<&YamlFrontmatter>,
    schema: &NoteTypeSchema,
    relation_exists: F,
) -> Vec<PropertyDiagnostic>
where
    F: Fn(&str) -> bool,
{
    let mut diags = Vec::new();

    for field in &schema.fields {
        let val = fm.and_then(|f| f.get(&field.key));
        let is_missing = match val {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(Value::Array(arr)) => arr.is_empty(),
            _ => false,
        };

        if is_missing {
            if field.required {
                let suggested_fix = field
                    .default
                    .as_ref()
                    .map(|d| format!("Set '{}' to default {}", field.key, d));
                diags.push(PropertyDiagnostic {
                    field: field.key.clone(),
                    kind: DiagnosticKind::MissingRequired,
                    message: format!(
                        "Required field '{}' ({}) is missing",
                        field.key, field.label
                    ),
                    suggested_fix,
                });
            }
            continue;
        }

        let val = val.expect("checked non-missing");
        match field.kind {
            FieldKind::Text => {
                if !val.is_string() {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects text, found {}",
                            field.key,
                            json_kind(val)
                        ),
                        suggested_fix: Some(format!("Convert '{}' to string", field.key)),
                    });
                }
            }
            FieldKind::Number => {
                if !val.is_number() {
                    let hint = val
                        .as_str()
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .map(|n| format!("Convert '{}' to numeric value {n}", field.key));
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects a number, found {}",
                            field.key,
                            json_kind(val)
                        ),
                        suggested_fix: hint,
                    });
                }
            }
            FieldKind::Boolean => {
                if !val.is_boolean() {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects a boolean, found {}",
                            field.key,
                            json_kind(val)
                        ),
                        suggested_fix: Some("Use true or false".to_string()),
                    });
                }
            }
            FieldKind::Date => {
                let ok = val
                    .as_str()
                    .is_some_and(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").is_ok());
                if !ok {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!("Field '{}' expects YYYY-MM-DD date string", field.key),
                        suggested_fix: Some("Format as YYYY-MM-DD (e.g. 2026-12-07)".to_string()),
                    });
                }
            }
            FieldKind::Datetime => {
                let ok = val
                    .as_str()
                    .is_some_and(|s| DateTime::parse_from_rfc3339(s.trim()).is_ok());
                if !ok {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects ISO-8601/RFC3339 datetime string",
                            field.key
                        ),
                        suggested_fix: Some(
                            "Format as ISO-8601 UTC (e.g. 2026-12-07T10:00:00Z)".to_string(),
                        ),
                    });
                }
            }
            FieldKind::Select => {
                let Some(s) = val.as_str() else {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects a single option string, found {}",
                            field.key,
                            json_kind(val)
                        ),
                        suggested_fix: None,
                    });
                    continue;
                };
                if !field.options.is_empty() && !field.options.iter().any(|o| o.value == s) {
                    let allowed: Vec<&str> =
                        field.options.iter().map(|o| o.value.as_str()).collect();
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::UnknownOption,
                        message: format!("Field '{}' has unknown option '{s}'", field.key),
                        suggested_fix: Some(format!("Choose one of: {}", allowed.join(", "))),
                    });
                }
            }
            FieldKind::MultiSelect => {
                let Some(arr) = val.as_array() else {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!(
                            "Field '{}' expects a list of options, found {}",
                            field.key,
                            json_kind(val)
                        ),
                        suggested_fix: Some(format!("Wrap '{}' value in a YAML list", field.key)),
                    });
                    continue;
                };
                for item in arr {
                    let Some(s) = item.as_str() else {
                        diags.push(PropertyDiagnostic {
                            field: field.key.clone(),
                            kind: DiagnosticKind::TypeMismatch,
                            message: format!(
                                "Field '{}' list items must be strings, found {}",
                                field.key,
                                json_kind(item)
                            ),
                            suggested_fix: None,
                        });
                        continue;
                    };
                    if !field.options.is_empty() && !field.options.iter().any(|o| o.value == s) {
                        let allowed: Vec<&str> =
                            field.options.iter().map(|o| o.value.as_str()).collect();
                        diags.push(PropertyDiagnostic {
                            field: field.key.clone(),
                            kind: DiagnosticKind::UnknownOption,
                            message: format!("Field '{}' contains unknown option '{s}'", field.key),
                            suggested_fix: Some(format!("Valid options: {}", allowed.join(", "))),
                        });
                    }
                }
            }
            FieldKind::Relation => {
                let targets: Vec<&str> = if field.multiple {
                    match val.as_array() {
                        Some(arr) => {
                            let mut out = Vec::new();
                            for item in arr {
                                if let Some(s) = item.as_str() {
                                    out.push(s);
                                } else {
                                    diags.push(PropertyDiagnostic {
                                        field: field.key.clone(),
                                        kind: DiagnosticKind::TypeMismatch,
                                        message: format!(
                                            "Relation field '{}' entries must be note IDs or path keys",
                                            field.key
                                        ),
                                        suggested_fix: None,
                                    });
                                }
                            }
                            out
                        }
                        None => {
                            diags.push(PropertyDiagnostic {
                                field: field.key.clone(),
                                kind: DiagnosticKind::TypeMismatch,
                                message: format!(
                                    "Multi-relation field '{}' expects a list of note references",
                                    field.key
                                ),
                                suggested_fix: Some(
                                    "Wrap relation value in a YAML list".to_string(),
                                ),
                            });
                            continue;
                        }
                    }
                } else {
                    match val.as_str() {
                        Some(s) => vec![s],
                        None => {
                            diags.push(PropertyDiagnostic {
                                field: field.key.clone(),
                                kind: DiagnosticKind::TypeMismatch,
                                message: format!(
                                    "Single-relation field '{}' expects a note reference string",
                                    field.key
                                ),
                                suggested_fix: None,
                            });
                            continue;
                        }
                    }
                };

                for target in targets {
                    if !relation_exists(target) {
                        diags.push(PropertyDiagnostic {
                            field: field.key.clone(),
                            kind: DiagnosticKind::BrokenRelation,
                            message: format!(
                                "Relation field '{}' references missing target '{target}'",
                                field.key
                            ),
                            suggested_fix: Some(
                                "Remove stale reference or create target note".to_string(),
                            ),
                        });
                    }
                }
            }
            FieldKind::Url => {
                let ok = val.as_str().is_some_and(|s| {
                    url::Url::parse(s.trim()).is_ok_and(|u| !u.scheme().is_empty())
                });
                if !ok {
                    diags.push(PropertyDiagnostic {
                        field: field.key.clone(),
                        kind: DiagnosticKind::TypeMismatch,
                        message: format!("Field '{}' expects a valid URL", field.key),
                        suggested_fix: Some(
                            "Provide a URL with scheme (e.g. https://...)".to_string(),
                        ),
                    });
                }
            }
        }
    }

    diags
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

// ---------------------------------------------------------------------------
// YAML parsing & formatting internals
// ---------------------------------------------------------------------------

#[inline]
fn strip_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

fn split_yaml_key_value(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b':' && !in_single && !in_double {
            let after_ok = i + 1 == bytes.len() || bytes[i + 1] == b' ' || bytes[i + 1] == b'\t';
            if after_ok && i > 0 {
                let raw_key = line[..i].trim();
                let key = unquote_key(raw_key);
                if !key.is_empty() {
                    let rest = line[i + 1..].trim_start_matches([' ', '\t']);
                    return Some((key, rest));
                }
            }
        }
    }
    None
}

fn unquote_key(k: &str) -> &str {
    if k.len() >= 2
        && ((k.starts_with('"') && k.ends_with('"')) || (k.starts_with('\'') && k.ends_with('\'')))
    {
        &k[1..k.len() - 1]
    } else {
        k
    }
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && in_double && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if b == b'#'
            && !in_single
            && !in_double
            && (i == 0 || bytes[i - 1] == b' ' || bytes[i - 1] == b'\t')
        {
            return s[..i].trim_end_matches([' ', '\t']);
        }
        i += 1;
    }
    s.trim_end_matches([' ', '\t'])
}

fn parse_field_value(rest: &str, cont_lines: &[&str]) -> Value {
    let clean_rest = strip_inline_comment(rest).trim();

    // Block scalar (`|`, `|-`, `|+`, `>`, `>-`, `>+`)
    if matches!(clean_rest, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
        let folded = clean_rest.starts_with('>');
        let min_indent = cont_lines
            .iter()
            .filter_map(|l| {
                let s = strip_cr(l);
                if s.trim().is_empty() {
                    None
                } else {
                    Some(s.bytes().take_while(|&b| b == b' ').count())
                }
            })
            .min()
            .unwrap_or(0);
        let stripped: Vec<&str> = cont_lines
            .iter()
            .map(|l| {
                let s = strip_cr(l);
                if s.len() >= min_indent {
                    &s[min_indent..]
                } else {
                    s.trim_start()
                }
            })
            .collect();
        let text = if folded {
            stripped.join(" ").trim().to_string()
        } else {
            stripped.join("\n").trim_end_matches('\n').to_string()
        };
        return Value::String(text);
    }

    if !clean_rest.is_empty() {
        return parse_yaml_inline_value(clean_rest);
    }

    if cont_lines.is_empty() {
        return Value::Null;
    }

    parse_yaml_block_lines(cont_lines)
}

fn parse_yaml_block_lines(lines: &[&str]) -> Value {
    // Inspect first non-empty, non-comment line to decide sequence vs mapping.
    let first_non_empty = lines.iter().find_map(|l| {
        let s = strip_cr(l).trim();
        if s.is_empty() || s.starts_with('#') {
            None
        } else {
            Some(s)
        }
    });
    let Some(first) = first_non_empty else {
        return Value::Null;
    };

    if first.starts_with("- ") || first == "-" {
        let mut items = Vec::new();
        let mut i = 0usize;
        while i < lines.len() {
            let s = strip_cr(lines[i]);
            let t = s.trim();
            if t.is_empty() || t.starts_with('#') {
                i += 1;
                continue;
            }
            if let Some(after_dash) = t.strip_prefix("- ").or_else(|| (t == "-").then_some("")) {
                let base_indent = s.bytes().take_while(|&b| b == b' ').count();
                let item_rest = strip_inline_comment(after_dash).trim();
                let mut child_end = i + 1;
                while child_end < lines.len() {
                    let cs = strip_cr(lines[child_end]);
                    let ct = cs.trim();
                    if ct.is_empty() || ct.starts_with('#') {
                        child_end += 1;
                        continue;
                    }
                    let c_indent = cs.bytes().take_while(|&b| b == b' ').count();
                    if c_indent > base_indent && !(c_indent == base_indent && ct.starts_with('-')) {
                        child_end += 1;
                    } else {
                        break;
                    }
                }
                if !item_rest.is_empty() {
                    if let Some((k, vrest)) = split_yaml_key_value(item_rest) {
                        // Sequence of objects
                        let mut obj = Map::new();
                        obj.insert(
                            k.to_string(),
                            parse_yaml_inline_value(strip_inline_comment(vrest).trim()),
                        );
                        if child_end > i + 1
                            && let Value::Object(extra) =
                                parse_yaml_block_lines(&lines[i + 1..child_end])
                        {
                            for (ek, ev) in extra {
                                obj.insert(ek, ev);
                            }
                        }
                        items.push(Value::Object(obj));
                    } else {
                        items.push(parse_yaml_inline_value(item_rest));
                    }
                } else if child_end > i + 1 {
                    items.push(parse_yaml_block_lines(&lines[i + 1..child_end]));
                } else {
                    items.push(Value::Null);
                }
                i = child_end;
            } else {
                i += 1;
            }
        }
        return Value::Array(items);
    }

    // Nested mapping
    let base_indent = lines
        .iter()
        .filter_map(|l| {
            let s = strip_cr(l);
            let t = s.trim();
            if t.is_empty() || t.starts_with('#') {
                None
            } else {
                Some(s.bytes().take_while(|&b| b == b' ').count())
            }
        })
        .min()
        .unwrap_or(0);

    let mut map = Map::new();
    let mut i = 0usize;
    while i < lines.len() {
        let s = strip_cr(lines[i]);
        let t = s.trim();
        if t.is_empty() || t.starts_with('#') {
            i += 1;
            continue;
        }
        let indent = s.bytes().take_while(|&b| b == b' ').count();
        if indent == base_indent
            && let Some((k, rest)) = split_yaml_key_value(&s[indent..])
        {
            let start = i;
            i += 1;
            while i < lines.len() {
                let ns = strip_cr(lines[i]);
                let nt = ns.trim();
                if nt.is_empty() || nt.starts_with('#') {
                    i += 1;
                    continue;
                }
                let n_indent = ns.bytes().take_while(|&b| b == b' ').count();
                if n_indent > base_indent {
                    i += 1;
                } else {
                    break;
                }
            }
            let val = parse_field_value(rest, &lines[start + 1..i]);
            map.insert(k.to_string(), val);
            continue;
        }
        i += 1;
    }
    Value::Object(map)
}

fn parse_yaml_inline_value(raw: &str) -> Value {
    let s = raw.trim();
    if s.is_empty() || s == "null" || s == "~" {
        return Value::Null;
    }

    // Flow sequence `[a, b, ...]`
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Value::Array(Vec::new());
        }
        let items = split_flow_items(inner)
            .into_iter()
            .map(parse_yaml_inline_value)
            .collect();
        return Value::Array(items);
    }

    // Flow mapping `{ k: v, ... }`
    if s.starts_with('{') && s.ends_with('}') {
        let inner = s[1..s.len() - 1].trim();
        let mut map = Map::new();
        if !inner.is_empty() {
            for item in split_flow_items(inner) {
                if let Some((k, v)) = split_yaml_key_value(item.trim()) {
                    map.insert(k.to_string(), parse_yaml_inline_value(v));
                }
            }
        }
        return Value::Object(map);
    }

    // Double-quoted string
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        return Value::String(unescape_double_quoted(&s[1..s.len() - 1]));
    }

    // Single-quoted string
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Value::String(s[1..s.len() - 1].replace("''", "'"));
    }

    // Booleans
    if s == "true" {
        return Value::Bool(true);
    }
    if s == "false" {
        return Value::Bool(false);
    }

    // Integer (strict decimal; avoids matching dates like `2026-12-07` or leading-zero codes)
    if is_yaml_int(s)
        && let Ok(n) = s.parse::<i64>()
    {
        return Value::Number(Number::from(n));
    }

    // Float
    if is_yaml_float(s)
        && let Ok(f) = s.parse::<f64>()
        && let Some(n) = Number::from_f64(f)
    {
        return Value::Number(n);
    }

    Value::String(s.to_string())
}

fn split_flow_items(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && in_double && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            match b {
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth = depth.saturating_sub(1),
                b',' if depth == 0 => {
                    parts.push(s[start..i].trim());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if start <= s.len() {
        let tail = s[start..].trim();
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts
}

fn unescape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn is_yaml_int(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    rest.len() == 1 || !rest.starts_with('0')
}

fn is_yaml_float(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    let Some((whole, frac)) = rest.split_once('.') else {
        return false;
    };
    !whole.is_empty()
        && !frac.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

fn format_yaml_field(key: &str, value: &Value, indent: usize) -> Vec<String> {
    let pad = " ".repeat(indent);
    match value {
        Value::Null => vec![format!("{pad}{key}: null")],
        Value::Bool(b) => vec![format!("{pad}{key}: {b}")],
        Value::Number(n) => vec![format!("{pad}{key}: {n}")],
        Value::String(s) => {
            if s.contains('\n') {
                let mut lines = vec![format!("{pad}{key}: |-")];
                let inner_pad = " ".repeat(indent + 2);
                for l in s.split('\n') {
                    lines.push(format!("{inner_pad}{l}"));
                }
                lines
            } else {
                vec![format!("{pad}{key}: {}", format_yaml_scalar_string(s))]
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                vec![format!("{pad}{key}: []")]
            } else {
                let mut lines = vec![format!("{pad}{key}:")];
                let item_pad = " ".repeat(indent + 2);
                for item in arr {
                    match item {
                        Value::Null => lines.push(format!("{item_pad}- null")),
                        Value::Bool(b) => lines.push(format!("{item_pad}- {b}")),
                        Value::Number(n) => lines.push(format!("{item_pad}- {n}")),
                        Value::String(s) => {
                            lines.push(format!("{item_pad}- {}", format_yaml_scalar_string(s)))
                        }
                        Value::Array(_) | Value::Object(_) => {
                            let compact = serde_json::to_string(item).unwrap_or_default();
                            lines.push(format!("{item_pad}- {compact}"));
                        }
                    }
                }
                lines
            }
        }
        Value::Object(map) => {
            if map.is_empty() {
                vec![format!("{pad}{key}: {{}}")]
            } else {
                let mut lines = vec![format!("{pad}{key}:")];
                for (k, v) in map {
                    lines.extend(format_yaml_field(k, v, indent + 2));
                }
                lines
            }
        }
    }
}

fn format_yaml_scalar_string(s: &str) -> String {
    if needs_yaml_quotes(s) {
        let escaped = s
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('\t', "\\t");
        format!("\"{escaped}\"")
    } else {
        s.to_string()
    }
}

fn needs_yaml_quotes(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if s.starts_with(' ')
        || s.ends_with(' ')
        || s.starts_with('\t')
        || s.ends_with('\t')
        || matches!(s, "true" | "false" | "null" | "~" | "yes" | "no")
        // Quote digit strings, including leading-zero codes. Other YAML
        // readers may coerce an unquoted 002 to an integer.
        || s.bytes().all(|b| b.is_ascii_digit())
        || is_yaml_float(s)
    {
        return true;
    }
    let first = s.as_bytes()[0];
    if matches!(
        first,
        b'-' | b'?'
            | b':'
            | b','
            | b'['
            | b']'
            | b'{'
            | b'}'
            | b'#'
            | b'&'
            | b'*'
            | b'!'
            | b'|'
            | b'>'
            | b'\''
            | b'"'
            | b'%'
            | b'@'
            | b'`'
    ) {
        return true;
    }
    s.contains(": ") || s.contains(" #") || s.ends_with(':') || s.contains('\n')
}
