//! Pigcode desktop semantic theme tokens (`PigcodeTheme`) and `rune_kit::Kit` derivation.
//!
//! Strictly follows RFC 04 (`docs/rfcs/04-m2-desktop-ui-design-system.md`):
//! - Unified `content_bg` across secondary navigation, transcript, workbench, terminal, and settings.
//! - Monochrome graphite default accent with `PaletteFocus::Ink` (never default blue focus/selection).
//! - Zero drop shadow on the main container and panels; soft ambient shadow reserved for overlays only.

use rune::{Color, ColorScheme, Cursor, Family, Shadow, TextStyle};
use rune_kit::syntax::{Syntax, SyntaxTheme};
use rune_kit::{Kit, MarkdownStyle, PaletteFocus, PaletteSeed, TableShrink};
use serde::{Deserialize, Serialize};

/// Bundled open-source SIL OFL 1.1 fonts matching `anomalyco/opencode-rune`:
/// - `InterVariable.ttf`: variable sans delivering real `440/530/600/670` weights for Latin &
///   digits while Rune's automatic system CJK fallback renders PingFang SC / YaHei / Noto Sans CJK.
/// - `OpenMono-{Regular,Bold,Italic}.ttf`: crisp monospace for inline code, fenced code blocks,
///   diffs, and the embedded PTY terminal.
pub const BUNDLED_FONTS: &[&[u8]] = &[
    include_bytes!("../../assets/fonts/InterVariable.ttf"),
    include_bytes!("../../assets/fonts/OpenMono-Regular.ttf"),
    include_bytes!("../../assets/fonts/OpenMono-Bold.ttf"),
    include_bytes!("../../assets/fonts/OpenMono-Italic.ttf"),
];

/// Declared weight ranges for bundled static mono cuts so `530`-weight inline code stays on
/// `OpenMono-Regular` (`100..=599`) rather than jumping to `OpenMono-Bold` (`600..=900`),
/// matching `anomalyco/opencode-rune` `apps/desktop/src/shell/appearance/mod.rs::FACE_WEIGHTS`.
pub const BUNDLED_FACE_WEIGHTS: &[rune::text::FaceWeights] = &[
    rune::text::FaceWeights {
        family: "OpenMono",
        weight: 400.0,
        range: (100.0, 599.0),
    },
    rune::text::FaceWeights {
        family: "OpenMono",
        weight: 700.0,
        range: (600.0, 900.0),
    },
];

/// Default `(sans, mono)` font slot families registered on `AppSpec::families`.
pub const BUNDLED_FONT_FAMILIES: (&str, &str) = ("Inter", "OpenMono");

/// User-selected appearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    #[must_use]
    pub const fn resolve_dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    #[must_use]
    pub const fn color_scheme(self) -> ColorScheme {
        match self {
            Self::System => ColorScheme::System,
            Self::Light => ColorScheme::Light,
            Self::Dark => ColorScheme::Dark,
        }
    }
}

/// Optional primary accent preset (still keeps list selection strictly neutral gray).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccentPreset {
    #[default]
    Graphite,
    Cobalt,
    Emerald,
    Amber,
    Rose,
    Violet,
}

impl AccentPreset {
    pub const ALL: &'static [Self] = &[
        Self::Graphite,
        Self::Cobalt,
        Self::Emerald,
        Self::Amber,
        Self::Rose,
        Self::Violet,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Graphite => "默认",
            Self::Cobalt => "蓝色",
            Self::Emerald => "绿色",
            Self::Amber => "橙色",
            Self::Rose => "粉色",
            Self::Violet => "紫色",
        }
    }

    #[must_use]
    pub const fn hex(self, dark: bool) -> &'static str {
        match (self, dark) {
            (Self::Graphite, false) => "#242424",
            (Self::Graphite, true) => "#EDEDED",
            (Self::Cobalt, false) => "#2563EB",
            (Self::Cobalt, true) => "#3B82F6",
            (Self::Emerald, false) => "#1E8A3E",
            (Self::Emerald, true) => "#34D399",
            (Self::Amber, false) => "#D97706",
            (Self::Amber, true) => "#F59E0B",
            (Self::Rose, false) => "#DB2777",
            (Self::Rose, true) => "#F472B6",
            (Self::Violet, false) => "#7C3AED",
            (Self::Violet, true) => "#A78BFA",
        }
    }

    #[must_use]
    pub fn primary_bg(self, dark: bool) -> Color {
        match (self, dark) {
            (Self::Graphite, false) => hex_rgb(0x24, 0x24, 0x24),
            (Self::Graphite, true) => hex_rgb(0xED, 0xED, 0xED),
            (Self::Cobalt, false) => hex_rgb(0x25, 0x63, 0xEB),
            (Self::Cobalt, true) => hex_rgb(0x3B, 0x82, 0xF6),
            (Self::Emerald, false) => hex_rgb(0x1E, 0x8A, 0x3E),
            (Self::Emerald, true) => hex_rgb(0x34, 0xD3, 0x99),
            (Self::Amber, false) => hex_rgb(0xD9, 0x77, 0x06),
            (Self::Amber, true) => hex_rgb(0xF5, 0x9E, 0x0B),
            (Self::Rose, false) => hex_rgb(0xDB, 0x27, 0x77),
            (Self::Rose, true) => hex_rgb(0xF4, 0x72, 0xB6),
            (Self::Violet, false) => hex_rgb(0x7C, 0x3A, 0xED),
            (Self::Violet, true) => hex_rgb(0xA7, 0x8B, 0xFA),
        }
    }
}

/// Five host identification dot colors (only rendered as 6px dots, never row fills).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostDotColor {
    #[default]
    Blue,
    Violet,
    Slate,
    Teal,
    Amber,
}

impl HostDotColor {
    pub const ALL: &'static [Self] = &[
        Self::Blue,
        Self::Violet,
        Self::Slate,
        Self::Teal,
        Self::Amber,
    ];

    #[must_use]
    pub fn color(self, dark: bool) -> Color {
        match (self, dark) {
            (Self::Blue, false) => hex_rgb(0x25, 0x63, 0xEB),
            (Self::Blue, true) => hex_rgb(0x3B, 0x82, 0xF6),
            (Self::Violet, false) => hex_rgb(0x7C, 0x3A, 0xED),
            (Self::Violet, true) => hex_rgb(0xA7, 0x8B, 0xFA),
            (Self::Slate, false) => hex_rgb(0x47, 0x55, 0x69),
            (Self::Slate, true) => hex_rgb(0x94, 0xA3, 0xB8),
            (Self::Teal, false) => hex_rgb(0x0D, 0x94, 0x88),
            (Self::Teal, true) => hex_rgb(0x2D, 0xD4, 0xBF),
            (Self::Amber, false) => hex_rgb(0xD9, 0x77, 0x06),
            (Self::Amber, true) => hex_rgb(0xF5, 0x9E, 0x0B),
        }
    }
}

/// Eight curated built-in theme presets (light & dark `(bg, fg, accent)` hex tuples).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePresetDef {
    pub id: &'static str,
    pub name: &'static str,
    pub light_bg: &'static str,
    pub light_fg: &'static str,
    pub light_accent: &'static str,
    pub dark_bg: &'static str,
    pub dark_fg: &'static str,
    pub dark_accent: &'static str,
}

