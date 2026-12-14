//! Shared cross-language golden fixture schema (`pigcode/fixtures/kb_live_preview/*.json`).
//!
//! Both Rust (`cargo test -p pigcode-kb`) and Mobile Dart (`flutter test`) deserialize and assert
//! against this exact JSON schema using UTF-8 byte offsets relative to each block's `raw` string.

use serde::{Deserialize, Serialize};

use crate::model::{ByteRange, Frontmatter, ViewMode};
use crate::projection::{
    BlockProjection, LineFill, LineFillKind, LinkKind, LinkRange, Replacement, ReplacementKind,
    SpanRange, SpanStyle, WidgetKind,
};

/// Top-level JSON fixture document (`schema_version = 1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoldenFixture {
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    pub markdown: String,
    #[serde(default)]
    pub expected_frontmatter: Option<ExpectedFrontmatter>,
    pub cases: Vec<FixtureCase>,
}

/// Expected isolated YAML frontmatter metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedFrontmatter {
    pub raw: String,
    pub yaml: String,
    pub line_count: usize,
}

impl GoldenFixture {
    /// Parses a golden fixture JSON document.
    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Serializes this fixture as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

impl From<&Frontmatter> for ExpectedFrontmatter {
    fn from(fm: &Frontmatter) -> Self {
        Self {
            raw: fm.raw.clone(),
            yaml: fm.yaml.clone(),
            line_count: fm.line_count,
        }
    }
}

/// A single selection / view-mode projection test case within a golden fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureCase {
    pub id: String,
    pub mode: ViewMode,
    pub selection: Option<FixtureSelection>,
    pub expected_blocks: Vec<ExpectedBlock>,
}

/// Document selection expressed via 0-based block index and UTF-8 byte offset inside that block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixtureSelection {
    pub anchor: FixturePos,
    pub focus: FixturePos,
}

/// Logical cursor coordinate in a golden fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixturePos {
    pub block: usize,
    pub utf8: usize,
}

/// Expected block kind, raw source, and projection output for one block in `expected_blocks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedBlock {
    pub kind: String,
    pub raw: String,
    pub widget_kind: WidgetKind,
    pub active: bool,
    #[serde(default)]
    pub concealed: Vec<[usize; 2]>,
    #[serde(default)]
    pub replacements: Vec<ExpectedReplacement>,
    #[serde(default)]
    pub spans: Vec<ExpectedSpan>,
    #[serde(default)]
    pub strikes: Vec<[usize; 2]>,
    #[serde(default)]
    pub line_fills: Vec<ExpectedLineFill>,
    #[serde(default)]
    pub links: Vec<ExpectedLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedReplacement {
    pub range: [usize; 2],
    pub display: String,
    pub kind: ReplacementKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedSpan {
    pub range: [usize; 2],
    pub style: SpanStyle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedLineFill {
    pub range: [usize; 2],
    #[serde(flatten)]
    pub kind: LineFillKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedLink {
    pub range: [usize; 2],
    pub target: String,
    pub kind: LinkKind,
}

impl ExpectedBlock {
    /// Converts a runtime `(block_kind_name, block_raw, BlockProjection)` into `ExpectedBlock`
    /// for exact equality assertions against golden fixture JSON.
    pub fn from_projection(kind: &str, raw: &str, proj: &BlockProjection) -> Self {
        Self {
            kind: kind.to_string(),
            raw: raw.to_string(),
            widget_kind: proj.widget_kind,
            active: proj.active,
            concealed: proj.concealed.iter().map(|r| r.to_pair()).collect(),
            replacements: proj
                .replacements
                .iter()
                .map(|r| ExpectedReplacement {
                    range: r.range.to_pair(),
                    display: r.display.clone(),
                    kind: r.kind,
                })
                .collect(),
            spans: proj
                .spans
                .iter()
                .map(|s| ExpectedSpan {
                    range: s.range.to_pair(),
                    style: s.style,
                })
                .collect(),
            strikes: proj.strikes.iter().map(|r| r.to_pair()).collect(),
            line_fills: proj
                .line_fills
                .iter()
                .map(|lf| ExpectedLineFill {
                    range: lf.range.to_pair(),
                    kind: lf.kind.clone(),
                })
                .collect(),
            links: proj
                .links
                .iter()
                .map(|lk| ExpectedLink {
                    range: lk.range.to_pair(),
                    target: lk.target.clone(),
                    kind: lk.kind,
                })
                .collect(),
        }
    }

    /// Converts back to a `BlockProjection` for convenience.
    pub fn to_projection(&self) -> BlockProjection {
        BlockProjection {
            widget_kind: self.widget_kind,
            active: self.active,
            concealed: self
                .concealed
                .iter()
                .copied()
                .map(ByteRange::from)
                .collect(),
            replacements: self
                .replacements
                .iter()
                .map(|r| Replacement {
                    range: ByteRange::from(r.range),
                    display: r.display.clone(),
                    kind: r.kind,
                })
                .collect(),
            spans: self
                .spans
                .iter()
                .map(|s| SpanRange {
                    range: ByteRange::from(s.range),
                    style: s.style,
                })
                .collect(),
            strikes: self.strikes.iter().copied().map(ByteRange::from).collect(),
            line_fills: self
                .line_fills
                .iter()
                .map(|lf| LineFill {
                    range: ByteRange::from(lf.range),
                    kind: lf.kind.clone(),
                })
                .collect(),
            links: self
                .links
                .iter()
                .map(|lk| LinkRange {
                    range: ByteRange::from(lk.range),
                    target: lk.target.clone(),
                    kind: lk.kind,
                })
                .collect(),
        }
    }
}
