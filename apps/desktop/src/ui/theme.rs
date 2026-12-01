//! Pigcode desktop semantic theme tokens (`PigcodeTheme`) and `rune_kit::Kit` derivation.
//!
//! Strictly follows RFC 04 (`docs/rfcs/04-m2-desktop-ui-design-system.md`):
//! - Unified `content_bg` across secondary navigation, transcript, workbench, terminal, and settings.
//! - Monochrome graphite default accent with `PaletteFocus::Ink` (never default blue focus/selection).
//! - Zero drop shadow on the main container and panels; soft ambient shadow reserved for overlays only.

use rune::{Color, ColorScheme, Shadow, TextStyle};
use rune_kit::{Kit, PaletteFocus, PaletteSeed};

/// User-selected appearance mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: &'static [Self] = &[Self::System, Self::Light, Self::Dark];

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

    #[must_use]
    pub fn primary_fg(self, dark: bool) -> Color {
        match (self, dark) {
            (Self::Graphite, true)
            | (Self::Emerald, true)
            | (Self::Amber, true)
            | (Self::Rose, true) => hex_rgb(0x18, 0x18, 0x18),
            _ => Color::WHITE,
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

/// Complete Pigcode visual palette + typography + underlying `rune_kit::Kit`.
#[derive(Clone)]
pub struct PigcodeTheme {
    pub dark: bool,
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
    pub fn build(dark: bool, accent: AccentPreset) -> Self {
        let content_bg = if dark {
            hex_rgb(0x1D, 0x1D, 0x1D)
        } else {
            Color::WHITE
        };
        let text_primary = if dark {
            hex_rgb(0xED, 0xED, 0xED)
        } else {
            hex_rgb(0x20, 0x20, 0x20)
        };
        let primary_bg = accent.primary_bg(dark);
        let primary_fg = accent.primary_fg(dark);

        let mut kit = Kit::from_palette_focus(
            PaletteSeed {
                bg: content_bg,
                fg: text_primary,
                accent: primary_bg,
            },
            PaletteFocus::Ink,
        );

        let ring_bg = if dark {
            hex_rgb(0x16, 0x16, 0x18)
        } else {
            hex_rgb(0xF3, 0xF3, 0xF5)
        };
        let frost_veil = if dark {
            hex_rgba(0x16, 0x16, 0x18, 0.22)
        } else {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.46)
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
            hex_rgba(0xFF, 0xFF, 0xFF, 0.10)
        } else {
            hex_rgba(0x21, 0x21, 0x26, 0.075)
        };
        let elevated_bg = if dark {
            hex_rgb(0x22, 0x22, 0x25)
        } else {
            Color::WHITE
        };
        let field_bg = if dark {
            hex_rgb(0x24, 0x24, 0x27)
        } else {
            hex_rgb(0xF4, 0xF4, 0xF5)
        };
        let code_inset_bg = if dark {
            hex_rgb(0x16, 0x16, 0x18)
        } else {
            hex_rgb(0xF6, 0xF6, 0xF7)
        };
        let hover = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.045)
        } else {
            hex_rgba(0x21, 0x21, 0x26, 0.045)
        };
        let selected = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.075)
        } else {
            hex_rgba(0x21, 0x21, 0x26, 0.075)
        };
        let hairline = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.09)
        } else {
            hex_rgba(0x21, 0x21, 0x26, 0.10)
        };
        let control_border = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.14)
        } else {
            hex_rgba(0x21, 0x21, 0x26, 0.14)
        };
        let focus_border = if dark {
            hex_rgb(0xD4, 0xD4, 0xD4)
        } else {
            hex_rgb(0x26, 0x26, 0x26)
        };
        let text_body = if dark {
            hex_rgb(0xD4, 0xD4, 0xD4)
        } else {
            hex_rgb(0x33, 0x33, 0x33)
        };
        let text_secondary = if dark {
            hex_rgb(0x9A, 0x9A, 0x9A)
        } else {
            hex_rgb(0x60, 0x60, 0x60)
        };
        let text_muted = if dark {
            hex_rgb(0x70, 0x70, 0x76)
        } else {
            hex_rgb(0x8C, 0x8C, 0x92)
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

        Self {
            dark,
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
            ty_greeting: TextStyle::new(22.0, 500.0).lh(26.0),
            ty_page_title: TextStyle::new(18.0, 500.0).lh(22.0),
            ty_heading: TextStyle::new(17.0, 500.0).lh(22.0),
            ty_transcript: TextStyle::new(15.0, 400.0).lh(24.0),
            ty_ui: TextStyle::new(13.0, 400.0).lh(18.0),
            ty_ui_medium: TextStyle::new(13.0, 500.0).lh(18.0),
            ty_caption: TextStyle::new(12.0, 400.0).lh(16.0),
            ty_small: TextStyle::new(11.0, 400.0).lh(14.0),
            ty_mono: TextStyle::new(12.0, 400.0).mono().lh(18.0),
            overlay_shadow_ambient,
            overlay_shadow_key,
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
