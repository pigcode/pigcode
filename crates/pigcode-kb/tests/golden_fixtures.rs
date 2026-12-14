//! Cross-language golden fixture verification suite.
//!
//! Loads all 12 canonical JSON fixtures from `pigcode/fixtures/kb_live_preview/` and verifies:
//! - Exact schema compliance (`schema_version == 1`),
//! - Byte-exact lossless Markdown roundtrip,
//! - Isolated YAML frontmatter parity,
//! - Block splitting parity (`kind` and `raw`),
//! - Pure `project_block` output parity across all selection & `ViewMode` cases,
//! - UTF-8 char-boundary & disjoint conceal/replacement invariants.

use std::fs;
use std::path::PathBuf;

use pigcode_kb::{
    BlockKind, DocPos, DocSelection, DocumentBuffer, ExpectedBlock, ExpectedFrontmatter,
    GoldenFixture, LinkKind,
};

const EXPECTED_FIXTURE_FILES: &[&str] = &[
    "cjk_mixed_inline.json",
    "caret_enter_leave_inline.json",
    "nested_and_unclosed_marks.json",
    "wikilink_variants.json",
    "headings_and_outline.json",
    "nested_lists_and_tasks.json",
    "blockquote_and_callout.json",
    "fenced_code_and_lang.json",
    "gfm_table_cjk.json",
    "math_inline_and_block.json",
    "mermaid_block.json",
    "frontmatter_and_tags.json",
];

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kb_live_preview")
}

fn verify_fixture_file(file_name: &str) -> GoldenFixture {
    let path = fixtures_dir().join(file_name);
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    let fixture = GoldenFixture::from_json_str(&content)
        .unwrap_or_else(|e| panic!("failed to parse fixture {}: {e}", path.display()));

    assert_eq!(
        fixture.schema_version, 1,
        "{file_name}: unexpected schema_version"
    );
    assert_eq!(
        format!("{}.json", fixture.name),
        file_name,
        "{file_name}: fixture.name must match file stem"
    );
    assert!(
        !fixture.cases.is_empty(),
        "{file_name}: fixture must define at least one test case"
    );

    let doc = DocumentBuffer::from_markdown(&fixture.markdown);
    assert_eq!(
        doc.to_markdown(),
        fixture.markdown,
        "{file_name}: lossless Markdown roundtrip failed"
    );

    let actual_fm = doc.frontmatter().map(ExpectedFrontmatter::from);
    assert_eq!(
        actual_fm, fixture.expected_frontmatter,
        "{file_name}: frontmatter mismatch"
    );

    for case in &fixture.cases {
        let doc_sel = case.selection.map(|s| {
            let a_block = doc.block_by_index(s.anchor.block).unwrap_or_else(|| {
                panic!(
                    "{file_name}/{}: anchor block {} out of bounds",
                    case.id, s.anchor.block
                )
            });
            let f_block = doc.block_by_index(s.focus.block).unwrap_or_else(|| {
                panic!(
                    "{file_name}/{}: focus block {} out of bounds",
                    case.id, s.focus.block
                )
            });
            assert!(
                a_block.raw.is_char_boundary(s.anchor.utf8),
                "{file_name}/{}: anchor utf8 {} is not a char boundary",
                case.id,
                s.anchor.utf8
            );
            assert!(
                f_block.raw.is_char_boundary(s.focus.utf8),
                "{file_name}/{}: focus utf8 {} is not a char boundary",
                case.id,
                s.focus.utf8
            );
            DocSelection::new(
                DocPos::new(a_block.id, s.anchor.utf8),
                DocPos::new(f_block.id, s.focus.utf8),
            )
        });

        assert_eq!(
            doc.blocks().len(),
            case.expected_blocks.len(),
            "{file_name}/{}: block count mismatch",
            case.id
        );

        for (block_idx, (block, expected)) in doc
            .blocks()
            .iter()
            .zip(case.expected_blocks.iter())
            .enumerate()
        {
            let proj = doc
                .project_block(block.id, doc_sel, case.mode)
                .expect("block projection");
            proj.validate(&block.raw).unwrap_or_else(|e| {
                panic!(
                    "{file_name}/{} block[{block_idx}]: projection invariant failed: {e}",
                    case.id
                )
            });
            let actual = ExpectedBlock::from_projection(block.kind.kind_name(), &block.raw, &proj);
            assert_eq!(
                actual, *expected,
                "{file_name}/{} block[{block_idx}] projection mismatch",
                case.id
            );
        }
    }

    fixture
}