pub const THEME_PRESETS: &[ThemePresetDef] = &[
    ThemePresetDef {
        id: "pigcode",
        name: "Pigcode",
        light_bg: "#FFFFFF",
        light_fg: "#161616",
        light_accent: "#242424",
        dark_bg: "#1A1A1A",
        dark_fg: "#FFFFFF",
        dark_accent: "#EDEDED",
    },
    ThemePresetDef {
        id: "chatgpt",
        name: "ChatGPT",
        light_bg: "#FFFFFF",
        light_fg: "#0D0D0D",
        light_accent: "#0169CC",
        dark_bg: "#181818",
        dark_fg: "#FFFFFF",
        dark_accent: "#339CFF",
    },
    ThemePresetDef {
        id: "claude",
        name: "Claude",
        light_bg: "#FAF9F5",
        light_fg: "#141413",
        light_accent: "#D97757",
        dark_bg: "#262624",
        dark_fg: "#FAF9F5",
        dark_accent: "#D97757",
    },
    ThemePresetDef {
        id: "linear",
        name: "Linear",
        light_bg: "#FCFCFD",
        light_fg: "#1B1B1F",
        light_accent: "#5E6AD2",
        dark_bg: "#0F1011",
        dark_fg: "#F7F8F8",
        dark_accent: "#7170FF",
    },
    ThemePresetDef {
        id: "github",
        name: "GitHub",
        light_bg: "#FFFFFF",
        light_fg: "#1F2328",
        light_accent: "#0969DA",
        dark_bg: "#0D1117",
        dark_fg: "#E6EDF3",
        dark_accent: "#2F81F7",
    },
    ThemePresetDef {
        id: "dracula",
        name: "Dracula",
        light_bg: "#FFFBEB",
        light_fg: "#1F1F1F",
        light_accent: "#644AC9",
        dark_bg: "#282A36",
        dark_fg: "#F8F8F2",
        dark_accent: "#BD93F9",
    },
    ThemePresetDef {
        id: "nord",
        name: "Nord",
        light_bg: "#ECEFF4",
        light_fg: "#2E3440",
        light_accent: "#5E81AC",
        dark_bg: "#2E3440",
        dark_fg: "#ECEFF4",
        dark_accent: "#88C0D0",
    },
    ThemePresetDef {
        id: "solarized",
        name: "Solarized",
        light_bg: "#FDF6E3",
        light_fg: "#586E75",
        light_accent: "#268BD2",
        dark_bg: "#002B36",
        dark_fg: "#93A1A1",
        dark_accent: "#268BD2",
    },
];

#[must_use]
pub fn find_theme_preset(id: &str) -> &'static ThemePresetDef {
    THEME_PRESETS
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(id))
        .unwrap_or(&THEME_PRESETS[0])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiFontChoice {
    #[default]
    System,
    Inter,
    PingFang,
    SourceHan,
}

