//! Window outer shell:
//! - 40px frosted top strip (`WindowTitlebar::from_insets`, centered 420x28 `⌘K` search capsule,
//!   macOS traffic-light clearance / Windows hamburger cascading `MenuItem::submenu`).
//! - Drag-resizable left icon rail (`48px` collapsed icon-only with hover Tooltip <-> `176px` expanded).
//! - Primary rail currently carries ONLY **首页** (top) and **设置** (pinned to bottom).

use rune::{
    Anim, Color, Cursor, Cx, Drag, El, Icon, Key, KeyEvent, LineCap, Mods, Phase, Shape,
    Transition, Tx, canvas, col, el, hairline, icon, row, text,
};
use rune_kit::{
    Menu, MenuEntry, MenuItem, Placement, Tooltip, TooltipAppearance, WindowTitlebar, popover,
    scrim,
};

use crate::state::{
    AppSubmenu, DesktopState, PrimaryNav, RAIL_COLLAPSED_W, RAIL_EXPANDED_W, SettingsSection,
    UsageRingDisplay,
};
use crate::ui::icons;
use crate::ui::settings_agents::{format_remaining_percent, format_reset_countdown};
use crate::ui::theme::{PigcodeTheme, hex_rgb, hex_rgba, parse_hex_rgb};

pub const TOPBAR_H: f32 = 40.0;
pub const RING_MARGIN: f32 = 6.0;

/// Builds the 40px frosted top bar (`WindowTitlebar::from_insets`).
pub fn build_topbar(
    state: &DesktopState,
    t: &PigcodeTheme,
    cx: &Cx<DesktopState>,
    layer: &mut Vec<El>,
) -> El {
    let insets = cx.chrome_insets();

    let sidebar_btn = el()
        .key("topbar-sidebar-toggle")
        .role("button")
        .label("切换侧栏")
        .help("切换侧栏")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .fill(Color::TRANSPARENT)
        .hover(t.hover)
        .press(t.selected)
        .on_press(|s: &mut DesktopState| {
            s.toggle_sidebar();
        })
        .child(
            icon(&icons::SIDEBAR_LEFT, 15.0).color(if state.sidebar_visible() {
                if t.dark { t.text_body } else { t.text_primary }
            } else {
                t.text_muted
            }),
        );

    // Centered 420x28 search pill triggering the ⌘K command palette.
    let shortcut_hint = if cfg!(target_os = "macos") {
        "⌘K"
    } else {
        "Ctrl K"
    };
    let search_border = if t.dark {
        hex_rgba(0xFF, 0xFF, 0xFF, if t.window_glass { 0.11 } else { 0.08 })
    } else {
        t.hairline
    };
    let search_fg = t.text_muted;
    let kbd_bg = if t.dark {
        if t.window_glass {
            hex_rgba(0xFF, 0xFF, 0xFF, 0.08)
        } else {
            t.field_bg
        }
    } else {
        t.hover
    };
    let kbd_border = if t.dark {
        hex_rgba(0xFF, 0xFF, 0xFF, if t.window_glass { 0.11 } else { 0.085 })
    } else {
        t.hairline
    };
    let search_pill = row()
        .key("topbar-search-pill")
        .role("button")
        .label("搜索会话、项目或命令")
        .w(420.0)
        .max_w(440.0)
        .shrink()
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .fill(t.search_bg)
        .border(0.5, search_border)
        .cursor(rune::Cursor::Pointer)
        .press(t.selected)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| s.open_command_palette(tx))
        .child(icon(&icons::SEARCH, 13.5).color(search_fg))
        .child(
            text("搜索会话、项目或命令")
                .font(t.ty_caption)
                .color(search_fg)
                .grow(1.0),
        )
        .child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(kbd_bg)
                .border(0.5, kbd_border)
                .child(text(shortcut_hint).font(t.ty_small).color(search_fg)),
        );

    let center_slot = row()
        .key("topbar-center-slot")
        .w_full()
        .h_full()
        .center()
        .child(search_pill);

    let mut bar = WindowTitlebar::from_insets(insets)
        .key("pigcode-titlebar")
        .height(TOPBAR_H)
        .leading_padding(if cfg!(target_os = "macos") { 10.0 } else { 8.0 })
        .trailing_padding(8.0)
        .gap(4.0)
        .fill(Color::TRANSPARENT);

    // Windows (and non-macOS) gets the hamburger cascading application menu in the leading slot.
    if !cfg!(target_os = "macos") {
        let menu_trigger = build_windows_app_menu(state, t, layer);
        bar = bar.leading(menu_trigger);
    }

    bar.leading(sidebar_btn).tabs(center_slot).build(&t.kit)
}

