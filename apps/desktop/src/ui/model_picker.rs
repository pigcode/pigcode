//! Redesigned Composer Agent & Model selector popover matching `pigcode/pigcode-electron`'s
//! two-pane `ModelPicker` refined to RFC 04 design standards:
//! - Left rail: Favorites (`Star`) + official Agent brand SVG tabs (`20px`, zero square backing).
//! - Right pane: inline search input + scrollable model list with provider name, default/context
//!   meta, active checkmark, `⌘1..9` hints, and per-model star favorites.
//! - Footer: compact reasoning effort selector, Plan mode toggle, and upward inline Permission
//!   mode switcher (`PermissionSwitch`).

use pigcode_protocol::{AgentInstanceOption, BotBackupModel, BotSummary, HostId, PermissionMode};
use rune::{Color, El, Icon, Key, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{DesktopState, HomeSchedulePopover, SettingsSection};
use crate::state_sync::{effort_short_label, permission_mode_label};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

pub const FAVORITES_TAB: &str = "__favorites__";
const DEFAULT_FAV_MODEL_KEY: &str = "__default__";

struct PickerRowItem {
    instance_id: String,
    agent_id: String,
    instance_name: String,
    available: bool,
    model_id: Option<String>,
    model_label: String,
    is_default: bool,
    context_window: Option<u32>,
}

/// Builds the composer Agent/Model pill trigger and mounts the two-pane floating picker popover
/// onto `layer` when open (works in both live mode and deterministic showcase/snap mode).
pub fn build_composer_agent_selector(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let selected_agent = state.selected_composer_agent();
    let (chip_agent_id, chip_instance_id, chip_agent_name) = match selected_agent {
        Some(inst) => (
            inst.agent_id.as_str(),
            Some(inst.id.as_str()),
            inst.display_name.as_str(),
        ),
        None => (
            state.selected_instance_id.as_deref().unwrap_or("claude"),
            state.selected_instance_id.as_deref(),
            state.selected_agent_label.as_str(),
        ),
    };

    let enabled_options = state.enabled_composer_agent_options();
    let selected_accent_hex = selected_agent.and_then(|inst| inst.accent_color.as_deref());
    let chip_same_brand = icons::count_same_brand(
        chip_agent_id,
        chip_instance_id,
        chip_agent_name,
        enabled_options.iter().map(|a| {
            (
                a.agent_id.as_str(),
                Some(a.id.as_str()),
                a.display_name.as_str(),
            )
        }),
    );
    let chip_show_badge = icons::should_show_instance_badge(chip_same_brand, selected_accent_hex);

    let (perm_icon, perm_color) = permission_icon_and_color(state.selected_permission_mode, t);
    let open = state.agent_picker_open;

    let mut chip = row()
        .key("composer-agent-chip")
        .role("button")
        .label(format!("切换 Agent 与模型：{}", state.selected_agent_label))
        .h(26.0)
        .px(7.0)
        .gap(5.0)
        .center_y()
        .radius(13.0)
        .cursor(t.interactive_cursor())
        .fill(if open { t.selected } else { Color::TRANSPARENT })
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            let next = !s.agent_picker_open;
            s.agent_picker_open = next;
            s.model_picker_permission_open = false;
            s.project_picker_open = false;
            s.host_picker_open = false;
            s.workdir_picker_open = false;
            s.branch_picker_open = false;
            s.composer_attach_menu_open = false;
            s.composer_context_popover_open = false;
            if next {
                s.model_picker_search.replace_text("");
                let enabled = s.enabled_composer_agent_options();
                let default_tab = s
                    .selected_instance_id
                    .clone()
                    .filter(|id| enabled.iter().any(|a| &a.id == id))
                    .or_else(|| enabled.first().map(|a| a.id.clone()))
                    .unwrap_or_else(|| FAVORITES_TAB.into());
                s.model_picker_tab = default_tab;
                tx.focus_when_shown("model-picker-search-input", false);
            }
        })
        .child(icons::agent_instance_icon(
            chip_agent_id,
            chip_instance_id,
            chip_agent_name,
            selected_accent_hex,
            chip_show_badge,
            15.0,
            if open { t.selected } else { t.content_bg },
            t,
        ));
    chip = chip.child(
        text(state.selected_agent_label.clone())
            .font(t.ty_caption)
            .color(t.text_primary)
            .truncate()
            .max_w(164.0),
    );

    if let Some(eff) = state.effective_selected_effort() {
        let fallback_label = state
            .selected_composer_model()
            .and_then(|m| {
                m.efforts
                    .iter()
                    .find(|opt| opt.value.eq_ignore_ascii_case(&eff))
                    .map(|opt| opt.label.as_str())
            })
            .unwrap_or(eff.as_str());
        chip = chip.child(
            text(effort_short_label(&eff, fallback_label).to_owned())
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }
    if state.selected_plan_mode {
        chip = chip.child(text("Plan").font(t.ty_small).color(t.text_secondary));
    }

    chip = chip
        .child(icon(perm_icon, 12.5).color(perm_color))
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));

    if !open {
        chip = chip.hover(t.hover).press(t.selected);
    }

    if open {
        mount_model_picker_popover(state, t, layer);
    }

    chip
}