#[test]
fn all_12_golden_fixtures_exist_and_pass() {
    let dir = fixtures_dir();
    let mut json_files: Vec<String> = fs::read_dir(&dir)
        .expect("read fixtures/kb_live_preview dir")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_string_lossy().into_owned();
            name.ends_with(".json").then_some(name)
        })
        .collect();
    json_files.sort();

    let mut expected_sorted: Vec<String> = EXPECTED_FIXTURE_FILES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    expected_sorted.sort();
    assert_eq!(
        json_files, expected_sorted,
        "fixtures/kb_live_preview must contain the exact 12 canonical fixture files"
    );

    let mut total_cases = 0usize;
    for file_name in EXPECTED_FIXTURE_FILES {
        let fixture = verify_fixture_file(file_name);
        total_cases += fixture.cases.len();
    }
    assert!(
        total_cases >= 30,
        "expected comprehensive coverage across 12 fixtures, got {total_cases} cases"
    );
}

#[test]
fn semantic_assertions_on_key_fixtures() {
    // 1. Caret enter/leave fixture covers all 5+ required states with sibling remaining collapsed.
    let caret_fx = verify_fixture_file("caret_enter_leave_inline.json");
    assert!(caret_fx.cases.len() >= 5);
    assert_eq!(caret_fx.cases[0].expected_blocks[0].concealed.len(), 4);
    assert_eq!(caret_fx.cases[1].expected_blocks[0].concealed.len(), 2);
    assert_eq!(caret_fx.cases[2].expected_blocks[0].concealed.len(), 2);
    assert_eq!(caret_fx.cases[3].expected_blocks[0].concealed.len(), 2);
    assert_eq!(caret_fx.cases[4].expected_blocks[0].concealed.len(), 4);
    assert_eq!(caret_fx.cases[5].expected_blocks[0].concealed.len(), 2);

    // 2. GFM table preserves 3 columns despite `\|` escapes inside wikilink & literal pipe.
    let table_fx = verify_fixture_file("gfm_table_cjk.json");
    let table_doc = DocumentBuffer::from_markdown(&table_fx.markdown);
    if let BlockKind::Table { table } = &table_doc.blocks()[0].kind {
        assert_eq!(table.header.len(), 3);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][1].text, "[[adr/存储|存储层]]");
        assert_eq!(table.rows[0][2].text, "支持 a|b 与 `x|y`");
    } else {
        panic!("gfm_table_cjk must parse as BlockKind::Table");
    }

    // 3. Frontmatter is isolated and ONLY real `#tags` are emitted (URL fragments & code excluded).
    let fm_fx = verify_fixture_file("frontmatter_and_tags.json");
    assert!(fm_fx.expected_frontmatter.is_some());
    let tag_links: Vec<&str> = fm_fx.cases[0].expected_blocks[0]
        .links
        .iter()
        .filter(|lk| lk.kind == LinkKind::Tag)
        .map(|lk| lk.target.as_str())
        .collect();
    assert_eq!(tag_links, vec!["父标签/子标签", "rust-2024"]);
    assert!(
        fm_fx.cases[0].expected_blocks[1].links.is_empty(),
        "code block must emit zero tag links"
    );
}

#[test]
fn paragraph_ids_are_editable_but_not_part_of_the_rendered_prose() {
    use pigcode_kb::{ByteRange, ViewMode, project_block};
    for raw in [
        "离线保存后继续写。 ^both-versions",
        "## 标题 ^h_2",
        "- [ ] 对照 [[清单]] ^task3",
        "**完成** ^done   ",
    ] {
        let doc = DocumentBuffer::from_markdown(raw);
        let b = &doc.blocks()[0];
        let id = raw.find(" ^").unwrap();
        for (mode, selection, hidden) in [
            (ViewMode::Reading, None, true),
            (ViewMode::LivePreview, None, true),
            (ViewMode::LivePreview, Some(ByteRange::new(id, id)), false),
            (ViewMode::Source, None, false),
        ] {
            let proj = project_block(b, selection, mode);
            proj.validate(raw).unwrap();
            assert_eq!(
                proj.concealed
                    .iter()
                    .any(|r| r.start == id && r.end == raw.len()),
                hidden,
                "{mode:?} {raw}"
            );
        }
        assert_eq!(doc.to_markdown(), raw);
    }
    for raw in [
        "普通文字 ^非法 标记",
        "x^2",
        "独立的 ^",
        "~~~md\n内容 ^literal\n~~~",
    ] {
        let doc = DocumentBuffer::from_markdown(raw);
        let b = &doc.blocks()[0];
        let proj = project_block(b, None, ViewMode::Reading);
        if let Some(idx) = raw.find('^') {
            assert!(!proj.concealed.iter().any(|r| r.start <= idx && r.end > idx));
        }
    }
}