/// Windows / Linux cascading application menu (`Menu` + `MenuItem::submenu`).
pub fn build_windows_app_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let mut hamburger = el()
        .key("win-app-menu-btn")
        .role("button")
        .label("Pigcode 应用菜单")
        .help("应用菜单")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .fill(if state.app_menu.open {
            t.elevated_bg
        } else {
            Color::TRANSPARENT
        })
        .border(
            0.5,
            if state.app_menu.open {
                t.control_border
            } else {
                t.hairline
            },
        )
        .on_press(|s: &mut DesktopState| {
            s.app_menu.open = !s.app_menu.open;
            if !s.app_menu.open {
                s.app_menu.submenu = None;
            }
        })
        .child(icon(&icons::HAMBURGER, 15.0).color(t.text_primary));
    if !state.app_menu.open {
        hamburger = hamburger.hover(t.hover).press(t.selected);
    }

    let send_edit_cmd = |tx: &mut Tx, ch: char, shift: bool| {
        tx.send_key(KeyEvent {
            key: Key::Command(ch),
            mods: Mods {
                cmd: true,
                ctrl: cfg!(not(target_os = "macos")),
                shift,
                ..Mods::default()
            },
        });
    };

    let file_sub = vec![
        MenuEntry::item(MenuItem::new("新建会话").shortcut("Ctrl+N").on_select_tx(
            |s: &mut DesktopState, tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.open_new_thread(tx);
            },
        )),
        MenuEntry::item(
            MenuItem::new("添加项目…").on_select(|s: &mut DesktopState| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.pick_and_add_project();
            }),
        ),
        MenuEntry::Separator,
        MenuEntry::item(MenuItem::new("设置").shortcut("Ctrl+,").on_select(
            |s: &mut DesktopState| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.open_settings(SettingsSection::General);
            },
        )),
        MenuEntry::Separator,
        MenuEntry::item(MenuItem::new("退出").shortcut("Alt+F4").on_select_tx(
            |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                tx.quit();
            },
        )),
    ];

    let view_sub = vec![
        MenuEntry::item(MenuItem::new("命令面板").shortcut("Ctrl+K").on_select_tx(
            |s: &mut DesktopState, tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.open_command_palette(tx);
            },
        )),
        MenuEntry::item(
            MenuItem::new("切换侧栏")
                .shortcut("Ctrl+Shift+B")
                .on_select(|s: &mut DesktopState| {
                    s.app_menu.open = false;
                    s.app_menu.submenu = None;
                    s.toggle_sidebar();
                }),
        ),
        MenuEntry::item(
            MenuItem::new("切换右侧工作台")
                .shortcut("Ctrl+Shift+R")
                .on_select(|s: &mut DesktopState| {
                    s.app_menu.open = false;
                    s.app_menu.submenu = None;
                    s.toggle_workbench();
                }),
        ),
        MenuEntry::item(MenuItem::new("切换底部终端").shortcut("Ctrl+J").on_select(
            |s: &mut DesktopState| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.toggle_terminal_drawer();
            },
        )),
    ];

    let edit_sub = vec![
        MenuEntry::item(MenuItem::new("撤销").shortcut("Ctrl+Z").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'z', false);
            },
        )),
        MenuEntry::item(MenuItem::new("重做").shortcut("Ctrl+Y").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'z', true);
            },
        )),
        MenuEntry::Separator,
        MenuEntry::item(MenuItem::new("剪切").shortcut("Ctrl+X").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'x', false);
            },
        )),
        MenuEntry::item(MenuItem::new("复制").shortcut("Ctrl+C").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'c', false);
            },
        )),
        MenuEntry::item(MenuItem::new("粘贴").shortcut("Ctrl+V").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'v', false);
            },
        )),
        MenuEntry::item(MenuItem::new("全选").shortcut("Ctrl+A").on_select_tx(
            move |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                send_edit_cmd(tx, 'a', false);
            },
        )),
    ];

    let window_sub = vec![
        MenuEntry::item(MenuItem::new("最小化").on_select_tx(
            |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                tx.minimize();
            },
        )),
        MenuEntry::item(MenuItem::new("切换最大化").on_select_tx(
            |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                tx.toggle_maximized();
            },
        )),
        MenuEntry::item(MenuItem::new("切换全屏").on_select_tx(
            |s: &mut DesktopState, tx: &mut Tx| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                tx.toggle_full_screen();
            },
        )),
        MenuEntry::Separator,
        MenuEntry::item(
            MenuItem::new("重置侧栏宽度").on_select(|s: &mut DesktopState| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.rail_width = RAIL_COLLAPSED_W;
            }),
        ),
    ];

    let help_sub = vec![
        MenuEntry::item(
            MenuItem::new("命令面板与快捷键")
                .shortcut("Ctrl+K")
                .on_select_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.app_menu.open = false;
                    s.app_menu.submenu = None;
                    s.open_command_palette(tx);
                }),
        ),
        MenuEntry::Separator,
        MenuEntry::item(
            MenuItem::new("关于 Pigcode").on_select(|s: &mut DesktopState| {
                s.app_menu.open = false;
                s.app_menu.submenu = None;
                s.show_toast("Pigcode Desktop · Rust + Rune");
            }),
        ),
    ];

    Menu::new("win-app-menu")
        .trigger(hamburger)
        .placement(Placement::BottomStart)
        .gutter(6.0)
        .min_width(196.0)
        .open(state.app_menu.open)
        .group_label("Pigcode")
        .item(
            MenuItem::new("文件")
                .submenu(file_sub, state.app_menu.submenu == Some(AppSubmenu::File))
                .submenu_min_width(210.0)
                .on_submenu(|s: &mut DesktopState, open| {
                    s.app_menu.submenu = if open { Some(AppSubmenu::File) } else { None };
                }),
        )
        .item(
            MenuItem::new("编辑")
                .submenu(edit_sub, state.app_menu.submenu == Some(AppSubmenu::Edit))
                .submenu_min_width(180.0)
                .on_submenu(|s: &mut DesktopState, open| {
                    s.app_menu.submenu = if open { Some(AppSubmenu::Edit) } else { None };
                }),
        )
        .item(
            MenuItem::new("视图")
                .submenu(view_sub, state.app_menu.submenu == Some(AppSubmenu::View))
                .submenu_min_width(210.0)
                .on_submenu(|s: &mut DesktopState, open| {
                    s.app_menu.submenu = if open { Some(AppSubmenu::View) } else { None };
                }),
        )
        .item(
            MenuItem::new("窗口")
                .submenu(
                    window_sub,
                    state.app_menu.submenu == Some(AppSubmenu::Window),
                )
                .submenu_min_width(180.0)
                .on_submenu(|s: &mut DesktopState, open| {
                    s.app_menu.submenu = if open { Some(AppSubmenu::Window) } else { None };
                }),
        )
        .item(
            MenuItem::new("帮助")
                .submenu(help_sub, state.app_menu.submenu == Some(AppSubmenu::Help))
                .submenu_min_width(180.0)
                .on_submenu(|s: &mut DesktopState, open| {
                    s.app_menu.submenu = if open { Some(AppSubmenu::Help) } else { None };
                }),
        )
        .on_close(|s: &mut DesktopState| {
            s.app_menu.open = false;
            s.app_menu.submenu = None;
        })
        .build(&t.kit, layer)
}

