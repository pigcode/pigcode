//! Unified thin-stroke monochrome SVG icons and official Agent brand marks for Pigcode desktop
//! (zero emoji icons, zero square backing tiles behind brand icons).

use rune::{Color, El, Icon, TextStyle, el, icon, text};

use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

/// File summary / link: open externally (`SquareArrowOutUpRight`)
pub static EXTERNAL_LINK: Icon = Icon {
    name: "pigcode-external-link",
    view: 24.0,
    body: r#"<path d="M21 13V19C21 20.1 20.1 21 19 21H5C3.9 21 3 20.1 3 19V5C3 3.9 3.9 3 5 3H11M21 3H15M21 3V9M21 3L11 13" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Turn navigator preview card: bookmark (outline)
pub static BOOKMARK: Icon = Icon {
    name: "pigcode-bookmark",
    view: 24.0,
    body: r#"<path d="M6.5 4.5C6.5 3.67 7.17 3 8 3H16C16.83 3 17.5 3.67 17.5 4.5V20.5L12 16.5L6.5 20.5V4.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Turn navigator preview card: bookmarked (filled)
pub static BOOKMARK_FILLED: Icon = Icon {
    name: "pigcode-bookmark-filled",
    view: 24.0,
    body: r#"<path d="M6.5 4.5C6.5 3.67 7.17 3 8 3H16C16.83 3 17.5 3.67 17.5 4.5V20.5L12 16.5L6.5 20.5V4.5Z" fill="currentColor" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Primary rail: Home (首页)
pub static HOME: Icon = Icon {
    name: "pigcode-home",
    view: 24.0,
    body: r#"<path d="M3.5 10.5L12 3.5L20.5 10.5V19.5C20.5 20.05 20.05 20.5 19.5 20.5H15V14.5H9V20.5H4.5C3.95 20.5 3.5 20.05 3.5 19.5V10.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Primary rail bottom: Settings (设置)
pub static SETTINGS: Icon = Icon {
    name: "pigcode-settings",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="3" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M19.4 15A1.65 1.65 0 0 0 19.73 16.82L19.79 16.88A2 2 0 1 1 16.96 19.71L16.9 19.65A1.65 1.65 0 0 0 15.08 19.32A1.65 1.65 0 0 0 14.08 20.83V21A2 2 0 1 1 10.08 21V20.91A1.65 1.65 0 0 0 9 19.4A1.65 1.65 0 0 0 7.18 19.73L7.12 19.79A2 2 0 1 1 4.29 16.96L4.35 16.9A1.65 1.65 0 0 0 4.68 15.08A1.65 1.65 0 0 0 3.17 14.08H3A2 2 0 1 1 3 10.08H3.09A1.65 1.65 0 0 0 4.6 9A1.65 1.65 0 0 0 4.27 7.18L4.21 7.12A2 2 0 1 1 7.04 4.29L7.1 4.35A1.65 1.65 0 0 0 8.92 4.68H9A1.65 1.65 0 0 0 10 3.17V3A2 2 0 1 1 14 3V3.09A1.65 1.65 0 0 0 15 4.6A1.65 1.65 0 0 0 16.82 4.27L16.88 4.21A2 2 0 1 1 19.71 7.04L19.65 7.1A1.65 1.65 0 0 0 19.32 8.92V9A1.65 1.65 0 0 0 20.83 10H21A2 2 0 1 1 21 14H20.91A1.65 1.65 0 0 0 19.4 15Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Topbar: Windows app menu hamburger
pub static HAMBURGER: Icon = Icon {
    name: "pigcode-hamburger",
    view: 24.0,
    body: r#"<path d="M4 7H20M4 12H20M4 17H20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>"#,
};

/// Topbar: toggle secondary sidebar
pub static SIDEBAR_LEFT: Icon = Icon {
    name: "pigcode-sidebar-left",
    view: 24.0,
    body: r#"<rect x="3" y="4" width="18" height="16" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M9 4V20" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Topbar / workbench strip: toggle right multi-tab workbench
pub static PANEL_RIGHT: Icon = Icon {
    name: "pigcode-panel-right",
    view: 24.0,
    body: r#"<rect x="2.75" y="4" width="18.5" height="16" rx="3.5" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="M16.8 7.5v9" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
};

/// Topbar: toggle bottom terminal drawer
pub static PANEL_BOTTOM: Icon = Icon {
    name: "pigcode-panel-bottom",
    view: 24.0,
    body: r#"<rect x="2.5" y="4" width="19" height="16" rx="3.3" fill="none" stroke="currentColor" stroke-width="1.8"/><path d="m6.4 8.8 3 2.9-3 2.9m5.7.3h4.4" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SEARCH: Icon = Icon {
    name: "pigcode-search",
    view: 24.0,
    body: r#"<circle cx="11" cy="11" r="6.5" fill="none" stroke="currentColor" stroke-width="1.7"/><path d="M16 16L20 20" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>"#,
};

pub static PENCIL: Icon = Icon {
    name: "pigcode-pencil",
    view: 24.0,
    body: r#"<path d="M16.5 4.5L19.5 7.5L8.5 18.5L4.5 19.5L5.5 15.5L16.5 4.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CLOCK: Icon = Icon {
    name: "pigcode-clock",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M12 7.5V12L15 13.8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SLIDERS: Icon = Icon {
    name: "pigcode-sliders",
    view: 24.0,
    body: r#"<path d="M3 7.8h3.3m4.8 0H21M3 16.2h10m4.9 0H21" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><g fill="none" stroke="currentColor" stroke-width="1.75"><circle cx="8.7" cy="7.8" r="2.4"/><circle cx="15.4" cy="16.2" r="2.4"/></g>"#,
};

// Larger two-tone marks for the workbench shortcuts. The small toolbar
// icons stay monochrome so they remain legible at 13–16 px.
pub static LAUNCH_FILES: Icon = Icon {
    name: "pigcode-launch-files",
    view: 32.0,
    body: r#"<path fill="currentColor" d="M2 8a3 3 0 0 1 3-3h6.5c1.3 0 2 .6 2.8 1.4L16 8h10a3 3 0 0 1 3 3v11H2Z" opacity=".64"/><path fill="currentColor" d="M2 14.5c0-1 .7-1.5 1.7-1.5h24.6c1.2 0 1.8.7 1.7 1.8l-.9 9.2a3 3 0 0 1-3 2.8H5.8a3 3 0 0 1-3-2.8Z"/>"#,
};

pub static LAUNCH_BROWSER: Icon = Icon {
    name: "pigcode-launch-browser",
    view: 32.0,
    body: r#"<circle cx="16" cy="16" r="14" fill="currentColor" opacity=".14"/><g stroke="currentColor" fill="none" stroke-width="1.8"><circle cx="16" cy="16" r="12.6"/><path d="M4 16h24m-22-7q10 5 20 0M6 23q10-5 20 0M16 3.5C8.4 8 8.4 24 16 28.5 23.6 24 23.6 8 16 3.5Z"/></g>"#,
};

pub static BROWSER_COMPASS: Icon = Icon {
    name: "pigcode-browser-compass",
    view: 64.0,
    body: r#"<circle cx="32" cy="32" r="30" fill="currentColor" opacity=".075"/><g stroke="currentColor" stroke-width="1.65" stroke-linecap="round" fill="none"><circle cx="32" cy="32" r="24"/><path opacity=".6" d="M32 12v3m0 34v3M12 32h3m34 0h3M18 18l1.8 1.8M46 46l-1.8-1.8M24.4 13.5l.8 1.9m13.6 33.2.8 1.9M13.5 24.4l1.9.8m33.2 13.6 1.9.8M24.4 50.5l.8-1.9m13.6-33.2.8-1.9M13.5 39.6l1.9-.8m33.2-13.6 1.9-.8"/></g><path d="M45.8 18.2 36.6 36.6 27.4 27.4Z" fill="currentColor"/><path d="M18.2 45.8 36.6 36.6 27.4 27.4Z" opacity=".38" fill="currentColor"/>"#,
};

pub static FOLDER: Icon = Icon {
    name: "pigcode-folder",
    view: 24.0,
    body: r#"<path d="M3.5 7C3.5 5.9 4.4 5 5.5 5H9.5L11.5 7.5H18.5C19.6 7.5 20.5 8.4 20.5 9.5V17.5C20.5 18.6 19.6 19.5 18.5 19.5H5.5C4.4 19.5 3.5 18.6 3.5 17.5V7Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
};

pub static FOLDER_PLUS: Icon = Icon {
    name: "pigcode-folder-plus",
    view: 24.0,
    body: r#"<path d="M2.8 7.1c0-1.25 1-2.25 2.25-2.25h4.4l2.3 2.5h7.1c1.3 0 2.35 1.05 2.35 2.35v7.6c0 1.3-1.05 2.35-2.35 2.35H5.05a2.25 2.25 0 0 1-2.25-2.25z" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linejoin="round"/><path d="M12 10.5v6m-3-3h6" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

pub static FILE: Icon = Icon {
    name: "pigcode-file",
    view: 24.0,
    body: r#"<path d="M6 3.5H14L18.5 8V20.5H6V3.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/><path d="M14 3.5V8H18.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
};

/// File explorer: code file icon (`< >` inside file frame)
pub static FILE_CODE: Icon = Icon {
    name: "pigcode-file-code",
    view: 24.0,
    body: r#"<path d="M6 3.5H14L18.5 8V20.5H6V3.5Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M14 3.5V8H18.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M10.2 12.2L8.4 14L10.2 15.8M13.8 12.2L15.6 14L13.8 15.8" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// File explorer: Markdown / prose / CSV document icon
pub static FILE_TEXT: Icon = Icon {
    name: "pigcode-file-text",
    view: 24.0,
    body: r#"<path d="M6 3.5H14L18.5 8V20.5H6V3.5Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M14 3.5V8H18.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M9 12.5H15.5M9 16H13.5" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round"/>"#,
};

/// File explorer: raster image & SVG icon
pub static FILE_IMAGE: Icon = Icon {
    name: "pigcode-file-image",
    view: 24.0,
    body: r#"<rect x="4" y="4.5" width="16" height="15" rx="2.2" fill="none" stroke="currentColor" stroke-width="1.6"/><circle cx="9" cy="9.5" r="1.2" fill="currentColor"/><path d="M5.5 17.5L10.5 12.5L13.5 15.5L16 13L19 16.5" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// File viewer toolbar: minus / zoom out
pub static MINUS: Icon = Icon {
    name: "pigcode-minus",
    view: 24.0,
    body: r#"<path d="M5 12H19" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

/// File viewer toolbar: copy relative path (crisp horizontal chain link glyph)
pub static LINK: Icon = Icon {
    name: "pigcode-link",
    view: 24.0,
    body: r#"<path d="M9.5 16.5H7.5C5 16.5 3 14.5 3 12C3 9.5 5 7.5 7.5 7.5H9.5M14.5 7.5H16.5C19 7.5 21 9.5 21 12C21 14.5 19 16.5 16.5 16.5H14.5M8.5 12H15.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// File viewer toolbar: table preview mode toggle (CSV/TSV)
pub static TABLE: Icon = Icon {
    name: "pigcode-table",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="17" height="15" rx="2" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M3.5 9.5H20.5M3.5 14.5H20.5M9.5 9.5V19.5" fill="none" stroke="currentColor" stroke-width="1.55"/>"#,
};

/// `±` diff / changes icon (matching opencode-rune Files Changed tab)
pub static DIFF_PM: Icon = Icon {
    name: "pigcode-diff-pm",
    view: 24.0,
    body: r#"<path d="M12 5V13M8 9H16M8 18H16" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/>"#,
};

pub static TERMINAL: Icon = Icon {
    name: "pigcode-terminal",
    view: 24.0,
    body: r#"<path d="M5 7L10 12L5 17M12 17H19" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static GLOBE: Icon = Icon {
    name: "pigcode-globe",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M3.8 12H20.2M12 3.5C14.5 6.2 15.6 9 15.6 12C15.6 15 14.5 17.8 12 20.5C9.5 17.8 8.4 15 8.4 12C8.4 9 9.5 6.2 12 3.5Z" fill="none" stroke="currentColor" stroke-width="1.5"/>"#,
};

pub static GIT_BRANCH: Icon = Icon {
    name: "pigcode-git-branch",
    view: 24.0,
    body: r#"<circle cx="7" cy="6" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="7" cy="18" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="17" cy="9" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M7 8.2V15.8M17 11.2C17 14 14.5 15.5 7 15.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static PLUS: Icon = Icon {
    name: "pigcode-plus",
    view: 24.0,
    body: r#"<path d="M12 5V19M5 12H19" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

pub static CLOSE: Icon = Icon {
    name: "pigcode-close",
    view: 24.0,
    body: r#"<path d="M7 7L17 17M17 7L7 17" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/>"#,
};

pub static CHEVRON_DOWN: Icon = Icon {
    name: "pigcode-chevron-down",
    view: 24.0,
    body: r#"<path d="M6.5 9.5L12 15L17.5 9.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CHEVRON_RIGHT: Icon = Icon {
    name: "pigcode-chevron-right",
    view: 24.0,
    body: r#"<path d="M9.5 6.5L15 12L9.5 17.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CHEVRON_LEFT: Icon = Icon {
    name: "pigcode-chevron-left",
    view: 24.0,
    body: r#"<path d="M14.5 6.5L9 12L14.5 17.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static MORE_HORIZONTAL: Icon = Icon {
    name: "pigcode-more-horizontal",
    view: 24.0,
    body: r#"<circle cx="5.5" cy="12" r="1.45" fill="currentColor"/><circle cx="12" cy="12" r="1.45" fill="currentColor"/><circle cx="18.5" cy="12" r="1.45" fill="currentColor"/>"#,
};

pub static MONITOR_SMARTPHONE: Icon = Icon {
    name: "pigcode-monitor-smartphone",
    view: 24.0,
    body: r#"<path d="M18 8V6a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="M10 19v-3.96 3.15" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/><path d="M7 19h5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/><rect x="16" y="12" width="6" height="10" rx="1.6" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

pub static FULL_VIEW_ENTER: Icon = Icon {
    name: "pigcode-full-view-enter",
    view: 24.0,
    body: r#"<path d="M13 5H19V11M11 19H5V13" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static FULL_VIEW_EXIT: Icon = Icon {
    name: "pigcode-full-view-exit",
    view: 24.0,
    body: r#"<path d="M20 10H14V4M4 14H10V20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static GRIP_VERTICAL: Icon = Icon {
    name: "pigcode-grip-vertical",
    view: 24.0,
    body: r#"<circle cx="9" cy="6.5" r="1.25" fill="currentColor"/><circle cx="15" cy="6.5" r="1.25" fill="currentColor"/><circle cx="9" cy="12" r="1.25" fill="currentColor"/><circle cx="15" cy="12" r="1.25" fill="currentColor"/><circle cx="9" cy="17.5" r="1.25" fill="currentColor"/><circle cx="15" cy="17.5" r="1.25" fill="currentColor"/>"#,
};

pub static MESSAGE_SQUARE: Icon = Icon {
    name: "pigcode-message-square",
    view: 24.0,
    body: r#"<path d="M20 15a2 2 0 0 1-2 2H8l-4 3.5V6a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CHEVRON_UP: Icon = Icon {
    name: "pigcode-chevron-up",
    view: 24.0,
    body: r#"<path d="M6.5 14.5L12 9L17.5 14.5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CALENDAR: Icon = Icon {
    name: "pigcode-calendar",
    view: 24.0,
    body: r#"<rect x="3.5" y="5" width="17" height="15.5" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M8 3.5V6.5M16 3.5V6.5M3.5 9.5H20.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static ARROW_UP: Icon = Icon {
    name: "pigcode-arrow-up",
    view: 24.0,
    body: r#"<path d="M12 18V6M6.5 11.5L12 6L17.5 11.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SHIELD: Icon = Icon {
    name: "pigcode-shield",
    view: 24.0,
    body: r#"<path d="M12 3.5L19 6.5V12C19 16.4 16 19.6 12 21C8 19.6 5 16.4 5 12V6.5L12 3.5Z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/>"#,
};

pub static HAND: Icon = Icon {
    name: "pigcode-hand",
    view: 24.0,
    body: r#"<path d="M8.5 12V6.5C8.5 5.7 9.2 5 10 5C10.8 5 11.5 5.7 11.5 6.5V11M11.5 11V5.5C11.5 4.7 12.2 4 13 4C13.8 4 14.5 4.7 14.5 5.5V11M14.5 11V6.8C14.5 6 15.2 5.3 16 5.3C16.8 5.3 17.5 6 17.5 6.8V13.8C17.5 17.5 14.8 20 11.4 20C8.4 20 6.5 18.1 5.6 15.6L4.4 12.4C4.1 11.6 4.5 10.7 5.3 10.4C6.1 10.1 7 10.5 7.4 11.2L8.5 12.8" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static COPY: Icon = Icon {
    name: "pigcode-copy",
    view: 24.0,
    body: r#"<rect x="9" y="9" width="11" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M15 9V6C15 4.9 14.1 4 13 4H6C4.9 4 4 4.9 4 6V13C4 14.1 4.9 15 6 15H9" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

pub static DOWNLOAD: Icon = Icon {
    name: "pigcode-download",
    view: 24.0,
    body: r#"<path d="M12 4.5V15.5M7.5 11L12 15.5L16.5 11M4.5 19.5H19.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static REFRESH: Icon = Icon {
    name: "pigcode-refresh",
    view: 24.0,
    body: r#"<path d="M20 12A8 8 0 1 1 17.6 6.3M20 4V9H15" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CUBE_LOGO: Icon = Icon {
    name: "pigcode-cube-logo",
    view: 24.0,
    body: r#"<path d="M12 3L20 7.5V16.5L12 21L4 16.5V7.5L12 3Z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/><path d="M12 12L20 7.5M12 12L4 7.5M12 12V21" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/>"#,
};

pub static LAPTOP: Icon = Icon {
    name: "pigcode-laptop",
    view: 24.0,
    body: r#"<rect x="4.5" y="5" width="15" height="11" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M2.5 19H21.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static SMARTPHONE: Icon = Icon {
    name: "pigcode-smartphone",
    view: 24.0,
    body: r#"<rect x="7" y="3" width="10" height="18" rx="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M11 17.5H13" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>"#,
};

pub static HOST_NODE: Icon = Icon {
    name: "pigcode-host-node",
    view: 24.0,
    body: r#"<rect x="4" y="4.5" width="16" height="6" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="4" y="13.5" width="16" height="6" rx="1.8" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="7.5" cy="7.5" r="0.9" fill="currentColor"/><circle cx="7.5" cy="16.5" r="0.9" fill="currentColor"/>"#,
};

pub static PLUG: Icon = Icon {
    name: "pigcode-plug",
    view: 24.0,
    body: r#"<path d="M9 4V8M15 4V8M7 8H17V11.5C17 14.2 14.8 16.5 12 16.5C9.2 16.5 7 14.2 7 11.5V8ZM12 16.5V20.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static PALETTE: Icon = Icon {
    name: "pigcode-palette",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="9" cy="10" r="1.1" fill="currentColor"/><circle cx="13" cy="8.5" r="1.1" fill="currentColor"/><circle cx="15.5" cy="12" r="1.1" fill="currentColor"/><circle cx="11.5" cy="15.5" r="1.1" fill="currentColor"/>"#,
};

pub static SPARK: Icon = Icon {
    name: "pigcode-spark",
    view: 24.0,
    body: r#"<path d="M12 3.5V20.5M4.6 7.8L19.4 16.2M19.4 7.8L4.6 16.2" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/>"#,
};

/// Skill mention & panel icon: Lucide `wand-sparkles` (24×24, aligned with ZCode).
pub static WAND_SPARKLES: Icon = Icon {
    name: "pigcode-wand-sparkles",
    view: 24.0,
    body: r#"<path d="m21.64 3.64-1.28-1.28a1.21 1.21 0 0 0-1.72 0L2.36 18.64a1.21 1.21 0 0 0 0 1.72l1.28 1.28a1.2 1.2 0 0 0 1.72 0L21.64 5.36a1.2 1.2 0 0 0 0-1.72" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="m14 7 3 3M5 6v4M19 14v4M10 2v2M7 8H3M21 16h-4M11 3H9" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Composer Computer Use entry button: Lucide `monitor-cog` (24×24, aligned with ZCode).
pub static MONITOR_COG: Icon = Icon {
    name: "pigcode-monitor-cog",
    view: 24.0,
    body: r#"<path d="M12 17V21M8 21H16" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><path d="M22 13V15A2 2 0 0 1 20 17H4A2 2 0 0 1 2 15V5A2 2 0 0 1 4 3H12" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"/><circle cx="18" cy="6" r="2.3" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M18 2.5V3.6M18 8.4V9.5M14.5 6H15.6M20.4 6H21.5M15.5 3.5L16.3 4.3M19.7 7.7L20.5 8.5M20.5 3.5L19.7 4.3M16.3 7.7L15.5 8.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

pub static BOT: Icon = Icon {
    name: "pigcode-bot",
    view: 24.0,
    body: r#"<path d="M12 8V4H8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><rect x="4" y="8" width="16" height="12" rx="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M2 14H4M20 14H22M9 13V15M15 13V15" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static CHECK: Icon = Icon {
    name: "pigcode-check",
    view: 24.0,
    body: r#"<path d="M5 12.5L9.5 17L19 7.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static CODE: Icon = Icon {
    name: "pigcode-code",
    view: 24.0,
    body: r#"<path d="M8.5 8L4.5 12L8.5 16M15.5 8L19.5 12L15.5 16M13.5 5.5L10.5 18.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static EYE: Icon = Icon {
    name: "pigcode-eye",
    view: 24.0,
    body: r#"<path d="M2.5 12C4.6 7.8 8 6 12 6C16 6 19.4 7.8 21.5 12C19.4 16.2 16 18 12 18C8 18 4.6 16.2 2.5 12Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><circle cx="12" cy="12" r="2.6" fill="none" stroke="currentColor" stroke-width="1.6"/>"#,
};

pub static EXTERNAL_TAB: Icon = Icon {
    name: "pigcode-external-tab",
    view: 24.0,
    body: r#"<path d="M14 5H19V10M19 5L11 13M10 6H6.5C5.67 6 5 6.67 5 7.5V17.5C5 18.33 5.67 19 6.5 19H16.5C17.33 19 18 18.33 18 17.5V14" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static FOLDER_OPEN: Icon = Icon {
    name: "pigcode-folder-open",
    view: 24.0,
    body: r#"<path d="M3.5 7.5C3.5 6.4 4.4 5.5 5.5 5.5H9.5L11.5 8H18.5C19.6 8 20.5 8.9 20.5 10V11H5.8L3.5 17.5V7.5ZM5.8 11H21L19.1 17.7C18.8 18.8 17.8 19.5 16.7 19.5H5.2C4.1 19.5 3.3 18.5 3.6 17.4L5.8 11Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/>"#,
};

pub static DETAILS_CARD: Icon = Icon {
    name: "pigcode-details-card",
    view: 24.0,
    body: r#"<rect x="3.5" y="3.5" width="17" height="17" rx="3" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M8 9H16M8 12.5H16M8 16H13" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static PIN: Icon = Icon {
    name: "pigcode-pin",
    view: 24.0,
    body: r#"<path d="M9 4.5H15L14 10L17.5 13.5H6.5L10 10L9 4.5ZM12 13.5V20" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static ARCHIVE: Icon = Icon {
    name: "pigcode-archive",
    view: 24.0,
    body: r#"<rect x="3.5" y="4.5" width="17" height="4" rx="1.2" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M5 8.5V18C5 18.8 5.7 19.5 6.5 19.5H17.5C18.3 19.5 19 18.8 19 18V8.5M10 12.5H14" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static MAXIMIZE_2: Icon = Icon {
    name: "pigcode-maximize-2",
    view: 24.0,
    body: r#"<path d="M15 3H21V9M9 21H3V15M21 3L14 10M3 21L10 14" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static MINIMIZE_2: Icon = Icon {
    name: "pigcode-minimize-2",
    view: 24.0,
    body: r#"<path d="M4 14H10V20M20 10H14V4M14 10L21 3M10 14L3 21" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static ARROW_DOWN: Icon = Icon {
    name: "pigcode-arrow-down",
    view: 24.0,
    body: r#"<path d="M12 6V18M6.5 12.5L12 18L17.5 12.5" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static WRAP_TEXT: Icon = Icon {
    name: "pigcode-wrap-text",
    view: 24.0,
    body: r#"<path d="M4 6H20M4 12H16.5C18.43 12 20 13.57 20 15.5C20 17.43 18.43 19 16.5 19H12M14.5 16.5L12 19L14.5 21.5M4 18H8.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static ALERT_CIRCLE: Icon = Icon {
    name: "pigcode-alert-circle",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M12 8V12.5" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><circle cx="12" cy="16" r="0.9" fill="currentColor"/>"#,
};

pub static INFO_CIRCLE: Icon = Icon {
    name: "pigcode-info-circle",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M12 11V16" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"/><circle cx="12" cy="8" r="0.9" fill="currentColor"/>"#,
};

pub static STOP_CIRCLE: Icon = Icon {
    name: "pigcode-stop-circle",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="9.2" y="9.2" width="5.6" height="5.6" rx="1" fill="none" stroke="currentColor" stroke-width="1.6"/>"#,
};

pub static STAR: Icon = Icon {
    name: "pigcode-star",
    view: 24.0,
    body: r#"<path d="M12 3.4L14.65 8.77L20.58 9.63L16.29 13.81L17.3 19.72L12 16.93L6.7 19.72L7.71 13.81L3.42 9.63L9.35 8.77L12 3.4Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static STAR_FILLED: Icon = Icon {
    name: "pigcode-star-filled",
    view: 24.0,
    body: r#"<path d="M12 3.4L14.65 8.77L20.58 9.63L16.29 13.81L17.3 19.72L12 16.93L6.7 19.72L7.71 13.81L3.42 9.63L9.35 8.77L12 3.4Z" fill="currentColor" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round"/>"#,
};

pub static LIST_CHECKS: Icon = Icon {
    name: "pigcode-list-checks",
    view: 24.0,
    body: r#"<path d="M4 7.5L5.8 9.3L9 5.8M12 7.5H20M4 13.5L5.8 15.3L9 11.8M12 13.5H20M12 19.5H20M4 19.5H8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static SHIELD_ALERT: Icon = Icon {
    name: "pigcode-shield-alert",
    view: 24.0,
    body: r#"<path d="M12 3.5L19 6.5V12C19 16.4 16 19.6 12 21C8 19.6 5 16.4 5 12V6.5L12 3.5Z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/><path d="M12 8.5V12.5" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round"/><circle cx="12" cy="15.8" r="0.85" fill="currentColor"/>"#,
};

pub static SHIELD_CHECK: Icon = Icon {
    name: "pigcode-shield-check",
    view: 24.0,
    body: r#"<path d="M12 3.5L19 6.5V12C19 16.4 16 19.6 12 21C8 19.6 5 16.4 5 12V6.5L12 3.5Z" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linejoin="round"/><path d="M8.8 12.2L11 14.4L15.4 9.8" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Thin-stroke monochrome reasoning / thought icon for Reasoning rows and reasoning-only SummaryGroups.
pub static BRAIN: Icon = Icon {
    name: "pigcode-brain",
    view: 24.0,
    body: r#"<path d="M12 5V19M9.5 4.8C7.8 4.8 6.5 6.1 6.5 7.7C5.1 8.2 4.2 9.5 4.2 11C4.2 12.2 4.8 13.3 5.8 13.9C5.5 14.5 5.4 15.1 5.4 15.8C5.4 17.7 7 19.2 8.9 19.2C10.1 19.2 11.2 18.6 11.8 17.6M14.5 4.8C16.2 4.8 17.5 6.1 17.5 7.7C18.9 8.2 19.8 9.5 19.8 11C19.8 12.2 19.2 13.3 18.2 13.9C18.5 14.5 18.6 15.1 18.6 15.8C18.6 17.7 17 19.2 15.1 19.2C13.9 19.2 12.8 18.6 12.2 17.6" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Thin-stroke fork icon for user bubble menu ("从此消息创建新会话").
pub static FORK: Icon = Icon {
    name: "pigcode-fork",
    view: 24.0,
    body: r#"<circle cx="7" cy="6" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="17" cy="6" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="12" cy="18" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M7 8.2V10.5C7 11.9 8.1 13 9.5 13H14.5C15.9 13 17 11.9 17 10.5V8.2M12 13V15.8" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Thin-stroke undo / rewind icon for user bubble menu ("撤销").
pub static UNDO: Icon = Icon {
    name: "pigcode-undo",
    view: 24.0,
    body: r#"<path d="M9 14L4 9L9 4" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/><path d="M4 9H14.5C17.5 9 20 11.5 20 14.5C20 17.5 17.5 20 14.5 20H11" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Usage filter bar: All providers (`LayoutGrid`, matching cc-switch top filter bar).
pub static LAYOUT_GRID: Icon = Icon {
    name: "pigcode-layout-grid",
    view: 24.0,
    body: r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="13.5" y="13.5" width="7" height="7" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Usage Hero overview: telemetry activity pulse (`Activity`).
pub static ACTIVITY: Icon = Icon {
    name: "pigcode-activity",
    view: 24.0,
    body: r#"<path d="M21 12H17.5L15 19.5L9 4.5L6.5 12H3" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Bot routine manual run trigger (`Play`).
pub static PLAY: Icon = Icon {
    name: "pigcode-play",
    view: 24.0,
    body: r#"<path d="M7.5 5.5L18.5 12L7.5 18.5V5.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
};

/// Bot / routine delete action (`Trash2`).
pub static TRASH: Icon = Icon {
    name: "pigcode-trash",
    view: 24.0,
    body: r#"<path d="M4.5 6.5H19.5M9.5 6.5V4.8C9.5 4.1 10.1 3.5 10.8 3.5H13.2C13.9 3.5 14.5 4.1 14.5 4.8V6.5M6.5 6.5L7.3 18.8C7.4 19.8 8.2 20.5 9.2 20.5H14.8C15.8 20.5 16.6 19.8 16.7 18.8L17.5 6.5M10 10.5V16.5M14 10.5V16.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Bot drawer primary model selector (`Cpu`).
pub static CPU: Icon = Icon {
    name: "pigcode-cpu",
    view: 24.0,
    body: r#"<rect x="6.5" y="6.5" width="11" height="11" rx="2" fill="none" stroke="currentColor" stroke-width="1.6"/><rect x="10" y="10" width="4" height="4" rx="0.6" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M9.5 3.5V6.5M14.5 3.5V6.5M9.5 17.5V20.5M14.5 17.5V20.5M3.5 9.5H6.5M3.5 14.5H6.5M17.5 9.5H20.5M17.5 14.5H20.5" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round"/>"#,
};

/// Bot backup model fallback chain (`Repeat`).
pub static REPEAT: Icon = Icon {
    name: "pigcode-repeat",
    view: 24.0,
    body: r#"<path d="M17 3.5L20 6.5L17 9.5M4 11V9.5C4 7.8 5.3 6.5 7 6.5H20M7 20.5L4 17.5L7 14.5M20 13V14.5C20 16.2 18.7 17.5 17 17.5H4" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Bot notification policy (`Bell`).
pub static BELL: Icon = Icon {
    name: "pigcode-bell",
    view: 24.0,
    body: r#"<path d="M6.5 9.5C6.5 6.5 8.9 4 12 4C15.1 4 17.5 6.5 17.5 9.5C17.5 14 19.2 15.8 20 16.8H4C4.8 15.8 6.5 14 6.5 9.5Z" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round"/><path d="M10 19.5C10.5 20.3 11.2 20.7 12 20.7C12.8 20.7 13.5 20.3 14 19.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};

/// Bot IM bubble action: emoji reaction trigger (`Smile`).
pub static SMILE: Icon = Icon {
    name: "pigcode-smile",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8.5" fill="none" stroke="currentColor" stroke-width="1.6"/><path d="M8.5 14.3C9.4 15.6 10.6 16.3 12 16.3C13.4 16.3 14.6 15.6 15.5 14.3" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/><circle cx="9.2" cy="10" r="1" fill="currentColor"/><circle cx="14.8" cy="10" r="1" fill="currentColor"/>"#,
};

/// Bot IM bubble action: quote reply (`CornerUpLeft`).
pub static REPLY: Icon = Icon {
    name: "pigcode-reply",
    view: 24.0,
    body: r#"<path d="M9 14L4 9L9 4" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/><path d="M20 19.5V13C20 10.8 18.2 9 16 9H4" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Schedules template: daily standup (`Target`).
pub static TARGET: Icon = Icon {
    name: "pigcode-target",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="12" cy="12" r="5" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="12" cy="12" r="1.5" fill="currentColor"/>"#,
};

/// Schedules action/status: pause (`Pause`).
pub static PAUSE: Icon = Icon {
    name: "pigcode-pause",
    view: 24.0,
    body: r#"<rect x="6.5" y="5" width="3.5" height="14" rx="1" fill="none" stroke="currentColor" stroke-width="1.65"/><rect x="14" y="5" width="3.5" height="14" rx="1" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Crisp thin-stroke monochrome mark for generic ACP protocol adapters (replaces faint `(A)` circle).
pub static AGENT_ACP: Icon = Icon {
    name: "agent-brand-acp",
    view: 24.0,
    body: r#"<path d="M12 3.2L19.4 7.5V16.5L12 20.8L4.6 16.5V7.5L12 3.2Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/><circle cx="12" cy="12" r="2.3" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M12 3.5V9.7M19 16.2L14 13.2M5 16.2L10 13.2" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round"/>"#,
};

// ---------------------------------------------------------------------------
// Official Agent Brand SVG Marks (sourced from pigcode/pigcode-electron)
// ---------------------------------------------------------------------------

/// Official Anthropic Claude starburst mark (brand color `#D97757`, drawn directly with no backing tile).
pub static AGENT_CLAUDE: Icon = Icon::svg(
    "agent-brand-claude",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 257"><path fill="currentColor" d="m50.228 170.321 50.357-28.257.843-2.463-.843-1.361h-2.462l-8.426-.518-28.775-.778-24.952-1.037-24.175-1.296-6.092-1.297L0 125.796l.583-3.759 5.12-3.434 7.324.648 16.202 1.101 24.304 1.685 17.629 1.037 26.118 2.722h4.148l.583-1.685-1.426-1.037-1.101-1.037-25.147-17.045-27.22-18.017-14.258-10.37-7.713-5.25-3.888-4.925-1.685-10.758 7-7.713 9.397.649 2.398.648 9.527 7.323 20.35 15.75L94.817 91.9l3.889 3.24 1.555-1.102.195-.777-1.75-2.917-14.453-26.118-15.425-26.572-6.87-11.018-1.814-6.61c-.648-2.723-1.102-4.991-1.102-7.778l7.972-10.823L71.42 0 82.05 1.426l4.472 3.888 6.61 15.101 10.694 23.786 16.591 32.34 4.861 9.592 2.592 8.879.973 2.722h1.685v-1.556l1.36-18.211 2.528-22.36 2.463-28.776.843-8.1 4.018-9.722 7.971-5.25 6.222 2.981 5.12 7.324-.713 4.73-3.046 19.768-5.962 30.98-3.889 20.739h2.268l2.593-2.593 10.499-13.934 17.628-22.036 7.778-8.749 9.073-9.657 5.833-4.601h11.018l8.1 12.055-3.628 12.443-11.342 14.388-9.398 12.184-13.48 18.147-8.426 14.518.778 1.166 2.01-.194 30.46-6.481 16.462-2.982 19.637-3.37 8.88 4.148.971 4.213-3.5 8.62-20.998 5.184-24.628 4.926-36.682 8.685-.454.324.519.648 16.526 1.555 7.065.389h17.304l32.21 2.398 8.426 5.574 5.055 6.805-.843 5.184-12.962 6.611-17.498-4.148-40.83-9.721-14-3.5h-1.944v1.167l11.666 11.406 21.387 19.314 26.767 24.887 1.36 6.157-3.434 4.86-3.63-.518-23.526-17.693-9.073-7.972-20.545-17.304h-1.36v1.814l4.73 6.935 25.017 37.59 1.296 11.536-1.814 3.76-6.481 2.268-7.13-1.297-14.647-20.544-15.1-23.138-12.185-20.739-1.49.843-7.194 77.448-3.37 3.953-7.778 2.981-6.48-4.925-3.436-7.972 3.435-15.749 4.148-20.544 3.37-16.333 3.046-20.285 1.815-6.74-.13-.454-1.49.194-15.295 20.999-23.267 31.433-18.406 19.702-4.407 1.75-7.648-3.954.713-7.064 4.277-6.286 25.47-32.405 15.36-20.092 9.917-11.6-.065-1.686h-.583L44.07 198.125l-12.055 1.555-5.185-4.86.648-7.972 2.463-2.593 20.35-13.999-.064.065Z"/></svg>"#,
);

/// Official OpenAI / Codex knot mark (inherits foreground ink).
pub static AGENT_OPENAI: Icon = Icon::svg(
    "agent-brand-openai",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 260"><path fill="currentColor" d="M239.184 106.203a64.716 64.716 0 0 0-5.576-53.103C219.452 28.459 191 15.784 163.213 21.74A65.586 65.586 0 0 0 52.096 45.22a64.716 64.716 0 0 0-43.23 31.36c-14.31 24.602-11.061 55.634 8.033 76.74a64.665 64.665 0 0 0 5.525 53.102c14.174 24.65 42.644 37.324 70.446 31.36a64.72 64.72 0 0 0 48.754 21.744c28.481.025 53.714-18.361 62.414-45.481a64.767 64.767 0 0 0 43.229-31.36c14.137-24.558 10.875-55.423-8.083-76.483Zm-97.56 136.338a48.397 48.397 0 0 1-31.105-11.255l1.535-.87 51.67-29.825a8.595 8.595 0 0 0 4.247-7.367v-72.85l21.845 12.636c.218.111.37.32.409.563v60.367c-.056 26.818-21.783 48.545-48.601 48.601Zm-104.466-44.61a48.345 48.345 0 0 1-5.781-32.589l1.534.921 51.722 29.826a8.339 8.339 0 0 0 8.441 0l63.181-36.425v25.221a.87.87 0 0 1-.358.665l-52.335 30.184c-23.257 13.398-52.97 5.431-66.404-17.803ZM23.549 85.38a48.499 48.499 0 0 1 25.58-21.333v61.39a8.288 8.288 0 0 0 4.195 7.316l62.874 36.272-21.845 12.636a.819.819 0 0 1-.767 0L41.353 151.53c-23.211-13.454-31.171-43.144-17.804-66.405v.256Zm179.466 41.695-63.08-36.63L161.73 77.86a.819.819 0 0 1 .768 0l52.233 30.184a48.6 48.6 0 0 1-7.316 87.635v-61.391a8.544 8.544 0 0 0-4.4-7.213Zm21.742-32.69-1.535-.922-51.619-30.081a8.39 8.39 0 0 0-8.492 0L99.98 99.808V74.587a.716.716 0 0 1 .307-.665l52.233-30.133a48.652 48.652 0 0 1 72.236 50.391v.205ZM88.061 139.097l-21.845-12.585a.87.87 0 0 1-.41-.614V65.685a48.652 48.652 0 0 1 79.757-37.346l-1.535.87-51.67 29.825a8.595 8.595 0 0 0-4.246 7.367l-.051 72.697Zm11.868-25.58 28.138-16.217 28.188 16.218v32.434l-28.086 16.218-28.188-16.218-.052-32.434Z"/></svg>"#,
);

/// Official Google Antigravity multi-color brand mark (rasterized natively in colour by Rune `resvg`).
pub static AGENT_ANTIGRAVITY: Icon = Icon::svg(
    "agent-brand-antigravity",
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 180 180" fill="none"><path d="M144.248 149.062C151.748 154.688 162.998 150.938 152.685 140.625C121.748 110.625 128.31 28.125 89.8727 28.125C51.4352 28.125 57.9977 110.625 27.0602 140.625C15.8102 151.875 27.9977 154.688 35.4977 149.062C64.5602 129.375 62.6852 94.6875 89.8727 94.6875C117.06 94.6875 115.185 129.375 144.248 149.062Z" fill="#3186FF"/><mask id="ag_m0" style="mask-type:alpha" maskUnits="userSpaceOnUse" x="22" y="28" width="136" height="125"><path d="M144.248 149.062C151.748 154.688 162.998 150.938 152.685 140.625C121.748 110.625 128.31 28.125 89.8727 28.125C51.4352 28.125 57.9977 110.625 27.0602 140.625C15.8102 151.875 27.9977 154.688 35.4977 149.062C64.5602 129.375 62.6852 94.6875 89.8727 94.6875C117.06 94.6875 115.185 129.375 144.248 149.062Z" fill="white"/></mask><g mask="url(#ag_m0)"><g filter="url(#ag_f0)"><ellipse cx="36.6225" cy="43.0872" rx="36.6225" ry="43.0872" transform="matrix(-0.112784 0.99362 -0.99362 -0.112781 106.557 -26.4847)" fill="#FFE432"/></g><g filter="url(#ag_f1)"><ellipse cx="155.163" cy="54.9292" rx="47.4118" ry="48.4541" transform="rotate(76.9243 155.163 54.9292)" fill="#FC413D"/></g><g filter="url(#ag_f2)"><ellipse cx="14.6006" cy="65.4425" rx="49.5515" ry="64.192" transform="rotate(74.1257 14.6006 65.4425)" fill="#00B95C"/></g><g filter="url(#ag_f3)"><ellipse cx="18.1226" cy="67.414" rx="48.5679" ry="53.4688" transform="rotate(45.6065 18.1226 67.414)" fill="#00B95C"/></g><g filter="url(#ag_f4)"><ellipse cx="121.837" cy="166.945" rx="46.6356" ry="44.9084" transform="rotate(76.9243 121.837 166.945)" fill="#3186FF"/></g><g filter="url(#ag_f5)"><ellipse cx="53.9456" cy="56.8997" rx="53.9456" ry="56.8997" transform="matrix(-0.409539 0.912293 -0.912294 -0.409537 162.811 -25.895)" fill="#FBBC04"/></g><g filter="url(#ag_f6)"><path d="M4.21557 239.063C-25.3231 227.467 25.1577 132.061 37.7105 100.085C50.2634 68.1097 84.3853 51.5888 113.924 63.1848C143.463 74.7809 178.474 138.65 165.921 170.626C153.368 202.601 33.7543 250.659 4.21557 239.063Z" fill="#3186FF"/></g><g filter="url(#ag_f7)"><ellipse cx="148.928" cy="36.7252" rx="71.1018" ry="44.199" transform="rotate(34.0763 148.928 36.7252)" fill="#FC413D"/></g></g><defs><filter id="ag_f0" x="4" y="-44" width="111" height="98" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="6.25"/></filter><filter id="ag_f1" x="46" y="-53" width="218" height="216" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="30.2"/></filter><filter id="ag_f2" x="-100" y="-37" width="229" height="204" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="25.7"/></filter><filter id="ag_f3" x="-84" y="-35" width="205" height="205" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="25.7"/></filter><filter id="ag_f4" x="28" y="72" width="188" height="191" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="24.4"/></filter><filter id="ag_f5" x="-12" y="-99" width="201" height="197" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="22.1"/></filter><filter id="ag_f6" x="-44" y="20" width="253" height="260" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="19.8"/></filter><filter id="ag_f7" x="14" y="-85" width="269" height="244" filterUnits="userSpaceOnUse"><feGaussianBlur stdDeviation="27"/></filter></defs></svg>"##,
);

/// Official Google Gemini 4-point sparkle mark (distinct from Antigravity's colorful arch).
pub static AGENT_GEMINI: Icon = Icon::svg(
    "agent-brand-gemini",
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><defs><linearGradient id="gem_g" x1="15%" y1="15%" x2="85%" y2="85%"><stop offset="0%" stop-color="#4796E3"/><stop offset="52%" stop-color="#9177C7"/><stop offset="100%" stop-color="#CA6673"/></linearGradient></defs><path fill="url(#gem_g)" d="M12 1.2C12.45 7.05 16.95 11.55 22.8 12C16.95 12.45 12.45 16.95 12 22.8C11.55 16.95 7.05 12.45 1.2 12C7.05 11.55 11.55 7.05 12 1.2Z"/></svg>"##,
);

/// Official OpenCode dual-tone mark (Light theme palette).
pub static AGENT_OPENCODE_LIGHT: Icon = Icon::svg(
    "agent-brand-opencode-light",
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 40"><path fill="#CFCECD" d="M24 32H8V16H24V32Z"/><path fill="#211E1E" d="M24 8H8V32H24V8ZM32 40H0V0H32V40Z"/></svg>"##,
);

/// Official OpenCode dual-tone mark (Dark theme palette).
pub static AGENT_OPENCODE_DARK: Icon = Icon::svg(
    "agent-brand-opencode-dark",
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 40"><path fill="#4B4646" d="M24 32H8V16H24V32Z"/><path fill="#F1ECEC" d="M24 8H8V32H24V8ZM32 40H0V0H32V40Z"/></svg>"##,
);

/// Official Cursor isometric cube mark (inherits foreground ink).
pub static AGENT_CURSOR: Icon = Icon::svg(
    "agent-brand-cursor",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 466.73 532.09"><path fill="currentColor" d="M457.43,125.94L244.42,2.96c-6.84-3.95-15.28-3.95-22.12,0L9.3,125.94c-5.75,3.32-9.3,9.46-9.3,16.11v247.99c0,6.65,3.55,12.79,9.3,16.11l213.01,122.98c6.84,3.95,15.28,3.95,22.12,0l213.01-122.98c5.75-3.32,9.3-9.46,9.3-16.11v-247.99c0-6.65-3.55-12.79-9.3-16.11h-.01ZM444.05,151.99l-205.63,356.16c-1.39,2.4-5.06,1.42-5.06-1.36v-233.21c0-4.66-2.49-8.97-6.53-11.31L24.87,145.67c-2.4-1.39-1.42-5.06,1.36-5.06h411.26c5.84,0,9.49,6.33,6.57,11.39h-.01Z"/></svg>"#,
);

/// Official Grok slash-orbit mark (inherits foreground ink).
pub static AGENT_GROK: Icon = Icon::svg(
    "agent-brand-grok",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" d="M9.26905 15.284L17.2479 9.36086C17.6391 9.07047 18.1981 9.18374 18.3845 9.63478C19.3655 12.0135 18.9272 14.8721 16.9755 16.8349C15.0238 18.7976 12.3082 19.228 9.8261 18.2477L7.1146 19.5102C11.0037 22.1834 15.7263 21.5223 18.6774 18.5525C21.0182 16.1985 21.7432 12.9897 21.0653 10.0961L21.0714 10.1023C20.0884 5.85143 21.3131 4.15233 23.8218 0.677913C23.8812 0.595532 23.9406 0.513151 24 0.428711L20.6987 3.74866V3.73836L9.267 15.2861"/><path fill="currentColor" d="M7.62249 16.7237C4.83113 14.0422 5.3124 9.89222 7.69417 7.49905C9.45541 5.72786 12.341 5.00497 14.86 6.06768L17.5653 4.81138C17.0779 4.45714 16.4533 4.07613 15.7365 3.80839C12.4966 2.46764 8.6178 3.13492 5.98413 5.78141C3.45081 8.32904 2.65415 12.2463 4.02219 15.5889C5.04412 18.0871 3.36889 19.8541 1.68137 21.6377C1.08337 22.2699 0.483318 22.9022 0 23.5716L7.62045 16.7257"/></svg>"#,
);

/// Official Pi Coding Agent geometric mark (inherits foreground ink).
pub static AGENT_PI: Icon = Icon::svg(
    "agent-brand-pi",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="165.29 165.29 469.43 469.43"><path fill="currentColor" fill-rule="evenodd" d="M165.29 165.29H517.36V400H400V517.36H282.65V634.72H165.29ZM282.65 282.65V400H400V282.65Z"/><path fill="currentColor" d="M517.36 400H634.72V634.72H517.36Z"/></svg>"#,
);

/// Official Fx brand mark (inherits foreground ink).
pub static AGENT_FX: Icon = Icon::svg(
    "agent-brand-fx",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="166.241 0 155.861 156"><path fill="currentColor" d="M237.89 0C243.18 0 249.38 1.42 253.03 3.07L255.09 4.01L250.08 18.63L247.68 17.75C244.9 16.72 241.94 15.8 238.49 15.8C234.98 15.8 232.79 16.56 231.08 18.32C229.23 20.23 227.63 23.64 226.23 29.76L225.14 34.85H241.67L260.43 34.95L260.69 34.95L260.84 35.17L278.85 61.63L296.74 34.95H320.87L291.68 76.74L322.1 119.75H299.33L299.18 119.55L241.14 40.48L239.35 49.4H222.07L205.69 127.21C203.93 135.71 201.19 142.84 196.78 147.87C192.27 153.01 186.2 155.75 178.34 155.75C174.18 155.75 170.75 155.11 167.91 154.11L166.24 153.52V137.18L166.9 137.4L169.53 138.28C172.18 139.16 174.41 139.8 177.14 139.8C178.53 139.8 179.7 139.53 180.73 138.98C181.76 138.43 182.68 137.6 183.52 136.44C185.3 133.99 186.72 130.13 187.9 124.67L203.76 49.4H189.87L191.76 39.44L192.04 39.35L206.82 34.47L208.15 28.64C210.52 18.21 213.77 10.94 218.71 6.32C223.74 1.61 230.13 0 237.89 0ZM273.99 99.08L260.07 120.25H234.54L261 82.02L273.99 99.08Z"/></svg>"#,
);

/// Official Kiro ghost silhouette (drawn directly without any square backing tile).
pub static AGENT_KIRO: Icon = Icon::svg(
    "agent-brand-kiro",
    r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="220 170 760 880"><path fill="#9046FF" fill-rule="evenodd" d="M398.554 818.914C316.315 1001.03 491.477 1046.74 620.672 940.156C658.687 1059.66 801.052 970.473 852.234 877.795C964.787 673.567 919.318 465.357 907.64 422.374C827.637 129.443 427.623 128.946 358.8 423.865C342.651 475.544 342.402 534.18 333.458 595.051C328.986 625.86 325.507 645.488 313.83 677.785C306.873 696.424 297.68 712.819 282.773 740.645C259.915 783.881 269.604 867.113 387.87 823.883L399.051 818.914H398.554ZM636.123 549.353C603.328 549.353 598.359 510.097 598.359 486.742C598.359 465.623 602.086 448.977 609.293 438.293C615.504 428.852 624.697 424.131 636.123 424.131C647.555 424.131 657.492 428.852 664.447 438.541C672.398 449.474 676.623 466.12 676.623 486.742C676.623 525.998 661.471 549.353 636.375 549.353H636.123ZM771.24 549.353C738.445 549.353 733.477 510.097 733.477 486.742C733.477 465.623 737.203 448.977 744.41 438.293C750.621 428.852 759.814 424.131 771.24 424.131C782.672 424.131 792.609 428.852 799.564 438.541C807.516 449.474 811.74 466.12 811.74 486.742C811.74 525.998 796.588 549.353 771.492 549.353H771.24Z"/></svg>"##,
);

/// An infinity mark for Muse Code.
pub static AGENT_MUSE: Icon = Icon::svg(
    "agent-brand-muse",
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M12 12C9 7.3 7.4 5.4 5.5 5.4 2.7 5.4 1 10.9 1 14.4c0 2.6 1.2 4.2 3.1 4.2 3 0 4.4-4.1 7.9-9 1.8-2.6 3.7-4.2 5.5-4.2 3 0 5.5 5.4 5.5 9 0 2.8-1.3 4.2-3.2 4.2-2.9 0-4.4-2.4-7.8-6.6Z" stroke="currentColor" stroke-width="2" stroke-linejoin="round" fill="none"/></svg>"#,
);

/// Recognized official Agent brands matching `pigcode/pigcode-electron/packages/ui-primitives/src/components/agent-icon.tsx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBrand {
    Claude,
    Codex,
    Antigravity,
    Gemini,
    OpenCode,
    Cursor,
    Grok,
    Pi,
    Fx,
    Kiro,
    Muse,
}

/// Explicit driver metadata wins over user-chosen instance ids and display names.
pub fn driver_key<'a>(adapter: &'a str, kind: Option<&'a str>) -> &'a str {
    match kind {
        Some("cursor") => "grok",
        Some(key) => key,
        None => adapter,
    }
}

pub fn option_key(option: &pigcode_protocol::AgentInstanceOption) -> &str {
    driver_key(&option.agent_id, option.driver_kind.as_deref())
}

/// Resolves an Agent's official brand from its driver `agent_id`, `instance_id`, or display `name`.
#[must_use]
pub fn detect_agent_brand(
    agent_id: &str,
    instance_id: Option<&str>,
    name: &str,
) -> Option<AgentBrand> {
    if agent_id == "acpRegistry" {
        return None;
    }
    if name == "Grok Build" && agent_id == "cursor" {
        return Some(AgentBrand::Grok);
    }
    for raw in [Some(agent_id), instance_id, Some(name)]
        .into_iter()
        .flatten()
    {
        let s = raw.trim().to_ascii_lowercase();
        if s.is_empty() || s == "acp" {
            continue;
        }
        if s == "claude" || s.contains("claude") || s.contains("anthropic") {
            return Some(AgentBrand::Claude);
        }
        if s == "codex" || s.contains("codex") || s.contains("openai") || s.contains("gpt-") {
            return Some(AgentBrand::Codex);
        }
        if s == "antigravity"
            || s == "agy"
            || s.starts_with("agy-")
            || s.starts_with("agy_")
            || s.contains("antigravity")
        {
            return Some(AgentBrand::Antigravity);
        }
        if s == "gemini" || s.contains("gemini") || s.contains("google") {
            return Some(AgentBrand::Gemini);
        }
        if s == "opencode" || s.contains("opencode") {
            return Some(AgentBrand::OpenCode);
        }
        if s == "cursor" || s.contains("cursor") {
            return Some(AgentBrand::Cursor);
        }
        if s == "grok" || s.contains("grok") || s.contains("xai") {
            return Some(AgentBrand::Grok);
        }
        if s == "kiro" || s.contains("kiro") {
            return Some(AgentBrand::Kiro);
        }
        if s == "muse" || s.starts_with("muse_") || s == "muse code" {
            return Some(AgentBrand::Muse);
        }
        if s == "pi" || s.starts_with("pi_") || s.starts_with("pi-") || s.contains("pi coding") {
            return Some(AgentBrand::Pi);
        }
        if s == "fx" || s.starts_with("fx_") || s.starts_with("fx-") {
            return Some(AgentBrand::Fx);
        }
    }
    None
}

/// Official brand SVG asset & tint color for a recognized `AgentBrand`.
#[must_use]
pub fn brand_icon_and_color(brand: AgentBrand, t: &PigcodeTheme) -> (&'static Icon, Color) {
    match brand {
        AgentBrand::Claude => (&AGENT_CLAUDE, hex_rgb(0xD9, 0x77, 0x57)),
        AgentBrand::Codex => (&AGENT_OPENAI, t.text_primary),
        AgentBrand::Antigravity => (&AGENT_ANTIGRAVITY, t.text_primary),
        AgentBrand::Gemini => (&AGENT_GEMINI, hex_rgb(0x47, 0x96, 0xE3)),
        AgentBrand::OpenCode => (
            if t.dark {
                &AGENT_OPENCODE_DARK
            } else {
                &AGENT_OPENCODE_LIGHT
            },
            t.text_primary,
        ),
        AgentBrand::Cursor => (&AGENT_CURSOR, t.text_primary),
        AgentBrand::Grok => (&AGENT_GROK, t.text_primary),
        AgentBrand::Pi => (&AGENT_PI, t.text_primary),
        AgentBrand::Fx => (&AGENT_FX, t.text_primary),
        AgentBrand::Muse => (&AGENT_MUSE, hex_rgb(0x2C, 0x83, 0xEB)),
        AgentBrand::Kiro => (&AGENT_KIRO, hex_rgb(0x90, 0x46, 0xFF)),
    }
}

/// Renders an Agent's official brand icon directly on the canvas (zero square backing tile per
/// RFC 04 §6.1), falling back to a crisp monochrome ACP node mark for generic ACP instances or
/// thin-stroke `BOT` glyph for custom agents (never a faint `(A)` letter circle).
#[must_use]
pub fn agent_brand_icon(
    agent_id: &str,
    instance_id: Option<&str>,
    name: &str,
    size: f32,
    t: &PigcodeTheme,
) -> El {
    if let Some(brand) = detect_agent_brand(agent_id, instance_id, name) {
        let (glyph, color) = brand_icon_and_color(brand, t);
        return icon(glyph, size).color(color);
    }
    let is_acp = agent_id.eq_ignore_ascii_case("acp")
        || instance_id.is_some_and(|id| id.to_ascii_lowercase().contains("acp"))
        || name.to_ascii_lowercase().contains("acp");
    if is_acp {
        icon(&AGENT_ACP, size).color(t.text_primary)
    } else {
        icon(&BOT, size).color(t.text_primary)
    }
}

/// Canonical protocol-free base brand name used for stripping redundant prefixes when deriving
/// compact T3-style corner badge initials.
#[must_use]
pub const fn brand_base_name(brand: Option<AgentBrand>) -> &'static str {
    match brand {
        Some(AgentBrand::Claude) => "Claude Code",
        Some(AgentBrand::Codex) => "Codex",
        Some(AgentBrand::Antigravity) => "Antigravity",
        Some(AgentBrand::Gemini) => "Gemini CLI",
        Some(AgentBrand::OpenCode) => "OpenCode",
        Some(AgentBrand::Cursor) => "Cursor",
        Some(AgentBrand::Grok) => "Grok",
        Some(AgentBrand::Pi) => "Pi",
        Some(AgentBrand::Fx) => "fx",
        Some(AgentBrand::Muse) => "Muse Code",
        Some(AgentBrand::Kiro) => "Kiro",
        None => "",
    }
}

/// Derives a crisp 1-character corner badge initial for a multi-instance Agent by stripping its
/// leading brand prefix and separators (`·`, `-`, `/`, `:`, spaces), e.g.:
/// - `"Claude · GLM"` -> `"G"`
/// - `"Claude Work"` -> `"W"`
/// - `"OpenCode · 公司"` -> `"公"`
/// - `"Antigravity · 个人"` -> `"个"`
/// - `"Codex 2"` -> `"2"`
#[must_use]
pub fn instance_badge_initials(display_name: &str, brand_base: &str) -> String {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return "?".into();
    }

    fn strip_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
        let p = prefix.trim();
        if p.is_empty() {
            return None;
        }
        let s_chars: Vec<(usize, char)> = s.char_indices().collect();
        let p_chars: Vec<char> = p.chars().collect();
        if s_chars.len() < p_chars.len() {
            return None;
        }
        for (idx, pc) in p_chars.iter().enumerate() {
            let sc = s_chars[idx].1;
            if !sc.to_lowercase().eq(pc.to_lowercase()) {
                return None;
            }
        }
        let next_byte = if p_chars.len() < s_chars.len() {
            s_chars[p_chars.len()].0
        } else {
            s.len()
        };
        Some(&s[next_byte..])
    }

    let mut remainder = trimmed;
    let base_trimmed = brand_base.trim();
    let first_word = base_trimmed.split_whitespace().next().unwrap_or("");
    for candidate in [base_trimmed, first_word] {
        if !candidate.is_empty()
            && let Some(rest) = strip_ci_prefix(trimmed, candidate)
        {
            remainder = rest;
            break;
        }
    }

    let cleaned = remainder.trim_start_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '·' | '•' | '-' | '—' | '–' | '/' | ':' | '：' | '_' | '(' | ')'
            )
    });
    let pick_from = if cleaned.is_empty() { trimmed } else { cleaned };
    let ch = pick_from
        .chars()
        .find(|c| c.is_alphanumeric())
        .or_else(|| pick_from.chars().find(|c| !c.is_whitespace()))
        .unwrap_or('?');
    ch.to_uppercase().collect()
}

/// Returns whether an Agent instance icon should display the T3-style corner accent & initials
/// badge (`same_brand_count > 1 || accent_color.is_some()`).
#[must_use]
pub fn should_show_instance_badge(same_brand_count: usize, accent_color: Option<&str>) -> bool {
    same_brand_count > 1 || accent_color.is_some_and(|c| !c.trim().is_empty())
}

/// Renders an Agent instance icon with an optional T3 Code-style bottom-right corner accent &
/// initials badge when multiple instances share a brand or an explicit accent color is set.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn agent_instance_icon(
    agent_id: &str,
    instance_id: Option<&str>,
    display_name: &str,
    accent_color: Option<&str>,
    show_badge: bool,
    size: f32,
    cutout_bg: Color,
    t: &PigcodeTheme,
) -> El {
    let base = agent_brand_icon(agent_id, instance_id, display_name, size, t);
    if !show_badge {
        return base;
    }

    let brand = detect_agent_brand(agent_id, instance_id, display_name);
    let initial = instance_badge_initials(display_name, brand_base_name(brand));

    let (badge_fill, badge_fg) = accent_color
        .and_then(parse_hex_rgb)
        .map(|(r, g, b)| {
            let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
            let fg = if luma > 175.0 {
                hex_rgb(0x11, 0x11, 0x11)
            } else {
                Color::WHITE
            };
            (hex_rgb(r, g, b), fg)
        })
        .unwrap_or_else(|| {
            let neutral = if t.dark {
                hex_rgb(0x3D, 0x42, 0x4E)
            } else {
                hex_rgb(0xE3, 0xE6, 0xEC)
            };
            (neutral, t.text_primary)
        });

    let badge_d = (size * 0.62).clamp(10.0, 14.0);
    let font_sz = (badge_d * 0.60).clamp(6.5, 8.5);
    let badge_style = TextStyle::new(font_sz, 650.0)
        .family(t.ty_small.family)
        .lh(font_sz);

    let badge = el()
        .size(badge_d, badge_d)
        .radius(badge_d * 0.5)
        .center()
        .fill(badge_fill)
        .border(1.5, cutout_bg)
        .pin(None, None, Some(-2.5), Some(-2.5))
        .a11y_hidden()
        .child(text(initial).font(badge_style).color(badge_fg));

    el().size(size, size).center().child(base).child(badge)
}

/// Counts how many instances in an iterator belong to the same recognized brand (or same driver
/// `agent_id` when unrecognized) as `(target_agent_id, target_instance_id, target_name)`.
#[must_use]
pub fn count_same_brand<'a>(
    target_agent_id: &str,
    target_instance_id: Option<&str>,
    target_name: &str,
    all: impl IntoIterator<Item = (&'a str, Option<&'a str>, &'a str)>,
) -> usize {
    let target_brand = detect_agent_brand(target_agent_id, target_instance_id, target_name);
    all.into_iter()
        .filter(|(aid, iid, name)| match target_brand {
            Some(b) => detect_agent_brand(aid, *iid, name) == Some(b),
            None => aid.eq_ignore_ascii_case(target_agent_id),
        })
        .count()
}