fn mount_model_picker_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let options = state.enabled_composer_agent_options();
    let active_tab = resolve_active_tab(state, &options);
    let fav_gold = if t.dark {
        hex_rgb(0xE8, 0xB3, 0x39)
    } else {
        hex_rgb(0xC9, 0x8A, 0x18)
    };

    // --- Left vertical rail: Favorites + official Agent brand icon tabs ---
    let fav_selected = active_tab == FAVORITES_TAB;
    let mut fav_btn = el()
        .key("model-rail-favorites")
        .role("tab")
        .label("收藏的模型")
        .size(32.0, 32.0)
        .radius(8.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if fav_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.model_picker_tab = FAVORITES_TAB.into();
            s.model_picker_permission_open = false;
        })
        .child(
            icon(
                if fav_selected {
                    &icons::STAR_FILLED
                } else {
                    &icons::STAR
                },
                15.0,
            )
            .color(if fav_selected {
                fav_gold
            } else {
                t.text_secondary
            }),
        );
    if !fav_selected {
        fav_btn = fav_btn.hover(t.hover).press(t.selected);
    }

    let mut rail = col()
        .key("model-picker-rail")
        .w(46.0)
        .h_full()
        .py(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.field_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(instant_interactive(fav_btn))
        .child(el().w(22.0).h(1.0).my(2.0).fill(t.hairline).a11y_hidden());

    for inst in &options {
        let selected = active_tab == inst.id;
        let is_current = state.selected_instance_id.as_deref() == Some(inst.id.as_str());
        let tab_id = inst.id.clone();
        let same_brand_count = icons::count_same_brand(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            options.iter().map(|a| {
                (
                    a.agent_id.as_str(),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let cutout_bg = if selected { t.selected } else { t.field_bg };

        let mut brand_el = icons::agent_instance_icon(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            inst.accent_color.as_deref(),
            show_badge,
            19.0,
            cutout_bg,
            t,
        );
        if show_badge {
            brand_el = brand_el.key(format!("model-rail-accent-{}", inst.id));
        }
        if !inst.available {
            brand_el = brand_el.opacity(0.48);
        }

        let mut tab_btn = el()
            .key(format!("model-rail-agent-{}", inst.id))
            .role("tab")
            .label(inst.display_name.clone())
            .help(inst.display_name.clone())
            .size(34.0, 34.0)
            .radius(8.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.model_picker_tab = tab_id.clone();
                s.model_picker_permission_open = false;
            })
            .child(brand_el);

        if is_current {
            tab_btn = tab_btn.child(
                el().size(6.5, 6.5)
                    .radius(3.25)
                    .fill(t.success)
                    .border(1.5, cutout_bg)
                    .pin(Some(2.0), Some(2.0), None, None)
                    .a11y_hidden(),
            );
        }
        if !selected {
            tab_btn = tab_btn.hover(t.hover).press(t.selected);
        }
        rail = rail.child(instant_interactive(tab_btn));
    }

    // --- Right pane: Search header + scrollable Model rows ---
    let query_raw = state.model_picker_search.text.clone();
    let query = query_raw.trim().to_ascii_lowercase();

    let mut search_bar = row()
        .key("model-picker-search-bar")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SEARCH, 13.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.model_picker_search)
                    .plain()
                    .label("搜索模型")
                    .placeholder("搜索模型…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.model_picker_search)
                    .build(&t.kit)
                    .key("model-picker-search-input"),
            ),
        );
    if !query_raw.is_empty() {
        search_bar = search_bar.child(
            el().key("model-picker-search-clear")
                .role("button")
                .label("清空搜索")
                .size(20.0, 20.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.model_picker_search.replace_text("");
                })
                .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        );
    }

    let rows = collect_picker_rows(state, &options, &active_tab, &query);
    let mut list_col = col()
        .key("model-picker-list")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .pt(6.0)
        .pb(12.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(20.0)
        .scroll_margin(12.0);

    if options.is_empty() {
        list_col = list_col.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .px(16.0)
                .child(
                    text("当前主机暂无可用 Agent")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(
                    el().key("model-picker-open-settings")
                        .role("button")
                        .h(26.0)
                        .px(12.0)
                        .radius(13.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| {
                            s.agent_picker_open = false;
                            s.model_picker_permission_open = false;
                            s.open_settings(SettingsSection::Agents);
                        })
                        .child(
                            text("打开 Agent 设置…")
                                .font(t.ty_caption)
                                .color(t.text_primary),
                        ),
                ),
        );
    } else if rows.is_empty() {
        let empty_msg = if active_tab == FAVORITES_TAB && query.is_empty() {
            "暂无收藏模型，点击星标收藏常用模型"
        } else {
            "没有匹配的模型"
        };
        list_col = list_col.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(6.0)
                .px(16.0)
                .children(
                    (active_tab == FAVORITES_TAB && query.is_empty())
                        .then(|| icon(&icons::STAR, 18.0).color(t.text_muted)),
                )
                .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for (idx, item) in rows.into_iter().enumerate() {
            let is_current = state.selected_instance_id.as_deref()
                == Some(item.instance_id.as_str())
                && (item.model_id.is_none()
                    || state.selected_model_id.as_deref() == item.model_id.as_deref());
            let fav_model_key = item.model_id.as_deref().unwrap_or(DEFAULT_FAV_MODEL_KEY);
            let is_fav = state.is_favorite_model(&item.instance_id, fav_model_key)
                || (item.model_id.is_none()
                    && state.is_favorite_model(&item.instance_id, &item.instance_name));

            let iid_choose = item.instance_id.clone();
            let mid_choose = item.model_id.clone();
            let iid_fav = item.instance_id.clone();
            let mid_fav = fav_model_key.to_owned();
            let row_key = format!(
                "model-row-{}-{}",
                item.instance_id,
                item.model_id.as_deref().unwrap_or("default")
            );
            let star_key = format!(
                "model-star-{}-{}",
                item.instance_id,
                item.model_id.as_deref().unwrap_or("default")
            );

            let mut line1 = row().w_full().min_w(0.0).gap(6.0).center_y().child(
                text(item.model_label.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
            if item.is_default {
                line1 = line1.child(text("默认").font(t.ty_small).color(t.text_muted));
            }

            let mut sub_parts = vec![item.instance_name.clone()];
            if let Some(ctx) = item.context_window {
                sub_parts.push(format_context_window(ctx));
            }
            if !item.available {
                sub_parts.push("未安装".into());
            }
            let line2 = text(sub_parts.join(" · "))
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate();

            let star_btn = el()
                .key(star_key)
                .role("button")
                .label(if is_fav {
                    "取消收藏"
                } else {
                    "收藏模型"
                })
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_favorite_model(&iid_fav, &mid_fav);
                })
                .child(
                    icon(
                        if is_fav {
                            &icons::STAR_FILLED
                        } else {
                            &icons::STAR
                        },
                        12.0,
                    )
                    .color(if is_fav { fav_gold } else { t.text_muted }),
                );

            let check_key = format!("{row_key}-check");
            let shortcut_key = format!("{row_key}-shortcut");
            let trailing_key = format!("{row_key}-trailing");
            let mut trailing = row().key(trailing_key).gap(5.0).center_y();
            if is_current {
                trailing = trailing.child(
                    icon(&icons::CHECK, 12.5)
                        .key(check_key)
                        .color(t.text_primary),
                );
            }
            if idx < 9 {
                let sc = if cfg!(target_os = "macos") {
                    format!("⌘{}", idx + 1)
                } else {
                    format!("^{}", idx + 1)
                };
                trailing = trailing.child(
                    text(sc)
                        .key(shortcut_key)
                        .font(t.ty_small)
                        .color(t.text_muted),
                );
            }
            trailing = trailing.child(instant_interactive(star_btn));

            let mut row_el = row()
                .key(row_key)
                .role("option")
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .cursor(t.interactive_cursor())
                .fill(if is_current {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.select_composer_agent_keep_open(&iid_choose, mid_choose.clone());
                });

            if active_tab == FAVORITES_TAB {
                let fav_inst = options.iter().find(|a| a.id == item.instance_id);
                let fav_accent = fav_inst.and_then(|a| a.accent_color.as_deref());
                let fav_same = icons::count_same_brand(
                    &item.agent_id,
                    Some(&item.instance_id),
                    &item.instance_name,
                    options.iter().map(|a| {
                        (
                            a.agent_id.as_str(),
                            Some(a.id.as_str()),
                            a.display_name.as_str(),
                        )
                    }),
                );
                let fav_badge = icons::should_show_instance_badge(fav_same, fav_accent);
                row_el = row_el.child(icons::agent_instance_icon(
                    &item.agent_id,
                    Some(&item.instance_id),
                    &item.instance_name,
                    fav_accent,
                    fav_badge,
                    16.0,
                    if is_current {
                        t.selected
                    } else {
                        t.elevated_bg
                    },
                    t,
                ));
            }

            row_el = row_el
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.0)
                        .child(line1)
                        .child(line2),
                )
                .child(trailing);

            if !is_current {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            if !item.available {
                row_el = row_el.opacity(0.65);
            }
            list_col = list_col.child(instant_interactive(row_el));
        }
    }

    let active_agent_header = if active_tab == FAVORITES_TAB {
        None
    } else {
        options.iter().find(|a| a.id == active_tab).map(|inst| {
            let accent = inst
                .accent_color
                .as_deref()
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| hex_rgb(r, g, b));
            let acct_label = state.resolve_effective_account_label(inst);
            let mut hdr = row()
                .key(format!("model-picker-agent-header-{}", inst.id))
                .w_full()
                .h(28.0)
                .px(12.0)
                .gap(6.0)
                .center_y()
                .fill(t.field_bg.alpha(0.55));
            if let Some(ac) = accent {
                hdr = hdr.child(el().size(6.0, 6.0).radius(3.0).fill(ac).a11y_hidden());
            }
            hdr = hdr.child(
                text(inst.display_name.clone())
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .truncate(),
            );
            if let Some(lbl) = acct_label {
                hdr = hdr
                    .child(text("·").font(t.ty_small).color(t.text_muted))
                    .child(
                        el().key(format!("model-picker-account-badge-{}", inst.id))
                            .px(6.0)
                            .py(1.0)
                            .radius(5.0)
                            .fill(t.content_bg)
                            .border(0.5, t.hairline)
                            .child(text(lbl).font(t.ty_small).color(t.text_primary).truncate()),
                    );
            }
            hdr
        })
    };

    let mut right_pane = col()
        .key("model-picker-pane")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.elevated_bg)
        .clip_rounded(0.0)
        .child(search_bar)
        .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    if let Some(hdr) = active_agent_header {
        right_pane = right_pane
            .child(hdr)
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    }
    let right_pane = right_pane.child(list_col);

    let body = row()
        .key("model-picker-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(rail)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    // --- Bottom footer bar: Effort selector (left) + Plan toggle & Permission switch (right) ---
    let footer = build_picker_footer(state, t);

    let frame = col()
        .key("model-picker-popover")
        .w(492.0)
        .h(344.0)
        .clip_rounded(11.0)
        .on_key_preview(handle_model_picker_key)
        .child(body)
        .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden())
        .child(footer);

    layer.push(
        scrim::<DesktopState>("model-picker-scrim", |s| {
            s.agent_picker_open = false;
            s.model_picker_permission_open = false;
        })
        .fill(Color::TRANSPARENT),
    );
    // Inset inner clipped surface by 1px so opaque rail/pane/footer fills never paint over
    // `popover::raised`'s outer 1px rounded border.
    let surface = popover::raised(&t.kit, el().padding(1.0).child(frame), 12.0).on_press(
        |s: &mut DesktopState| {
            s.model_picker_permission_open = false;
        },
    );
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "composer-agent-chip",
        Placement::TopEnd,
        8.0,
    ));

    if state.model_picker_permission_open {
        mount_permission_submenu(state, t, layer);
    }
}

