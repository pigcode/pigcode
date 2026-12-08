//! Monochrome graphite visual tokens & typography scale for the Desktop Live Preview PoC,
//! derived directly from `PigcodeTheme` (RFC 04).

use rune::{Color, Cursor, Family, TextStyle};

use crate::ui::theme::{PigcodeTheme, hex_rgb, hex_rgba};

/// Visual palette and typography styles for the Live Preview editor.
#[derive(Debug, Clone)]
pub struct KbTheme {
    pub dark: bool,
    pub interactive_cursor: Cursor,
    pub page_bg: Color,
    pub surface_subtle: Color,
    pub surface_active: Color,
    pub surface_elevated: Color,
    pub hairline: Color,
    pub control_border: Color,
    pub text_primary: Color,
    pub text_body: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    /// Muted ink for revealed Markdown syntax markers (`**`, `# `, `[[`, `]]`, `` ` ``, `> `).
    pub syntax_marker: Color,
    /// Caret & neutral selection highlight (never default OS blue).
    pub caret: Color,
    pub selection_bg: Color,
    /// Inline code chip fill and foreground.
    pub inline_code_bg: Color,
    pub inline_code_fg: Color,
    /// `==highlight==` warm neutral amber wash.
    pub highlight_bg: Color,
    /// Wikilink & external link ink (high-contrast graphite-slate / subtle underline).
    pub wikilink_fg: Color,
    pub wikilink_underline: Color,
    pub external_link_fg: Color,
    /// Tag `#parent/child` chip tint.
    pub tag_bg: Color,
    pub tag_fg: Color,
    /// Blockquote left bar & subtle ink.
    pub quote_bar: Color,
    pub quote_fg: Color,
    /// Fenced code / math / mermaid card surface.
    pub code_bg: Color,
    /// Table header surface.
    pub table_header_bg: Color,
    /// Task checkbox colors.
    pub checkbox_checked_bg: Color,
    pub checkbox_mark: Color,
    pub checkbox_unchecked_bg: Color,
    pub checkbox_border: Color,
    // Typography
    pub ty_inline_title: TextStyle,
    pub ty_body: TextStyle,
    pub ty_source: TextStyle,
    pub ty_code: TextStyle,
    pub ty_ui_medium: TextStyle,
    pub ty_caption: TextStyle,
    pub ty_small: TextStyle,
}

