//! Isolated Desktop Knowledge Base Gate 0 Live Preview PoC (`--scene kb-live-preview` &
//! `--scene kb-10k-bench`).
//!
//! Zero intrusion into `DesktopState`, `PrimaryNav`, main sidebar, settings, or `storage/db.rs`.

pub mod bench;
pub mod catalog;
pub mod chrome;
pub mod coordinator;
pub mod display_map;
pub mod projection;
pub mod style;
pub mod view;

#[cfg(test)]
mod tests;

use rune::{App, AppSpec, Titlebar, WindowBackdrop, WindowOptions};

use crate::kb_poc::bench::make_10k_bench_state;
use crate::kb_poc::coordinator::{KbPocState, handle_document_key};
use crate::kb_poc::view::view_kb_poc;
use crate::ui::theme::{self, ThemeMode};

/// Returns `true` when `--scene <name>` targets the isolated KB Gate 0 PoC.
#[must_use]
pub fn is_kb_poc_scene(scene: &str) -> bool {
    matches!(
        scene,
        "kb-live-preview"
            | "kb-live-preview-light"
            | "kb-live-preview-dark"
            | "kb-10k-bench"
            | "kb-10k-bench-light"
            | "kb-10k-bench-dark"
    )
}

fn scene_live_preview(s: &mut KbPocState) {
    *s = KbPocState::new_demo(ThemeMode::System);
}

fn scene_live_preview_light(s: &mut KbPocState) {
    *s = KbPocState::new_demo(ThemeMode::Light);
}

fn scene_live_preview_dark(s: &mut KbPocState) {
    *s = KbPocState::new_demo(ThemeMode::Dark);
}

fn scene_10k_bench(s: &mut KbPocState) {
    *s = make_10k_bench_state(ThemeMode::System);
}

fn scene_10k_bench_light(s: &mut KbPocState) {
    *s = make_10k_bench_state(ThemeMode::Light);
}

fn scene_10k_bench_dark(s: &mut KbPocState) {
    *s = make_10k_bench_state(ThemeMode::Dark);
}

fn init_live_preview_system() -> KbPocState {
    KbPocState::new_demo(ThemeMode::System)
}

fn init_live_preview_dark() -> KbPocState {
    KbPocState::new_demo(ThemeMode::Dark)
}

fn init_10k_bench_system() -> KbPocState {
    make_10k_bench_state(ThemeMode::System)
}

fn init_10k_bench_dark() -> KbPocState {
    make_10k_bench_state(ThemeMode::Dark)
}

/// Launches the standalone Rune `App` for the requested KB Gate 0 PoC scene.
pub fn run_scene(scene: &str) {
    rune::text::set_face_weights(theme::BUNDLED_FACE_WEIGHTS);

    let init_fn: fn() -> KbPocState =
        match (scene.starts_with("kb-10k-bench"), scene.ends_with("-dark")) {
            (true, true) => init_10k_bench_dark,
            (true, false) => init_10k_bench_system,
            (false, true) => init_live_preview_dark,
            (false, false) => init_live_preview_system,
        };

    let mut spec = AppSpec::<KbPocState>::new(
        "Pigcode KB · Live Preview PoC",
        (1360.0, 860.0),
        init_fn,
        view_kb_poc,
    );
    spec.min_size = Some((900.0, 600.0));
    spec.fonts = theme::BUNDLED_FONTS;
    spec.families = theme::BUNDLED_FONT_FAMILIES;
    spec.on_key = Some(handle_document_key);
    spec.scenes = &[
        ("kb-live-preview", scene_live_preview),
        ("kb-live-preview-light", scene_live_preview_light),
        ("kb-live-preview-dark", scene_live_preview_dark),
        ("kb-10k-bench", scene_10k_bench),
        ("kb-10k-bench-light", scene_10k_bench_light),
        ("kb-10k-bench-dark", scene_10k_bench_dark),
    ];

    let mut app = App::new(spec)
        .titlebar(Titlebar::new(44.0).traffic_lights(14.0, 14.0))
        .on_key_capture(handle_document_key);

    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        app = app.window_options(WindowOptions {
            transparent: false,
            ..Default::default()
        });
    }
    if cfg!(target_os = "windows") {
        app = app.window_backdrop(WindowBackdrop::Mica);
    }

    app.run();
}
