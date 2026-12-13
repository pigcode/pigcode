//! Gate 2 PoC: Native GPU terminal grid renderer backed by `pigcode-terminal` (`alacritty_terminal`
//! + `portable-pty`) and Rune's first-class `rune::grid` + `Rc<GridRow>` memoization.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use pigcode_host::terminal::{MAX_TERMINAL_WRITE_BYTES, clamp_terminal_size};
use pigcode_terminal::{
    PtySession, Rgb, SpecialKey, TerminalEmulator, TerminalRow, TerminalSize, TerminalSnapshot,
    encode_special_key,
};
use rune::tok::TextStyle;
use rune::{
    Color, Drag, El, GridRow, Ime, Key, KeyEvent, Phase, Span, Tx, WheelEvent, col, el, grid, text,
};
use rune_kit::Kit;

const FONT_SIZE: f32 = 13.0;
const FALLBACK_CELL_W: f32 = 7.8;
const CELL_H: f32 = 18.0;
const PAD: f32 = 10.0;

fn mono_style() -> TextStyle {
    TextStyle::new(FONT_SIZE, 400.0).mono().lh(CELL_H)
}

fn measure_cell_width() -> f32 {
    let (w, _) = rune::text::measure("01234567890123456789", &[], mono_style(), None);
    let cell_w = w / 20.0;
    if cell_w.is_finite() && cell_w >= 4.0 {
        cell_w
    } else {
        FALLBACK_CELL_W
    }
}