fn build_picker_footer(state: &DesktopState, t: &PigcodeTheme) -> El {
    // Left: dynamic per-model reasoning effort selector (omitted cleanly when the selected model
    // exposes no `efforts`, matching Orca's per-model thinking depth UX).
    let model_efforts = state
        .selected_composer_model()
        .map_or(&[][..], |m| m.efforts.as_slice());
    let effective_effort = state.effective_selected_effort();

    let effort_control = if model_efforts.is_empty() {
        None
    } else {
        let stop_px = if model_efforts.len() >= 5 { 6.0 } else { 7.0 };
        let mut effort_bar = row()
            .key("model-effort-control")
            .padding(2.0)
            .gap(1.0)
            .center_y()
            .radius(7.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border);

        let default_active = effective_effort.is_none();
        let mut default_seg = el()
            .key("model-effort-default")
            .role("button")
            .label("思考深度：默认")
            .h(20.0)
            .px(stop_px)
            .radius(5.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if default_active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                s.set_composer_effort(None);
            })
            .child(text("默认").font(t.ty_small).color(if default_active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !default_active {
            default_seg = default_seg.hover(t.hover);
        }
        effort_bar = effort_bar.child(instant_interactive(default_seg));

        for opt in model_efforts {
            let active = effective_effort
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(&opt.value));
            let next_val = Some(opt.value.clone());
            let label = effort_short_label(&opt.value, &opt.label).to_owned();
            let seg_key = format!("model-effort-{}", opt.value.to_ascii_lowercase());
            let mut seg = el()
                .key(seg_key)
                .role("button")
                .label(format!("思考深度：{label}"))
                .h(20.0)
                .px(stop_px)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.set_composer_effort(next_val.clone());
                })
                .child(text(label).font(t.ty_small).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                seg = seg.hover(t.hover);
            }
            effort_bar = effort_bar.child(instant_interactive(seg));
        }

        Some(effort_bar)
    };

    // Right: Plan toggle + Permission mode switcher
    let plan_on = state.selected_plan_mode;
    let mut plan_btn = row()
        .key("model-plan-toggle")
        .role("button")
        .label("切换 Plan 规划模式")
        .h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(7.0)
        .cursor(t.interactive_cursor())
        .fill(if plan_on {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.selected_plan_mode = !s.selected_plan_mode;
            s.model_picker_permission_open = false;
        })
        .child(
            icon(
                if plan_on {
                    &icons::LIST_CHECKS
                } else {
                    &icons::BOT
                },
                12.5,
            )
            .color(if plan_on {
                t.text_primary
            } else {
                t.text_muted
            }),
        )
        .child(
            text(if plan_on { "Plan" } else { "执行" })
                .font(t.ty_caption)
                .color(if plan_on {
                    t.text_primary
                } else {
                    t.text_secondary
                }),
        );
    if !plan_on {
        plan_btn = plan_btn.hover(t.hover).press(t.selected);
    }

    let (perm_icon, perm_color) = permission_icon_and_color(state.selected_permission_mode, t);
    let perm_open = state.model_picker_permission_open;
    let perm_label_color = if state.selected_permission_mode == PermissionMode::FullAccess {
        t.warning
    } else if perm_open {
        t.text_primary
    } else {
        t.text_secondary
    };

    let mut perm_btn = row()
        .key("model-permission-btn")
        .role("button")
        .label("切换权限策略")
        .h(26.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(7.0)
        .cursor(t.interactive_cursor())
        .fill(if perm_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.model_picker_permission_open = !s.model_picker_permission_open;
        })
        .child(icon(perm_icon, 12.5).color(perm_color))
        .child(
            text(permission_mode_label(state.selected_permission_mode))
                .font(t.ty_caption)
                .color(perm_label_color),
        )
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(t.text_muted));
    if !perm_open {
        perm_btn = perm_btn.hover(t.hover).press(t.selected);
    }

    row()
        .key("model-picker-footer")
        .w_full()
        .h(42.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .fill(t.field_bg)
        .children(effort_control)
        .child(el().grow(1.0))
        .child(row().gap(4.0).center_y().child(plan_btn).child(perm_btn))
}

fn mount_permission_submenu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let modes: [(PermissionMode, &'static str); 4] = [
        (
            PermissionMode::ApprovalRequired,
            "敏感命令与写入前先请求你的确认",
        ),
        (
            PermissionMode::AutoAcceptEdits,
            "自动应用文件编辑，执行命令前确认",
        ),
        (PermissionMode::Auto, "按 Agent 策略自动判断安全操作"),
        (PermissionMode::FullAccess, "无需确认直接执行命令与修改文件"),
    ];

    let mut menu_col = col()
        .key("model-permission-menu")
        .w(264.0)
        .padding(5.0)
        .gap(2.0)
        .on_key_preview(handle_model_picker_key);

    for (mode, desc) in modes {
        let active = state.selected_permission_mode == mode;
        let (glyph, glyph_color) = permission_icon_and_color(mode, t);
        let label_color = if mode == PermissionMode::FullAccess {
            t.warning
        } else {
            t.text_primary
        };
        let mut item = row()
            .key(format!("model-perm-opt-{mode:?}"))
            .role("menuitemradio")
            .w_full()
            .px(9.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .radius(7.0)
            .cursor(t.interactive_cursor())
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.selected_permission_mode = mode;
                s.model_picker_permission_open = false;
            })
            .child(icon(glyph, 13.5).color(glyph_color))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(1.0)
                    .child(
                        text(permission_mode_label(mode))
                            .font(t.ty_ui)
                            .color(label_color),
                    )
                    .child(text(desc).font(t.ty_small).color(t.text_muted).wrap()),
            )
            .children(active.then(|| icon(&icons::CHECK, 12.5).color(t.text_primary)));
        if !active {
            item = item.hover(t.hover).press(t.selected);
        }
        menu_col = menu_col.child(item);
    }

    let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "model-permission-btn",
        Placement::TopEnd,
        6.0,
    ));
}

fn resolve_active_tab(state: &DesktopState, options: &[AgentInstanceOption]) -> String {
    if state.model_picker_tab == FAVORITES_TAB {
        return FAVORITES_TAB.into();
    }
    if !state.model_picker_tab.is_empty() && options.iter().any(|a| a.id == state.model_picker_tab)
    {
        return state.model_picker_tab.clone();
    }
    state
        .selected_instance_id
        .clone()
        .filter(|id| options.iter().any(|a| &a.id == id))
        .or_else(|| options.first().map(|a| a.id.clone()))
        .unwrap_or_else(|| FAVORITES_TAB.into())
}

fn visible_models(inst: &AgentInstanceOption) -> Vec<&pigcode_protocol::AgentModelOption> {
    inst.models
        .iter()
        .filter(|m| {
            !m.id.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == &m.id)
        })
        .collect()
}

fn collect_picker_rows(
    state: &DesktopState,
    options: &[AgentInstanceOption],
    active_tab: &str,
    query: &str,
) -> Vec<PickerRowItem> {
    let mut out = Vec::new();
    let matches_query = |label: &str, id: &str, agent_name: &str, acct: Option<&str>| {
        query.is_empty()
            || label.to_ascii_lowercase().contains(query)
            || id.to_ascii_lowercase().contains(query)
            || agent_name.to_ascii_lowercase().contains(query)
            || acct.is_some_and(|a| a.to_ascii_lowercase().contains(query))
    };

    if active_tab == FAVORITES_TAB {
        for inst in options {
            let acct_label = state.resolve_effective_account_label(inst);
            let models = visible_models(inst);
            if models.is_empty() {
                if (state.is_favorite_model(&inst.id, DEFAULT_FAV_MODEL_KEY)
                    || state.is_favorite_model(&inst.id, &inst.display_name))
                    && matches_query(
                        &inst.display_name,
                        &inst.id,
                        &inst.display_name,
                        acct_label.as_deref(),
                    )
                {
                    out.push(PickerRowItem {
                        instance_id: inst.id.clone(),
                        agent_id: inst.agent_id.clone(),
                        instance_name: inst.display_name.clone(),
                        available: inst.available,
                        model_id: None,
                        model_label: "跟随 CLI 默认".into(),
                        is_default: true,
                        context_window: None,
                    });
                }
            } else {
                for model in models {
                    if state.is_favorite_model(&inst.id, &model.id)
                        && matches_query(
                            &model.display_name,
                            &model.id,
                            &inst.display_name,
                            acct_label.as_deref(),
                        )
                    {
                        out.push(PickerRowItem {
                            instance_id: inst.id.clone(),
                            agent_id: inst.agent_id.clone(),
                            instance_name: inst.display_name.clone(),
                            available: inst.available,
                            model_id: Some(model.id.clone()),
                            model_label: model.display_name.clone(),
                            is_default: inst.default_model_id.as_deref() == Some(model.id.as_str()),
                            context_window: model.context_window,
                        });
                    }
                }
            }
        }
        return out;
    }

    if let Some(inst) = options.iter().find(|a| a.id == active_tab) {
        let acct_label = state.resolve_effective_account_label(inst);
        let models = visible_models(inst);
        if models.is_empty() {
            if matches_query(
                "跟随 CLI 默认",
                &inst.id,
                &inst.display_name,
                acct_label.as_deref(),
            ) {
                out.push(PickerRowItem {
                    instance_id: inst.id.clone(),
                    agent_id: inst.agent_id.clone(),
                    instance_name: inst.display_name.clone(),
                    available: inst.available,
                    model_id: None,
                    model_label: "跟随 CLI 默认".into(),
                    is_default: true,
                    context_window: None,
                });
            }
        } else {
            for model in models {
                if matches_query(
                    &model.display_name,
                    &model.id,
                    &inst.display_name,
                    acct_label.as_deref(),
                ) {
                    out.push(PickerRowItem {
                        instance_id: inst.id.clone(),
                        agent_id: inst.agent_id.clone(),
                        instance_name: inst.display_name.clone(),
                        available: inst.available,
                        model_id: Some(model.id.clone()),
                        model_label: model.display_name.clone(),
                        is_default: inst.default_model_id.as_deref() == Some(model.id.as_str()),
                        context_window: model.context_window,
                    });
                }
            }
        }
    }
    out
}