/// Drag-resizable left primary icon rail: **首页** (top) + **使用量圆环** & **设置** (pinned bottom).
pub fn build_icon_rail(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let expanded = state.rail_is_expanded();

    let home_btn = rail_nav_item(
        state,
        t,
        layer,
        PrimaryNav::Home,
        "首页",
        &icons::HOME,
        0,
        expanded,
        |s: &mut DesktopState| {
            s.nav = PrimaryNav::Home;
            s.sync_cua_pip_overlays();
            s.rail_hovered = None;
            s.usage.ring_menu_open = false;
        },
    );

    let bots_badge = state.bots_badge_count();
    let bots_btn = rail_nav_item(
        state,
        t,
        layer,
        PrimaryNav::Bots,
        "助手",
        &icons::BOT,
        bots_badge,
        expanded,
        |s: &mut DesktopState| {
            s.open_bots_page();
        },
    );

    let usage_btn = rail_usage_item(state, t, layer, expanded);

    let settings_btn = rail_nav_item(
        state,
        t,
        layer,
        PrimaryNav::Settings,
        "设置",
        &icons::SETTINGS,
        0,
        expanded,
        |s: &mut DesktopState| {
            s.open_settings(s.settings.section);
        },
    );

    // Drag handle along the right edge of the rail to expand/collapse between 48px and 176px.
    let drag_handle = el()
        .key("icon-rail-resize-grip")
        .w(5.0)
        .h_full()
        .hit()
        .fill(Color::TRANSPARENT)
        .cursor(Cursor::ResizeEw)
        .on_drag(
            |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
                Phase::Down => {
                    s.rail_drag_origin_w = Some(s.rail_width);
                    s.rail_hovered = None;
                }
                Phase::Move => {
                    let origin = s.rail_drag_origin_w.unwrap_or(s.rail_width);
                    s.rail_width = (origin + d.dx).clamp(RAIL_COLLAPSED_W, RAIL_EXPANDED_W + 16.0);
                    tx.instant();
                }
                Phase::Up => {
                    s.snap_rail_after_drag();
                }
            },
        )
        .on_double_press(|s: &mut DesktopState| {
            s.rail_width = if s.rail_is_expanded() {
                RAIL_COLLAPSED_W
            } else {
                RAIL_EXPANDED_W
            };
        });

    let kb_btn = state.kb_feature_enabled().then(|| {
        rail_nav_item(
            state,
            t,
            layer,
            PrimaryNav::KnowledgeBase,
            "知识库",
            &crate::ui::kb::ICON_BOOK_OPEN,
            0,
            expanded,
            |s: &mut DesktopState| {
                s.rail_hovered = None;
                s.usage.ring_menu_open = false;
                s.open_kb_workspace();
            },
        )
    });

    let rail_col = col()
        .key("icon-rail-inner")
        .grow(1.0)
        .h_full()
        .py(8.0)
        .px(8.0)
        .gap(4.0)
        .child(home_btn)
        .child(bots_btn)
        .children(kb_btn)
        .child(el().grow(1.0))
        .child(usage_btn)
        .child(settings_btn);

    row()
        .key("primary-icon-rail")
        .w(state.rail_width)
        .h_full()
        .child(rail_col)
        .child(drag_handle)
}