impl UiFontChoice {
    pub const ALL: &'static [Self] = &[Self::System, Self::Inter, Self::PingFang, Self::SourceHan];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "默认",
            Self::Inter => "Inter",
            Self::PingFang => "苹方",
            Self::SourceHan => "思源黑体",
        }
    }

    #[must_use]
    pub const fn family(self) -> Family {
        match self {
            Self::System => Family::Sans,
            Self::Inter => Family::Named("Inter"),
            Self::PingFang => Family::Named("PingFang SC"),
            Self::SourceHan => Family::Named("Source Han Sans SC"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContentFontChoice {
    #[default]
    SameAsUi,
    System,
    Inter,
    Serif,
}

impl ContentFontChoice {
    pub const ALL: &'static [Self] = &[Self::SameAsUi, Self::System, Self::Inter, Self::Serif];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SameAsUi => "与界面字体相同",
            Self::System => "默认",
            Self::Inter => "Inter",
            Self::Serif => "衬线体",
        }
    }

    #[must_use]
    pub const fn family(self, ui: UiFontChoice) -> Family {
        match self {
            Self::SameAsUi => ui.family(),
            Self::System => Family::Sans,
            Self::Inter => Family::Named("Inter"),
            Self::Serif => Family::Named("Georgia, Songti SC"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodeFontChoice {
    #[default]
    System,
    OpenMono,
    JetBrainsMono,
    SfMono,
    FiraCode,
    Menlo,
}

impl CodeFontChoice {
    pub const ALL: &'static [Self] = &[
        Self::System,
        Self::OpenMono,
        Self::JetBrainsMono,
        Self::SfMono,
        Self::FiraCode,
        Self::Menlo,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "默认",
            Self::OpenMono => "OpenMono",
            Self::JetBrainsMono => "JetBrains Mono",
            Self::SfMono => "SF Mono",
            Self::FiraCode => "Fira Code",
            Self::Menlo => "Menlo",
        }
    }

    #[must_use]
    pub const fn family(self) -> Family {
        match self {
            Self::System => Family::Mono,
            Self::OpenMono => Family::Named("OpenMono"),
            Self::JetBrainsMono => Family::Named("JetBrains Mono"),
            Self::SfMono => Family::SystemMono,
            Self::FiraCode => Family::Named("Fira Code"),
            Self::Menlo => Family::Named("Menlo"),
        }
    }

    /// CSS family list applied to Rune's mono slot so inline code and code blocks both follow
    /// the user's selected monospace face while falling back cleanly to bundled `OpenMono`.
    #[must_use]
    pub const fn slot_family(self) -> &'static str {
        match self {
            Self::System | Self::OpenMono => "OpenMono",
            Self::JetBrainsMono => "JetBrains Mono, OpenMono",
            Self::SfMono => "ui-monospace, OpenMono",
            Self::FiraCode => "Fira Code, OpenMono",
            Self::Menlo => "Menlo, OpenMono",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontWeightChoice {
    #[default]
    Regular,
    Medium,
}

impl FontWeightChoice {
    pub const ALL: &'static [Self] = &[Self::Regular, Self::Medium];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Regular => "常规",
            Self::Medium => "中等",
        }
    }

    #[must_use]
    pub const fn base_weight(self) -> f32 {
        match self {
            Self::Regular => 400.0,
            Self::Medium => 500.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MotionPref {
    #[default]
    System,
    On,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiffMarkerStyle {
    #[default]
    Color,
    PlusMinus,
}

/// Independent color & font configuration for either Light or Dark mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeSlotConfig {
    pub preset_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg_hex: Option<String>,
    #[serde(default)]
    pub ui_font: UiFontChoice,
}

impl Default for ThemeSlotConfig {
    fn default() -> Self {
        Self {
            preset_id: "pigcode".into(),
            accent_hex: None,
            bg_hex: None,
            fg_hex: None,
            ui_font: UiFontChoice::System,
        }
    }
}

impl ThemeSlotConfig {
    #[must_use]
    pub fn effective_bg_hex(&self, dark: bool) -> String {
        if let Some(h) = self.bg_hex.as_deref().and_then(normalize_hex) {
            return h;
        }
        let preset = find_theme_preset(&self.preset_id);
        if dark {
            preset.dark_bg.to_owned()
        } else {
            preset.light_bg.to_owned()
        }
    }

    #[must_use]
    pub fn effective_fg_hex(&self, dark: bool) -> String {
        if let Some(h) = self.fg_hex.as_deref().and_then(normalize_hex) {
            return h;
        }
        let preset = find_theme_preset(&self.preset_id);
        if dark {
            preset.dark_fg.to_owned()
        } else {
            preset.light_fg.to_owned()
        }
    }

    #[must_use]
    pub fn effective_accent_hex(&self, dark: bool, fallback_accent: AccentPreset) -> String {
        if let Some(h) = self.accent_hex.as_deref().and_then(normalize_hex) {
            return h;
        }
        if self.preset_id != "pigcode" {
            let preset = find_theme_preset(&self.preset_id);
            return if dark {
                preset.dark_accent.to_owned()
            } else {
                preset.light_accent.to_owned()
            };
        }
        fallback_accent.hex(dark).to_owned()
    }
}

/// Schema version for default appearance migrations (`13/13/12` -> `opencode-rune` `13/14/13`).
pub const APPEARANCE_DEFAULTS_VERSION: u8 = 2;

/// Complete ChatGPT-inspired appearance configuration persisted in `settings.json["desktop.uiPrefs"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceConfig {
    /// Persisted defaults migration version (`0` for pre-Wave-7 configs, `2` for current).
    #[serde(default)]
    pub defaults_version: u8,
    #[serde(default)]
    pub light: ThemeSlotConfig,
    #[serde(default)]
    pub dark: ThemeSlotConfig,
    #[serde(default)]
    pub separate_light_dark: bool,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: u8,
    #[serde(default = "default_content_font_size")]
    pub content_font_size: u8,
    #[serde(default = "default_code_font_size")]
    pub code_font_size: u8,
    #[serde(default)]
    pub reduce_motion: MotionPref,
    #[serde(default)]
    pub ui_font_weight: FontWeightChoice,
    #[serde(default)]
    pub content_font: ContentFontChoice,
    #[serde(default)]
    pub content_font_weight: FontWeightChoice,
    #[serde(default)]
    pub code_font: CodeFontChoice,
    #[serde(default)]
    pub code_font_weight: FontWeightChoice,
    #[serde(default = "default_contrast")]
    pub contrast: u8,
    #[serde(default = "default_true")]
    pub smart_punctuation: bool,
    #[serde(default)]
    pub full_width_page: bool,
    #[serde(default)]
    pub diff_marker_style: DiffMarkerStyle,
    #[serde(default)]
    pub pointer_cursor: bool,
}

const fn default_ui_font_size() -> u8 {
    13
}
const fn default_content_font_size() -> u8 {
    14
}
const fn default_code_font_size() -> u8 {
    13
}
const fn default_contrast() -> u8 {
    45
}
const fn default_true() -> bool {
    true
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            defaults_version: APPEARANCE_DEFAULTS_VERSION,
            light: ThemeSlotConfig::default(),
            dark: ThemeSlotConfig::default(),
            separate_light_dark: false,
            ui_font_size: default_ui_font_size(),
            content_font_size: default_content_font_size(),
            code_font_size: default_code_font_size(),
            reduce_motion: MotionPref::System,
            ui_font_weight: FontWeightChoice::Regular,
            content_font: ContentFontChoice::SameAsUi,
            content_font_weight: FontWeightChoice::Regular,
            code_font: CodeFontChoice::System,
            code_font_weight: FontWeightChoice::Regular,
            contrast: default_contrast(),
            smart_punctuation: true,
            full_width_page: false,
            diff_marker_style: DiffMarkerStyle::Color,
            pointer_cursor: false,
        }
    }
}

impl AppearanceConfig {
    #[must_use]
    pub fn slot(&self, dark: bool) -> &ThemeSlotConfig {
        if dark { &self.dark } else { &self.light }
    }

    pub fn slot_mut(&mut self, dark: bool) -> &mut ThemeSlotConfig {
        if dark {
            &mut self.dark
        } else {
            &mut self.light
        }
    }
}

/// Parses `#RRGGBB` or `RRGGBB` (case-insensitive) into `(r, g, b)`.
#[must_use]
pub fn parse_hex_rgb(input: &str) -> Option<(u8, u8, u8)> {
    let trimmed = input.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Normalizes valid 6-digit hex color input to uppercase `#RRGGBB`.
#[must_use]
pub fn normalize_hex(input: &str) -> Option<String> {
    let (r, g, b) = parse_hex_rgb(input)?;
    Some(format!("#{r:02X}{g:02X}{b:02X}"))
}

/// Computes readable foreground (`#181818` or `#FFFFFF`) over `(r, g, b)` by perceived luminance.
#[must_use]
fn readable_fg_for(r: u8, g: u8, b: u8) -> Color {
    let lum = 0.2126 * srgb_channel(r) + 0.7152 * srgb_channel(g) + 0.0722 * srgb_channel(b);
    if lum > 0.36 {
        hex_rgb(0x18, 0x18, 0x18)
    } else {
        Color::WHITE
    }
}

#[inline]
fn blend_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        ((f32::from(x) * (1.0 - t) + f32::from(y) * t).round()).clamp(0.0, 255.0) as u8
    };
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

/// Piecewise-linear contrast multiplier passing through `(0, 0.4)`, `(45, 1.0)`, `(100, 1.8)`.
#[must_use]
fn contrast_factor(contrast: u8) -> f32 {
    let c = f32::from(contrast.min(100));
    if c <= 45.0 {
        0.4 + (0.6 * c) / 45.0
    } else {
        1.0 + (0.8 * (c - 45.0)) / 55.0
    }
}

/// Exact 1:1 `anomalyco/opencode-rune` (`oc-2` theme in `apps/desktop/assets/themes.json` &
/// `crates/opencode-ui/src/palette.rs::Code`) 13-token syntax highlighting palette + diff ink.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CodeSyntaxPalette {
    pub comment: Color,
    pub string: Color,
    pub keyword: Color,
    pub primitive: Color,
    pub property: Color,
    pub ty: Color,
    pub constant: Color,
    pub punctuation: Color,
    pub variable: Color,
    /// Muted unhighlighted code base ink (`#6F6F6F` light / `#A0A0A0` dark) also bound to
    /// `Syntax::Parameter` and `.code_block_text(...)`.
    pub parameter: Color,
    pub info: Color,
    pub operator: Color,
    pub regexp: Color,
    pub diff_add: Color,
    pub diff_delete: Color,
}

impl CodeSyntaxPalette {
    /// Returns the exact `opencode-rune` (`oc-2`) Light or Dark 13-token syntax palette.
    #[must_use]
    pub fn opencode(dark: bool) -> Self {
        if dark {
            Self {
                comment: hex_rgb(0xAE, 0xAE, 0xAE),
                string: hex_rgb(0x96, 0xE3, 0xA6),
                keyword: hex_rgb(0xF7, 0x99, 0xC6),
                primitive: hex_rgb(0xF7, 0x99, 0xC6),
                property: hex_rgb(0xFF, 0xC1, 0xA4),
                ty: hex_rgb(0x9E, 0x99, 0xF7),
                constant: hex_rgb(0x93, 0xE9, 0xF6),
                punctuation: hex_rgb(0x70, 0x70, 0x70),
                variable: hex_rgb(0xED, 0xED, 0xED),
                parameter: hex_rgb(0xA0, 0xA0, 0xA0),
                info: hex_rgb(0xFA, 0xCF, 0xFE),
                operator: hex_rgb(0x70, 0x70, 0x70),
                regexp: hex_rgb(0xA0, 0xA0, 0xA0),
                diff_add: hex_rgb(0x6B, 0xD5, 0x86),
                diff_delete: hex_rgb(0xF1, 0x74, 0x71),
            }
        } else {
            Self {
                comment: hex_rgb(0x5C, 0x5C, 0x5C),
                string: hex_rgb(0x19, 0x8B, 0x43),
                keyword: hex_rgb(0xC8, 0x3D, 0x8B),
                primitive: hex_rgb(0xC8, 0x3D, 0x8B),
                property: hex_rgb(0xD1, 0x64, 0x27),
                ty: hex_rgb(0x52, 0x30, 0xC2),
                constant: hex_rgb(0x00, 0x7B, 0x80),
                punctuation: hex_rgb(0x6F, 0x6F, 0x6F),
                variable: hex_rgb(0x17, 0x17, 0x17),
                parameter: hex_rgb(0x6F, 0x6F, 0x6F),
                info: hex_rgb(0x8C, 0x18, 0x96),
                operator: hex_rgb(0x6F, 0x6F, 0x6F),
                regexp: hex_rgb(0x6F, 0x6F, 0x6F),
                diff_add: hex_rgb(0x19, 0x8B, 0x43),
                diff_delete: hex_rgb(0xB8, 0x2D, 0x35),
            }
        }
    }

    /// Maps all 17 `rune_kit::syntax::Syntax` token kinds identically to `anomalyco/opencode-rune`
    /// (`crates/opencode-ui/src/palette.rs::Code::syntax`), including bold Markdown headings.
    #[must_use]
    pub fn to_syntax_theme(self, base: SyntaxTheme) -> SyntaxTheme {
        [
            (Syntax::Keyword, self.keyword),
            (Syntax::String, self.string),
            (Syntax::Number, self.constant),
            (Syntax::Comment, self.comment),
            (Syntax::Type, self.ty),
            (Syntax::Function, self.primitive),
            (Syntax::Property, self.variable),
            (Syntax::Punctuation, self.punctuation),
            (Syntax::Inserted, self.diff_add),
            (Syntax::Deleted, self.diff_delete),
            (Syntax::Parameter, self.parameter),
            (Syntax::Heading, self.keyword),
            (Syntax::Link, self.info),
            (Syntax::Operator, self.operator),
            (Syntax::Regex, self.regexp),
            (Syntax::Attribute, self.property),
            (Syntax::Variable, self.variable),
        ]
        .into_iter()
        .fold(base, |theme, (kind, color)| theme.with(kind, color))
        .with_weight(Syntax::Heading, 700.0)
    }
}

/// Complete Pigcode visual palette + typography + underlying `rune_kit::Kit`.
#[derive(Clone)]
pub struct PigcodeTheme {
    pub dark: bool,
    pub window_glass: bool,
    pub pointer_cursor: bool,
    pub reduce_motion: bool,
    pub kit: Kit,
    pub code_syntax: CodeSyntaxPalette,
    // Outer ring & chrome
    pub ring_bg: Color,
    pub frost_veil: Color,
    pub search_bg: Color,
    pub search_hover: Color,
    pub rail_hover: Color,
    pub rail_active: Color,
    // Unified content surfaces
    pub content_bg: Color,
    /// Fill for the unified rounded content container (`content_bg` when solid, translucent
    /// OpenBot glass card fill when transparent window mode is enabled).
    pub container_bg: Color,
    /// Crisp 1px top border rim around the unified rounded content container.
    pub container_border: Color,
    /// Fill for top-level panes inside the unified container (`Color::TRANSPARENT` in transparent
    /// window mode so desktop blur shines cleanly without stacked alpha muddiness).
    pub pane_bg: Color,
    /// macOS System Settings grouped bordered card background, border, and inner controls.
    pub settings_card_bg: Color,
    pub settings_card_border: Color,
    pub settings_control_bg: Color,
    pub settings_input_bg: Color,
    pub settings_badge_bg: Color,
    /// Chat composer pill fill (solid `#212121` / `#FFFFFF`, or translucent glass in glass mode).
    pub composer_bg: Color,
    /// Outer recessed tray fill behind the New Thread composer header + inner card.
    pub composer_tray_bg: Color,
    pub elevated_bg: Color,
    pub field_bg: Color,
    pub code_inset_bg: Color,
    /// Opaque active pill/row surface (`#F2F2F2` light / `#2E2E2E` dark, matching `cv_user_fill`
    /// and `opencode-rune` `layer-02`) used uniformly across active sidebar rows and chrome tabs.
    pub surface_active: Color,
    // Interactive overlays (strictly neutral)
    pub hover: Color,
    pub selected: Color,
    pub selection_bg: Color,
    // Hairline borders
    pub hairline: Color,
    pub control_border: Color,
    pub focus_border: Color,
    // Text hierarchy
    pub text_primary: Color,
    pub text_body: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    // Primary action / switch on
    pub primary_bg: Color,
    pub primary_fg: Color,
    // Semantic statuses & diff tints
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub diff_add_bg: Color,
    pub diff_del_bg: Color,
    // Conversation-area semantic tokens (1:1 `pigcode-electron` / `opencode-rune`)
    pub cv_subtle: Color,
    pub cv_subtlest: Color,
    pub cv_hairline: Color,
    pub cv_user_fill: Color,
    pub cv_code_block_bg: Color,
    pub cv_inline_code: Color,
    pub cv_added: Color,
    pub cv_removed: Color,
    pub cv_file_fg: Color,
    pub cv_subagent_fg: Color,
    // ZCode-aligned inline mention colors (light / dark)
    pub skill_mention_fg: Color,
    pub file_mention_fg: Color,
    pub mcp_mention_fg: Color,
    pub command_mention_fg: Color,
    // Markdown link & task checkbox tokens (`opencode-rune` parity)
    pub md_link: Color,
    pub md_link_hover: Color,
    pub md_checkbox_checked: Color,
    pub md_checkbox_mark: Color,
    pub md_checkbox_unchecked: Color,
    pub md_checkbox_border: Color,
    // Tooltip
    pub tooltip_bg: Color,
    pub tooltip_fg: Color,
    // Typography
    pub ty_greeting: TextStyle,
    pub ty_page_title: TextStyle,
    pub ty_heading: TextStyle,
    pub ty_transcript: TextStyle,
    pub ty_user_bubble: TextStyle,
    pub ty_thought: TextStyle,
    pub ty_cv_ui: TextStyle,
    pub ty_cv_ui_medium: TextStyle,
    pub ty_cv_sm: TextStyle,
    pub ty_cv_mono: TextStyle,
    pub ty_tool_code: TextStyle,
    pub ty_cv_mono_sm: TextStyle,
    pub ty_cv_diff_count: TextStyle,
    pub ty_ui: TextStyle,
    pub ty_ui_medium: TextStyle,
    pub ty_ui_semibold: TextStyle,
    pub ty_caption: TextStyle,
    pub ty_small: TextStyle,
    pub ty_mono: TextStyle,
    // Shadows (ONLY for popovers, menus, command palette, dialogs)
    pub overlay_shadow_ambient: Shadow,
    pub overlay_shadow_key: Shadow,
}

impl PigcodeTheme {
    #[must_use]
    pub fn build_with_appearance(
        dark: bool,
        accent: AccentPreset,
        appearance: &AppearanceConfig,
    ) -> Self {
        Self::build_with_appearance_and_glass(dark, accent, appearance, false)
    }

    #[must_use]
    pub fn build_with_appearance_and_glass(
        dark: bool,
        accent: AccentPreset,
        appearance: &AppearanceConfig,
        window_glass: bool,
    ) -> Self {
        let slot = appearance.slot(dark);
        let bg_hex = slot.effective_bg_hex(dark);
        let fg_hex = slot.effective_fg_hex(dark);
        let accent_hex = slot.effective_accent_hex(dark, accent);

        let bg_rgb = parse_hex_rgb(&bg_hex).unwrap_or(if dark {
            (0x1A, 0x1A, 0x1A)
        } else {
            (0xFF, 0xFF, 0xFF)
        });
        let fg_rgb = parse_hex_rgb(&fg_hex).unwrap_or(if dark {
            (0xFF, 0xFF, 0xFF)
        } else {
            (0x16, 0x16, 0x16)
        });
        let accent_rgb = parse_hex_rgb(&accent_hex).unwrap_or(if dark {
            (0xED, 0xED, 0xED)
        } else {
            (0x24, 0x24, 0x24)
        });

        let content_bg = hex_rgb(bg_rgb.0, bg_rgb.1, bg_rgb.2);
        let text_primary = hex_rgb(fg_rgb.0, fg_rgb.1, fg_rgb.2);
        let primary_bg = hex_rgb(accent_rgb.0, accent_rgb.1, accent_rgb.2);
        let primary_fg = readable_fg_for(accent_rgb.0, accent_rgb.1, accent_rgb.2);

        let is_default_surfaces =
            slot.preset_id == "pigcode" && slot.bg_hex.is_none() && slot.fg_hex.is_none();
        let cf = contrast_factor(appearance.contrast);

        let mut kit = Kit::from_palette_focus(
            PaletteSeed {
                bg: content_bg,
                fg: text_primary,
                accent: primary_bg,
            },
            PaletteFocus::Ink,
        );

        let ring_rgb = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-frame: #0d0d0d` obsidian outer frame.
                (0x0D, 0x0D, 0x0D)
            } else {
                // Exact OpenBot light `--openbot-bg-frame: #e8e8eb`.
                (0xE8, 0xE8, 0xEB)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0x05, 0x05, 0x05), 0.40)
        } else {
            blend_rgb(bg_rgb, fg_rgb, 0.06)
        };
        let ring_bg = hex_rgb(ring_rgb.0, ring_rgb.1, ring_rgb.2);

        // OpenBot `data-openbot-window-glass` translucent outer shell veil:
        // grounds the behind-window `NSVisualEffectView` into a smoky dark/light frame so higher
        // surfaces (`container_bg`, `settings_card_bg`, `composer_bg`) step cleanly upward in
        // luminance without double-stacking dark alpha.
        let frost_veil = if dark {
            hex_rgba(ring_rgb.0, ring_rgb.1, ring_rgb.2, 0.50)
        } else {
            hex_rgba(ring_rgb.0, ring_rgb.1, ring_rgb.2, 0.36)
        };
        let search_bg = if dark {
            if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.06)
            } else if is_default_surfaces {
                hex_rgb(0x1A, 0x1A, 0x1A)
            } else {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.055)
            }
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.52)
        } else {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.72)
        };
        let search_hover = if dark {
            if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.10)
            } else if is_default_surfaces {
                hex_rgb(0x24, 0x24, 0x24)
            } else {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.095)
            }
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.78)
        } else {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.92)
        };
        let rail_hover = if dark {
            if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.07)
            } else if is_default_surfaces {
                hex_rgb(0x24, 0x24, 0x24)
            } else {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.07)
            }
        } else if window_glass {
            hex_rgba(0x14, 0x14, 0x14, 0.06)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.05)
        };
        let rail_active = if dark {
            if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.11)
            } else if is_default_surfaces {
                // Exact OpenBot `--openbot-bg-control-active: #2a2a2a` active rail capsule.
                hex_rgb(0x2A, 0x2A, 0x2A)
            } else {
                let c = blend_rgb(ring_rgb, (0xFF, 0xFF, 0xFF), 0.12);
                hex_rgb(c.0, c.1, c.2)
            }
        } else if window_glass {
            hex_rgba(0x14, 0x14, 0x14, 0.09)
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.075 * cf).clamp(0.04, 0.16))
        };
        let elevated_rgb = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-surface-raised` / `--openbot-bg-control-hover: #242424`.
                (0x24, 0x24, 0x24)
            } else {
                (0xFF, 0xFF, 0xFF)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0xFF, 0xFF, 0xFF), 0.06)
        } else {
            blend_rgb(bg_rgb, (0xFF, 0xFF, 0xFF), 0.35)
        };
        let elevated_bg = hex_rgba(
            elevated_rgb.0,
            elevated_rgb.1,
            elevated_rgb.2,
            if window_glass { 0.94 } else { 1.0 },
        );

        let field_rgb = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-surface` / `--openbot-bg-control: #212121`.
                (0x21, 0x21, 0x21)
            } else {
                (0xF5, 0xF5, 0xF5)
            }
        } else {
            blend_rgb(bg_rgb, fg_rgb, 0.04)
        };
        let field_bg = hex_rgba(
            field_rgb.0,
            field_rgb.1,
            field_rgb.2,
            if window_glass { 0.60 } else { 1.0 },
        );

        let container_bg = if window_glass {
            if dark {
                if is_default_surfaces {
                    // Subtle frosted lift above `frost_veil` so the inner workspace container
                    // stays brighter than the darker outer frame while desktop blur shines through.
                    hex_rgba(0xFF, 0xFF, 0xFF, 0.045)
                } else {
                    content_bg.alpha(0.32)
                }
            } else {
                content_bg.alpha(0.54)
            }
        } else {
            content_bg
        };
        let container_border = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, if window_glass { 0.12 } else { 0.095 })
        } else {
            hex_rgba(0x14, 0x14, 0x14, if window_glass { 0.11 } else { 0.095 })
        };
        let pane_bg = if window_glass {
            Color::TRANSPARENT
        } else {
            content_bg
        };
        // Structural panes expose the window material; nested controls add a tinted surface.
        let content_bg = if window_glass {
            content_bg.alpha(if dark { 0.54 } else { 0.65 })
        } else {
            content_bg
        };
        let settings_card_bg = if dark {
            if window_glass {
                // Crisp frosted elevation above `container_bg` matching macOS Dark Glass cards.
                hex_rgba(0xFF, 0xFF, 0xFF, 0.045)
            } else {
                field_bg
            }
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.62)
        } else {
            // Crisp white macOS System Settings card over `#FFFFFF` / subtle tinted canvas.
            hex_rgb(0xFF, 0xFF, 0xFF)
        };
        let settings_card_border = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, if window_glass { 0.10 } else { 0.09 })
        } else {
            hex_rgba(0x14, 0x14, 0x14, 0.095)
        };
        let settings_control_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, if window_glass { 0.07 } else { 0.045 })
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.68)
        } else {
            hex_rgb(0xFF, 0xFF, 0xFF)
        };
        let settings_input_bg = if dark {
            hex_rgba(0x00, 0x00, 0x00, if window_glass { 0.24 } else { 0.20 })
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.72)
        } else {
            hex_rgb(0xFF, 0xFF, 0xFF)
        };
        let settings_badge_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.08)
        } else {
            hex_rgba(0x14, 0x14, 0x14, 0.05)
        };
        let composer_bg = if dark {
            if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.055)
            } else {
                field_bg
            }
        } else if window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.78)
        } else {
            content_bg
        };
        // Outer recessed tray behind the New Thread composer trigger strip and `composer_box`.
        // In Light glass mode, `container_bg` already composites to ~`#F5F5F5` over the frosted
        // backdrop, so opaque `field_bg` (`#F5F5F5`) would vanish with zero contrast; a subtle
        // translucent ink tint (`rgba(20, 20, 20, 0.055)`) keeps the tray cleanly recessed over
        // any desktop wallpaper while preserving solid `#F5F5F5` when glass is off.
        let composer_tray_bg = if dark {
            field_bg
        } else if window_glass {
            hex_rgba(0x14, 0x14, 0x14, 0.055)
        } else {
            field_bg
        };

        let code_inset_rgb = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-native-canvas` / `--openbot-bg-sheet: #141414`.
                (0x14, 0x14, 0x14)
            } else {
                (0xFA, 0xFA, 0xFA)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0x00, 0x00, 0x00), 0.22)
        } else {
            blend_rgb(bg_rgb, fg_rgb, 0.02)
        };
        let code_inset_bg = hex_rgba(
            code_inset_rgb.0,
            code_inset_rgb.1,
            code_inset_rgb.2,
            if window_glass { 0.63 } else { 1.0 },
        );

        let hover = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.06 * cf).clamp(0.03, 0.12))
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.04 * cf).clamp(0.02, 0.10))
        };
        let selected = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.10 * cf).clamp(0.05, 0.18))
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.075 * cf).clamp(0.035, 0.16))
        };
        let selection_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.18 * cf).clamp(0.12, 0.28))
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.14 * cf).clamp(0.10, 0.24))
        };
        let hairline = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.065 * cf).clamp(0.035, 0.16))
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.09 * cf).clamp(0.04, 0.22))
        };
        let control_border = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.095 * cf).clamp(0.045, 0.22))
        } else {
            hex_rgba(0x00, 0x00, 0x00, (0.14 * cf).clamp(0.06, 0.30))
        };
        let focus_border = if dark {
            hex_rgb(0x97, 0x97, 0x97)
        } else {
            hex_rgb(0x24, 0x24, 0x24)
        };

        let body_mix = if dark { 0.86 } else { 0.90 };
        let sec_mix = (0.68 * cf).clamp(0.45, 0.86);
        let mut_mix = (0.54 * cf).clamp(0.34, 0.74);
        let text_body = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                // Exact OpenBot `--openbot-text-secondary: #dcdcdc`.
                hex_rgb(0xDC, 0xDC, 0xDC)
            } else {
                hex_rgb(0x24, 0x24, 0x24)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, body_mix);
            hex_rgb(c.0, c.1, c.2)
        };
        let text_secondary = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0xB4, 0xB4, 0xB4)
            } else {
                hex_rgb(0x5C, 0x5C, 0x5C)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, sec_mix);
            hex_rgb(c.0, c.1, c.2)
        };
        let text_muted = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                // Exact OpenBot `--openbot-text-muted: #979797`.
                hex_rgb(0x97, 0x97, 0x97)
            } else {
                hex_rgb(0x80, 0x80, 0x80)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, mut_mix);
            hex_rgb(c.0, c.1, c.2)
        };
        let success = if dark {
            hex_rgb(0x4A, 0xDE, 0x80)
        } else {
            hex_rgb(0x1E, 0x8A, 0x3E)
        };
        let warning = if dark {
            hex_rgb(0xF5, 0x9E, 0x0B)
        } else {
            hex_rgb(0xD9, 0x77, 0x06)
        };
        let danger = if dark {
            hex_rgb(0xF8, 0x71, 0x71)
        } else {
            hex_rgb(0xE0, 0x31, 0x31)
        };
        let diff_add_bg = if dark {
            hex_rgba(0x4A, 0xDE, 0x80, 0.14)
        } else {
            hex_rgba(0x1E, 0x8A, 0x3E, 0.10)
        };
        let diff_del_bg = if dark {
            hex_rgba(0xF8, 0x71, 0x71, 0.14)
        } else {
            hex_rgba(0xE0, 0x31, 0x31, 0.10)
        };

        // Conversation 3-tier ink & semantic accents aligned to `anomalyco/opencode-rune`
        // (`apps/desktop/assets/theme.json`: `grey-700`/`grey-600` light, `grey-500`/`grey-600` dark,
        // `layer-02` = `#F2F2F2` light / `#2E2E2E` dark for soft borderless user bubbles).
        let cv_subtle = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0xB4, 0xB4, 0xB4)
            } else {
                hex_rgb(0x5C, 0x5C, 0x5C)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, (0.64 * cf).clamp(0.45, 0.80));
            hex_rgb(c.0, c.1, c.2)
        };
        let cv_subtlest = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0x97, 0x97, 0x97)
            } else {
                hex_rgb(0x80, 0x80, 0x80)
            }
        } else {
            let mix = if dark { 0.50 } else { 0.46 };
            let c = blend_rgb(bg_rgb, fg_rgb, (mix * cf).clamp(0.28, 0.68));
            hex_rgb(c.0, c.1, c.2)
        };
        let cv_hairline = hairline.alpha(hairline.a * 0.72);
        let cv_user_fill = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-control-active` (`#2A2A2A` solid, crisp frosted lift
                // in Dark Glass so active rows, tabs, and user bubbles sit clearly above the canvas).
                if window_glass {
                    hex_rgba(0xFF, 0xFF, 0xFF, 0.09)
                } else {
                    hex_rgb(0x2A, 0x2A, 0x2A)
                }
            } else if window_glass {
                hex_rgba(0x14, 0x14, 0x14, 0.07)
            } else {
                hex_rgb(0xF2, 0xF2, 0xF2)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, if dark { 0.10 } else { 0.055 });
            if window_glass {
                hex_rgba(c.0, c.1, c.2, if dark { 0.42 } else { 0.65 })
            } else {
                hex_rgb(c.0, c.1, c.2)
            }
        };
        let surface_active = cv_user_fill;
        let cv_code_block_bg = if is_default_surfaces {
            if dark {
                // Exact OpenBot `--openbot-bg-native-canvas: #141414` (recessed dark well in glass).
                if window_glass {
                    hex_rgba(0x00, 0x00, 0x00, 0.28)
                } else {
                    hex_rgb(0x14, 0x14, 0x14)
                }
            } else if window_glass {
                hex_rgba(0xFF, 0xFF, 0xFF, 0.55)
            } else {
                hex_rgb(0xFC, 0xFC, 0xFC)
            }
        } else if dark {
            let c = blend_rgb(bg_rgb, (0x00, 0x00, 0x00), 0.18);
            if window_glass {
                hex_rgba(c.0, c.1, c.2, 0.48)
            } else {
                hex_rgb(c.0, c.1, c.2)
            }
        } else {
            let c = blend_rgb(bg_rgb, (0xFF, 0xFF, 0xFF), 0.35);
            if window_glass {
                hex_rgba(c.0, c.1, c.2, 0.55)
            } else {
                hex_rgb(c.0, c.1, c.2)
            }
        };
        // `opencode-rune` `palette.rs:473`: `color-mix(in oklch, text-base 8%, transparent)`
        let cv_inline_code = text_primary.alpha(0.08);
        let (md_link, md_link_hover) = if dark {
            (hex_rgb(0xA2, 0xBC, 0xFF), hex_rgb(0xC3, 0xD4, 0xFD))
        } else {
            (hex_rgb(0x3B, 0x5C, 0xF6), hex_rgb(0x0B, 0x34, 0xF4))
        };
        let (md_checkbox_checked, md_checkbox_mark, md_checkbox_unchecked, md_checkbox_border) =
            if dark {
                (
                    hex_rgb(0x75, 0x75, 0x75),
                    hex_rgb(0x3B, 0x3B, 0x3B),
                    hex_rgb(0x3B, 0x3B, 0x3B),
                    hex_rgb(0x62, 0x62, 0x62),
                )
            } else {
                (
                    hex_rgb(0xD2, 0xD2, 0xD2),
                    hex_rgb(0xFF, 0xFF, 0xFF),
                    hex_rgb(0xF9, 0xF9, 0xF9),
                    hex_rgb(0xD1, 0xD1, 0xD1),
                )
            };
        let cv_added = if dark {
            hex_rgb(0x46, 0xBF, 0x72)
        } else {
            hex_rgb(0x1E, 0x8A, 0x3E)
        };
        let cv_removed = if dark {
            hex_rgb(0xFF, 0x5C, 0x5C)
        } else {
            hex_rgb(0xE0, 0x31, 0x31)
        };
        let cv_file_fg = if dark {
            hex_rgb(0x8F, 0xC5, 0xEF)
        } else {
            hex_rgb(0x1A, 0x70, 0xB8)
        };
        let cv_subagent_fg = if dark {
            hex_rgb(0xC8, 0xCD, 0x90)
        } else {
            hex_rgb(0x6F, 0x7A, 0x2F)
        };
        let skill_mention_fg = if dark {
            hex_rgb(0xBD, 0xA5, 0xE6)
        } else {
            hex_rgb(0x74, 0x53, 0xB0)
        };
        let file_mention_fg = cv_file_fg;
        let mcp_mention_fg = cv_subagent_fg;
        let command_mention_fg = if dark {
            hex_rgb(0xB5, 0xC0, 0xCC)
        } else {
            hex_rgb(0x56, 0x62, 0x70)
        };

        // Lock rune-kit semantic surfaces to unified `content_bg` and graphite controls.
        kit.c.page = if window_glass { pane_bg } else { ring_bg };
        kit.c.bg_base = content_bg;
        kit.c.bg_deep = if window_glass {
            ring_bg.alpha(0.64)
        } else {
            ring_bg
        };
        kit.c.layer_01 = content_bg;
        kit.c.layer_02 = field_bg;
        kit.c.layer_03 = elevated_bg;
        kit.c.layer_04 = (if dark {
            hex_rgb(0x3A, 0x3A, 0x3F)
        } else {
            hex_rgb(0xD4, 0xD4, 0xD8)
        })
        .alpha(if window_glass { 0.8 } else { 1.0 });
        kit.c.surface_base = content_bg;
        kit.c.surface_raised = elevated_bg;
        kit.c.surface_float = elevated_bg;
        kit.c.bg_accent = primary_bg;
        kit.c.bg_contrast = primary_bg;
        kit.c.text_base = text_primary;
        kit.c.text_muted = text_secondary;
        kit.c.text_faint = text_muted;
        kit.c.text_contrast = primary_fg;
        kit.c.text_inverse = primary_fg;
        kit.c.icon_base = text_primary;
        kit.c.icon_muted = text_secondary;
        kit.c.icon_faint = text_muted;
        kit.c.icon_contrast = primary_fg;
        kit.c.border_muted = hairline;
        kit.c.border_base = control_border;
        kit.c.border_focus = focus_border;
        kit.c.hover = hover;
        kit.c.pressed = selected;
        kit.c.success.icon = success;
        kit.c.warning.icon = warning;
        kit.c.danger.icon = danger;
        kit.c.knob = Color::WHITE;
        kit.c.knob_on = primary_fg;

        // Zero panel shadows; keep subtle shadows only for floating overlays.
        kit.elevation.raised.clear();
        kit.elevation.button_neutral.clear();
        kit.elevation.switch_off.clear();
        kit.elevation.switch_on.clear();

        let overlay_shadow_ambient = Shadow::core_animation(
            0.0,
            12.0,
            32.0,
            if dark {
                hex_rgba(0x00, 0x00, 0x00, 0.48)
            } else {
                hex_rgba(0x18, 0x18, 0x1B, 0.12)
            },
        );
        let overlay_shadow_key = Shadow::core_animation(
            0.0,
            2.0,
            8.0,
            if dark {
                hex_rgba(0x00, 0x00, 0x00, 0.36)
            } else {
                hex_rgba(0x18, 0x18, 0x1B, 0.06)
            },
        );

        let ui_sz = f32::from(appearance.ui_font_size.clamp(11, 18));
        let content_sz = f32::from(appearance.content_font_size.clamp(11, 20));
        let code_sz = f32::from(appearance.code_font_size.clamp(10, 18));
        let ui_w = appearance.ui_font_weight.base_weight();
        let ui_med_w = (ui_w + 100.0).min(600.0);
        let content_w = appearance.content_font_weight.base_weight();
        let content_med_w = (content_w + 100.0).min(600.0);
        let code_w = appearance.code_font_weight.base_weight();
        let ui_fam = slot.ui_font.family();
        let content_fam = appearance.content_font.family(slot.ui_font);
        let code_fam = appearance.code_font.family();

        let ty_ui = TextStyle::new(ui_sz, ui_w)
            .family(ui_fam)
            .lh((ui_sz + 5.0).round());
        let ty_ui_medium = TextStyle::new(ui_sz, ui_med_w)
            .family(ui_fam)
            .lh((ui_sz + 5.0).round());
        let ty_ui_semibold = TextStyle::new(ui_sz, 600.0)
            .family(ui_fam)
            .lh((ui_sz + 4.0).round());
        let ty_caption = TextStyle::new((ui_sz - 1.0).max(10.0), ui_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round());
        let ty_small = TextStyle::new((ui_sz - 2.0).max(9.0), ui_w)
            .family(ui_fam)
            .lh((ui_sz + 1.0).round());
        // `anomalyco/opencode-rune` (`crates/opencode-ui/src/style.rs` & `crates/session-view/src/style.rs`)
        // native Rune/Parley typography scale:
        // - `MD`: 14/22.4 (w440), `BUBBLE`: 14/21 (w440), `THOUGHT`: 13/20 (w440)
        // - `UI`: 13/16 (w440, tracking -0.04), `UI_MED`: 13/16 (w530, tracking -0.04)
        // - `CODE`: 13/20 mono (w440), `TOOL_CODE`: 13/20 mono (w440, tracking -0.04)
        // - `PROMPT_META` / `UI_SMALL`: 12/18 (w440, tracking +0.05)
        let cv_body_w = if (content_w - 400.0).abs() < 1.0 {
            440.0
        } else {
            content_w
        };
        let cv_ui_w = if (ui_w - 400.0).abs() < 1.0 {
            440.0
        } else {
            ui_w
        };
        let cv_ui_med_w = if (ui_w - 400.0).abs() < 1.0 {
            530.0
        } else {
            (ui_w + 130.0).min(670.0)
        };
        let cv_code_w = if (code_w - 400.0).abs() < 1.0 {
            440.0
        } else {
            code_w
        };
        let ty_transcript = TextStyle::new(content_sz, cv_body_w)
            .family(content_fam)
            .lh(content_sz * 1.6);
        let ty_user_bubble = TextStyle::new(content_sz, cv_body_w)
            .family(content_fam)
            .lh(content_sz * 1.5);
        let thought_sz = (content_sz - 1.0).max(11.0);
        let ty_thought = TextStyle::new(thought_sz, cv_body_w)
            .family(content_fam)
            .lh((thought_sz + 7.0).round());
        let ty_cv_ui = TextStyle::new(ui_sz, cv_ui_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round())
            .tracking(-0.04);
        let ty_cv_ui_medium = TextStyle::new(ui_sz, cv_ui_med_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round())
            .tracking(-0.04);
        let cv_sm_sz = (ui_sz - 1.0).max(11.0);
        let ty_cv_sm = TextStyle::new(cv_sm_sz, cv_ui_w)
            .family(ui_fam)
            .lh((cv_sm_sz + 6.0).round())
            .tracking(0.05);
        let ty_mono = TextStyle::new(code_sz, code_w)
            .family(code_fam)
            .lh((code_sz + 6.0).round());
        let ty_cv_mono = TextStyle::new(code_sz, cv_code_w)
            .family(code_fam)
            .lh((code_sz + 7.0).round());
        let ty_tool_code = TextStyle::new(code_sz, cv_code_w)
            .family(code_fam)
            .lh((code_sz + 7.0).round())
            .tracking(-0.04);
        let ty_cv_mono_sm = TextStyle::new((code_sz - 1.0).max(11.0), cv_code_w)
            .family(code_fam)
            .lh((code_sz + 5.0).round());
        let ty_cv_diff_count = TextStyle::new(ui_sz, cv_code_w)
            .family(code_fam)
            .lh((ui_sz + 3.0).round())
            .features("'tnum' 1");

        // Propagate chosen fonts, sizes, and weights into `rune_kit::Kit` so Markdown,
        // TextInput, Menu, Slider, and DiffView all follow Appearance settings live.
        kit.ty.ui = ty_ui;
        kit.ty.ui_medium = ty_ui_medium;
        kit.ty.ui_compact = TextStyle::new(ui_sz, ui_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round());
        kit.ty.body = TextStyle::new(content_sz, content_w)
            .family(content_fam)
            .lh((content_sz * 1.45).round());
        kit.ty.body_medium = TextStyle::new(content_sz, content_med_w)
            .family(content_fam)
            .lh((content_sz * 1.45).round());
        kit.ty.text_small = ty_ui;
        kit.ty.text_small_medium = ty_ui_medium;
        kit.ty.text_xsmall = ty_caption;
        kit.ty.text_xsmall_medium = TextStyle::new((ui_sz - 1.0).max(10.0), ui_med_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round());
        kit.ty.small = ty_small;
        kit.ty.small_medium = TextStyle::new((ui_sz - 2.0).max(9.0), ui_med_w)
            .family(ui_fam)
            .lh((ui_sz + 1.0).round());
        kit.ty.mono = ty_mono;

        let code_syntax = CodeSyntaxPalette::opencode(dark);

        Self {
            dark,
            window_glass,
            pointer_cursor: appearance.pointer_cursor,
            reduce_motion: matches!(appearance.reduce_motion, MotionPref::On),
            kit,
            code_syntax,
            ring_bg,
            frost_veil,
            search_bg,
            search_hover,
            rail_hover,
            rail_active,
            content_bg,
            container_bg,
            container_border,
            pane_bg,
            settings_card_bg,
            settings_card_border,
            settings_control_bg,
            settings_input_bg,
            settings_badge_bg,
            composer_bg,
            composer_tray_bg,
            elevated_bg,
            field_bg,
            code_inset_bg,
            surface_active,
            hover,
            selected,
            selection_bg,
            hairline,
            control_border,
            focus_border,
            text_primary,
            text_body,
            text_secondary,
            text_muted,
            primary_bg,
            primary_fg,
            success,
            warning,
            danger,
            diff_add_bg,
            diff_del_bg,
            cv_subtle,
            cv_subtlest,
            cv_hairline,
            cv_user_fill,
            cv_code_block_bg,
            cv_inline_code,
            cv_added,
            cv_removed,
            cv_file_fg,
            cv_subagent_fg,
            skill_mention_fg,
            file_mention_fg,
            mcp_mention_fg,
            command_mention_fg,
            md_link,
            md_link_hover,
            md_checkbox_checked,
            md_checkbox_mark,
            md_checkbox_unchecked,
            md_checkbox_border,
            tooltip_bg: hex_rgb(0x18, 0x18, 0x1B),
            tooltip_fg: Color::WHITE,
            ty_greeting: TextStyle::new((ui_sz + 9.0).max(20.0), 500.0)
                .family(ui_fam)
                .lh((ui_sz + 13.0).max(24.0)),
            ty_page_title: TextStyle::new((ui_sz + 5.0).max(17.0), 500.0)
                .family(ui_fam)
                .lh((ui_sz + 9.0).max(21.0)),
            ty_heading: TextStyle::new((ui_sz + 4.0).max(16.0), 500.0)
                .family(ui_fam)
                .lh((ui_sz + 9.0).max(21.0)),
            ty_transcript,
            ty_user_bubble,
            ty_thought,
            ty_cv_ui,
            ty_cv_ui_medium,
            ty_cv_sm,
            ty_cv_mono,
            ty_tool_code,
            ty_cv_mono_sm,
            ty_cv_diff_count,
            ty_ui,
            ty_ui_medium,
            ty_ui_semibold,
            ty_caption,
            ty_small,
            ty_mono,
            overlay_shadow_ambient,
            overlay_shadow_key,
        }
    }

    /// Returns `Cursor::Pointer` when the user enabled "使用指针光标", otherwise `Cursor::Default`.
    #[must_use]
    pub const fn interactive_cursor(&self) -> Cursor {
        if self.pointer_cursor {
            Cursor::Pointer
        } else {
            Cursor::Default
        }
    }

    /// Builds the `opencode-rune` 13-token syntax theme for Markdown code fences and code views.
    #[must_use]
    pub fn syntax_theme(&self) -> SyntaxTheme {
        self.code_syntax
            .to_syntax_theme(SyntaxTheme::from_kit(&self.kit))
    }

    /// Builds a transcript-aligned `MarkdownStyle` matching `anomalyco/opencode-rune` 1:1
    /// (`crates/opencode-ui/src/style.rs::markdown_style`) refined to RFC 04 monochrome & zero-shadow:
    /// - Body (`MD`): `14/22.4` (`1.6×`, weight `440`) in `text_primary`
    /// - Headings (`MD_H`): `h1 = 17/25.5 w600`, `h2 = 15/22.5 w600`, `h3 = 14/21 w670`,
    ///   `h4 = 14/21 w530` (muted), margins `28/12`, `24/10`, `20/8`
    /// - Paragraphs: `0 / 12px` margin; strong weight `670`
    /// - Inline code: `1.0×` mono, weight `530`, `cv_inline_code` bg, `4px` pad
    /// - Lists: `32px` indent, outside markers, nested `16/28px`, `8px` gap, monochrome task checkboxes
    /// - Quote: `0.5px` hairline rule, `8px` pad, `cv_subtle` text; transparent horizontal rule
    /// - Code block (`CODE`): `13/20` mono, `12/10px` pad, `12/24px` margin, calm `#6F6F6F`/`#A0A0A0`
    ///   unhighlighted base ink + exact 13-token `opencode-rune` Light/Dark syntax palette
    /// - Table (`table_card` without drop shadow): `field_bg` 2pt inset frame + `content_bg` body,
    ///   muted `530`-weight header, `13/20` tabular cell font, `(12, 8)`/`(12, 10)` padding,
    ///   `12/16px` margin, `table_full_width(true)`, `table_column_align(false)`,
    ///   `TableShrink::WidestFirst`, `table_min_column(80.0)`, `table_fade(0.0)`, `table_row_hover(None)`.
    #[must_use]
    pub fn transcript_markdown_style(&self, text_width: f32) -> MarkdownStyle {
        let base_sz = self.ty_transcript.size;
        let h_style = |delta: f32, weight: f32| {
            let sz = (base_sz + delta).max(12.0);
            TextStyle {
                size: sz,
                weight,
                line_height: sz * 1.5,
                tracking: 0.0,
                ..self.ty_transcript
            }
        };
        let table_font = TextStyle {
            size: self.ty_cv_ui.size,
            weight: self.ty_cv_ui.weight,
            line_height: (self.ty_cv_ui.size + 7.0).round(),
            tracking: -0.04,
            ..self.ty_cv_ui
        };
        let syntax = self.syntax_theme();

        MarkdownStyle::from_kit(&self.kit)
            .body_font(self.ty_transcript)
            .heading_font(1, h_style(3.0, 600.0))
            .heading_font(2, h_style(1.0, 600.0))
            .heading_font(3, h_style(0.0, 670.0))
            .heading_font(4, h_style(0.0, 530.0))
            .heading_margin(1, 28.0, 12.0)
            .heading_margin(2, 24.0, 10.0)
            .heading_margin(3, 20.0, 8.0)
            .text(self.text_primary)
            .strong_color(self.text_primary)
            .strong_weight(670.0)
            .muted(self.cv_subtle)
            .link(self.md_link)
            .link_underline(Color::TRANSPARENT)
            .link_hover(self.md_link_hover)
            .inline_code_bg(self.cv_inline_code)
            .inline_code_font(1.0, 530.0)
            .inline_code_pad(4.0)
            .code_block(Color::TRANSPARENT, Color::TRANSPARENT)
            .code_block_radius(0.0)
            .code_block_padding(12.0, 10.0)
            .code_block_font(self.ty_cv_mono)
            .code_block_text(self.code_syntax.parameter)
            .plain_code_text(self.cv_subtle)
            .code_margin(12.0, 24.0)
            .paragraph_margin(0.0, 12.0)
            .list(32.0, 8.0)
            .list_markers_outside(true)
            .list_nested_indent(16.0, 28.0)
            .list_margin(8.0, 12.0)
            .task_checkbox(
                13.0,
                3.0,
                10.0,
                Some(3.5),
                self.md_checkbox_checked,
                self.md_checkbox_mark,
                self.md_checkbox_unchecked,
                self.md_checkbox_border,
            )
            .quote(self.hairline, 0.5, 8.0, self.cv_subtle)
            .quote_margin(12.0, 12.0)
            .rule(Color::TRANSPARENT)
            .rule_margin(20.0, 20.0)
            .table_frame(self.code_inset_bg, self.cv_hairline, 2.0)
            .table_body(self.content_bg, 4.0, &[])
            .table_rules(self.hairline)
            .table_header_text(self.cv_subtle)
            .table_header_weight(530.0)
            .table_header_pad(12.0, 8.0)
            .table_cell_padding(12.0, 10.0)
            .table_font(table_font)
            .table_tabular_figures(true)
            .table_full_width(true)
            .table_column_align(false)
            .table_shrink(TableShrink::WidestFirst)
            .table_min_column(80.0)
            .table_row_hover(None)
            .table_margin(12.0, 16.0)
            .text_width(text_width.max(1.0))
            .wide_fade(0.0)
            .table_fade(0.0)
            .table_scroll_bar(self.hairline, self.control_border)
            .diff(self.diff_add_bg, self.diff_del_bg)
            .diff_text(self.text_primary, self.text_primary)
            .diff_hunk(self.cv_subtlest)
            .syntax_theme(syntax)
            .syntax_highlight(true)
            .selection(self.selection_bg)
    }

    /// Builds muted Markdown styling for expanded Reasoning blocks (`opencode-rune` `style.rs:132`):
    /// `THOUGHT` 13/20 body & headings, all text/strong/muted/inline-code inheriting `cv_subtle`
    /// with `cv_inline_code` chips and zero drop shadows.
    #[must_use]
    pub fn thought_markdown_style(&self, text_width: f32) -> MarkdownStyle {
        self.transcript_markdown_style(text_width)
            .body_font(self.ty_thought)
            .heading_font(1, self.ty_thought)
            .heading_font(2, self.ty_thought)
            .heading_font(3, self.ty_thought)
            .heading_font(4, self.ty_thought)
            .text(self.cv_subtle)
            .strong_color(self.cv_subtle)
            .muted(self.cv_subtle)
            .inline_code_bg(self.cv_inline_code)
    }
}

