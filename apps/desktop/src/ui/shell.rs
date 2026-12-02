//! Window outer shell:
//! - 40px frosted top strip (`WindowTitlebar::from_insets`, centered 420x28 `⌘K` search capsule,
//!   macOS traffic-light clearance / Windows hamburger cascading `MenuItem::submenu`).
//! - Drag-resizable left icon rail (`48px` collapsed icon-only with hover Tooltip <-> `176px` expanded).
//! - Primary rail currently carries ONLY **首页** (top) and **设置** (pinned to bottom).

use rune::{
    Color, Cursor, Cx, Drag, El, Icon, Key, KeyEvent, Mods, Phase, Tx, col, el, icon, row, text,
};
use rune_kit::{Menu, MenuEntry, MenuItem, Placement, Tooltip, TooltipAppearance, WindowTitlebar};

use crate::state::{
    AppSubmenu, DesktopState, PrimaryNav, RAIL_COLLAPSED_W, RAIL_EXPANDED_W, SettingsSection,
};
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;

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
            icon(&icons::SIDEBAR_LEFT, 15.0).color(if state.sidebar_open {
                t.text_primary
            } else {
                t.text_secondary
            }),
        );

    // Centered 420x28 search pill triggering the ⌘K command palette.
    let shortcut_hint = if cfg!(target_os = "macos") {
        "⌘K"
    } else {
        "Ctrl K"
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
        .border(0.5, t.hairline)
        .hover(t.search_hover)
        .press(t.selected)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| s.open_command_palette(tx))
        .child(icon(&icons::SEARCH, 13.5).color(t.text_muted))
        .child(
            text("搜索会话、项目或命令")
                .font(t.ty_caption)
                .color(t.text_muted)
                .grow(1.0),
        )
        .child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.hover)
                .border(0.5, t.hairline)
                .child(text(shortcut_hint).font(t.ty_small).color(t.text_muted)),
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

/// Drag-resizable left primary icon rail: ONLY **首页** (top) + **设置** (pinned bottom).
pub fn build_icon_rail(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let expanded = state.rail_is_expanded();

    let home_btn = rail_nav_item(
        state,
        t,
        layer,
        PrimaryNav::Home,
        "首页",
        &icons::HOME,
        expanded,
        |s: &mut DesktopState| {
            s.nav = PrimaryNav::Home;
            s.rail_hovered = None;
        },
    );

    let settings_btn = rail_nav_item(
        state,
        t,
        layer,
        PrimaryNav::Settings,
        "设置",
        &icons::SETTINGS,
        expanded,
        |s: &mut DesktopState| {
            s.nav = PrimaryNav::Settings;
            s.rail_hovered = None;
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

    let rail_col = col()
        .key("icon-rail-inner")
        .grow(1.0)
        .h_full()
        .py(8.0)
        .px(8.0)
        .gap(4.0)
        .child(home_btn)
        .child(el().grow(1.0))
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
    expanded: bool,
    on_press: fn(&mut DesktopState),
) -> El {
    let active = state.nav == item;
    let key = match item {
        PrimaryNav::Home => "rail-nav-home",
        PrimaryNav::Settings => "rail-nav-settings",
    };

    let mut btn = row()
        .key(key)
        .role("tab")
        .label(title)
        .h(32.0)
        .radius(8.0)
        .center_y()
        .fill(if active {
            t.rail_active
        } else {
            Color::TRANSPARENT
        })
        .on_press(on_press)
        .on_hover_change(move |s: &mut DesktopState, inside, _tx: &mut Tx| {
            if inside {
                s.rail_hovered = Some(item);
            } else if s.rail_hovered == Some(item) {
                s.rail_hovered = None;
            }
        });
    if !active {
        btn = btn.hover(t.hover).press(t.selected);
    }

    let glyph_el = icon(glyph, 16.0).color(if active {
        t.text_primary
    } else {
        t.text_secondary
    });

    if expanded {
        btn = btn.w_full().px(8.0).gap(10.0).child(glyph_el).child(
            text(title)
                .font(if active { t.ty_ui_medium } else { t.ty_ui })
                .color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }),
        );
        btn
    } else {
        btn = btn.w(32.0).justify_center().child(glyph_el);
        let tip_open = state.rail_hovered == Some(item);
        Tooltip::new(format!("{key}-tip"))
            .trigger(btn)
            .appearance(TooltipAppearance::Compact)
            .placement(Placement::Right)
            .label(title)
            .open(tip_open)
            .build(&t.kit, layer)
    }
}