#[allow(clippy::too_many_arguments)]
fn rail_nav_item(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    item: PrimaryNav,
    title: &'static str,
    glyph: &'static Icon,
    badge: u32,
    expanded: bool,
    on_press: fn(&mut DesktopState),
) -> El {
    let active = state.nav == item;
    let key = match item {
        PrimaryNav::Home => "rail-nav-home",
        PrimaryNav::Bots => "rail-nav-bots",
        PrimaryNav::Usage => "rail-nav-usage",
        PrimaryNav::Settings => "rail-nav-settings",
        PrimaryNav::KnowledgeBase => "rail-nav-kb",
    };

    let mut btn = row()
        .key(key)
        .role("tab")
        .checked(active)
        .label(title)
        .cursor(t.interactive_cursor())
        .h(32.0)
        .radius(8.0)
        .center_y()
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.rail_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(move |s: &mut DesktopState, tx| {
            tx.instant();
            on_press(s);
        })
        .on_hover_change(move |s: &mut DesktopState, inside, _tx: &mut Tx| {
            if inside {
                s.rail_hovered = Some(item);
            } else if s.rail_hovered == Some(item) {
                s.rail_hovered = None;
            }
        });
    if !active {
        btn = btn
            .hover(t.rail_hover)
            .press(if t.dark { t.rail_active } else { t.selected });
    }

    let inactive_ink = if t.dark {
        t.text_muted
    } else {
        t.text_secondary
    };
    let glyph_el = icon(glyph, 16.0).color(if active { t.text_primary } else { inactive_ink });

    let badge_label = if badge > 99 {
        "99+".to_owned()
    } else {
        badge.to_string()
    };

    if expanded {
        btn = btn.w_full().px(8.0).gap(10.0).child(glyph_el).child(
            text(title)
                .font(t.ty_ui)
                .color(if active { t.text_primary } else { inactive_ink })
                .grow(1.0),
        );
        if badge > 0 {
            let badge_bg = crate::ui::theme::hex_rgb(0xD9, 0x77, 0x06);
            btn = btn.child(
                el().key(format!("{key}-badge"))
                    .min_w(16.0)
                    .h(16.0)
                    .px(5.0)
                    .radius(8.0)
                    .center()
                    .fill(badge_bg)
                    .child(text(badge_label).font(t.ty_small).color(Color::WHITE)),
            );
        }
        btn
    } else {
        let trigger = if badge > 0 {
            let badge_bg = crate::ui::theme::hex_rgb(0xD9, 0x77, 0x06);
            el().size(32.0, 32.0)
                .child(btn.w(32.0).justify_center().child(glyph_el))
                .child(
                    el().key(format!("{key}-badge"))
                        .pin(None, Some(-3.0), Some(-3.0), None)
                        .min_w(15.0)
                        .h(15.0)
                        .px(4.0)
                        .radius(7.5)
                        .center()
                        .fill(badge_bg)
                        .a11y_hidden()
                        .child(text(badge_label).font(t.ty_small).color(Color::WHITE)),
                )
        } else {
            btn.w(32.0).justify_center().child(glyph_el)
        };
        let tip_open = state.rail_hovered == Some(item);
        Tooltip::new(format!("{key}-tip"))
            .trigger(trigger)
            .appearance(TooltipAppearance::Compact)
            .placement(Placement::Right)
            .label(title)
            .open(tip_open)
            .build(&t.kit, layer)
    }
}

