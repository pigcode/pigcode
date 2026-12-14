//! Verification of the standardized 10,000-line (~500 KB) mixed CJK/English stress document
//! generator and parse/incremental-edit/projection latency budgets (LP-5).

use std::time::Instant;

use pigcode_kb::{
    BlockKind, DocPos, DocSelection, DocumentBuffer, ViewMode, generate_stress_document_10k,
    project_block,
};

#[test]
fn stress_document_10k_metrics_and_speed() {
    let gen_start = Instant::now();
    let stress = generate_stress_document_10k();
    let gen_ms = gen_start.elapsed().as_secs_f64() * 1000.0;

    // 1. Verify canonical LP-5 structural guarantees.
    assert_eq!(stress.stats.line_count, 10_000);
    assert_eq!(stress.markdown.lines().count(), 10_000);
    assert!(
        (450_000..=620_000).contains(&stress.stats.byte_len),
        "expected ~500 KB stress doc, got {} bytes",
        stress.stats.byte_len
    );
    assert_eq!(stress.stats.heading_count, 200);
    assert!(
        stress.stats.wikilink_count >= 500,
        "expected >= 500 wikilinks, got {}",
        stress.stats.wikilink_count
    );
    assert_eq!(stress.stats.table_count, 40);
    assert_eq!(stress.stats.code_fence_count, 80);
    assert_eq!(stress.stats.image_embed_count, 50);

    // 2. Parse full 10k doc and verify parsed block counts match generator stats.
    let parse_start = Instant::now();
    let mut doc = DocumentBuffer::from_markdown(&stress.markdown);
    let parse_ms = parse_start.elapsed().as_secs_f64() * 1000.0;

    assert!(doc.frontmatter().is_some());
    assert_eq!(
        doc.to_markdown(),
        stress.markdown,
        "10k doc must roundtrip byte-exact"
    );

    let mut parsed_headings = 0usize;
    let mut parsed_tables = 0usize;
    let mut parsed_fences = 0usize;
    let mut parsed_embeds = 0usize;
    for b in doc.blocks() {
        match &b.kind {
            BlockKind::Heading { .. } => parsed_headings += 1,
            BlockKind::Table { .. } => parsed_tables += 1,
            BlockKind::CodeFence { .. } => parsed_fences += 1,
            BlockKind::EmbedBlock { .. } => parsed_embeds += 1,
            _ => {}
        }
    }
    assert_eq!(parsed_headings, 200);
    assert_eq!(parsed_tables, 40);
    assert_eq!(parsed_fences, 80);
    assert_eq!(parsed_embeds, 50);

    // 3. Project a visible viewport window (60 blocks around middle) and validate every projection.
    let mid = doc.block_count() / 2;
    let proj_start = Instant::now();
    for b in &doc.blocks()[mid.saturating_sub(30)..(mid + 30).min(doc.block_count())] {
        let p = project_block(b, None, ViewMode::LivePreview);
        p.validate(&b.raw).expect("valid 10k block projection");
    }
    let proj_60_ms = proj_start.elapsed().as_secs_f64() * 1000.0;

    // 4. Incremental mid-document typing benchmark (50 sequential edits at middle block).
    let edit_block_idx = doc
        .blocks()
        .iter()
        .enumerate()
        .skip(mid)
        .find(|(_, b)| matches!(b.kind, BlockKind::Paragraph) && !b.raw.is_empty())
        .map(|(i, _)| i)
        .expect("mid paragraph exists");
    let edit_block_id = doc.blocks()[edit_block_idx].id;

    let edit_start = Instant::now();
    for step in 0..50 {
        let end_off = doc.block(edit_block_id).unwrap().raw.len();
        let _pos = doc
            .replace_selection(
                DocSelection::collapsed(DocPos::new(edit_block_id, end_off)),
                if step % 2 == 0 { "字" } else { "a" },
            )
            .expect("mid-doc edit");
        let b = doc.block(edit_block_id).unwrap();
        let p = project_block(
            b,
            Some(pigcode_kb::ByteRange::new(b.raw.len(), b.raw.len())),
            ViewMode::LivePreview,
        );
        p.validate(&b.raw).expect("valid edited projection");
    }
    let edit_avg_ms = edit_start.elapsed().as_secs_f64() * 1000.0 / 50.0;

    // 5. Print metrics and enforce generous debug-mode upper bounds (release is ~10x faster).
    eprintln!(
        "[10k-bench] bytes={} blocks={} gen={:.2}ms parse={:.2}ms proj60={:.2}ms edit_avg={:.3}ms",
        stress.stats.byte_len,
        doc.block_count(),
        gen_ms,
        parse_ms,
        proj_60_ms,
        edit_avg_ms,
    );
    assert!(
        parse_ms < 500.0,
        "10k parse unexpectedly slow even in debug: {parse_ms:.2}ms"
    );
    assert!(
        edit_avg_ms < 16.0,
        "mid-doc incremental edit unexpectedly slow: {edit_avg_ms:.3}ms"
    );
}
