//! Terminal grid state machine and background PTY session driver.
//!
//! Keeps all terminal emulation (`alacritty_terminal`) and PTY I/O (`portable-pty`) completely
//! decoupled from any UI framework so the Rune main thread only consumes lightweight snapshots.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags as CellFlags;
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, Color as AnsiColor, NamedColor};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("failed to open PTY: {0}")]
    OpenPty(String),
    #[error("failed to spawn shell command: {0}")]
    Spawn(String),
    #[error("PTY I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to resize PTY: {0}")]
    Resize(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSize {
    pub fn clamped(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(2),
            rows: rows.max(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub wide: bool,
    pub wide_spacer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpan {
    pub start_col: usize,
    pub width_cols: usize,
    pub text: String,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRow {
    pub row_index: usize,
    pub cells: Vec<TerminalCell>,
    pub spans: Vec<TerminalSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorSnapshot {
    pub col: usize,
    pub row: usize,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: usize,
    pub rows: usize,
    pub cursor: CursorSnapshot,
    pub display_offset: usize,
    pub history_lines: usize,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub lines: Vec<TerminalRow>,
    pub generation: u64,
    pub bytes_processed: u64,
    pub exited: bool,
    pub app_cursor_mode: bool,
    pub bracketed_paste: bool,
}

impl TerminalSnapshot {
    /// Extract plain text from a grid selection (inclusive of start and end cell coordinates).
    pub fn extract_selection(&self, start: (usize, usize), end: (usize, usize)) -> String {
        if self.lines.is_empty() {
            return String::new();
        }
        let ((r0, c0), (r1, c1)) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        let last_row = r1.min(self.lines.len() - 1);
        if r0 > last_row {
            return String::new();
        }
        let mut out = Vec::new();
        for (row, line) in self.lines.iter().enumerate().take(last_row + 1).skip(r0) {
            let left = if row == r0 { c0 } else { 0 };
            let right = if row == r1 {
                c1.min(line.cells.len().saturating_sub(1))
            } else {
                line.cells.len().saturating_sub(1)
            };
            if left > right || line.cells.is_empty() {
                out.push(String::new());
                continue;
            }
            let mut s = String::new();
            for cell in &line.cells[left..=right] {
                if !cell.wide_spacer {
                    s.push(cell.ch);
                }
            }
            out.push(s.trim_end().to_owned());
        }
        out.join("\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialKey {
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Ctrl(char),
}

/// Encode a logical terminal key into VT/ANSI escape bytes.
pub fn encode_special_key(key: SpecialKey, app_cursor: bool) -> Vec<u8> {
    match key {
        SpecialKey::Enter => vec![b'\r'],
        SpecialKey::Backspace => vec![0x7f],
        SpecialKey::Tab => vec![b'\t'],
        SpecialKey::Escape => vec![0x1b],
        SpecialKey::Up => {
            if app_cursor {
                b"\x1bOA".to_vec()
            } else {
                b"\x1b[A".to_vec()
            }
        }
        SpecialKey::Down => {
            if app_cursor {
                b"\x1bOB".to_vec()
            } else {
                b"\x1b[B".to_vec()
            }
        }
        SpecialKey::Right => {
            if app_cursor {
                b"\x1bOC".to_vec()
            } else {
                b"\x1b[C".to_vec()
            }
        }
        SpecialKey::Left => {
            if app_cursor {
                b"\x1bOD".to_vec()
            } else {
                b"\x1b[D".to_vec()
            }
        }
        SpecialKey::Home => b"\x1b[H".to_vec(),
        SpecialKey::End => b"\x1b[F".to_vec(),
        SpecialKey::PageUp => b"\x1b[5~".to_vec(),
        SpecialKey::PageDown => b"\x1b[6~".to_vec(),
        SpecialKey::Delete => b"\x1b[3~".to_vec(),
        SpecialKey::Ctrl(ch) => {
            let upper = ch.to_ascii_uppercase();
            if upper.is_ascii_uppercase() {
                vec![(upper as u8) - b'@']
            } else if ch == ' ' {
                vec![0x00]
            } else if ch == '[' {
                vec![0x1b]
            } else if ch == '\\' {
                vec![0x1c]
            } else if ch == ']' {
                vec![0x1d]
            } else {
                Vec::new()
            }
        }
    }
}

#[derive(Clone, Default)]
struct TermEventListener {
    pty_writer: Option<Arc<Mutex<Box<dyn Write + Send>>>>,
}

impl EventListener for TermEventListener {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(text) = event
            && let Some(writer) = &self.pty_writer
            && let Ok(mut w) = writer.lock()
        {
            drop(w.write_all(text.as_bytes()));
            drop(w.flush());
        }
    }
}

#[derive(Clone, Copy)]
struct SimpleDimensions {
    cols: usize,
    rows: usize,
}

impl Dimensions for SimpleDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TerminalPalette {
    pub fg: Rgb,
    pub bg: Rgb,
    pub ansi: [Rgb; 16],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self {
            fg: Rgb::new(226, 232, 240),
            bg: Rgb::new(15, 17, 23),
            ansi: [
                Rgb::new(30, 34, 45),    // black
                Rgb::new(248, 113, 113), // red
                Rgb::new(74, 222, 128),  // green
                Rgb::new(250, 204, 21),  // yellow
                Rgb::new(96, 165, 250),  // blue
                Rgb::new(192, 132, 252), // magenta
                Rgb::new(34, 211, 238),  // cyan
                Rgb::new(226, 232, 240), // white
                Rgb::new(100, 116, 139), // bright black
                Rgb::new(252, 165, 165), // bright red
                Rgb::new(134, 239, 172), // bright green
                Rgb::new(253, 224, 71),  // bright yellow
                Rgb::new(147, 197, 253), // bright blue
                Rgb::new(216, 180, 254), // bright magenta
                Rgb::new(103, 232, 249), // bright cyan
                Rgb::new(248, 250, 252), // bright white
            ],
        }
    }
}

impl TerminalPalette {
    fn resolve(&self, color: AnsiColor, is_fg: bool) -> Rgb {
        match color {
            AnsiColor::Spec(rgb) => Rgb::new(rgb.r, rgb.g, rgb.b),
            AnsiColor::Named(named) => match named {
                NamedColor::Black => self.ansi[0],
                NamedColor::Red => self.ansi[1],
                NamedColor::Green => self.ansi[2],
                NamedColor::Yellow => self.ansi[3],
                NamedColor::Blue => self.ansi[4],
                NamedColor::Magenta => self.ansi[5],
                NamedColor::Cyan => self.ansi[6],
                NamedColor::White => self.ansi[7],
                NamedColor::BrightBlack | NamedColor::DimBlack => self.ansi[8],
                NamedColor::BrightRed | NamedColor::DimRed => self.ansi[9],
                NamedColor::BrightGreen | NamedColor::DimGreen => self.ansi[10],
                NamedColor::BrightYellow | NamedColor::DimYellow => self.ansi[11],
                NamedColor::BrightBlue | NamedColor::DimBlue => self.ansi[12],
                NamedColor::BrightMagenta | NamedColor::DimMagenta => self.ansi[13],
                NamedColor::BrightCyan | NamedColor::DimCyan => self.ansi[14],
                NamedColor::BrightWhite | NamedColor::DimWhite => self.ansi[15],
                NamedColor::Foreground
                | NamedColor::BrightForeground
                | NamedColor::DimForeground => self.fg,
                NamedColor::Background => self.bg,
                NamedColor::Cursor => self.fg,
            },
            AnsiColor::Indexed(idx) => {
                if (idx as usize) < 16 {
                    self.ansi[idx as usize]
                } else if idx < 232 {
                    let n = idx - 16;
                    let r = n / 36;
                    let g = (n % 36) / 6;
                    let b = n % 6;
                    let map = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                    Rgb::new(map(r), map(g), map(b))
                } else {
                    let v = 8 + (idx - 232) * 10;
                    Rgb::new(v, v, v)
                }
            }
        }
        .fallback(is_fg, self)
    }
}

impl Rgb {
    const fn fallback(self, _is_fg: bool, _palette: &TerminalPalette) -> Self {
        self
    }
}

/// Pure in-memory terminal emulator backed by `alacritty_terminal`.
pub struct TerminalEmulator {
    term: Term<TermEventListener>,
    parser: ansi::Processor,
    palette: TerminalPalette,
    generation: u64,
    bytes_processed: u64,
    exited: bool,
}

impl TerminalEmulator {
    pub fn new(size: TerminalSize) -> Self {
        Self::with_listener(size, TermEventListener::default())
    }

    pub fn with_pty_writer(
        size: TerminalSize,
        pty_writer: Arc<Mutex<Box<dyn Write + Send>>>,
    ) -> Self {
        Self::with_listener(
            size,
            TermEventListener {
                pty_writer: Some(pty_writer),
            },
        )
    }

    fn with_listener(size: TerminalSize, listener: TermEventListener) -> Self {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let dims = SimpleDimensions {
            cols: usize::from(size.cols),
            rows: usize::from(size.rows),
        };
        let config = TermConfig {
            scrolling_history: 10_000,
            ..TermConfig::default()
        };
        Self {
            term: Term::new(config, &dims, listener),
            parser: ansi::Processor::new(),
            palette: TerminalPalette::default(),
            generation: 0,
            bytes_processed: 0,
            exited: false,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.parser.advance(&mut self.term, bytes);
        self.bytes_processed = self.bytes_processed.saturating_add(bytes.len() as u64);
        self.generation = self.generation.saturating_add(1);
    }

    pub fn resize(&mut self, size: TerminalSize) {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let dims = SimpleDimensions {
            cols: usize::from(size.cols),
            rows: usize::from(size.rows),
        };
        self.term.resize(dims);
        self.generation = self.generation.saturating_add(1);
    }

    pub fn scroll_display(&mut self, delta_lines: i32) {
        self.term.scroll_display(Scroll::Delta(delta_lines));
        self.generation = self.generation.saturating_add(1);
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
        self.generation = self.generation.saturating_add(1);
    }

    pub fn mark_exited(&mut self) {
        self.exited = true;
        self.generation = self.generation.saturating_add(1);
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn app_cursor_mode(&self) -> bool {
        self.term.mode().contains(TermMode::APP_CURSOR)
    }

    pub fn snapshot(&self) -> TerminalSnapshot {
        let grid = self.term.grid();
        let rows = grid.screen_lines();
        let cols = grid.columns();
        let display_offset = grid.display_offset();
        let history_lines = grid.history_size();

        let cursor_point = grid.cursor.point;
        let cursor_screen_row = cursor_point.line.0 + display_offset as i32;
        let cursor_visible = self.term.mode().contains(TermMode::SHOW_CURSOR)
            && cursor_screen_row >= 0
            && (cursor_screen_row as usize) < rows;

        let mut lines = Vec::with_capacity(rows);
        for row_idx in 0..rows {
            let line = Line(row_idx as i32 - display_offset as i32);
            let mut cells = Vec::with_capacity(cols);
            let mut spans: Vec<TerminalSpan> = Vec::new();

            for col_idx in 0..cols {
                let raw = &grid[line][Column(col_idx)];
                let flags = raw.flags;
                let mut fg = self.palette.resolve(raw.fg, true);
                let mut bg = self.palette.resolve(raw.bg, false);
                if flags.contains(CellFlags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let bold = flags.contains(CellFlags::BOLD);
                let italic = flags.contains(CellFlags::ITALIC);
                let underline = flags.contains(CellFlags::UNDERLINE);
                let wide = flags.contains(CellFlags::WIDE_CHAR);
                let wide_spacer = flags.contains(CellFlags::WIDE_CHAR_SPACER);
                let ch = if raw.c == '\0' { ' ' } else { raw.c };

                cells.push(TerminalCell {
                    ch,
                    fg,
                    bg,
                    bold,
                    italic,
                    underline,
                    wide,
                    wide_spacer,
                });

                if wide_spacer {
                    continue;
                }

                let cell_cols = if wide { 2 } else { 1 };
                let can_merge = spans.last().is_some_and(|prev| {
                    prev.fg == fg
                        && prev.bg == bg
                        && prev.bold == bold
                        && prev.italic == italic
                        && prev.underline == underline
                        && prev.start_col + prev.width_cols == col_idx
                });

                if can_merge {
                    if let Some(last) = spans.last_mut() {
                        last.text.push(ch);
                        last.width_cols += cell_cols;
                    }
                } else {
                    let mut text = String::with_capacity(16);
                    text.push(ch);
                    spans.push(TerminalSpan {
                        start_col: col_idx,
                        width_cols: cell_cols,
                        text,
                        fg,
                        bg,
                        bold,
                        italic,
                        underline,
                    });
                }
            }

            lines.push(TerminalRow {
                row_index: row_idx,
                cells,
                spans,
            });
        }

        TerminalSnapshot {
            cols,
            rows,
            cursor: CursorSnapshot {
                col: cursor_point.column.0.min(cols.saturating_sub(1)),
                row: cursor_screen_row.clamp(0, rows.saturating_sub(1) as i32) as usize,
                visible: cursor_visible,
            },
            display_offset,
            history_lines,
            default_fg: self.palette.fg,
            default_bg: self.palette.bg,
            lines,
            generation: self.generation,
            bytes_processed: self.bytes_processed,
            exited: self.exited,
            app_cursor_mode: self.app_cursor_mode(),
            bracketed_paste: self.term.mode().contains(TermMode::BRACKETED_PASTE),
        }
    }
}

/// A reader keeps its own master descriptor. Dropping the UI's handle alone
/// will not wake a blocked read. The reader and the tab share a single owner
/// of the child handle so only one of them can terminate or reap it.
struct SessionChild(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for SessionChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _termination = self.0.kill();
            let _status = self.0.wait();
        }
    }
}

/// Live PTY-backed terminal session running its reader on a background OS thread.
pub struct PtySession {
    child: Arc<Mutex<Option<SessionChild>>>,
    emulator: Arc<Mutex<TerminalEmulator>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    shell_name: String,
    cwd: Option<PathBuf>,
}

impl Drop for PtySession {
    fn drop(&mut self) {
        let child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(child) = child {
            // portable-pty allows a shell a grace period on Unix. Never pay
            // for that wait in the Rune tab-close callback. On spawn failure
            // the guard is still dropped along with the unstarted closure.
            let _cleanup = thread::Builder::new()
                .name("pigcode-pty-close".into())
                .spawn(move || drop(child));
        }
    }
}

impl PtySession {
    pub fn spawn_shell(size: TerminalSize) -> Result<Self, TerminalError> {
        Self::spawn_shell_in_dir_with_wake(size, None, None)
    }

    pub fn spawn_shell_with_wake(
        size: TerminalSize,
        on_output: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, TerminalError> {
        Self::spawn_shell_in_dir_with_wake(size, None, on_output)
    }

    pub fn spawn_shell_in_dir_with_wake(
        size: TerminalSize,
        cwd: Option<&Path>,
        on_output: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, TerminalError> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| {
            if cfg!(windows) {
                "powershell.exe".to_owned()
            } else {
                "/bin/sh".to_owned()
            }
        });
        let shell_name = Path::new(&shell)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&shell)
            .to_owned();
        let mut cmd = CommandBuilder::new(shell);
        if let Some(dir) = cwd {
            cmd.cwd(dir);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("LANG", "en_US.UTF-8");
        Self::spawn_command_inner(cmd, size, shell_name, cwd.map(Path::to_path_buf), on_output)
    }

    pub fn spawn_command(cmd: CommandBuilder, size: TerminalSize) -> Result<Self, TerminalError> {
        Self::spawn_command_with_wake(cmd, size, None)
    }

    pub fn spawn_command_with_wake(
        cmd: CommandBuilder,
        size: TerminalSize,
        on_output: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, TerminalError> {
        Self::spawn_command_inner(cmd, size, "shell".into(), None, on_output)
    }

    fn spawn_command_inner(
        cmd: CommandBuilder,
        size: TerminalSize,
        shell_name: String,
        cwd: Option<PathBuf>,
        on_output: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, TerminalError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| TerminalError::OpenPty(err.to_string()))?;

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| TerminalError::Spawn(err.to_string()))?;
        let child = Arc::new(Mutex::new(Some(SessionChild(child))));
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| TerminalError::OpenPty(err.to_string()))?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .map_err(|err| TerminalError::OpenPty(err.to_string()))?,
        ));

        let emulator = Arc::new(Mutex::new(TerminalEmulator::with_pty_writer(
            size,
            Arc::clone(&writer),
        )));
        let reader_emu = Arc::clone(&emulator);
        let reader_child = Arc::clone(&child);

        thread::Builder::new()
            .name("pigcode-pty-reader".into())
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut emu) = reader_emu.lock() {
                                emu.feed(&buf[..n]);
                            }
                            if let Some(wake) = &on_output {
                                wake();
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                if let Ok(mut emu) = reader_emu.lock() {
                    emu.mark_exited();
                }
                if let Some(wake) = &on_output {
                    wake();
                }
                // EOF may arrive while the user keeps the exited tab open.
                // Take the handle out of the lock before waiting for the shell.
                let finished = reader_child
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                drop(finished);
            })
            .map_err(TerminalError::Io)?;

        Ok(Self {
            child,
            emulator,
            master: Mutex::new(pair.master),
            writer,
            shell_name,
            cwd,
        })
    }

    pub fn shell_name(&self) -> &str {
        &self.shell_name
    }

    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }

    pub fn write_bytes(&self, bytes: &[u8]) -> Result<(), TerminalError> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| TerminalError::Io(std::io::Error::other("writer mutex poisoned")))?;
        writer.write_all(bytes)?;
        writer.flush()?;
        Ok(())
    }

    pub fn send_special_key(&self, key: SpecialKey) -> Result<(), TerminalError> {
        let app_cursor = self
            .emulator
            .lock()
            .map(|emu| emu.app_cursor_mode())
            .unwrap_or(false);
        let bytes = encode_special_key(key, app_cursor);
        if !bytes.is_empty() {
            self.write_bytes(&bytes)?;
        }
        Ok(())
    }

    pub fn resize(&self, size: TerminalSize) -> Result<(), TerminalError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        if let Ok(master) = self.master.lock() {
            master
                .resize(PtySize {
                    rows: size.rows,
                    cols: size.cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|err| TerminalError::Resize(err.to_string()))?;
        }
        if let Ok(mut emu) = self.emulator.lock() {
            emu.resize(size);
        }
        Ok(())
    }

    pub fn scroll_display(&self, delta_lines: i32) {
        if let Ok(mut emu) = self.emulator.lock() {
            emu.scroll_display(delta_lines);
        }
    }

    pub fn scroll_to_bottom(&self) {
        if let Ok(mut emu) = self.emulator.lock() {
            emu.scroll_to_bottom();
        }
    }

    pub fn generation(&self) -> u64 {
        self.emulator
            .lock()
            .map(|emu| emu.generation())
            .unwrap_or(0)
    }

    pub fn snapshot(&self) -> TerminalSnapshot {
        self.emulator
            .lock()
            .expect("terminal emulator mutex poisoned")
            .snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    #[cfg(unix)]
    fn closing_a_tab_releases_a_quiet_pty_before_its_command_finishes() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf 'ready\\n'; exec sleep 10");
        let pty = PtySession::spawn_command(cmd, TerminalSize { cols: 40, rows: 8 }).unwrap();
        let reader = Arc::downgrade(&pty.emulator);
        let start = Instant::now();
        while pty.snapshot().bytes_processed == 0 && start.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(pty.snapshot().bytes_processed > 0 && !pty.snapshot().exited);
        drop(pty);
        let until = Instant::now() + Duration::from_secs(2);
        while reader.strong_count() != 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            reader.strong_count(),
            0,
            "the PTY reader must not keep the shell alive after its tab is closed"
        );
    }

    #[test]
    fn emulator_tracks_cjk_wide_cells_and_ansi_colors() {
        let mut emu = TerminalEmulator::new(TerminalSize { cols: 24, rows: 4 });
        emu.feed("\x1b[32m你好\x1b[0m Rust\r\n第二行".as_bytes());
        let snap = emu.snapshot();

        assert_eq!(snap.lines[0].cells[0].ch, '你');
        assert!(snap.lines[0].cells[0].wide);
        assert!(snap.lines[0].cells[1].wide_spacer);
        assert_eq!(snap.lines[0].cells[2].ch, '好');
        assert!(snap.lines[0].cells[2].wide);
        assert!(snap.lines[0].cells[3].wide_spacer);
        assert_eq!(
            snap.lines[0].cells[0].fg,
            TerminalPalette::default().ansi[2]
        );
        assert_eq!(snap.extract_selection((0, 0), (1, 10)), "你好 Rust\n第二行");
    }

    #[test]
    fn emulator_handles_high_throughput_50k_lines_quickly() {
        let mut emu = TerminalEmulator::new(TerminalSize { cols: 80, rows: 24 });
        let mut payload = String::with_capacity(350_000);
        for i in 1..=50_000 {
            use std::fmt::Write as _;
            writeln!(&mut payload, "{i}").expect("write to String never fails");
        }
        let start = Instant::now();
        emu.feed(payload.as_bytes());
        let elapsed = start.elapsed();
        let snap = emu.snapshot();
        assert!(
            elapsed < Duration::from_secs(2),
            "50k lines feed took too long: {elapsed:?}"
        );
        assert!(snap.history_lines > 1000);
        let last_non_empty = snap
            .lines
            .iter()
            .rev()
            .map(|r| {
                r.cells
                    .iter()
                    .filter(|c| !c.wide_spacer)
                    .map(|c| c.ch)
                    .collect::<String>()
            })
            .find(|s| !s.trim().is_empty())
            .unwrap_or_default();
        assert_eq!(last_non_empty.trim(), "50000");
    }

    #[test]
    fn emulator_replies_to_primary_device_attributes_query() {
        #[derive(Clone, Default)]
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("buf lock").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let captured = SharedBuf::default();
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(Box::new(captured.clone())));
        let mut emu =
            TerminalEmulator::with_pty_writer(TerminalSize { cols: 80, rows: 24 }, writer);
        // Primary Device Attributes (DA1) query sent by fish/zsh/vim on startup.
        emu.feed(b"\x1b[c");
        let reply = String::from_utf8(captured.0.lock().expect("buf").clone()).expect("utf8");
        assert!(
            reply.starts_with("\x1b[?") && reply.ends_with('c'),
            "expected DA1 reply (CSI ? ... c), got {reply:?}"
        );
    }

    #[test]
    fn encodes_ctrl_and_arrow_keys() {
        assert_eq!(encode_special_key(SpecialKey::Ctrl('c'), false), vec![0x03]);
        assert_eq!(encode_special_key(SpecialKey::Escape, false), vec![0x1b]);
        assert_eq!(encode_special_key(SpecialKey::Up, false), b"\x1b[A");
        assert_eq!(encode_special_key(SpecialKey::Up, true), b"\x1bOA");
    }

    #[cfg(unix)]
    #[test]
    fn live_pty_streams_cjk_output_wakes_callback_and_resizes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.arg("-c");
        cmd.arg("printf '\\033[32m中文PTY输出\\033[0m\\n'; sleep 0.05");
        cmd.env("LANG", "en_US.UTF-8");

        let pty = PtySession::spawn_command_with_wake(
            cmd,
            TerminalSize { cols: 40, rows: 8 },
            Some(Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::Relaxed);
            })),
        )
        .expect("spawn live pty");

        pty.resize(TerminalSize { cols: 60, rows: 12 })
            .expect("resize live pty");

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut found = false;
        while Instant::now() < deadline {
            let snap = pty.snapshot();
            let text = snap.extract_selection((0, 0), (snap.rows - 1, snap.cols - 1));
            if text.contains("中文PTY输出") {
                found = true;
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }

        assert!(found, "live PTY output did not contain expected CJK text");
        assert!(
            wakes.load(Ordering::Relaxed) >= 1,
            "wake callback did not fire"
        );
        let snap = pty.snapshot();
        assert_eq!((snap.cols, snap.rows), (60, 12));
    }
}