pub(crate) fn format_context_window(ctx: u32) -> String {
    match ctx {
        1_047_576 | 1_048_576 | 1_050_000 => "1M".to_owned(),
        262_144 => "256K".to_owned(),
        204_800 => "200K".to_owned(),
        131_072 => "128K".to_owned(),
        c if c >= 1_000_000 => {
            if c.is_multiple_of(1_000_000) {
                format!("{}M", c / 1_000_000)
            } else {
                format!("{:.1}M", f64::from(c) / 1_000_000.0)
            }
        }
        c if c >= 1_000 => format!("{}K", c / 1_000),
        c => format!("{c}K"),
    }
}

fn permission_icon_and_color(mode: PermissionMode, t: &PigcodeTheme) -> (&'static Icon, Color) {
    match mode {
        PermissionMode::FullAccess => (&icons::SHIELD_ALERT, t.warning),
        PermissionMode::ApprovalRequired => (&icons::SHIELD_CHECK, t.success),
        PermissionMode::AutoAcceptEdits | PermissionMode::Auto => {
            (&icons::SHIELD, t.text_secondary)
        }
    }
}

/// Handles keyboard shortcuts while the ModelPicker popover is open:
/// - `Escape`: closes the upward permission submenu first, then the picker popover.
/// - `Cmd/Ctrl + 1..9`: selects the `n`-th visible model row (`model-picker.tsx` parity).
/// - `Enter` (when permission submenu is closed): selects the first matching model row.
pub(crate) fn handle_model_picker_key(
    state: &mut DesktopState,
    ev: &KeyEvent,
    _tx: &mut Tx,
) -> bool {
    if !state.agent_picker_open {
        return false;
    }

    if ev.key == Key::Escape {
        if state.model_picker_permission_open {
            state.model_picker_permission_open = false;
            return true;
        }
        state.agent_picker_open = false;
        return true;
    }

    let primary = if cfg!(target_os = "macos") {
        ev.mods.cmd
    } else {
        ev.mods.ctrl
    };

    let digit_char = match &ev.key {
        Key::Command(ch) if ch.is_ascii_digit() && *ch != '0' => Some(*ch),
        Key::Text(s) if primary => s
            .chars()
            .next()
            .filter(|ch| s.len() == 1 && ch.is_ascii_digit() && *ch != '0'),
        _ => None,
    };

    if let Some(ch) = digit_char {
        let idx = (ch as u8 - b'1') as usize;
        if select_picker_row_at(state, idx) {
            state.model_picker_permission_open = false;
            return true;
        }
    }

    ev.key == Key::Enter
        && !state.model_picker_permission_open
        && !ev.mods.shift
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && select_picker_row_at(state, 0)
}

fn select_picker_row_at(state: &mut DesktopState, idx: usize) -> bool {
    let options = state.enabled_composer_agent_options();
    let active_tab = resolve_active_tab(state, &options);
    let query = state.model_picker_search.text.trim().to_ascii_lowercase();
    let rows = collect_picker_rows(state, &options, &active_tab, &query);
    let Some(chosen) = rows.get(idx) else {
        return false;
    };
    state.select_composer_agent_keep_open(&chosen.instance_id, chosen.model_id.clone());
    true
}

// ---------------------------------------------------------------------------
// Home「定时任务」Composer Agent & Model Selector (aligned with `ScheduleComposer`
// + two-pane `ModelPicker`, scoped to the target task's Host)
// ---------------------------------------------------------------------------