#[inline]
fn srgb_channel(c: u8) -> f32 {
    let x = f32::from(c) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
#[must_use]
pub fn hex_rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: srgb_channel(r),
        g: srgb_channel(g),
        b: srgb_channel(b),
        a: 1.0,
    }
}

#[inline]
#[must_use]
pub fn hex_rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color {
        r: srgb_channel(r),
        g: srgb_channel(g),
        b: srgb_channel(b),
        a,
    }
}

/// Converts sRGB `(r, g, b)` bytes into HSV `(hue_deg: 0..360, sat: 0..=1, val: 0..=1)`.
#[must_use]
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let h = if delta <= 1e-6 {
        0.0
    } else if (max - rf).abs() <= 1e-6 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() <= 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    let s = if max <= 1e-6 { 0.0 } else { delta / max };
    (h.clamp(0.0, 360.0), s.clamp(0.0, 1.0), max.clamp(0.0, 1.0))
}

/// Converts HSV `(hue_deg: 0..=360, sat: 0..=1, val: 0..=1)` into sRGB `(r, g, b)` bytes.
#[must_use]
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |ch: f32| ((ch + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    (to_u8(r1), to_u8(g1), to_u8(b1))
}

/// Converts HSV directly into a linear-space Rune [`Color`].
#[must_use]
pub fn hsv_to_color(h: f32, s: f32, v: f32) -> Color {
    let (r, g, b) = hsv_to_rgb(h, s, v);
    hex_rgb(r, g, b)
}

/// Formats sRGB bytes as an uppercase `#RRGGBB` hex string.
#[must_use]
pub fn format_rgb_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}
