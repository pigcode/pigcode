//! LP-5 10,000-line CJK/English benchmark harness & head-to-head comparison:
//! Strategy D-1 (`El::virtual_rows` + `memo` + active-only `text_input`) vs
//! Single monolithic 10,000-line `text_input`.

use std::time::Instant;

#[cfg(test)]
use pigcode_kb::DocumentBuffer;
use pigcode_kb::generate_stress_document_10k;
#[cfg(test)]
use rune::{Env, Ime, Key, KeyEvent, Mods, Runtime};

use crate::kb_poc::coordinator::KbPocState;
#[cfg(test)]
use crate::kb_poc::coordinator::{BenchEngineMode, BenchMetrics};
#[cfg(test)]
use crate::kb_poc::view::view_kb_poc;
use crate::ui::theme::ThemeMode;

/// Full head-to-head benchmark report comparing Strategy D-1 against a single 10k `text_input`.
#[cfg(test)]
#[derive(Debug, Clone)]
pub struct HeadToHeadBenchReport {
    pub metrics: BenchMetrics,
    pub parse_ms: f64,
    pub d1_typing_p95_ms: f64,
    pub d1_ime_p99_ms: f64,
    pub d1_scroll_p50_ms: f64,
    pub d1_scroll_p99_ms: f64,
    pub d1_scroll_drop_120hz_pct: f64,
    pub d1_scroll_drop_60hz_pct: f64,
    pub single_typing_p95_ms: f64,
    pub single_ime_p99_ms: f64,
    pub single_scroll_p50_ms: f64,
    pub single_scroll_p99_ms: f64,
}

/// Constructs the interactive `--scene kb-10k-bench` state using `pigcode-kb`'s canonical
/// 10,000-line mixed CJK/English stress document.
#[must_use]
pub fn make_10k_bench_state(theme_mode: ThemeMode) -> KbPocState {
    let stress = generate_stress_document_10k();
    let t0 = Instant::now();
    let mut state = KbPocState::from_markdown(&stress.markdown, theme_mode, true);
    let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
    state.bench_metrics.doc_lines = stress.stats.line_count;
    state.bench_metrics.doc_bytes = stress.stats.byte_len;
    state.bench_metrics.block_count = state.doc.block_count();
    state.bench_metrics.d1_first_frame_ms = parse_ms;
    state.status_message = Some(format!(
        "10k 压测文档就绪 · 解析 {:.1}ms · {} 标题 / {} 双链 / {} 表格 / {} 代码块 / {} 图片",
        parse_ms,
        stress.stats.heading_count,
        stress.stats.wikilink_count,
        stress.stats.table_count,
        stress.stats.code_fence_count,
        stress.stats.image_embed_count
    ));
    state
}

