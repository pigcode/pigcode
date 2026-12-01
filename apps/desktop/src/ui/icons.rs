//! Unified thin-stroke monochrome SVG icons for Pigcode desktop (zero emoji icons).

use rune::Icon;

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
    body: r#"<rect x="3" y="4" width="18" height="16" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M15 4V20" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
};

/// Topbar: toggle bottom terminal drawer
pub static PANEL_BOTTOM: Icon = Icon {
    name: "pigcode-panel-bottom",
    view: 24.0,
    body: r#"<rect x="3" y="4" width="18" height="16" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.65"/><path d="M3 15H21" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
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
    body: r#"<path d="M4 7H9M13 7H20M4 17H15M19 17H20M9 5V9M15 15V19" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static FOLDER: Icon = Icon {
    name: "pigcode-folder",
    view: 24.0,
    body: r#"<path d="M3.5 7C3.5 5.9 4.4 5 5.5 5H9.5L11.5 7.5H18.5C19.6 7.5 20.5 8.4 20.5 9.5V17.5C20.5 18.6 19.6 19.5 18.5 19.5H5.5C4.4 19.5 3.5 18.6 3.5 17.5V7Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
};

pub static FOLDER_PLUS: Icon = Icon {
    name: "pigcode-folder-plus",
    view: 24.0,
    body: r#"<path d="M3.5 7C3.5 5.9 4.4 5 5.5 5H9.5L11.5 7.5H18.5C19.6 7.5 20.5 8.4 20.5 9.5V17.5C20.5 18.6 19.6 19.5 18.5 19.5H5.5C4.4 19.5 3.5 18.6 3.5 17.5V7Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/><path d="M12 11V16M9.5 13.5H14.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>"#,
};

pub static FILE: Icon = Icon {
    name: "pigcode-file",
    view: 24.0,
    body: r#"<path d="M6 3.5H14L18.5 8V20.5H6V3.5Z" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/><path d="M14 3.5V8H18.5" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linejoin="round"/>"#,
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

pub static LAYERS: Icon = Icon {
    name: "pigcode-layers",
    view: 24.0,
    body: r#"<path d="M12 4L20 8.5L12 13L4 8.5L12 4ZM4 13L12 17.5L20 13M4 16.5L12 21L20 16.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub static BOT: Icon = Icon {
    name: "pigcode-bot",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="8" fill="none" stroke="currentColor" stroke-width="1.65"/><circle cx="12" cy="12" r="2.2" fill="none" stroke="currentColor" stroke-width="1.65"/>"#,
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