impl KbTheme {
    #[must_use]
    pub fn from_pigcode(t: &PigcodeTheme) -> Self {
        let dark = t.dark;
        let syntax_marker = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.34)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.34)
        };
        let inline_code_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.09)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.055)
        };
        let inline_code_fg = if dark {
            hex_rgb(0xE4, 0xE4, 0xE7)
        } else {
            hex_rgb(0x27, 0x27, 0x2A)
        };
        let highlight_bg = if dark {
            hex_rgba(0xF5, 0x9E, 0x0B, 0.24)
        } else {
            hex_rgba(0xFE, 0xF0, 0x8A, 0.72)
        };
        let wikilink_fg = if dark {
            hex_rgb(0xE4, 0xE4, 0xE7)
        } else {
            hex_rgb(0x18, 0x18, 0x1B)
        };
        let wikilink_underline = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.38)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.34)
        };
        let external_link_fg = t.md_link;
        let tag_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.08)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.05)
        };
        let tag_fg = if dark {
            hex_rgb(0xD4, 0xD4, 0xD8)
        } else {
            hex_rgb(0x3F, 0x3F, 0x46)
        };
        let quote_bar = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.24)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.22)
        };
        let table_header_bg = if dark {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.04)
        } else {
            hex_rgba(0x00, 0x00, 0x00, 0.03)
        };

        let ty_inline_title = TextStyle::new(28.0, 600.0)
            .family(Family::Sans)
            .lh(36.0)
            .tracking(-0.3);
        let ty_body = TextStyle::new(15.5, 420.0).family(Family::Sans).lh(26.0);
        let ty_source = TextStyle::new(13.5, 440.0).family(Family::Mono).lh(22.0);
        let ty_code = TextStyle::new(13.0, 440.0).family(Family::Mono).lh(20.0);

        Self {
            dark,
            interactive_cursor: t.interactive_cursor(),
            page_bg: t.content_bg,
            surface_subtle: t.field_bg,
            surface_active: t.surface_active,
            surface_elevated: t.elevated_bg,
            hairline: t.hairline,
            control_border: t.control_border,
            text_primary: t.text_primary,
            text_body: t.text_body,
            text_secondary: t.text_secondary,
            text_muted: t.text_muted,
            syntax_marker,
            caret: t.text_primary,
            selection_bg: t.selection_bg,
            inline_code_bg,
            inline_code_fg,
            highlight_bg,
            wikilink_fg,
            wikilink_underline,
            external_link_fg,
            tag_bg,
            tag_fg,
            quote_bar,
            quote_fg: t.text_secondary,
            code_bg: t.cv_code_block_bg,
            table_header_bg,
            checkbox_checked_bg: t.md_checkbox_checked,
            checkbox_mark: t.md_checkbox_mark,
            checkbox_unchecked_bg: t.md_checkbox_unchecked,
            checkbox_border: t.md_checkbox_border,
            ty_inline_title,
            ty_body,
            ty_source,
            ty_code,
            ty_ui_medium: t.ty_ui_medium,
            ty_caption: t.ty_caption,
            ty_small: t.ty_small,
        }
    }

    /// Heading typography for Markdown levels 1..=6 (restrained editorial weights, never harsh black).
    #[must_use]
    pub fn heading_style(&self, level: u8) -> TextStyle {
        match level {
            1 => TextStyle::new(26.0, 600.0)
                .family(Family::Sans)
                .lh(34.0)
                .tracking(-0.25),
            2 => TextStyle::new(20.0, 600.0)
                .family(Family::Sans)
                .lh(28.0)
                .tracking(-0.15),
            3 => TextStyle::new(17.0, 600.0).family(Family::Sans).lh(25.0),
            4 => TextStyle::new(15.5, 580.0).family(Family::Sans).lh(23.5),
            5 => TextStyle::new(15.0, 560.0).family(Family::Sans).lh(22.5),
            _ => TextStyle::new(14.5, 540.0).family(Family::Sans).lh(22.0),
        }
    }

    /// Returns `(left_bar_color, surface_bg, title_fg)` for a Callout type (`note`, `warning`,
    /// `tip`, `danger`, etc.) in quiet RFC 04 monochrome-first restraint.
    #[must_use]
    pub fn callout_colors(&self, callout_type: &str) -> (Color, Color, Color) {
        match callout_type.to_ascii_lowercase().as_str() {
            "warning" | "caution" | "attention" => {
                if self.dark {
                    (
                        hex_rgb(0xF5, 0x9E, 0x0B),
                        hex_rgba(0xF5, 0x9E, 0x0B, 0.08),
                        hex_rgb(0xFB, 0xBF, 0x24),
                    )
                } else {
                    (
                        hex_rgb(0xD9, 0x77, 0x06),
                        hex_rgba(0xD9, 0x77, 0x06, 0.06),
                        hex_rgb(0xB4, 0x53, 0x09),
                    )
                }
            }
            "danger" | "error" | "bug" => {
                if self.dark {
                    (
                        hex_rgb(0xF1, 0x74, 0x71),
                        hex_rgba(0xF1, 0x74, 0x71, 0.08),
                        hex_rgb(0xF8, 0x71, 0x71),
                    )
                } else {
                    (
                        hex_rgb(0xB8, 0x2D, 0x35),
                        hex_rgba(0xB8, 0x2D, 0x35, 0.06),
                        hex_rgb(0x99, 0x1B, 0x1B),
                    )
                }
            }
            "tip" | "success" | "check" => {
                if self.dark {
                    (
                        hex_rgb(0x6B, 0xD5, 0x86),
                        hex_rgba(0x6B, 0xD5, 0x86, 0.08),
                        hex_rgb(0x6B, 0xD5, 0x86),
                    )
                } else {
                    (
                        hex_rgb(0x19, 0x8B, 0x43),
                        hex_rgba(0x19, 0x8B, 0x43, 0.06),
                        hex_rgb(0x16, 0x65, 0x34),
                    )
                }
            }
            _ => {
                if self.dark {
                    (
                        hex_rgb(0xA1, 0xA1, 0xAA),
                        hex_rgba(0xFF, 0xFF, 0xFF, 0.04),
                        self.text_primary,
                    )
                } else {
                    (
                        hex_rgb(0x3F, 0x3F, 0x46),
                        hex_rgba(0x00, 0x00, 0x00, 0.03),
                        self.text_primary,
                    )
                }
            }
        }
    }
}
