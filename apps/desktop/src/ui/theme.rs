//! Pigcode desktop semantic theme tokens (`PigcodeTheme`) and `rune_kit::Kit` derivation.
//!
//! Strictly follows RFC 04 (`docs/rfcs/04-m2-desktop-ui-design-system.md`):
//! - Unified `content_bg` across secondary navigation, transcript, workbench, terminal, and settings.
//! - Monochrome graphite default accent with `PaletteFocus::Ink` (never default blue focus/selection).
//! - Zero drop shadow on the main container and panels; soft ambient shadow reserved for overlays only.

use rune::{Color, ColorScheme, Cursor, Family, Shadow, TextStyle};
use rune_kit::{Kit, PaletteFocus, PaletteSeed};
use serde::{Deserialize, Serialize};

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
            (Self::Graphite, false) => "#262626",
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
            (Self::Graphite, false) => hex_rgb(0x26, 0x26, 0x26),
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
        light_fg: "#202020",
        light_accent: "#262626",
        dark_bg: "#1D1D1D",
        dark_fg: "#EDEDED",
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
            Self::System => "系统",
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
            Self::System => "系统",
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
    JetBrainsMono,
    SfMono,
    FiraCode,
    Menlo,
}

impl CodeFontChoice {
    pub const ALL: &'static [Self] = &[
        Self::System,
        Self::JetBrainsMono,
        Self::SfMono,
        Self::FiraCode,
        Self::Menlo,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "系统",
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
            Self::JetBrainsMono => Family::Named("JetBrains Mono"),
            Self::SfMono => Family::SystemMono,
            Self::FiraCode => Family::Named("Fira Code"),
            Self::Menlo => Family::Named("Menlo"),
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

/// Complete ChatGPT-inspired appearance configuration persisted in `settings.json["desktop.uiPrefs"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceConfig {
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
    15
}
const fn default_code_font_size() -> u8 {
    12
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

/// Complete Pigcode visual palette + typography + underlying `rune_kit::Kit`.
#[derive(Clone)]
pub struct PigcodeTheme {
    pub dark: bool,
    pub pointer_cursor: bool,
    pub reduce_motion: bool,
    pub kit: Kit,
    // Outer ring & chrome
    pub ring_bg: Color,
    pub frost_veil: Color,
    pub search_bg: Color,
    pub search_hover: Color,
    pub rail_active: Color,
    // Unified content surfaces
    pub content_bg: Color,
    pub elevated_bg: Color,
    pub field_bg: Color,
    pub code_inset_bg: Color,
    // Interactive overlays (strictly neutral)
    pub hover: Color,
    pub selected: Color,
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
    // Semantic statuses
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    // Tooltip
    pub tooltip_bg: Color,
    pub tooltip_fg: Color,
    // Typography
    pub ty_greeting: TextStyle,
    pub ty_page_title: TextStyle,
    pub ty_heading: TextStyle,
    pub ty_transcript: TextStyle,
    pub ty_ui: TextStyle,
    pub ty_ui_medium: TextStyle,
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
        let slot = appearance.slot(dark);
        let bg_hex = slot.effective_bg_hex(dark);
        let fg_hex = slot.effective_fg_hex(dark);
        let accent_hex = slot.effective_accent_hex(dark, accent);

        let bg_rgb = parse_hex_rgb(&bg_hex).unwrap_or(if dark {
            (0x1D, 0x1D, 0x1D)
        } else {
            (0xFF, 0xFF, 0xFF)
        });
        let fg_rgb = parse_hex_rgb(&fg_hex).unwrap_or(if dark {
            (0xED, 0xED, 0xED)
        } else {
            (0x20, 0x20, 0x20)
        });
        let accent_rgb = parse_hex_rgb(&accent_hex).unwrap_or(if dark {
            (0xED, 0xED, 0xED)
        } else {
            (0x26, 0x26, 0x26)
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
                (0x16, 0x16, 0x18)
            } else {
                (0xF3, 0xF3, 0xF5)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0x08, 0x08, 0x0A), 0.25)
        } else {
            blend_rgb(bg_rgb, fg_rgb, 0.05)
        };
        let ring_bg = hex_rgb(ring_rgb.0, ring_rgb.1, ring_rgb.2);

        let frost_veil = if dark {
            hex_rgba(ring_rgb.0, ring_rgb.1, ring_rgb.2, 0.22)
        } else {
            hex_rgba(bg_rgb.0, bg_rgb.1, bg_rgb.2, 0.46)
        };
        let search_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.07)
        } else {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.64)
        };
        let search_hover = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.11)
        } else {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.88)
        };
        let rail_active = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.10 * cf).clamp(0.05, 0.20))
        } else {
            hex_rgba(0x21, 0x21, 0x26, (0.075 * cf).clamp(0.04, 0.16))
        };
        let elevated_rgb = if is_default_surfaces {
            if dark {
                (0x22, 0x22, 0x25)
            } else {
                (0xFF, 0xFF, 0xFF)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0xFF, 0xFF, 0xFF), 0.04)
        } else {
            blend_rgb(bg_rgb, (0xFF, 0xFF, 0xFF), 0.35)
        };
        let elevated_bg = hex_rgb(elevated_rgb.0, elevated_rgb.1, elevated_rgb.2);

        let field_rgb = if is_default_surfaces {
            if dark {
                (0x24, 0x24, 0x27)
            } else {
                (0xF4, 0xF4, 0xF5)
            }
        } else {
            blend_rgb(bg_rgb, fg_rgb, if dark { 0.06 } else { 0.045 })
        };
        let field_bg = hex_rgb(field_rgb.0, field_rgb.1, field_rgb.2);

        let code_inset_rgb = if is_default_surfaces {
            if dark {
                (0x16, 0x16, 0x18)
            } else {
                (0xF6, 0xF6, 0xF7)
            }
        } else if dark {
            blend_rgb(bg_rgb, (0x00, 0x00, 0x00), 0.22)
        } else {
            blend_rgb(bg_rgb, fg_rgb, 0.035)
        };
        let code_inset_bg = hex_rgb(code_inset_rgb.0, code_inset_rgb.1, code_inset_rgb.2);

        let hover = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.045 * cf).clamp(0.02, 0.12))
        } else {
            hex_rgba(0x21, 0x21, 0x26, (0.045 * cf).clamp(0.02, 0.12))
        };
        let selected = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.075 * cf).clamp(0.035, 0.16))
        } else {
            hex_rgba(0x21, 0x21, 0x26, (0.075 * cf).clamp(0.035, 0.16))
        };
        let hairline = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.09 * cf).clamp(0.04, 0.22))
        } else {
            hex_rgba(0x21, 0x21, 0x26, (0.10 * cf).clamp(0.04, 0.24))
        };
        let control_border = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, (0.14 * cf).clamp(0.06, 0.30))
        } else {
            hex_rgba(0x21, 0x21, 0x26, (0.14 * cf).clamp(0.06, 0.30))
        };
        let focus_border = if dark {
            hex_rgb(0xD4, 0xD4, 0xD4)
        } else {
            hex_rgb(0x26, 0x26, 0x26)
        };

        let body_mix = if dark { 0.88 } else { 0.90 };
        let sec_mix = (0.62 * cf).clamp(0.42, 0.84);
        let mut_mix = (0.44 * cf).clamp(0.28, 0.68);
        let text_body = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0xD4, 0xD4, 0xD4)
            } else {
                hex_rgb(0x33, 0x33, 0x33)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, body_mix);
            hex_rgb(c.0, c.1, c.2)
        };
        let text_secondary = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0x9A, 0x9A, 0x9A)
            } else {
                hex_rgb(0x60, 0x60, 0x60)
            }
        } else {
            let c = blend_rgb(bg_rgb, fg_rgb, sec_mix);
            hex_rgb(c.0, c.1, c.2)
        };
        let text_muted = if is_default_surfaces && appearance.contrast == 45 {
            if dark {
                hex_rgb(0x70, 0x70, 0x76)
            } else {
                hex_rgb(0x8C, 0x8C, 0x92)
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

        // Lock rune-kit semantic surfaces to unified `content_bg` and graphite controls.
        kit.c.page = ring_bg;
        kit.c.bg_base = content_bg;
        kit.c.bg_deep = ring_bg;
        kit.c.layer_01 = content_bg;
        kit.c.layer_02 = field_bg;
        kit.c.layer_03 = elevated_bg;
        kit.c.layer_04 = if dark {
            hex_rgb(0x3A, 0x3A, 0x3F)
        } else {
            hex_rgb(0xD4, 0xD4, 0xD8)
        };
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
        let ty_caption = TextStyle::new((ui_sz - 1.0).max(10.0), ui_w)
            .family(ui_fam)
            .lh((ui_sz + 3.0).round());
        let ty_small = TextStyle::new((ui_sz - 2.0).max(9.0), ui_w)
            .family(ui_fam)
            .lh((ui_sz + 1.0).round());
        let ty_transcript = TextStyle::new(content_sz, content_w)
            .family(content_fam)
            .lh((content_sz * 1.6).round());
        let ty_mono = TextStyle::new(code_sz, code_w)
            .family(code_fam)
            .lh((code_sz + 6.0).round());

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

        Self {
            dark,
            pointer_cursor: appearance.pointer_cursor,
            reduce_motion: matches!(appearance.reduce_motion, MotionPref::On),
            kit,
            ring_bg,
            frost_veil,
            search_bg,
            search_hover,
            rail_active,
            content_bg,
            elevated_bg,
            field_bg,
            code_inset_bg,
            hover,
            selected,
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
            ty_ui,
            ty_ui_medium,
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