/// Vector remaining-quota ring with subtle centered soft diamond (`rune::canvas`).
/// Full circle = 100% remaining, clockwise from 12 o'clock, shrinking as quota is spent.
pub fn build_usage_ring_icon(
    remaining_pct: Option<f32>,
    ring_color: Color,
    track_color: Color,
    center_color: Color,
    size: f32,
) -> El {
    let cx = size * 0.5;
    let cy = size * 0.5;
    let stroke_w = (size * 0.105).clamp(1.6, 2.1);
    let r = (size * 0.5 - stroke_w * 0.85).max(3.0);
    let segments: usize = 48;

    let full_ring: Vec<[f32; 2]> = (0..segments)
        .map(|i| {
            let a =
                -std::f32::consts::FRAC_PI_2 + (i as f32 / segments as f32) * std::f32::consts::TAU;
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect();

    let mut shape = Shape::new().stroke_with(
        full_ring.clone(),
        true,
        stroke_w,
        LineCap::Round,
        track_color,
    );

    if let Some(rem) = remaining_pct {
        let clamped = rem.clamp(0.0, 100.0);
        if clamped >= 99.5 {
            shape = shape.stroke_with(full_ring, true, stroke_w, LineCap::Round, ring_color);
        } else if clamped > 0.5 {
            let frac = clamped / 100.0;
            let steps = ((frac * segments as f32).ceil() as usize).max(6);
            let sweep = frac * std::f32::consts::TAU;
            let arc_pts: Vec<[f32; 2]> = (0..=steps)
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + (i as f32 / steps as f32) * sweep;
                    [cx + r * a.cos(), cy + r * a.sin()]
                })
                .collect();
            shape = shape.stroke(arc_pts, stroke_w, ring_color);
        }
    }

    // Subtle soft-cornered diamond at center (matching reference icon silhouette).
    let d = size * 0.20;
    let c = d * 0.20;
    let diamond = vec![
        [cx - c, cy - d + c],
        [cx + c, cy - d + c],
        [cx + d - c, cy - c],
        [cx + d - c, cy + c],
        [cx + c, cy + d - c],
        [cx - c, cy + d - c],
        [cx - d + c, cy + c],
        [cx - d + c, cy - c],
    ];
    shape = shape.fill(diamond, center_color);

    canvas(shape).size(size, size).a11y_hidden()
}