#[inline]
fn srgb_to_linear(channel: u8) -> f32 {
    let c = f32::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn rgb_to_rune(rgb: Rgb) -> Color {
    Color {
        r: srgb_to_linear(rgb.r),
        g: srgb_to_linear(rgb.g),
        b: srgb_to_linear(rgb.b),
        a: 1.0,
    }
}

struct CachedGridRow {
    hash: u64,
    row: Rc<GridRow>,
}

pub enum TerminalBackend {
    /// Deterministic in-memory emulator (used for headless `--snap`, scenes, and automated tests).
    InMemory(Box<TerminalEmulator>),
    /// Real native OS shell running in a background PTY reader thread.
    LivePty(PtySession),
}

#[derive(Debug)]
pub enum RemoteTerminalInput {
    Write(String),
    Resize(TerminalSize),
}

pub struct TerminalViewState {
    pub backend: TerminalBackend,
    pub remote_id: Option<String>,
    remote_tx: Option<tokio::sync::mpsc::UnboundedSender<RemoteTerminalInput>>,
    pub shell_name: String,
    pub cwd_name: String,
    pub launch_directory: Option<PathBuf>,
    pub focused: bool,
    pub light_theme: bool,
    pub size: TerminalSize,
    pub cell_w: f32,
    pub snapshot: TerminalSnapshot,
    pub last_generation: u64,
    pub ime_preedit: Option<String>,
    pub selection_anchor: Option<(usize, usize)>,
    pub selection_head: Option<(usize, usize)>,
    pub last_copied: Option<String>,
    pub resize_count: usize,
    pub last_build_us: u64,
    pub cache_hits: usize,
    pub cache_misses: usize,
    #[cfg(test)]
    pub sent_bytes_log: Vec<Vec<u8>>,
    cached_rows: Vec<CachedGridRow>,
    built_rows: Vec<Rc<GridRow>>,
    wheel_remainder: f32,
}

impl Default for TerminalViewState {
    fn default() -> Self {
        let size = TerminalSize { cols: 58, rows: 24 };
        let cell_w = measure_cell_width();
        let mut emu = TerminalEmulator::new(size);
        emu.feed(sample_cjk_ansi_banner().as_bytes());
        let snapshot = emu.snapshot();
        let last_generation = snapshot.generation;
        let mut state = Self {
            backend: TerminalBackend::InMemory(Box::new(emu)),
            remote_id: None,
            remote_tx: None,
            shell_name: String::new(),
            cwd_name: "pigcode".into(),
            launch_directory: None,
            focused: false,
            light_theme: true,
            size,
            cell_w,
            snapshot,
            last_generation,
            ime_preedit: None,
            selection_anchor: None,
            selection_head: None,
            last_copied: None,
            resize_count: 0,
            last_build_us: 0,
            cache_hits: 0,
            cache_misses: 0,
            #[cfg(test)]
            sent_bytes_log: Vec::new(),
            cached_rows: Vec::new(),
            built_rows: Vec::new(),
            wheel_remainder: 0.0,
        };
        state.rebuild_grid_rows();
        state
    }
}

impl TerminalViewState {
    pub fn connect_remote(
        &mut self,
        id: String,
        cwd_label: String,
        size: TerminalSize,
        sender: tokio::sync::mpsc::UnboundedSender<RemoteTerminalInput>,
    ) {
        self.size = size;
        self.cwd_name = cwd_label;
        self.backend = TerminalBackend::InMemory(Box::new(TerminalEmulator::new(size)));
        self.remote_id = Some(id);
        self.remote_tx = Some(sender);
        self.refresh_snapshot();
    }

    pub fn on_remote_output(&mut self, output: Option<&str>) {
        if let TerminalBackend::InMemory(emu) = &mut self.backend {
            if let Some(output) = output {
                emu.feed(output.as_bytes());
            } else {
                emu.mark_exited();
                self.remote_tx = None;
            }
        }
        self.refresh_snapshot();
    }

    pub fn attach_live_pty(
        &mut self,
        cwd: Option<&Path>,
        on_output: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<(), String> {
        if cwd.is_some_and(|dir| !dir.is_dir()) {
            return Err("工作目录不存在或不可用".into());
        }
        let pty = PtySession::spawn_shell_in_dir_with_wake(self.size, cwd, Some(on_output))
            .map_err(|err| err.to_string())?;
        self.shell_name = pty.shell_name().to_owned();
        self.launch_directory = cwd.map(Path::to_path_buf);
        if let Some(name) = cwd
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        {
            self.cwd_name = name.to_owned();
        }
        self.snapshot = pty.snapshot();
        self.last_generation = self.snapshot.generation;
        self.backend = TerminalBackend::LivePty(pty);
        self.cached_rows.clear();
        self.rebuild_grid_rows();
        Ok(())
    }

    pub fn is_exited(&self) -> bool {
        self.snapshot.exited
    }

    /// Poll backend for any newly produced PTY output; returns `true` only when the screen changed.
    pub fn poll_updates(&mut self) -> bool {
        let generation = match &self.backend {
            TerminalBackend::InMemory(emu) => emu.generation(),
            TerminalBackend::LivePty(pty) => pty.generation(),
        };
        if generation == self.last_generation {
            return false;
        }
        self.refresh_snapshot();
        true
    }

    pub fn refresh_snapshot(&mut self) {
        self.snapshot = match &self.backend {
            TerminalBackend::InMemory(emu) => emu.snapshot(),
            TerminalBackend::LivePty(pty) => pty.snapshot(),
        };
        self.last_generation = self.snapshot.generation;
        self.rebuild_grid_rows();
    }

    /// Trigger a 50,000-line high-throughput stress burst (`seq 1 50000` + CJK ANSI summary).
    pub fn run_50k_stress(&mut self) {
        match &mut self.backend {
            TerminalBackend::LivePty(pty) => {
                drop(pty.write_bytes(
                    b"seq 1 50000 && printf '\\033[1;32m[50k \xe5\x8e\x8b\xe6\xb5\x8b\xe5\xae\x8c\xe6\x88\x90]\\033[0m \xe4\xb8\xad\xe6\x96\x87\xe5\xaf\xb9\xe9\xbd\x90: | \xe6\xa8\xa1\xe5\x9d\x97 | \xe7\x8a\xb6\xe6\x80\x81 |\\n'\r",
                ));
            }
            TerminalBackend::InMemory(emu) => {
                let mut payload = String::with_capacity(420_000);
                for i in 1..=50_000 {
                    use std::fmt::Write as _;
                    if write!(
                        &mut payload,
                        "{i:05} | pigcode-terminal throughput line\r\n"
                    )
                    .is_err()
                    {
                        break;
                    }
                }
                payload.push_str(
                    "\x1b[1;32m[50k 压测完成]\x1b[0m 中文对齐: | 协议层 | 宿主层 | 终端层 |\r\n",
                );
                emu.feed(payload.as_bytes());
                self.refresh_snapshot();
            }
        }
    }

    pub fn send_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            self.sent_bytes_log.push(bytes.to_vec());
            if self.sent_bytes_log.len() > 16 {
                self.sent_bytes_log.remove(0);
            }
        }
        if self.remote_id.is_some() {
            if let Some(sender) = &self.remote_tx {
                // Chunk after wrapping bracketed pastes so the shell still sees
                // one paste and each RPC is a complete UTF-8 string.
                let text = String::from_utf8_lossy(bytes);
                let mut rest = text.as_ref();
                while !rest.is_empty() {
                    let end = rest.floor_char_boundary(MAX_TERMINAL_WRITE_BYTES);
                    let (chunk, tail) = rest.split_at(end);
                    if sender
                        .send(RemoteTerminalInput::Write(chunk.into()))
                        .is_err()
                    {
                        break;
                    }
                    rest = tail;
                }
            }
            return;
        }
        match &mut self.backend {
            TerminalBackend::LivePty(pty) => {
                pty.scroll_to_bottom();
                drop(pty.write_bytes(bytes));
            }
            TerminalBackend::InMemory(emu) => {
                emu.scroll_to_bottom();
                // Echo printable input in deterministic in-memory mode for headless testing.
                if bytes == [0x03] {
                    emu.feed(b"^C\r\n$ ");
                } else if bytes == [0x1b] {
                    emu.feed(b"<ESC>");
                } else if bytes == b"\r" {
                    emu.feed(b"\r\n$ ");
                } else {
                    emu.feed(bytes);
                }
                self.refresh_snapshot();
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        if self.snapshot.bracketed_paste {
            // Keep embedded escape sequences from ending the paste early.
            let body = normalized.replace(['\x1b', '\u{9b}'], "");
            self.send_bytes(format!("\x1b[200~{body}\x1b[201~").as_bytes());
        } else {
            self.send_bytes(normalized.replace('\n', "\r").as_bytes());
        }
    }

    pub fn send_special_key(&mut self, key: SpecialKey) {
        let encoded = encode_special_key(key, self.snapshot.app_cursor_mode);
        self.send_bytes(&encoded);
    }

    pub fn handle_ime(&mut self, ime: &Ime) -> bool {
        if !self.focused {
            return false;
        }
        match ime {
            Ime::Preedit(text, _, _) => {
                self.ime_preedit = (!text.is_empty()).then(|| text.clone());
                true
            }
            Ime::Commit(text) => {
                self.ime_preedit = None;
                self.send_bytes(text.as_bytes());
                true
            }
            Ime::Disabled => {
                self.ime_preedit = None;
                true
            }
            _ => false,
        }
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.focused {
            return false;
        }
        // Cmd+C copies active terminal selection; Ctrl+C sends SIGINT (0x03).
        if ev.mods.cmd
            && !ev.mods.ctrl
            && matches!(ev.key, Key::Command('c'))
            && let Some(selected) = self.selected_text()
        {
            tx.copy(selected.clone());
            self.last_copied = Some(selected);
            return true;
        }

        if !cfg!(target_os = "macos") && ev.mods.ctrl && matches!(ev.key, Key::Command('v')) {
            return false; // Let Rune request the native clipboard.
        }
        if ev.mods.ctrl && !ev.mods.cmd {
            match &ev.key {
                Key::Text(s) if s.len() == 1 => {
                    if let Some(ch) = s.chars().next() {
                        self.send_special_key(SpecialKey::Ctrl(ch));
                        return true;
                    }
                }
                Key::Command(ch) => {
                    self.send_special_key(SpecialKey::Ctrl(*ch));
                    return true;
                }
                _ => {}
            }
        }

        match &ev.key {
            Key::Enter => self.send_special_key(SpecialKey::Enter),
            Key::Backspace => self.send_special_key(SpecialKey::Backspace),
            Key::Tab => self.send_special_key(SpecialKey::Tab),
            Key::Escape => self.send_special_key(SpecialKey::Escape),
            Key::Up => self.send_special_key(SpecialKey::Up),
            Key::Down => self.send_special_key(SpecialKey::Down),
            Key::Left => self.send_special_key(SpecialKey::Left),
            Key::Right => self.send_special_key(SpecialKey::Right),
            Key::Home => self.send_special_key(SpecialKey::Home),
            Key::End => self.send_special_key(SpecialKey::End),
            Key::PageUp => self.send_special_key(SpecialKey::PageUp),
            Key::PageDown => self.send_special_key(SpecialKey::PageDown),
            Key::Delete => self.send_special_key(SpecialKey::Delete),
            Key::Text(s) if !ev.mods.cmd => {
                if ev.mods.alt {
                    let mut seq = Vec::with_capacity(1 + s.len());
                    seq.push(0x1b);
                    seq.extend_from_slice(s.as_bytes());
                    self.send_bytes(&seq);
                } else {
                    self.send_bytes(s.as_bytes());
                }
            }
            _ => return false,
        }
        true
    }

    pub fn handle_layout(&mut self, rect: [f32; 4]) {
        // Ignore collapsed or mid-collapse zero-height rects so closing the drawer never shrinks PTY rows.
        if rect[2] < 48.0 || rect[3] < 40.0 {
            return;
        }
        let cell_w = measure_cell_width();
        self.cell_w = cell_w;
        let inner_w = (rect[2] - 2.0 * PAD).max(cell_w * 10.0);
        let inner_h = (rect[3] - 2.0 * PAD).max(CELL_H * 4.0);
        let cols = (inner_w / cell_w).floor().clamp(16.0, 240.0) as u16;
        let rows = (inner_h / CELL_H).floor().clamp(4.0, 120.0) as u16;
        let (cols, rows) = if self.remote_id.is_some() {
            clamp_terminal_size(cols, rows)
        } else {
            (cols, rows)
        };
        let next = TerminalSize { cols, rows };
        if next == self.size {
            return;
        }
        self.size = next;
        self.resize_count += 1;
        if let Some(sender) = &self.remote_tx {
            drop(sender.send(RemoteTerminalInput::Resize(next)));
        }
        match &mut self.backend {
            TerminalBackend::LivePty(pty) => {
                drop(pty.resize(next));
            }
            TerminalBackend::InMemory(emu) => {
                emu.resize(next);
            }
        }
        self.selection_anchor = None;
        self.selection_head = None;
        self.refresh_snapshot();
    }

    pub fn handle_wheel(&mut self, wheel: WheelEvent) -> bool {
        self.wheel_remainder += wheel.dy;
        let lines = (self.wheel_remainder / CELL_H).trunc() as i32;
        if lines == 0 {
            return true;
        }
        self.wheel_remainder -= lines as f32 * CELL_H;
        match &mut self.backend {
            TerminalBackend::LivePty(pty) => pty.scroll_display(lines),
            TerminalBackend::InMemory(emu) => emu.scroll_display(lines),
        }
        self.refresh_snapshot();
        true
    }

    pub fn handle_drag(&mut self, drag: &Drag, tx: &mut Tx) {
        let cell_w = self.cell_w;
        let to_cell = |px: f32, py: f32| -> (usize, usize) {
            let col = ((px - PAD) / cell_w).floor().max(0.0) as usize;
            let row = ((py - PAD) / CELL_H).floor().max(0.0) as usize;
            (
                row.min(self.snapshot.rows.saturating_sub(1)),
                col.min(self.snapshot.cols.saturating_sub(1)),
            )
        };
        match drag.phase {
            Phase::Down => {
                self.focused = true;
                let cell = to_cell(drag.start_x, drag.start_y);
                self.selection_anchor = Some(cell);
                self.selection_head = Some(cell);
                self.rebuild_grid_rows();
            }
            Phase::Move => {
                let cell = to_cell(drag.x, drag.y);
                if self.selection_head != Some(cell) {
                    self.selection_head = Some(cell);
                    self.rebuild_grid_rows();
                }
            }
            Phase::Up => {
                let cell = to_cell(drag.x, drag.y);
                self.selection_head = Some(cell);
                if self.selection_anchor == self.selection_head {
                    self.selection_anchor = None;
                    self.selection_head = None;
                } else if let Some(text) = self.selected_text() {
                    tx.copy(text.clone());
                    self.last_copied = Some(text);
                }
                self.rebuild_grid_rows();
            }
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let a = self.selection_anchor?;
        let b = self.selection_head?;
        if a == b {
            return None;
        }
        let text = self.snapshot.extract_selection(a, b);
        (!text.is_empty()).then_some(text)
    }

    pub fn selection_bounds_for_row(&self, row_idx: usize) -> Option<(u16, u16)> {
        let a = self.selection_anchor?;
        let b = self.selection_head?;
        if a == b {
            return None;
        }
        let ((r0, c0), (r1, c1)) = if a <= b { (a, b) } else { (b, a) };
        if row_idx < r0 || row_idx > r1 {
            return None;
        }
        let start = if row_idx == r0 { c0 } else { 0 };
        let end = if row_idx == r1 {
            (c1 + 1).min(self.snapshot.cols)
        } else {
            self.snapshot.cols
        };
        (end > start).then_some((start as u16, end as u16))
    }

    pub fn grid_rows(&self) -> Vec<Rc<GridRow>> {
        self.built_rows.clone()
    }

    pub fn set_light_theme(&mut self, light: bool) {
        if self.light_theme != light {
            self.light_theme = light;
            self.cached_rows.clear();
            self.rebuild_grid_rows();
        }
    }

    /// Rebuilds only rows whose hash changed, reusing cached `Rc<GridRow>` for untouched lines.
    pub fn rebuild_grid_rows(&mut self) {
        let started = Instant::now();
        let style = TextStyle::new(FONT_SIZE, 400.0).mono().lh(CELL_H);
        let default_fg = self.snapshot.default_fg;
        let default_bg = self.snapshot.default_bg;
        let light_theme = self.light_theme;
        let cursor = self.snapshot.cursor;
        let show_cursor = cursor.visible && self.snapshot.display_offset == 0;
        let cursor_color = if light_theme {
            Color {
                r: 0.02,
                g: 0.02,
                b: 0.02,
                a: if self.focused { 0.45 } else { 0.18 },
            }
        } else {
            Color {
                r: 0.85,
                g: 0.85,
                b: 0.88,
                a: if self.focused { 0.55 } else { 0.22 },
            }
        };
        let sel_color = if light_theme {
            Color {
                r: 0.02,
                g: 0.02,
                b: 0.02,
                a: 0.12,
            }
        } else {
            Color {
                r: 0.85,
                g: 0.85,
                b: 0.88,
                a: 0.20,
            }
        };

        let mut next_cache = Vec::with_capacity(self.snapshot.lines.len());
        let mut next_rows = Vec::with_capacity(self.snapshot.lines.len());
        let mut hits = 0usize;
        let mut misses = 0usize;

        for (row_idx, line) in self.snapshot.lines.iter().enumerate() {
            let sel = self.selection_bounds_for_row(row_idx);
            let cursor_col = (show_cursor && cursor.row == row_idx).then_some(cursor.col as u16);
            let hash = hash_row(line, sel, cursor_col, self.focused, light_theme);

            if let Some(prev) = self.cached_rows.get(row_idx)
                && prev.hash == hash
            {
                hits += 1;
                next_rows.push(Rc::clone(&prev.row));
                next_cache.push(CachedGridRow {
                    hash,
                    row: Rc::clone(&prev.row),
                });
                continue;
            }

            misses += 1;
            let built = Rc::new(build_grid_row(
                line,
                style,
                default_fg,
                default_bg,
                light_theme,
                sel,
                sel_color,
                cursor_col,
                cursor_color,
            ));
            next_rows.push(Rc::clone(&built));
            next_cache.push(CachedGridRow { hash, row: built });
        }

        self.cached_rows = next_cache;
        self.built_rows = next_rows;
        self.cache_hits = hits;
        self.cache_misses = misses;
        self.last_build_us = started.elapsed().as_micros() as u64;
    }
}

fn hash_row(
    line: &TerminalRow,
    sel: Option<(u16, u16)>,
    cursor_col: Option<u16>,
    focused: bool,
    light_theme: bool,
) -> u64 {
    let mut h = DefaultHasher::new();
    sel.hash(&mut h);
    cursor_col.hash(&mut h);
    focused.hash(&mut h);
    light_theme.hash(&mut h);
    for cell in &line.cells {
        cell.ch.hash(&mut h);
        (cell.fg.r, cell.fg.g, cell.fg.b).hash(&mut h);
        (cell.bg.r, cell.bg.g, cell.bg.b).hash(&mut h);
        (
            cell.bold,
            cell.italic,
            cell.underline,
            cell.wide,
            cell.wide_spacer,
        )
            .hash(&mut h);
    }
    h.finish()
}

fn resolve_fg(fg: Rgb, bg: Rgb, default_fg: Rgb, default_bg: Rgb, light_theme: bool) -> Color {
    // When a terminal program draws an explicit cell background (e.g., Powerlevel10k/Starship
    // prompt pill or tmux status bar), keep its authored foreground untouched for readability.
    if !light_theme || bg != default_bg {
        return rgb_to_rune(fg);
    }
    if fg == default_fg {
        return rgb_to_rune(Rgb {
            r: 0x26,
            g: 0x26,
            b: 0x26,
        });
    }
    // Remap bright ANSI foregrounds so terminal output stays high-contrast on light `content_bg`.
    let lum = 0.2126 * f32::from(fg.r) + 0.7152 * f32::from(fg.g) + 0.0722 * f32::from(fg.b);
    if lum > 175.0 {
        rgb_to_rune(Rgb {
            r: (f32::from(fg.r) * 0.45) as u8,
            g: (f32::from(fg.g) * 0.45) as u8,
            b: (f32::from(fg.b) * 0.45) as u8,
        })
    } else {
        rgb_to_rune(fg)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_grid_row(
    line: &TerminalRow,
    base_style: TextStyle,
    default_fg: Rgb,
    default_bg: Rgb,
    light_theme: bool,
    sel: Option<(u16, u16)>,
    sel_color: Color,
    cursor_col: Option<u16>,
    cursor_color: Color,
) -> GridRow {
    let mut narrow_text = String::with_capacity(line.cells.len());
    let mut spans: Vec<Span> = Vec::new();
    let mut wide_cells: Vec<(u16, char, Rgb, Rgb, bool, bool)> = Vec::new();
    let mut bg_runs: Vec<(u16, u16, Rgb)> = Vec::new();

    for (col_idx, cell) in line.cells.iter().enumerate() {
        let col_u16 = col_idx as u16;
        if cell.bg != default_bg {
            if let Some(last) = bg_runs.last_mut()
                && last.1 == col_u16
                && last.2 == cell.bg
            {
                last.1 = col_u16 + 1;
            } else {
                bg_runs.push((col_u16, col_u16 + 1, cell.bg));
            }
        }

        if cell.wide_spacer {
            narrow_text.push(' ');
            continue;
        }
        if cell.wide {
            // Leave a space in the narrow line so columns after this wide CJK char never drift;
            // the wide glyph itself is pinned at `col_u16` spanning 2 columns via `GridRow::cell`.
            narrow_text.push(' ');
            wide_cells.push((col_u16, cell.ch, cell.fg, cell.bg, cell.bold, cell.italic));
            continue;
        }

        let start = narrow_text.len();
        narrow_text.push(cell.ch);
        let end = narrow_text.len();

        let needs_span =
            light_theme || cell.fg != default_fg || cell.bold || cell.italic || cell.underline;
        if needs_span {
            let color = resolve_fg(cell.fg, cell.bg, default_fg, default_bg, light_theme);
            let mut span = Span::new(start, end).color(color);
            if cell.bold {
                span = span.bold();
            }
            if cell.italic {
                span = span.italic();
            }
            if cell.underline {
                span.underline = Some(color);
            }
            spans.push(span);
        }
    }

    let mut row = GridRow::new(narrow_text, spans, base_style);
    for (start, end, bg) in bg_runs {
        row = row.fill(start, end, rgb_to_rune(bg));
    }
    if let Some((s, e)) = sel {
        row = row.fill(s, e, sel_color);
    }
    if let Some(c) = cursor_col {
        row = row.fill(c, c + 1, cursor_color);
    }
    for (col_u16, ch, fg, bg, bold, italic) in wide_cells {
        let mut cell_style = if bold {
            TextStyle::new(FONT_SIZE, 600.0).mono().lh(CELL_H)
        } else {
            base_style
        };
        if italic {
            cell_style = cell_style.italic();
        }
        row = row.cell(
            col_u16,
            2,
            ch.to_string(),
            cell_style,
            resolve_fg(fg, bg, default_fg, default_bg, light_theme),
        );
    }
    row
}

/// Element key set for one embedded GPU terminal instance so bottom drawer & workbench
/// terminal tabs never collide in Rune's node tree.
#[derive(Debug, Clone)]
pub struct TerminalSurfaceKeys {
    pub surface: String,
    pub grid: String,
    pub ime_caret: String,
    pub preedit: String,
}

impl Default for TerminalSurfaceKeys {
    fn default() -> Self {
        Self {
            surface: "terminal_surface".into(),
            grid: "terminal_grid".into(),
            ime_caret: "terminal_ime_caret".into(),
            preedit: "terminal_preedit_overlay".into(),
        }
    }
}

impl TerminalSurfaceKeys {
    #[must_use]
    pub fn workbench(seq: usize) -> Self {
        Self {
            surface: format!("wb_terminal_surface_{seq}"),
            grid: format!("wb_terminal_grid_{seq}"),
            ime_caret: format!("wb_terminal_ime_caret_{seq}"),
            preedit: format!("wb_terminal_preedit_overlay_{seq}"),
        }
    }
}

/// Compact GPU terminal surface with custom element keys & fallible state accessor
/// (used for both the bottom terminal drawer and multi-instance workbench terminal tabs).
pub fn build_terminal_surface_with_keys<S: 'static, FGet, FFocus>(
    k: &Kit,
    state: &TerminalViewState,
    keys: TerminalSurfaceKeys,
    bg_override: Option<Color>,
    get: FGet,
    on_focus_terminal: FFocus,
) -> El
where
    FGet: Fn(&mut S) -> Option<&mut TerminalViewState> + Copy + 'static,
    FFocus: Fn(&mut S, &mut Tx) + Copy + 'static,
{
    let snap = &state.snapshot;
    let term_bg = bg_override.unwrap_or_else(|| {
        if state.light_theme {
            Color::WHITE
        } else {
            rgb_to_rune(snap.default_bg)
        }
    });
    let term_fg = if state.light_theme {
        rgb_to_rune(Rgb {
            r: 0x26,
            g: 0x26,
            b: 0x26,
        })
    } else {
        rgb_to_rune(snap.default_fg)
    };

    let cell_w = state.cell_w;
    let grid_w = snap.cols as f32 * cell_w;
    let grid_h = snap.rows as f32 * CELL_H;
    let mut grid_el = grid(snap.cols as u16, cell_w, CELL_H, state.grid_rows())
        .key(keys.grid)
        .absolute(PAD, PAD)
        .color(term_fg)
        .w(grid_w)
        .h(grid_h);
    if snap.cursor.visible && snap.display_offset == 0 {
        grid_el = grid_el.grid_caret(snap.cursor.col as u16, snap.cursor.row as u16);
    }

    let cursor_x = PAD + snap.cursor.col as f32 * cell_w;
    let cursor_y = PAD + snap.cursor.row as f32 * CELL_H;
    let mut ime_anchor = el()
        .key(keys.ime_caret)
        .absolute(cursor_x, cursor_y)
        .size(cell_w.max(2.0), CELL_H);
    if state.focused {
        ime_anchor = ime_anchor.ime_cursor().ime_option_as_alt(true);
    }

    let mut terminal_surface = col()
        .key(keys.surface)
        .label("内嵌 PTY 终端")
        .focusable(true)
        .grow(1.0)
        .shrink()
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(term_bg)
        .clip_soft(0.0)
        .on_focus_change(move |s: &mut S, focused, _| {
            if let Some(term) = get(s) {
                term.focused = focused;
            }
        })
        .on_press_tx(move |s: &mut S, tx| on_focus_terminal(s, tx))
        .on_key(move |s: &mut S, ev, tx| get(s).is_some_and(|t| t.handle_key(ev, tx)))
        .on_wheel(move |s: &mut S, wheel, _tx| get(s).is_some_and(|t| t.handle_wheel(wheel)))
        .on_drag(move |s: &mut S, drag, tx| {
            if let Some(t) = get(s) {
                t.handle_drag(drag, tx);
            }
        })
        .on_layout(move |s: &mut S, rect| {
            if let Some(t) = get(s) {
                t.handle_layout(rect);
            }
        })
        .child(grid_el)
        .child(ime_anchor);

    if let Some(preedit) = &state.ime_preedit {
        terminal_surface = terminal_surface.child(
            el().key(keys.preedit)
                .absolute(cursor_x, cursor_y)
                .px(4.0)
                .h(CELL_H)
                .radius(3.0)
                .fill(k.c.bg_accent)
                .child(
                    text(preedit.clone())
                        .font(TextStyle::new(FONT_SIZE, 500.0).mono().lh(CELL_H))
                        .color(k.c.text_inverse),
                ),
        );
    }

    terminal_surface
}

pub fn sample_cjk_ansi_banner() -> String {
    [
        "user@macbook:~/pigcode$ cargo test -p pigcode-protocol",
        "   Compiling pigcode-protocol v0.1.0",
        "running 12 tests ... \x1b[32mok\x1b[0m (0.14s) · 中文终端网格就绪",
        "user@macbook:~/pigcode$ ",
    ]
    .join("\r\n")
}

#[cfg(test)]
mod remote_tests {
    use super::*;

    fn remote() -> (
        TerminalViewState,
        tokio::sync::mpsc::UnboundedReceiver<RemoteTerminalInput>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut terminal = TerminalViewState::default();
        terminal.connect_remote("session".into(), "workspace".into(), terminal.size, tx);
        (terminal, rx)
    }

    #[test]
    fn long_paste_preserves_utf8_and_one_pair_of_bracketed_paste_markers() {
        let (mut terminal, mut rx) = remote();
        terminal.on_remote_output(Some("\x1b[?2004h"));
        let body = format!(
            "{}🦀\n{}",
            "a".repeat(MAX_TERMINAL_WRITE_BYTES - 7),
            "中文".repeat(3000)
        );
        terminal.paste(&body);
        let mut received = String::new();
        while let Ok(RemoteTerminalInput::Write(chunk)) = rx.try_recv() {
            assert!(!chunk.is_empty() && chunk.len() <= MAX_TERMINAL_WRITE_BYTES);
            received.push_str(&chunk);
        }
        assert_eq!(received, format!("\x1b[200~{body}\x1b[201~"));
    }

    #[test]
    fn remote_grid_and_resize_requests_obey_the_hosts_size_limits() {
        let (mut terminal, mut rx) = remote();
        for (width, height) in [(50.0, 44.0), (3000.0, 3000.0)] {
            terminal.handle_layout([0.0, 0.0, width, height]);
            let RemoteTerminalInput::Resize(size) = rx.try_recv().unwrap() else {
                panic!("missing resize");
            };
            assert_eq!(size, terminal.size);
            assert_eq!(
                (size.cols, size.rows),
                clamp_terminal_size(size.cols, size.rows)
            );
        }
    }
}