/// Builds the interactive Agent & Model selector pill inside the Home「定时任务」editor's
/// nested composer card and mounts its two-pane searchable picker popover onto `layer` when open.
pub fn build_schedule_agent_selector(
    state: &DesktopState,
    host_id: &str,
    editing_bot: Option<&BotSummary>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let effective_bot = state.home_schedule_effective_bot(host_id, editing_bot);
    let options = state.home_schedule_agent_options_for_host(host_id);
    let selected_agent = state.resolve_home_schedule_effective_agent(host_id, effective_bot);
    let selected_model = state.resolve_home_schedule_effective_model(host_id, effective_bot);
    let effective_effort = state.resolve_home_schedule_effective_effort(host_id, effective_bot);
    let form = &state.home_schedules.form;

    let explicit_agent_or_instance = form
        .agent_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || form
            .instance_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    let explicit_model_requested = form
        .model_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let override_unavailable = (explicit_agent_or_instance
        && selected_agent.is_none_or(|a| !a.enabled))
        || (explicit_model_requested && selected_model.is_none());

    let fallback_agent_id = effective_bot
        .map(|b| b.default_agent_id.clone())
        .unwrap_or_else(|| state.preferred_default_agent_id_for_host(&HostId(host_id.to_owned())));
    let chip_agent_id = selected_agent
        .map(|a| a.agent_id.as_str())
        .or_else(|| {
            form.agent_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback_agent_id.as_str());
    let chip_instance_id = selected_agent
        .map(|a| a.id.as_str())
        .or_else(|| {
            form.instance_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| effective_bot.and_then(|b| b.default_instance_id.as_deref()));
    let chip_agent_name = selected_agent
        .map(|a| a.display_name.as_str())
        .unwrap_or(chip_agent_id);
    let base_chip_label = selected_model
        .map(|m| m.display_name.clone())
        .or_else(|| {
            form.model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| selected_agent.map(|a| a.display_name.clone()))
        .or_else(|| {
            form.instance_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| effective_bot.and_then(|b| b.default_model_id.clone()))
        .unwrap_or_else(|| fallback_agent_id.clone());
    let chip_label = if override_unavailable {
        format!("{base_chip_label} (不可用)")
    } else {
        base_chip_label
    };

    let selected_accent_hex = selected_agent.and_then(|inst| inst.accent_color.as_deref());
    let chip_same_brand = icons::count_same_brand(
        chip_agent_id,
        chip_instance_id,
        chip_agent_name,
        options.iter().map(|a| {
            (
                a.agent_id.as_str(),
                Some(a.id.as_str()),
                a.display_name.as_str(),
            )
        }),
    );
    let chip_show_badge = icons::should_show_instance_badge(chip_same_brand, selected_accent_hex);

    let open = state.home_schedules.open_popover == Some(HomeSchedulePopover::FormAgentModel);
    let host_for_open = host_id.to_owned();
    let default_tab_hint = selected_agent.map(|a| a.id.clone());
    let card_surface = if t.dark { t.elevated_bg } else { t.content_bg };

    let mut chip = row()
        .key("schedule-form-agent-btn")
        .role("button")
        .label(format!("切换定时任务 Agent 与模型：{chip_label}"))
        .h(26.0)
        .px(7.0)
        .gap(5.0)
        .center_y()
        .radius(13.0)
        .cursor(t.interactive_cursor())
        .fill(if open { t.selected } else { Color::TRANSPARENT })
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            if s.home_schedules.open_popover == Some(HomeSchedulePopover::FormAgentModel) {
                s.home_schedules.open_popover = None;
                return;
            }
            s.home_schedules.open_popover = Some(HomeSchedulePopover::FormAgentModel);
            s.home_schedules.model_picker_search.replace_text("");
            let opts = s.home_schedule_agent_options_for_host(&host_for_open);
            let default_tab = default_tab_hint
                .clone()
                .filter(|id| opts.iter().any(|a| &a.id == id))
                .or_else(|| opts.first().map(|a| a.id.clone()))
                .unwrap_or_else(|| FAVORITES_TAB.into());
            s.home_schedules.model_picker_tab = default_tab;
            tx.focus_when_shown("schedule-model-picker-search-input", false);
        })
        .child(icons::agent_instance_icon(
            chip_agent_id,
            chip_instance_id,
            chip_agent_name,
            selected_accent_hex,
            chip_show_badge,
            15.0,
            if open { t.selected } else { card_surface },
            t,
        ))
        .child(
            text(chip_label)
                .font(t.ty_caption)
                .color(if override_unavailable {
                    t.warning
                } else {
                    t.text_primary
                })
                .truncate()
                .max_w(168.0),
        );

    if let Some(ref eff) = effective_effort {
        let fallback_label = selected_model
            .and_then(|m| {
                m.efforts
                    .iter()
                    .find(|opt| opt.value.eq_ignore_ascii_case(eff))
                    .map(|opt| opt.label.as_str())
            })
            .unwrap_or(eff.as_str());
        chip = chip.child(
            text(effort_short_label(eff, fallback_label).to_owned())
                .font(t.ty_small)
                .color(t.text_muted),
        );
    }

    chip = chip.child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
    if !open {
        chip = chip.hover(t.hover).press(t.selected);
    }

    if open {
        mount_schedule_model_picker_popover(state, host_id, effective_bot, &options, t, layer);
    }

    instant_interactive(chip)
}

fn resolve_schedule_picker_tab(
    state: &DesktopState,
    options: &[AgentInstanceOption],
    effective_instance_id: Option<&str>,
) -> String {
    let cur = state.home_schedules.model_picker_tab.as_str();
    if cur == FAVORITES_TAB {
        return FAVORITES_TAB.into();
    }
    if !cur.is_empty() && options.iter().any(|a| a.id == cur) {
        return cur.to_owned();
    }
    effective_instance_id
        .filter(|id| options.iter().any(|a| a.id == *id))
        .map(str::to_owned)
        .or_else(|| options.first().map(|a| a.id.clone()))
        .unwrap_or_else(|| FAVORITES_TAB.into())
}

fn mount_schedule_model_picker_popover(
    state: &DesktopState,
    host_id: &str,
    editing_bot: Option<&BotSummary>,
    options: &[AgentInstanceOption],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let selected_agent = state.resolve_home_schedule_effective_agent(host_id, editing_bot);
    let selected_model = state.resolve_home_schedule_effective_model(host_id, editing_bot);
    let effective_iid = selected_agent.map(|a| a.id.as_str());
    let effective_mid =
        selected_model
            .map(|m| m.id.as_str())
            .or(state.home_schedules.form.model_id.as_deref());
    let active_tab = resolve_schedule_picker_tab(state, options, effective_iid);

    let fav_gold = if t.dark {
        hex_rgb(0xE8, 0xB3, 0x39)
    } else {
        hex_rgb(0xC9, 0x8A, 0x18)
    };

    // --- Left vertical rail: Favorites + official Agent brand icon tabs ---
    let fav_selected = active_tab == FAVORITES_TAB;
    let mut fav_btn = el()
        .key("schedule-model-rail-favorites")
        .role("tab")
        .label("收藏的模型")
        .size(32.0, 32.0)
        .radius(8.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if fav_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.home_schedules.model_picker_tab = FAVORITES_TAB.into();
        })
        .child(
            icon(
                if fav_selected {
                    &icons::STAR_FILLED
                } else {
                    &icons::STAR
                },
                15.0,
            )
            .color(if fav_selected {
                fav_gold
            } else {
                t.text_secondary
            }),
        );
    if !fav_selected {
        fav_btn = fav_btn.hover(t.hover).press(t.selected);
    }

    let mut rail = col()
        .key("schedule-model-picker-rail")
        .w(46.0)
        .h_full()
        .py(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.field_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(instant_interactive(fav_btn))
        .child(el().w(22.0).h(1.0).my(2.0).fill(t.hairline).a11y_hidden());

    for inst in options {
        let selected = active_tab == inst.id;
        let is_current = effective_iid == Some(inst.id.as_str());
        let tab_id = inst.id.clone();
        let same_brand_count = icons::count_same_brand(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            options.iter().map(|a| {
                (
                    a.agent_id.as_str(),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let cutout_bg = if selected { t.selected } else { t.field_bg };

        let mut brand_el = icons::agent_instance_icon(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            inst.accent_color.as_deref(),
            show_badge,
            19.0,
            cutout_bg,
            t,
        );
        if show_badge {
            brand_el = brand_el.key(format!("schedule-model-rail-accent-{}", inst.id));
        }
        if !inst.available {
            brand_el = brand_el.opacity(0.48);
        }

        let mut tab_btn = el()
            .key(format!("schedule-model-rail-agent-{}", inst.id))
            .role("tab")
            .label(inst.display_name.clone())
            .help(inst.display_name.clone())
            .size(34.0, 34.0)
            .radius(8.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.home_schedules.model_picker_tab = tab_id.clone();
            })
            .child(brand_el);

        if is_current {
            tab_btn = tab_btn.child(
                el().size(6.5, 6.5)
                    .radius(3.25)
                    .fill(t.success)
                    .border(1.5, cutout_bg)
                    .pin(Some(2.0), Some(2.0), None, None)
                    .a11y_hidden(),
            );
        }
        if !selected {
            tab_btn = tab_btn.hover(t.hover).press(t.selected);
        }
        rail = rail.child(instant_interactive(tab_btn));
    }

    // --- Right pane: Search header + Agent header + scrollable Model rows ---
    let query_raw = state.home_schedules.model_picker_search.text.clone();
    let query = query_raw.trim().to_ascii_lowercase();

    let mut search_bar = row()
        .key("schedule-model-picker-search-bar")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SEARCH, 13.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.home_schedules.model_picker_search)
                    .plain()
                    .label("搜索定时任务模型")
                    .placeholder("搜索模型…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.home_schedules.model_picker_search)
                    .build(&t.kit)
                    .key("schedule-model-picker-search-input"),
            ),
        );
    if !query_raw.is_empty() {
        search_bar = search_bar.child(instant_interactive(
            el().key("schedule-model-picker-search-clear")
                .role("button")
                .label("清空搜索")
                .size(20.0, 20.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.home_schedules.model_picker_search.replace_text("");
                })
                .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        ));
    }

    let rows = collect_picker_rows(state, options, &active_tab, &query);
    let mut list_col = col()
        .key("schedule-model-picker-list")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .pt(6.0)
        .pb(12.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(20.0)
        .scroll_margin(12.0);

    if options.is_empty() {
        list_col = list_col.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(8.0)
                .px(16.0)
                .child(
                    text("当前主机暂无可用 Agent")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                )
                .child(instant_interactive(
                    el().key("schedule-model-picker-open-settings")
                        .role("button")
                        .h(26.0)
                        .px(12.0)
                        .radius(13.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .fill(t.content_bg)
                        .border(0.5, t.control_border)
                        .hover(t.hover)
                        .press(t.selected)
                        .on_press(|s: &mut DesktopState| {
                            s.home_schedules.open_popover = None;
                            s.open_settings(SettingsSection::Agents);
                        })
                        .child(
                            text("打开 Agent 设置…")
                                .font(t.ty_caption)
                                .color(t.text_primary),
                        ),
                )),
        );
    } else if rows.is_empty() {
        let empty_msg = if active_tab == FAVORITES_TAB && query.is_empty() {
            "暂无收藏模型，点击星标收藏常用模型"
        } else {
            "没有匹配的模型"
        };
        list_col = list_col.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(6.0)
                .px(16.0)
                .children(
                    (active_tab == FAVORITES_TAB && query.is_empty())
                        .then(|| icon(&icons::STAR, 18.0).color(t.text_muted)),
                )
                .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for (idx, item) in rows.into_iter().enumerate() {
            let is_current = effective_iid == Some(item.instance_id.as_str())
                && match item.model_id.as_deref() {
                    Some(mid) => effective_mid == Some(mid),
                    None => effective_mid.is_none(),
                };
            let fav_model_key = item.model_id.as_deref().unwrap_or(DEFAULT_FAV_MODEL_KEY);
            let is_fav = state.is_favorite_model(&item.instance_id, fav_model_key)
                || (item.model_id.is_none()
                    && state.is_favorite_model(&item.instance_id, &item.instance_name));

            let hid_choose = host_id.to_owned();
            let iid_choose = item.instance_id.clone();
            let mid_choose = item.model_id.clone();
            let iid_fav = item.instance_id.clone();
            let mid_fav = fav_model_key.to_owned();
            let row_key = format!(
                "schedule-model-row-{}-{}",
                item.instance_id,
                item.model_id.as_deref().unwrap_or("default")
            );
            let row_brand_key = format!("{row_key}-brand");
            let row_meta_key = format!("{row_key}-meta");
            let row_trail_key = format!("{row_key}-trail");
            let star_key = format!(
                "schedule-model-star-{}-{}",
                item.instance_id,
                item.model_id.as_deref().unwrap_or("default")
            );

            let mut line1 = row().w_full().min_w(0.0).gap(6.0).center_y().child(
                text(item.model_label.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
            if item.is_default {
                line1 = line1.child(text("默认").font(t.ty_small).color(t.text_muted));
            }

            let mut sub_parts = vec![item.instance_name.clone()];
            if let Some(ctx) = item.context_window {
                sub_parts.push(format_context_window(ctx));
            }
            if !item.available {
                sub_parts.push("未安装".into());
            }
            let line2 = text(sub_parts.join(" · "))
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate();

            let star_btn = el()
                .key(star_key)
                .role("button")
                .label(if is_fav {
                    "取消收藏"
                } else {
                    "收藏模型"
                })
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_favorite_model(&iid_fav, &mid_fav);
                })
                .child(
                    icon(
                        if is_fav {
                            &icons::STAR_FILLED
                        } else {
                            &icons::STAR
                        },
                        12.0,
                    )
                    .color(if is_fav { fav_gold } else { t.text_muted }),
                );

            let check_key = format!("{row_key}-check");
            let shortcut_key = format!("{row_key}-shortcut");
            let mut trailing = row().key(row_trail_key).gap(5.0).center_y();
            if is_current {
                trailing = trailing.child(
                    icon(&icons::CHECK, 12.5)
                        .key(check_key)
                        .color(t.text_primary),
                );
            }
            if idx < 9 {
                let sc = if cfg!(target_os = "macos") {
                    format!("⌘{}", idx + 1)
                } else {
                    format!("^{}", idx + 1)
                };
                trailing = trailing.child(
                    text(sc)
                        .key(shortcut_key)
                        .font(t.ty_small)
                        .color(t.text_muted),
                );
            }
            trailing = trailing.child(instant_interactive(star_btn));

            let mut row_el = row()
                .key(row_key)
                .role("option")
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .cursor(t.interactive_cursor())
                .fill(if is_current {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.select_home_schedule_model(&hid_choose, &iid_choose, mid_choose.clone());
                });

            if active_tab == FAVORITES_TAB {
                let fav_inst = options.iter().find(|a| a.id == item.instance_id);
                let fav_accent = fav_inst.and_then(|a| a.accent_color.as_deref());
                let fav_same = icons::count_same_brand(
                    &item.agent_id,
                    Some(&item.instance_id),
                    &item.instance_name,
                    options.iter().map(|a| {
                        (
                            a.agent_id.as_str(),
                            Some(a.id.as_str()),
                            a.display_name.as_str(),
                        )
                    }),
                );
                let fav_badge = icons::should_show_instance_badge(fav_same, fav_accent);
                row_el = row_el.child(
                    icons::agent_instance_icon(
                        &item.agent_id,
                        Some(&item.instance_id),
                        &item.instance_name,
                        fav_accent,
                        fav_badge,
                        16.0,
                        if is_current {
                            t.selected
                        } else {
                            t.elevated_bg
                        },
                        t,
                    )
                    .key(row_brand_key),
                );
            }

            row_el = row_el
                .child(
                    col()
                        .key(row_meta_key)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.0)
                        .child(line1)
                        .child(line2),
                )
                .child(trailing);

            if !is_current {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            if !item.available {
                row_el = row_el.opacity(0.65);
            }
            list_col = list_col.child(instant_interactive(row_el));
        }
    }

    let active_agent_header = if active_tab == FAVORITES_TAB {
        None
    } else {
        options.iter().find(|a| a.id == active_tab).map(|inst| {
            let accent = inst
                .accent_color
                .as_deref()
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| hex_rgb(r, g, b));
            let acct_label = state.resolve_effective_account_label(inst);
            let mut hdr = row()
                .key(format!("schedule-model-picker-agent-header-{}", inst.id))
                .w_full()
                .h(28.0)
                .px(12.0)
                .gap(6.0)
                .center_y()
                .fill(t.field_bg.alpha(0.55));
            if let Some(ac) = accent {
                hdr = hdr.child(el().size(6.0, 6.0).radius(3.0).fill(ac).a11y_hidden());
            }
            hdr = hdr.child(
                text(inst.display_name.clone())
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .truncate(),
            );
            if let Some(lbl) = acct_label {
                hdr = hdr
                    .child(text("·").font(t.ty_small).color(t.text_muted))
                    .child(
                        el().key(format!("schedule-model-picker-account-badge-{}", inst.id))
                            .px(6.0)
                            .py(1.0)
                            .radius(5.0)
                            .fill(t.content_bg)
                            .border(0.5, t.hairline)
                            .child(text(lbl).font(t.ty_small).color(t.text_primary).truncate()),
                    );
            }
            hdr
        })
    };

    let mut right_pane = col()
        .key("schedule-model-picker-pane")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.elevated_bg)
        .clip_rounded(0.0)
        .child(search_bar)
        .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    if let Some(hdr) = active_agent_header {
        right_pane = right_pane
            .child(hdr)
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    }
    let right_pane = right_pane.child(list_col);

    let body = row()
        .key("schedule-model-picker-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .clip_rounded(0.0)
        .child(rail)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    let footer = build_schedule_picker_footer(state, host_id, editing_bot, t);

    let frame = col()
        .key("schedule-model-picker-popover")
        .w(492.0)
        .h(344.0)
        .clip_rounded(11.0)
        .on_key_preview(handle_schedule_model_picker_key)
        .child(body)
        .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden())
        .child(footer);

    layer.push(
        scrim::<DesktopState>("schedule-model-picker-scrim", |s| {
            s.home_schedules.open_popover = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, el().padding(1.0).child(frame), 12.0)
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "schedule-form-agent-btn",
        Placement::TopEnd,
        8.0,
    ));
}

fn build_schedule_picker_footer(
    state: &DesktopState,
    host_id: &str,
    editing_bot: Option<&BotSummary>,
    t: &PigcodeTheme,
) -> El {
    let model_efforts = state
        .resolve_home_schedule_effective_model(host_id, editing_bot)
        .map_or(&[][..], |m| m.efforts.as_slice());
    let effective_effort = state.resolve_home_schedule_effective_effort(host_id, editing_bot);

    let effort_control = if model_efforts.is_empty() {
        None
    } else {
        let stop_px = if model_efforts.len() >= 5 { 6.0 } else { 7.0 };
        let mut effort_bar = row()
            .key("schedule-model-effort-control")
            .padding(2.0)
            .gap(1.0)
            .center_y()
            .radius(7.0)
            .fill(t.content_bg)
            .border(0.5, t.control_border);

        let default_active = effective_effort.is_none();
        let hid_default = host_id.to_owned();
        let mut default_seg = el()
            .key("schedule-model-effort-default")
            .role("button")
            .label("思考深度：默认")
            .h(20.0)
            .px(stop_px)
            .radius(5.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if default_active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.set_home_schedule_effort(&hid_default, None);
            })
            .child(text("默认").font(t.ty_small).color(if default_active {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !default_active {
            default_seg = default_seg.hover(t.hover);
        }
        effort_bar = effort_bar.child(instant_interactive(default_seg));

        for opt in model_efforts {
            let active = effective_effort
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(&opt.value));
            let next_val = Some(opt.value.clone());
            let hid_opt = host_id.to_owned();
            let label = effort_short_label(&opt.value, &opt.label).to_owned();
            let seg_key = format!("schedule-model-effort-{}", opt.value.to_ascii_lowercase());
            let mut seg = el()
                .key(seg_key)
                .role("button")
                .label(format!("思考深度：{label}"))
                .h(20.0)
                .px(stop_px)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(if active {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.set_home_schedule_effort(&hid_opt, next_val.clone());
                })
                .child(text(label).font(t.ty_small).color(if active {
                    t.text_primary
                } else {
                    t.text_muted
                }));
            if !active {
                seg = seg.hover(t.hover);
            }
            effort_bar = effort_bar.child(instant_interactive(seg));
        }

        Some(effort_bar)
    };

    let right_slot = if state.home_schedules.form.has_explicit_model_override() {
        instant_interactive(
            el().key("schedule-model-reset-default")
                .role("button")
                .label("用默认的 Agent")
                .h(24.0)
                .px(9.0)
                .radius(12.0)
                .center()
                .cursor(t.interactive_cursor())
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| {
                    s.reset_home_schedule_model_override();
                })
                .child(
                    text("用默认的 Agent")
                        .font(t.ty_small)
                        .color(t.text_primary),
                ),
        )
    } else {
        text("用默认的 Agent")
            .key("schedule-model-default-caption")
            .font(t.ty_small)
            .color(t.text_muted)
    };

    row()
        .key("schedule-model-picker-footer")
        .w_full()
        .h(42.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .fill(t.field_bg)
        .children(effort_control)
        .child(el().key("schedule-model-footer-spacer").grow(1.0))
        .child(right_slot)
}

pub(crate) fn handle_schedule_model_picker_key(
    state: &mut DesktopState,
    ev: &KeyEvent,
    _tx: &mut Tx,
) -> bool {
    if state.home_schedules.open_popover != Some(HomeSchedulePopover::FormAgentModel) {
        return false;
    }

    if ev.key == Key::Escape {
        state.home_schedules.open_popover = None;
        return true;
    }

    let primary = if cfg!(target_os = "macos") {
        ev.mods.cmd
    } else {
        ev.mods.ctrl
    };

    let digit_char = match &ev.key {
        Key::Command(ch) if ch.is_ascii_digit() && *ch != '0' => Some(*ch),
        Key::Text(s) if primary => s
            .chars()
            .next()
            .filter(|ch| s.len() == 1 && ch.is_ascii_digit() && *ch != '0'),
        _ => None,
    };

    if let Some(ch) = digit_char {
        let idx = (ch as u8 - b'1') as usize;
        if select_schedule_picker_row_at(state, idx) {
            return true;
        }
    }

    ev.key == Key::Enter
        && !ev.mods.shift
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && select_schedule_picker_row_at(state, 0)
}

fn select_schedule_picker_row_at(state: &mut DesktopState, idx: usize) -> bool {
    let host_id = state.home_schedule_active_host_id();
    let editing_bot = state
        .home_schedules
        .form
        .editing_target
        .as_ref()
        .and_then(|(hid, bid, _)| state.store.bots().bot(hid, bid))
        .cloned();
    let effective_bot = state
        .home_schedule_effective_bot(&host_id, editing_bot.as_ref())
        .cloned();
    let options = state.home_schedule_agent_options_for_host(&host_id);
    let effective_iid = state
        .resolve_home_schedule_effective_agent(&host_id, effective_bot.as_ref())
        .map(|a| a.id.clone());
    let active_tab = resolve_schedule_picker_tab(state, &options, effective_iid.as_deref());
    let query = state
        .home_schedules
        .model_picker_search
        .text
        .trim()
        .to_ascii_lowercase();
    let rows = collect_picker_rows(state, &options, &active_tab, &query);
    let Some(chosen) = rows.get(idx) else {
        return false;
    };
    state.select_home_schedule_model(&host_id, &chosen.instance_id, chosen.model_id.clone());
    true
}

/// Target mode for the two-pane searchable Bot Settings model picker popover.
pub enum BotModelPickerMode<'a> {
    Create {
        anchor_key: &'static str,
    },
    Primary {
        bot: &'a BotSummary,
        anchor_key: &'static str,
    },
    Backup {
        bot: &'a BotSummary,
        backups: &'a [BotBackupModel],
        anchor_key: &'static str,
    },
}

fn resolve_bot_picker_tab(
    state: &DesktopState,
    options: &[AgentInstanceOption],
    effective_instance_id: Option<&str>,
) -> String {
    let tab = state.bots.model_picker_tab.as_str();
    if tab == FAVORITES_TAB {
        return FAVORITES_TAB.into();
    }
    if !tab.is_empty() && options.iter().any(|a| a.id == tab) {
        return tab.to_owned();
    }
    effective_instance_id
        .filter(|id| options.iter().any(|a| a.id == *id))
        .map(str::to_owned)
        .or_else(|| options.first().map(|a| a.id.clone()))
        .unwrap_or_else(|| FAVORITES_TAB.into())
}

/// Mounts a two-pane searchable Agent + Favorites + Model picker popover for Bot primary or backup
/// model selection, matching the Home Composer & Schedules Model Picker experience.
pub fn mount_bot_model_picker_popover(
    mode: BotModelPickerMode<'_>,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let is_create = matches!(mode, BotModelPickerMode::Create { .. });
    let (bot, backups_slice, anchor_key, is_backup, scrim_key, popover_key, key_prefix) = match mode
    {
        BotModelPickerMode::Create { anchor_key } => (
            None,
            &[][..],
            anchor_key,
            false,
            "bot-create-model-scrim",
            "bot-create-model-popover",
            "bot-create-model",
        ),
        BotModelPickerMode::Primary { bot, anchor_key } => (
            Some(bot),
            &[][..],
            anchor_key,
            false,
            "bot-model-menu-scrim",
            "bot-model-menu-popover",
            "bot-model-opt",
        ),
        BotModelPickerMode::Backup {
            bot,
            backups,
            anchor_key,
        } => (
            Some(bot),
            backups,
            anchor_key,
            true,
            "bot-backup-menu-scrim",
            "bot-backup-menu-popover",
            "bot-backup-pick",
        ),
    };

    layer.push(scrim::<DesktopState>(scrim_key, |s| {
        s.close_all_bot_popovers();
    }));

    let options = if let Some(bot) = bot {
        state.home_schedule_agent_options_for_host(&bot.host_id.0)
    } else {
        state
            .bot_create_agent_options()
            .iter()
            .filter(|agent| {
                crate::bots_types::BotCreateAgentStatus::from_instance(agent).can_create()
            })
            .cloned()
            .collect()
    };
    let creation_agent = is_create
        .then(|| state.bot_create_selected_agent())
        .flatten();
    let effective_iid = if let Some(bot) = bot {
        bot.default_instance_id.as_deref().or_else(|| {
            options
                .iter()
                .find(|a| a.agent_id == bot.default_agent_id)
                .map(|a| a.id.as_str())
        })
    } else {
        creation_agent.map(|agent| agent.id.as_str())
    };
    let creation_model = creation_agent.and_then(|agent| state.bot_create_model_id(agent));
    let current_model = bot
        .and_then(|bot| bot.default_model_id.as_deref())
        .or(creation_model.as_deref());
    let active_tab = resolve_bot_picker_tab(state, &options, effective_iid);

    let fav_gold = if t.dark {
        hex_rgb(0xE8, 0xB3, 0x39)
    } else {
        hex_rgb(0xC9, 0x8A, 0x18)
    };

    // --- Left vertical rail: Favorites + Agent brand icon tabs ---
    let fav_selected = active_tab == FAVORITES_TAB;
    let mut fav_btn = el()
        .key(format!("{key_prefix}-rail-favorites"))
        .role("tab")
        .label("收藏的模型")
        .size(32.0, 32.0)
        .radius(8.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(if fav_selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.bots.model_picker_tab = FAVORITES_TAB.into();
        })
        .child(
            icon(
                if fav_selected {
                    &icons::STAR_FILLED
                } else {
                    &icons::STAR
                },
                15.0,
            )
            .color(if fav_selected {
                fav_gold
            } else {
                t.text_secondary
            }),
        );
    if !fav_selected {
        fav_btn = fav_btn.hover(t.hover).press(t.selected);
    }

    let mut rail = col()
        .key(format!("{key_prefix}-rail"))
        .w(46.0)
        .h_full()
        .py(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.field_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(instant_interactive(fav_btn))
        .child(el().w(22.0).h(1.0).my(2.0).fill(t.hairline).a11y_hidden());

    for inst in &options {
        let selected = active_tab == inst.id;
        let is_current = effective_iid == Some(inst.id.as_str());
        let tab_id = inst.id.clone();
        let same_brand_count = icons::count_same_brand(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            options.iter().map(|a| {
                (
                    a.agent_id.as_str(),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let cutout_bg = if selected { t.selected } else { t.field_bg };

        let mut brand_el = icons::agent_instance_icon(
            &inst.agent_id,
            Some(&inst.id),
            &inst.display_name,
            inst.accent_color.as_deref(),
            show_badge,
            19.0,
            cutout_bg,
            t,
        );
        if show_badge {
            brand_el = brand_el.key(format!("{key_prefix}-rail-accent-{}", inst.id));
        }
        if !inst.available {
            brand_el = brand_el.opacity(0.48);
        }

        let mut tab_btn = el()
            .key(format!("{key_prefix}-rail-agent-{}", inst.id))
            .role("tab")
            .label(inst.display_name.clone())
            .help(inst.display_name.clone())
            .size(34.0, 34.0)
            .radius(8.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.bots.model_picker_tab = tab_id.clone();
            })
            .child(brand_el);
        if is_current {
            tab_btn = tab_btn.child(
                el().key(format!("{key_prefix}-rail-dot-{}", inst.id))
                    .size(6.5, 6.5)
                    .radius(3.25)
                    .fill(t.success)
                    .border(1.5, cutout_bg)
                    .pin(Some(2.0), Some(2.0), None, None)
                    .a11y_hidden(),
            );
        }
        if !selected {
            tab_btn = tab_btn.hover(t.hover).press(t.selected);
        }
        rail = rail.child(instant_interactive(tab_btn));
    }

    // --- Right pane: Search header + Agent header + scrollable Model rows ---
    let query_raw = state.bots.model_picker_search.text.clone();
    let query = query_raw.trim().to_ascii_lowercase();

    let mut search_bar = row()
        .key(format!("{key_prefix}-search-bar"))
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SEARCH, 13.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.bots.model_picker_search)
                    .plain()
                    .label("搜索 Bot 模型")
                    .placeholder("搜索模型…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.bots.model_picker_search)
                    .build(&t.kit)
                    .key(format!("{key_prefix}-search-input")),
            ),
        );
    if !query_raw.is_empty() {
        search_bar = search_bar.child(instant_interactive(
            el().key(format!("{key_prefix}-search-clear"))
                .role("button")
                .label("清空搜索")
                .size(20.0, 20.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.bots.model_picker_search.replace_text("");
                })
                .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        ));
    }

    let rows = collect_picker_rows(state, &options, &active_tab, &query);
    let mut list_col = col()
        .key(format!("{key_prefix}-list"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(8.0)
        .pt(6.0)
        .pb(12.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .scroll_edge_fade(20.0)
        .scroll_margin(12.0);

    if options.is_empty() {
        list_col = list_col.child(
            col()
                .key(format!("{key_prefix}-empty-agents"))
                .w_full()
                .grow(1.0)
                .center()
                .px(16.0)
                .child(
                    text("当前主机暂无可用模型")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    } else if rows.is_empty() {
        let empty_msg = if active_tab == FAVORITES_TAB && query.is_empty() {
            "暂无收藏模型，点击星标收藏常用模型"
        } else {
            "没有匹配的模型"
        };
        list_col = list_col.child(
            col()
                .key(format!("{key_prefix}-empty-rows"))
                .w_full()
                .grow(1.0)
                .center()
                .gap(6.0)
                .px(16.0)
                .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for item in rows {
            let candidate_backup = BotBackupModel {
                agent_id: item.agent_id.clone(),
                instance_id: Some(item.instance_id.clone()),
                model_id: item.model_id.clone(),
                effort: None,
            };
            let is_current = if is_backup {
                backups_slice.iter().any(|b| {
                    b.agent_id == candidate_backup.agent_id
                        && b.instance_id == candidate_backup.instance_id
                        && b.model_id == candidate_backup.model_id
                })
            } else {
                effective_iid == Some(item.instance_id.as_str())
                    && current_model == item.model_id.as_deref()
            };

            let fav_model_key = item.model_id.as_deref().unwrap_or(DEFAULT_FAV_MODEL_KEY);
            let is_fav = state.is_favorite_model(&item.instance_id, fav_model_key)
                || (item.model_id.is_none()
                    && state.is_favorite_model(&item.instance_id, &item.instance_name));

            let row_key = match item.model_id.as_deref() {
                Some(mid) => format!("{key_prefix}-{}-{mid}", item.instance_id),
                None => format!("{key_prefix}-{}", item.instance_id),
            };
            let row_brand_key = format!("{row_key}-brand");
            let row_meta_key = format!("{row_key}-meta");
            let row_trail_key = format!("{row_key}-trail");
            let check_key = format!("{row_key}-check");
            let star_key = format!("{row_key}-star");

            let iid_fav = item.instance_id.clone();
            let mid_fav = fav_model_key.to_owned();
            let aid_choose = item.agent_id.clone();
            let iid_choose = Some(item.instance_id.clone());
            let mid_choose = item.model_id.clone();

            let mut line1 = row().w_full().min_w(0.0).gap(6.0).center_y().child(
                text(item.model_label.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
            if item.is_default {
                line1 = line1.child(text("默认").font(t.ty_small).color(t.text_muted));
            }

            let mut sub_parts = vec![item.instance_name.clone()];
            if let Some(ctx) = item.context_window {
                sub_parts.push(format_context_window(ctx));
            }
            if !item.available {
                sub_parts.push("未安装".into());
            }
            let line2 = text(sub_parts.join(" · "))
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate();

            let star_btn = el()
                .key(star_key)
                .role("button")
                .label(if is_fav {
                    "取消收藏"
                } else {
                    "收藏模型"
                })
                .size(22.0, 22.0)
                .radius(6.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.toggle_favorite_model(&iid_fav, &mid_fav);
                })
                .child(
                    icon(
                        if is_fav {
                            &icons::STAR_FILLED
                        } else {
                            &icons::STAR
                        },
                        12.0,
                    )
                    .color(if is_fav { fav_gold } else { t.text_muted }),
                );

            let mut trailing = row().key(row_trail_key).gap(5.0).center_y();
            if is_current {
                trailing = trailing.child(
                    icon(&icons::CHECK, 12.5)
                        .key(check_key)
                        .color(t.text_primary),
                );
            }
            trailing = trailing.child(instant_interactive(star_btn));

            let mut row_el = row()
                .key(row_key)
                .role("option")
                .label(format!("{} · {}", item.instance_name, item.model_label))
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .cursor(t.interactive_cursor())
                .fill(if is_current {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    if is_create {
                        s.bots.create_draft.instance_id = iid_choose.clone();
                        s.bots.create_draft.model_id = mid_choose.clone();
                        s.bots.create_draft.model_menu_open = false;
                    } else if is_backup {
                        s.add_bot_backup_model(candidate_backup.clone());
                    } else {
                        s.set_bot_primary_model(
                            aid_choose.clone(),
                            iid_choose.clone(),
                            mid_choose.clone(),
                        );
                    }
                    s.bots.model_picker_search.replace_text("");
                    s.bots.model_picker_tab.clear();
                });

            if active_tab == FAVORITES_TAB {
                let fav_inst = options.iter().find(|a| a.id == item.instance_id);
                let fav_accent = fav_inst.and_then(|a| a.accent_color.as_deref());
                let fav_same = icons::count_same_brand(
                    &item.agent_id,
                    Some(&item.instance_id),
                    &item.instance_name,
                    options.iter().map(|a| {
                        (
                            a.agent_id.as_str(),
                            Some(a.id.as_str()),
                            a.display_name.as_str(),
                        )
                    }),
                );
                let fav_badge = icons::should_show_instance_badge(fav_same, fav_accent);
                row_el = row_el.child(
                    icons::agent_instance_icon(
                        &item.agent_id,
                        Some(&item.instance_id),
                        &item.instance_name,
                        fav_accent,
                        fav_badge,
                        16.0,
                        if is_current {
                            t.selected
                        } else {
                            t.elevated_bg
                        },
                        t,
                    )
                    .key(row_brand_key),
                );
            }

            row_el = row_el
                .child(
                    col()
                        .key(row_meta_key)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(1.0)
                        .child(line1)
                        .child(line2),
                )
                .child(trailing);

            if !is_current {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            if !item.available {
                row_el = row_el.opacity(0.65);
            }
            list_col = list_col.child(instant_interactive(row_el));
        }
    }

    let active_agent_header = if active_tab == FAVORITES_TAB {
        None
    } else {
        options.iter().find(|a| a.id == active_tab).map(|inst| {
            let accent = inst
                .accent_color
                .as_deref()
                .and_then(parse_hex_rgb)
                .map(|(r, g, b)| hex_rgb(r, g, b));
            let acct_label = state.resolve_effective_account_label(inst);
            let mut hdr = row()
                .key(format!("{key_prefix}-agent-header-{}", inst.id))
                .w_full()
                .h(28.0)
                .px(12.0)
                .gap(6.0)
                .center_y()
                .fill(t.field_bg.alpha(0.55));
            if let Some(ac) = accent {
                hdr = hdr.child(el().size(6.0, 6.0).radius(3.0).fill(ac).a11y_hidden());
            }
            hdr = hdr.child(
                text(inst.display_name.clone())
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .truncate(),
            );
            if let Some(lbl) = acct_label {
                hdr = hdr
                    .child(text("·").font(t.ty_small).color(t.text_muted))
                    .child(
                        el().key(format!("{key_prefix}-account-badge-{}", inst.id))
                            .px(6.0)
                            .py(1.0)
                            .radius(5.0)
                            .fill(t.content_bg)
                            .border(0.5, t.hairline)
                            .child(text(lbl).font(t.ty_small).color(t.text_primary).truncate()),
                    );
            }
            hdr
        })
    };

    let mut right_pane = col()
        .key(format!("{key_prefix}-pane"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.elevated_bg)
        .clip_rounded(0.0)
        .child(search_bar)
        .child(
            el().key(format!("{key_prefix}-search-sep"))
                .w_full()
                .h(1.0)
                .fill(t.hairline)
                .a11y_hidden(),
        );
    if let Some(hdr) = active_agent_header {
        right_pane = right_pane.child(hdr).child(
            el().key(format!("{key_prefix}-hdr-sep"))
                .w_full()
                .h(1.0)
                .fill(t.hairline)
                .a11y_hidden(),
        );
    }
    let right_pane = right_pane.child(list_col);

    let body = row()
        .key(format!("{key_prefix}-body"))
        .w(380.0)
        .h(340.0)
        .clip_rounded(10.0)
        .child(rail)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    let body = if is_create && state.hosts.len() > 1 {
        let mut hosts = row().w_full().px(8.0).py(6.0).gap(4.0).flex_wrap();
        for host in &state.hosts {
            let host_id = host.id.clone();
            let active = host_id == state.bots.create_draft.host_id;
            hosts = hosts.child(crate::ui::settings::pill_secondary_btn(
                format!("bot-create-host-{host_id}"),
                host.name.clone(),
                None,
                active,
                t,
                move |s| {
                    s.bots.create_draft.host_id = host_id.clone();
                    s.bots.create_draft.instance_id = None;
                    s.bots.create_draft.model_id = None;
                    s.bots.model_picker_tab.clear();
                },
            ));
        }
        col().w(380.0).child(hosts).child(body)
    } else {
        body
    };
    let surface = popover::raised(&t.kit, body, 10.0)
        .key(popover_key)
        .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
}

#[cfg(test)]
mod tests {
    use super::format_context_window;

    #[test]
    fn format_context_window_handles_tokens_and_legacy_k_values() {
        assert_eq!(format_context_window(200_000), "200K");
        assert_eq!(format_context_window(204_800), "200K");
        assert_eq!(format_context_window(262_144), "256K");
        assert_eq!(format_context_window(400_000), "400K");
        assert_eq!(format_context_window(1_000_000), "1M");
        assert_eq!(format_context_window(1_048_576), "1M");
        assert_eq!(format_context_window(1_500_000), "1.5M");
        assert_eq!(format_context_window(200), "200K");
    }
}