fn rail_usage_item(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    expanded: bool,
) -> El {
    let active = state.nav == PrimaryNav::Usage;
    let ring = state.resolve_usage_ring_state();
    let now_ms = crate::state::now_unix_ms();

    let ring_color = match ring.remaining_pct {
        Some(rem) if rem <= 10.0 => t.danger,
        Some(rem) if rem <= 25.0 => t.warning,
        Some(_) if active => t.text_primary,
        Some(_) => {
            if t.dark {
                t.text_muted
            } else {
                t.text_secondary
            }
        }
        None => t.text_muted.alpha(0.55),
    };
    let track_color = if t.dark {
        hex_rgba(0xFF, 0xFF, 0xFF, 0.14)
    } else {
        t.text_muted.alpha(0.22)
    };
    let center_color = if ring.remaining_pct.is_some_and(|rem| rem <= 10.0) {
        t.danger.alpha(0.72)
    } else if !ring.is_auto
        && let Some(hex) = ring.accent_color.as_deref()
        && let Some((r, g, b)) = parse_hex_rgb(hex)
    {
        hex_rgb(r, g, b).alpha(0.78)
    } else if t.dark {
        hex_rgba(0xFF, 0xFF, 0xFF, 0.44)
    } else {
        t.text_muted.alpha(0.42)
    };

    let ring_icon = build_usage_ring_icon(
        ring.remaining_pct,
        ring_color,
        track_color,
        center_color,
        19.0,
    );

    let mut btn = row()
        .key("rail-nav-usage")
        .role("tab")
        .checked(active)
        .label("用量")
        .cursor(t.interactive_cursor())
        .h(32.0)
        .radius(8.0)
        .center_y()
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.rail_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(|s: &mut DesktopState, tx| {
            tx.instant();
            s.open_usage_page();
        })
        .on_secondary_press(|s: &mut DesktopState, _point, _tx: &mut Tx| {
            s.rail_hovered = None;
            s.usage.ring_menu_open = !s.usage.ring_menu_open;
        })
        .on_hover_change(|s: &mut DesktopState, inside, _tx: &mut Tx| {
            if inside {
                s.rail_hovered = Some(PrimaryNav::Usage);
            } else if s.rail_hovered == Some(PrimaryNav::Usage) {
                s.rail_hovered = None;
            }
        });
    if !active {
        btn = btn
            .hover(t.rail_hover)
            .press(if t.dark { t.rail_active } else { t.selected });
    }

    let trigger_el = if expanded {
        let title_str = if ring.is_auto {
            "用量".to_owned()
        } else {
            ring.instance_name.clone()
        };
        let mut r = btn.w_full().px(8.0).gap(10.0).child(ring_icon).child(
            text(title_str)
                .font(t.ty_ui)
                .color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
        if let Some(rem) = ring.remaining_pct {
            let pct_color = if rem <= 10.0 {
                t.danger
            } else if rem <= 25.0 {
                t.warning
            } else {
                t.text_muted
            };
            r = r.child(
                text(format!("{:.0}%", rem.round()))
                    .font(t.ty_small)
                    .color(pct_color),
            );
        }
        r
    } else {
        btn.w(32.0).justify_center().child(ring_icon)
    };

    if state.usage.ring_menu_open {
        mount_usage_ring_account_menu(state, t, layer);
    } else if state.rail_hovered == Some(PrimaryNav::Usage) {
        mount_usage_ring_hover_card(state, t, &ring, now_ms, layer);
    }

    trigger_el
}

const MAX_USAGE_HOVER_WINDOWS: usize = 3;

fn mount_usage_ring_hover_card(
    state: &DesktopState,
    t: &PigcodeTheme,
    ring: &UsageRingDisplay,
    now_ms: i64,
    layer: &mut Vec<El>,
) {
    let target_inst = ring.instance_id.as_deref().and_then(|id| {
        state
            .usage_host_agents()
            .into_iter()
            .find(|inst| inst.id == id)
    });

    let header_icon = if let Some(inst) = target_inst.as_ref() {
        icons::agent_brand_icon(&inst.agent_id, Some(&inst.id), &inst.display_name, 14.0, t)
    } else {
        let track_color = t.text_muted.alpha(if t.dark { 0.26 } else { 0.22 });
        build_usage_ring_icon(
            ring.remaining_pct,
            t.text_secondary,
            track_color,
            t.text_muted.alpha(0.45),
            14.0,
        )
    };

    let plan_label = target_inst
        .as_ref()
        .and_then(|inst| inst.usage_limits.as_ref())
        .and_then(|limits| limits.plan.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mode_badge = if ring.is_auto { "自动" } else { "已固定" };

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(header_icon)
        .child(
            text(ring.instance_name.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    if let Some(plan) = plan_label {
        header = header.child(
            el().px(5.0)
                .py(1.5)
                .radius(4.0)
                .fill(t.field_bg)
                .child(text(plan).font(t.ty_small).color(t.text_muted)),
        );
    }
    header = header.child(
        el().px(5.0)
            .py(1.5)
            .radius(4.0)
            .fill(t.field_bg)
            .child(text(mode_badge).font(t.ty_small).color(t.text_muted)),
    );

    let mut windows_col = col().w_full().min_w(0.0).gap(9.0);
    let mut rendered_count = 0usize;

    if let Some(limits) = target_inst
        .as_ref()
        .and_then(|inst| inst.usage_limits.as_ref())
        && !limits.windows.is_empty()
    {
        let mut active_windows: Vec<&pigcode_protocol::AgentUsageWindow> = limits
            .windows
            .iter()
            .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
            .collect();
        if active_windows.is_empty() {
            active_windows = limits.windows.iter().collect();
        }
        active_windows.sort_by(|a, b| b.used_percent.total_cmp(&a.used_percent));
        let total_windows = active_windows.len();

        let track_color = t.text_muted.alpha(if t.dark { 0.22 } else { 0.16 });
        let tick_color = t.text_primary.alpha(if t.dark { 0.62 } else { 0.48 });

        for win in active_windows.into_iter().take(MAX_USAGE_HOVER_WINDOWS) {
            rendered_count += 1;
            let used = win.used_percent.clamp(0.0, 100.0);
            let remaining = (100.0 - used).clamp(0.0, 100.0);
            let bar_color = crate::ui::usage::remaining_quota_color(remaining, t);
            let pct_color = if remaining <= 10.0 {
                t.danger
            } else if remaining <= 25.0 {
                t.warning
            } else {
                t.text_primary
            };
            let pct_label = if remaining <= 0.5 {
                "已用尽".to_owned()
            } else {
                format!("剩余 {}", format_remaining_percent(used))
            };
            let pacing = crate::ui::usage::compute_pacing_fraction(win, now_ms);
            let bar = crate::ui::usage::build_remaining_quota_bar(
                remaining as f32,
                pacing,
                bar_color,
                track_color,
                tick_color,
                4.0,
            );
            let countdown = win
                .resets_at_ms
                .and_then(|ms| format_reset_countdown(ms, now_ms));

            let mut win_block = col()
                .key(format!("rail-usage-hover-win-{}", win.id))
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .center_y()
                        .gap(8.0)
                        .child(
                            text(win.label.clone())
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .child(text(pct_label).font(t.ty_cv_mono_sm).color(pct_color)),
                )
                .child(bar);
            if let Some(cd) = countdown {
                win_block = win_block.child(text(cd).font(t.ty_small).color(t.text_muted));
            }
            windows_col = windows_col.child(win_block);
        }
        if total_windows > MAX_USAGE_HOVER_WINDOWS {
            windows_col = windows_col.child(
                text(format!(
                    "还有 {} 个配额窗口",
                    total_windows - MAX_USAGE_HOVER_WINDOWS
                ))
                .font(t.ty_small)
                .color(t.text_muted),
            );
        }
    }

    if rendered_count == 0 {
        windows_col = windows_col.child(
            text("暂无远程配额窗口，点击查看本地用量详情")
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    let body = col()
        .key("rail-usage-hover-card")
        .w(256.0)
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(windows_col)
        .child(hairline(t.hairline).w_full())
        .child(
            text("点击查看用量 · 右键切换账号")
                .font(t.ty_small)
                .color(t.text_muted),
        );

    let surface = popover::raised(&t.kit, body, 10.0);
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "rail-nav-usage",
        Placement::RightEnd,
        8.0,
    ));
}

fn mount_usage_ring_account_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let cursor = t.interactive_cursor();
    let agents = state.usage_host_agents();
    let pinned_id = state.usage_ring_instance_id.as_deref();
    let now_ms = crate::state::now_unix_ms();

    let menu_item_row = |key: String,
                         selected: bool,
                         title: String,
                         trailing_text: Option<String>,
                         dot: Option<Color>,
                         on_select: Box<dyn Fn(&mut DesktopState)>| {
        let mut r = row()
            .key(key)
            .role("menuitem")
            .cursor(cursor)
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| on_select(s));
        if !selected {
            r = r.hover(t.hover).press(t.selected);
        }
        if let Some(c) = dot {
            r = r.child(el().size(7.0, 7.0).radius(3.5).fill(c));
        }
        r = r.child(
            text(title)
                .font(t.ty_caption)
                .color(if selected {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
        if let Some(tr) = trailing_text {
            r = r.child(text(tr).font(t.ty_small).color(t.text_muted));
        }
        if selected {
            r = r.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
        }
        r
    };

    let mut body = col()
        .key("rail-usage-ring-menu")
        .w(232.0)
        .padding(6.0)
        .gap(2.0)
        .child(
            el().px(8.0)
                .py(4.0)
                .child(text("圆环显示账号").font(t.ty_small).color(t.text_muted)),
        )
        .child(menu_item_row(
            "rail-ring-opt-auto".into(),
            pinned_id.is_none(),
            "自动（当前会话 / 最低余量）".into(),
            None,
            None,
            Box::new(|s: &mut DesktopState| s.set_usage_ring_instance(None)),
        ));

    if !agents.is_empty() {
        body = body.child(el().py(3.0).child(hairline(t.hairline).w_full()));
    }

    for inst in agents {
        let is_sel = pinned_id == Some(inst.id.as_str());
        let rem_label = inst
            .usage_limits
            .as_ref()
            .and_then(|l| {
                l.windows
                    .iter()
                    .filter(|w| w.resets_at_ms.is_none_or(|ms| ms > now_ms))
                    .max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
                    .or_else(|| l.windows.first())
            })
            .map(|w| {
                let rem = (100.0 - w.used_percent.clamp(0.0, 100.0)).clamp(0.0, 100.0);
                format!("剩 {:.0}%", rem.round())
            });
        let dot = inst
            .accent_color
            .as_deref()
            .and_then(parse_hex_rgb)
            .map(|(r, g, b)| hex_rgb(r, g, b));
        let iid = inst.id.clone();
        body = body.child(menu_item_row(
            format!("rail-ring-opt-{}", inst.id),
            is_sel,
            inst.display_name,
            rem_label,
            dot,
            Box::new(move |s: &mut DesktopState| s.set_usage_ring_instance(Some(iid.clone()))),
        ));
    }

    body = body
        .child(el().py(3.0).child(hairline(t.hairline).w_full()))
        .child(menu_item_row(
            "rail-ring-open-usage-page".into(),
            false,
            "打开用量详情页".into(),
            None,
            None,
            Box::new(|s: &mut DesktopState| s.open_usage_page()),
        ));

    layer.push(
        scrim::<DesktopState>("rail-usage-ring-scrim", |s| {
            s.usage.ring_menu_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "rail-nav-usage",
        Placement::RightEnd,
        6.0,
    ));
}