/// Runs the deterministic automated LP-5 head-to-head benchmark (Strategy D-1 vs Single 10k
/// `text_input`) on a headless Rune `Runtime`.
#[cfg(test)]
#[must_use]
pub fn run_10k_head_to_head_benchmark() -> HeadToHeadBenchReport {
    let stress = generate_stress_document_10k();

    // Measure DocumentBuffer parse time alone.
    let p0 = Instant::now();
    let _parsed = DocumentBuffer::from_markdown(&stress.markdown);
    let parse_ms = p0.elapsed().as_secs_f64() * 1000.0;

    // ------------------------------------------------------------------------
    // 1. Strategy D-1: El::virtual_rows + memo + active-only text_input
    // ------------------------------------------------------------------------
    let state_d1 = KbPocState::from_markdown(&stress.markdown, ThemeMode::Light, true);
    let block_count = state_d1.doc.block_count();
    let mut rt_d1 = Runtime::new(state_d1, view_kb_poc, (1360.0, 860.0), Env::new(true, 2.0));

    let f0 = Instant::now();
    rt_d1.frame(0.0);
    let d1_first_frame_ms = f0.elapsed().as_secs_f64() * 1000.0;
    let d1_mounted_rows = rt_d1.state.visible_block_range.len();

    // Activate a mid-document textual paragraph (~50% into the 10k doc) and benchmark typing + IME.
    let mid_idx = block_count / 2;
    let mid_block_id = rt_d1.state.doc.blocks()[mid_idx..]
        .iter()
        .find(|b| matches!(b.kind, pigcode_kb::BlockKind::Paragraph) && !b.raw.is_empty())
        .map_or(rt_d1.state.doc.blocks()[0].id, |b| b.id);

    rt_d1.update(move |s, tx| {
        let len = s.doc.block(mid_block_id).map_or(0, |b| b.raw.len());
        s.activate_block_at(mid_block_id, len, tx);
        tx.scroll_key_to(KbPocState::block_row_key(mid_block_id), 120.0);
    });
    rt_d1.frame(0.016);

    let d1_type_iters: usize = if cfg!(debug_assertions) { 6 } else { 40 };
    let mut d1_typing_ms = Vec::with_capacity(d1_type_iters);
    for step in 0..d1_type_iters {
        let ch = if step % 3 == 0 { "中" } else { "a" };
        let t = Instant::now();
        rt_d1.key(KeyEvent {
            key: Key::Text(ch.into()),
            mods: Mods::default(),
        });
        rt_d1.frame(0.016);
        d1_typing_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let ime_preedits: &[&str] = if cfg!(debug_assertions) {
        &["pi", "pinggu"]
    } else {
        &["p", "pi", "pin", "ping", "pingg", "pinggu"]
    };
    let mut d1_ime_ms = Vec::with_capacity(ime_preedits.len() + 1);
    for pre in ime_preedits {
        let t = Instant::now();
        rt_d1.ime(Ime::Preedit(
            (*pre).into(),
            Some((0, pre.len())),
            Vec::new(),
        ));
        rt_d1.frame(0.016);
        d1_ime_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let t = Instant::now();
    rt_d1.ime(Ime::Commit("评估".into()));
    rt_d1.frame(0.016);
    d1_ime_ms.push(t.elapsed().as_secs_f64() * 1000.0);

    // Scroll sweep: real wheel scroll down & up (full 60-frame sweep in release).
    let d1_scroll_iters: usize = if cfg!(debug_assertions) { 8 } else { 60 };
    let d1_half_scroll = d1_scroll_iters / 2;
    let mut d1_scroll_ms = Vec::with_capacity(d1_scroll_iters);
    for step in 0..d1_scroll_iters {
        let dy = if step < d1_half_scroll { -600.0 } else { 600.0 };
        let t = Instant::now();
        rt_d1.wheel(680.0, 430.0, dy);
        rt_d1.frame(0.016);
        d1_scroll_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let d1_typing_p50_ms = percentile(&mut d1_typing_ms, 50.0);
    let d1_typing_p95_ms = percentile(&mut d1_typing_ms, 95.0);
    let d1_typing_p99_ms = percentile(&mut d1_typing_ms, 99.0);
    let d1_ime_p99_ms = percentile(&mut d1_ime_ms, 99.0);
    let d1_scroll_p50_ms = percentile(&mut d1_scroll_ms, 50.0);
    let d1_scroll_p99_ms = percentile(&mut d1_scroll_ms, 99.0);
    let drops_120 = d1_scroll_ms.iter().filter(|&&ms| ms > 8.33).count();
    let drops_60 = d1_scroll_ms.iter().filter(|&&ms| ms > 16.67).count();
    let d1_scroll_drop_120hz_pct = (drops_120 as f64 / d1_scroll_ms.len() as f64) * 100.0;
    let d1_scroll_drop_60hz_pct = (drops_60 as f64 / d1_scroll_ms.len() as f64) * 100.0;

    // ------------------------------------------------------------------------
    // 2. Baseline: Single monolithic 10,000-line text_input
    // ------------------------------------------------------------------------
    let mut state_single = KbPocState::from_markdown(&stress.markdown, ThemeMode::Light, true);
    state_single.bench_mode = BenchEngineMode::SingleTextInput;
    state_single
        .single_input_edit
        .replace_text(stress.markdown.clone());
    let mid_byte = pigcode_kb::clamp_to_char_boundary(
        &state_single.single_input_edit.text,
        state_single.single_input_edit.text.len() / 2,
    );
    state_single.single_input_edit.set_caret(mid_byte);
    state_single.single_input_edit.focused = true;

    let mut rt_single = Runtime::new(
        state_single,
        view_kb_poc,
        (1360.0, 860.0),
        Env::new(true, 2.0),
    );
    let sf0 = Instant::now();
    rt_single.frame(0.0);
    let single_first_frame_ms = sf0.elapsed().as_secs_f64() * 1000.0;

    let single_type_iters: usize = if cfg!(debug_assertions) { 2 } else { 20 };
    let mut single_typing_ms = Vec::with_capacity(single_type_iters);
    for step in 0..single_type_iters {
        let ch = if step % 3 == 0 { "中" } else { "a" };
        let t = Instant::now();
        rt_single.key(KeyEvent {
            key: Key::Text(ch.into()),
            mods: Mods::default(),
        });
        rt_single.frame(0.016);
        single_typing_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let mut single_ime_ms = Vec::with_capacity(ime_preedits.len() + 1);
    for pre in ime_preedits {
        let t = Instant::now();
        rt_single.ime(Ime::Preedit(
            (*pre).into(),
            Some((0, pre.len())),
            Vec::new(),
        ));
        rt_single.frame(0.016);
        single_ime_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let t = Instant::now();
    rt_single.ime(Ime::Commit("评估".into()));
    rt_single.frame(0.016);
    single_ime_ms.push(t.elapsed().as_secs_f64() * 1000.0);

    let single_scroll_iters: usize = if cfg!(debug_assertions) { 2 } else { 20 };
    let single_half_scroll = single_scroll_iters / 2;
    let mut single_scroll_ms = Vec::with_capacity(single_scroll_iters);
    for step in 0..single_scroll_iters {
        let dy = if step < single_half_scroll {
            -600.0
        } else {
            600.0
        };
        let t = Instant::now();
        rt_single.wheel(680.0, 430.0, dy);
        rt_single.frame(0.016);
        single_scroll_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    debug_assert!(
        rt_d1.state.doc.to_markdown().len() > stress.markdown.len(),
        "D-1 benchmark must actually insert typed + IME text"
    );
    debug_assert!(
        rt_single.state.single_input_edit.text.len() > stress.markdown.len(),
        "Single text_input baseline must actually insert typed + IME text"
    );

    let single_typing_p50_ms = percentile(&mut single_typing_ms, 50.0);
    let single_typing_p95_ms = percentile(&mut single_typing_ms, 95.0);
    let single_typing_p99_ms = percentile(&mut single_typing_ms, 99.0);
    let single_ime_p99_ms = percentile(&mut single_ime_ms, 99.0);
    let single_scroll_p50_ms = percentile(&mut single_scroll_ms, 50.0);
    let single_scroll_p99_ms = percentile(&mut single_scroll_ms, 99.0);

    HeadToHeadBenchReport {
        metrics: BenchMetrics {
            doc_lines: stress.stats.line_count,
            doc_bytes: stress.stats.byte_len,
            block_count,
            d1_first_frame_ms,
            d1_typing_p50_ms,
            d1_typing_p99_ms,
            d1_scroll_drop_pct: d1_scroll_drop_60hz_pct,
            d1_mounted_rows,
            single_first_frame_ms,
            single_typing_p50_ms,
            single_typing_p99_ms,
        },
        parse_ms,
        d1_typing_p95_ms,
        d1_ime_p99_ms,
        d1_scroll_p50_ms,
        d1_scroll_p99_ms,
        d1_scroll_drop_120hz_pct,
        d1_scroll_drop_60hz_pct,
        single_typing_p95_ms,
        single_ime_p99_ms,
        single_scroll_p50_ms,
        single_scroll_p99_ms,
    }
}

#[cfg(test)]
fn percentile(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p / 100.0) * (samples.len().saturating_sub(1) as f64)).ceil() as usize;
    samples[rank.min(samples.len() - 1)]
}
