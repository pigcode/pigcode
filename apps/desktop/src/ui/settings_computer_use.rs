//! Dedicated `Settings → 浏览器控制` (`SettingsSection::BrowserUse`) and
//! `Settings → 电脑控制` (`SettingsSection::ComputerUse`) views.
//!
//! Aligned 1:1 with ZCode's ultra-clean settings structure while adhering strictly to Pigcode's
//! ChatGPT flat-hairline settings design standard (`agents/desktop-settings-style.md`):
//! - Zero outer card boxes or nested bordered containers; all groups sit directly on `content_bg`.
//! - `电脑控制`:
//!   1. `启用电脑控制`
//!   2. `在输入框显示电脑操作按钮`
//!   3. `辅助功能 (Accessibility)` & `屏幕录制 (Screen Recording)` (shown while Computer Use is enabled)
//!   4. Conditional external `cua-driver` conflict row (shown only when an external conflict is enabled)
//! - `浏览器控制`:
//!   1. `启用浏览器控制` & `默认浏览器` (Capsule dropdown: `内置浏览器` / `Google Chrome`)
//!   2. `打开方式` → `单击 HTML 文件时在内置浏览器中打开`
//!   3. `安全` → `忽略证书校验`
//!   4. `浏览器数据` → `导入 Chrome 登录状态`、`清除内置浏览器缓存`、`清除全部浏览器数据` (with confirm modal)

use pigcode_computer_use::PermissionState;
use pigcode_computer_use_native::OsPermissionKind;
use pigcode_protocol::{McpServerEntry, McpServerSource, McpTransport};
use rune::{Anim, Color, El, Transition, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, popover, scrim};

use crate::computer_use_pane::permission_state_label;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    mount_settings_modal, pill_secondary_btn, quiet_badge, quiet_text_btn, section_header,
    settings_flat_row, settings_group_card, settings_group_section, status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

// ============================================================================
// Settings → 浏览器控制 (Browser Use)
// ============================================================================

pub fn build_browser_use_section(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let bu_enabled = state.is_builtin_mcp_enabled("builtin:browser-use");

    if state.is_configuring_remote_host() {
        let remote_body = col()
            .w_full()
            .child(settings_flat_row(
                "启用浏览器控制",
                "控制当前所选远程主机是否启用 builtin:browser-use MCP 能力",
                Switch::new(bu_enabled)
                    .flat()
                    .label("启用浏览器控制")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        let next = !s.is_builtin_mcp_enabled("builtin:browser-use");
                        s.toggle_mcp_server("builtin:browser-use", next);
                        s.show_toast(if next {
                            "已开启内置浏览器控制"
                        } else {
                            "已关闭内置浏览器控制"
                        });
                    })
                    .build(&t.kit)
                    .key("settings-bu-master-toggle"),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "本机专属配置已隔离",
                "内置浏览器打开方式、安全策略与浏览器数据仅作用于本机主机；如需调整请将上方「当前配置主机」切换为本机。",
                quiet_badge("仅限本机", t.text_muted, t),
                t,
            ));
        let remote_group = settings_group_section("远程主机开关", None, remote_body, t)
            .key("settings-bu-remote-group");
        return col()
            .key("settings-browser-use-page")
            .w_full()
            .gap(20.0)
            .child(section_header(
                "浏览器控制",
                "管理所选远程主机的 Browser Use 能力开关",
                None,
                t,
            ))
            .child(remote_group);
    }

    // ---- 核心控制（启用浏览器控制 / 默认浏览器） ----
    let default_browser_dd = build_default_browser_dropdown(state, t, layer);

    let core_body = col()
        .w_full()
        .child(settings_flat_row(
            "启用浏览器控制",
            "启用 Browser Use 官方插件，让新会话可以通过浏览器访问和操作网页。",
            Switch::new(bu_enabled)
                .flat()
                .label("启用浏览器控制")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:browser-use");
                    s.toggle_mcp_server("builtin:browser-use", next);
                    s.show_toast(if next {
                        "已开启内置浏览器控制"
                    } else {
                        "已关闭内置浏览器控制"
                    });
                })
                .build(&t.kit)
                .key("settings-bu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认浏览器",
            "选择使用内置浏览器，或者外部浏览器，比如 Google Chrome。",
            default_browser_dd,
            t,
        ));
    let core_group = settings_group_card(core_body, t).key("settings-bu-core-group");

    // ---- 打开方式 ----
    let open_group = settings_group_section(
        "打开方式",
        None,
        settings_flat_row(
            "单击 HTML 文件时在内置浏览器中打开",
            "开启后，在文件树中单击本地 .html 文件会在内置浏览器中打开；关闭时打开源码预览。右键菜单的「打开」始终打开源码预览。",
            Switch::new(state.settings.browser_html_click_opens_browser)
                .flat()
                .label("单击 HTML 文件时在内置浏览器中打开")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let prev = s.settings.browser_html_click_opens_browser;
                    s.settings.browser_html_click_opens_browser = !prev;
                    if let Err(err) = s.save_browser_settings_to_disk() {
                        s.settings.browser_html_click_opens_browser = prev;
                        s.show_toast(format!("保存打开方式失败：{err}"));
                    }
                })
                .build(&t.kit)
                .key("settings-bu-html-click-toggle"),
            t,
        ),
        t,
    )
    .key("settings-bu-open-group");

    // ---- 安全 ----
    let security_group = settings_group_section(
        "安全",
        None,
        settings_flat_row(
            "忽略证书校验",
            "开启后内置浏览器不再校验 HTTPS 证书，仅影响内置浏览器。修改后需重启生效。",
            Switch::new(state.settings.browser_ignore_certificate_errors)
                .flat()
                .label("忽略证书校验")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let prev = s.settings.browser_ignore_certificate_errors;
                    s.settings.browser_ignore_certificate_errors = !prev;
                    if let Err(err) = s.save_browser_settings_to_disk() {
                        s.settings.browser_ignore_certificate_errors = prev;
                        s.show_toast(err);
                        return;
                    }
                    s.show_toast("证书校验设置已保存，重启应用后生效");
                })
                .build(&t.kit)
                .key("settings-bu-ignore-cert-toggle"),
            t,
        ),
        t,
    )
    .key("settings-bu-security-group");

    // ---- 浏览器数据（导入 Chrome 登录状态 / 清除内置浏览器缓存 / 清除全部浏览器数据） ----
    let importing = state.settings.browser_chrome_import_in_progress;
    let import_btn = pill_secondary_btn(
        "settings-bu-import-chrome-btn",
        if importing {
            "导入中…"
        } else {
            "导入浏览器数据"
        },
        None,
        importing,
        t,
        |s| s.start_chrome_login_import(),
    );

    let clear_cache_btn = pill_secondary_btn(
        "settings-bu-clear-cache-btn",
        "清除缓存",
        None,
        importing,
        t,
        |s| s.clear_builtin_browser_cache(),
    );

    let mut clear_all_btn = el()
        .key("settings-bu-clear-all-data-btn")
        .role("button")
        .label("清除全部")
        .h(28.0)
        .px(12.0)
        .radius(14.0)
        .center()
        .fill(t.danger)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .child(text("清除全部").font(t.ty_caption).color(Color::WHITE));
    if importing {
        clear_all_btn = clear_all_btn.opacity(0.45);
    } else {
        clear_all_btn =
            clear_all_btn
                .cursor(t.interactive_cursor())
                .on_press(|s: &mut DesktopState| {
                    s.settings.browser_clear_all_confirm_open = true;
                });
    }

    let mut data_body = col().w_full();

    #[cfg(not(target_os = "windows"))]
    {
        data_body = data_body.child(settings_flat_row(
            "导入 Chrome 登录状态",
            "一次性把 Chrome 登录状态带到内置浏览器，AI 就能直接打开你已经登录的网站，操作更流畅。",
            import_btn,
            t,
        ));
        if let Some(status) = &state.settings.browser_chrome_import_status {
            data_body = data_body.child(
                el().key("settings-bu-import-chrome-status")
                    .w_full()
                    .px(16.0)
                    .pb(10.0)
                    .child(
                        text(status.clone())
                            .font(t.ty_caption)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );
        }
        data_body = data_body.child(hairline(t.hairline).w_full());
    }
    #[cfg(target_os = "windows")]
    {
        let _ = import_btn;
    }

    data_body = data_body
        .child(settings_flat_row(
            "清除内置浏览器缓存",
            "清除 HTTP 缓存、Cache Storage 和 Service Worker，保留 Cookie、本地站点数据和最近访问记录。",
            clear_cache_btn,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "清除全部浏览器数据",
            "删除内置浏览器中的 Cookie、站点数据、缓存和最近访问记录。此操作不可撤销。",
            clear_all_btn,
            t,
        ));

    let data_group =
        settings_group_section("浏览器数据", None, data_body, t).key("settings-bu-data-group");

    if state.settings.browser_clear_all_confirm_open {
        mount_clear_all_browser_data_modal(t, layer);
    }

    col()
        .key("settings-browser-use-page")
        .w_full()
        .gap(22.0)
        .child(section_header("浏览器控制", "", None, t))
        .child(core_group)
        .child(open_group)
        .child(security_group)
        .child(data_group)
}

fn build_default_browser_dropdown(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let menu_open = state.settings.browser_default_browser_menu_open;
    let use_builtin = state.settings.browser_route_agent_to_builtin;
    let current_label = if use_builtin {
        "内置浏览器"
    } else {
        "Google Chrome"
    };
    let anchor_key = "settings-bu-default-browser";

    let mut trigger = row()
        .key(anchor_key)
        .role("button")
        .label("默认浏览器")
        .cursor(t.interactive_cursor())
        .h(32.0)
        .min_w(136.0)
        .px(11.0)
        .gap(8.0)
        .center_y()
        .radius(16.0)
        .fill(if menu_open {
            t.selected
        } else {
            t.settings_control_bg
        })
        .border(0.5, t.control_border)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.settings.browser_default_browser_menu_open =
                !s.settings.browser_default_browser_menu_open;
        })
        .child(
            text(current_label)
                .font(t.ty_caption)
                .color(t.text_primary)
                .grow(1.0)
                .single_line(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
    if !menu_open {
        trigger = trigger.hover(t.hover).press(t.selected);
    }

    if menu_open {
        const OPTIONS: [(&str, bool); 2] = [("内置浏览器", true), ("Google Chrome", false)];
        let mut body = col()
            .key("settings-bu-default-browser-popover")
            .w(168.0)
            .padding(6.0)
            .gap(2.0);
        for (idx, (label, target_builtin)) in OPTIONS.into_iter().enumerate() {
            let selected = use_builtin == target_builtin;
            let mut item = row()
                .key(format!("settings-bu-default-browser-opt-{idx}"))
                .role("menuitem")
                .cursor(t.interactive_cursor())
                .w_full()
                .h(30.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.settings.browser_default_browser_menu_open = false;
                    let prev = s.settings.browser_route_agent_to_builtin;
                    if prev == target_builtin {
                        return;
                    }
                    s.settings.browser_route_agent_to_builtin = target_builtin;
                    if let Err(err) = s.save_browser_settings_to_disk() {
                        s.settings.browser_route_agent_to_builtin = prev;
                        s.show_toast(err);
                    }
                })
                .child(
                    text(label)
                        .font(t.ty_caption)
                        .color(if selected {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .grow(1.0)
                        .single_line(),
                );
            if selected {
                item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
            } else {
                item = item.hover(t.hover).press(t.selected);
            }
            body = body.child(item);
        }
        layer.push(
            scrim::<DesktopState>("settings-bu-default-browser-scrim", |s| {
                s.settings.browser_default_browser_menu_open = false;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, body, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            anchor_key,
            Placement::BottomEnd,
            6.0,
        ));
    }

    trigger
}

fn mount_clear_all_browser_data_modal(t: &PigcodeTheme, layer: &mut Vec<El>) {
    let body = col()
        .w_full()
        .padding(20.0)
        .gap(14.0)
        .child(
            text("清除全部内置浏览器数据？")
                .font(t.ty_heading)
                .color(t.text_primary),
        )
        .child(
            text("这会退出内置浏览器中已登录的网站，并删除 Cookie、站点数据、缓存和最近访问记录。此操作不可撤销。")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .pt(6.0)
                .justify_end()
                .gap(8.0)
                .child(pill_secondary_btn(
                    "settings-bu-clear-all-cancel-btn",
                    "取消",
                    None,
                    false,
                    t,
                    |s| s.settings.browser_clear_all_confirm_open = false,
                ))
                .child(
                    el().key("settings-bu-clear-all-confirm-btn")
                        .role("button")
                        .label("确认清除")
                        .cursor(t.interactive_cursor())
                        .h(32.0)
                        .px(14.0)
                        .radius(16.0)
                        .center()
                        .fill(t.danger)
                        .transition(Transition::none())
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(|s: &mut DesktopState| s.clear_all_builtin_browser_data())
                        .child(text("确认清除").font(t.ty_caption).color(Color::WHITE)),
                ),
        );

    mount_settings_modal(
        "settings-bu-clear-all-modal",
        412.0,
        true,
        |s| s.settings.browser_clear_all_confirm_open = false,
        body,
        t,
        layer,
    );
}

// ============================================================================
// Settings → 电脑控制 (Computer Use)
// ============================================================================

fn contains_cua_driver(haystack: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    lower.contains("cua-driver") || lower.contains("cua_driver")
}

fn is_enabled_external_cua_driver(server: &McpServerEntry) -> bool {
    if !server.enabled
        || server.id.starts_with("builtin:")
        || matches!(server.source, McpServerSource::Builtin {})
    {
        return false;
    }
    if contains_cua_driver(&server.id) || contains_cua_driver(&server.name) {
        return true;
    }
    match &server.transport {
        McpTransport::Stdio { command, args, .. } => {
            contains_cua_driver(command) || args.iter().any(|arg| contains_cua_driver(arg))
        }
        McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => contains_cua_driver(url),
    }
}

/// Returns enabled external MCP servers on the current host that conflict with built-in
/// `builtin:computer-use` (matching `cua-driver` case-insensitively in `id`, `name`, `command`,
/// `args`, or transport `url`).
///
/// Returns an empty list when `builtin:computer-use` is disabled on the current host.
#[must_use]
pub fn conflicting_external_cua_driver_servers(
    servers: &[McpServerEntry],
    builtin_computer_use_enabled: bool,
) -> Vec<&McpServerEntry> {
    if !builtin_computer_use_enabled {
        return Vec::new();
    }
    servers
        .iter()
        .filter(|server| is_enabled_external_cua_driver(server))
        .collect()
}

fn external_cua_origin_label(server: &McpServerEntry) -> String {
    match &server.source {
        McpServerSource::ExternalCli {
            path: Some(path), ..
        }
        | McpServerSource::ProjectFile { path: Some(path) }
            if !path.trim().is_empty() =>
        {
            format!(
                "{} · {}",
                crate::composer::mcp_source_badge(&server.source),
                path.trim()
            )
        }
        _ => {
            let badge = crate::composer::mcp_source_badge(&server.source);
            if badge.is_empty() {
                server.id.clone()
            } else {
                badge
            }
        }
    }
}

fn append_external_cua_conflict_rows(
    mut group: El,
    state: &DesktopState,
    cu_enabled: bool,
    t: &PigcodeTheme,
) -> El {
    let conflicts =
        conflicting_external_cua_driver_servers(&state.settings.mcp_servers, cu_enabled);
    for (idx, ext) in conflicts.iter().copied().enumerate() {
        let ext_id = ext.id.clone();
        let ext_name = ext.name.clone();
        let duplicate_name = conflicts
            .iter()
            .filter(|other| other.name.eq_ignore_ascii_case(&ext.name))
            .count()
            > 1;
        let row_key = if idx == 0 {
            "settings-cu-external-cua-conflict".to_owned()
        } else {
            format!("settings-cu-external-cua-conflict-{idx}")
        };
        let btn_id = if idx == 0 {
            "settings-cu-disable-external-cua".to_owned()
        } else {
            format!("settings-cu-disable-external-cua-{idx}")
        };
        let (desc, toast_label) = if duplicate_name {
            let base_origin = external_cua_origin_label(ext);
            let duplicate_origin = conflicts.iter().any(|other| {
                other.id != ext.id
                    && other.name.eq_ignore_ascii_case(&ext.name)
                    && external_cua_origin_label(other) == base_origin
            });
            let origin = if duplicate_origin {
                format!("{base_origin} · {}", ext.id)
            } else {
                base_origin
            };
            (
                format!(
                    "外部 MCP「{}」（{origin}）已启用，可能导致 Agent 优先走外部工具而跳过内置虚拟光标与实时预览",
                    ext.name
                ),
                format!("已停用外部 MCP「{ext_name}」（{origin}）"),
            )
        } else {
            (
                format!(
                    "外部 MCP「{}」已启用，可能导致 Agent 优先走外部工具而跳过内置虚拟光标与实时预览",
                    ext.name
                ),
                format!("已停用外部 MCP「{ext_name}」"),
            )
        };
        let disable_btn = pill_secondary_btn(btn_id, "停用外部项", None, false, t, move |s| {
            s.toggle_mcp_server(&ext_id, false);
            s.show_toast(toast_label.clone());
        });
        group = group.child(hairline(t.hairline).w_full()).child(
            settings_flat_row("检测到外部 cua-driver 冲突", desc, disable_btn, t).key(row_key),
        );
    }
    group
}

pub fn build_computer_use_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cu_enabled = state.is_builtin_mcp_enabled("builtin:computer-use");
    let cu_pane = &state.workbench.computer_use_pane;

    if state.is_configuring_remote_host() {
        let mut remote_body = col()
            .w_full()
            .child(settings_flat_row(
                "启用电脑控制",
                "控制当前所选远程主机是否启用 builtin:computer-use MCP 能力",
                Switch::new(cu_enabled)
                    .flat()
                    .label("启用电脑控制")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        let next = !s.is_builtin_mcp_enabled("builtin:computer-use");
                        s.toggle_mcp_server("builtin:computer-use", next);
                        s.show_toast(if next {
                            "已在所选主机启用电脑控制（Computer Use）"
                        } else {
                            "已在所选主机关闭电脑控制（Computer Use）"
                        });
                    })
                    .build(&t.kit)
                    .key("settings-cu-master-toggle"),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "本机专属配置已隔离",
                "系统辅助功能/屏幕录制权限仅作用于本机主机；如需管理请将上方「当前配置主机」切换为本机。",
                quiet_badge("仅限本机", t.text_muted, t),
                t,
            ));
        remote_body = append_external_cua_conflict_rows(remote_body, state, cu_enabled, t);
        let remote_group = settings_group_section("远程主机开关", None, remote_body, t)
            .key("settings-cu-remote-group");
        return col()
            .key("settings-computer-use-page")
            .w_full()
            .gap(20.0)
            .child(section_header(
                "电脑控制",
                "管理所选远程主机的 Computer Use 能力开关",
                None,
                t,
            ))
            .child(remote_group);
    }

    let composer_entry_desc = if cu_enabled {
        "关闭后输入框不再显示电脑操作按钮。"
    } else {
        "启用电脑控制后才能显示输入框中的电脑操作按钮。"
    };
    let composer_entry_switch = if cu_enabled {
        Switch::new(state.settings.show_cua_composer_entry)
            .flat()
            .label("在输入框显示电脑操作按钮")
            .hide_label()
            .on_toggle(|s: &mut DesktopState| {
                s.settings.show_cua_composer_entry = !s.settings.show_cua_composer_entry;
                s.persist_ui_prefs();
            })
            .build(&t.kit)
            .key("settings-cu-composer-entry-toggle")
    } else {
        Switch::new(state.settings.show_cua_composer_entry)
            .flat()
            .label("在输入框显示电脑操作按钮")
            .hide_label()
            .build(&t.kit)
            .key("settings-cu-composer-entry-toggle")
            .opacity(0.45)
    };

    let mut core_body = col()
        .w_full()
        .child(settings_flat_row(
            "启用电脑控制",
            "开启后将启用电脑控制及其 MCP 与技能。",
            Switch::new(cu_enabled)
                .flat()
                .label("启用电脑控制")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:computer-use");
                    s.toggle_mcp_server("builtin:computer-use", next);
                    s.show_toast(if next {
                        "已启用电脑控制（Computer Use）"
                    } else {
                        "电脑控制已关闭，已有对话需重新启动会话后生效。"
                    });
                })
                .build(&t.kit)
                .key("settings-cu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "在输入框显示电脑操作按钮",
            composer_entry_desc,
            composer_entry_switch,
            t,
        ));
    core_body = append_external_cua_conflict_rows(core_body, state, cu_enabled, t);
    let core_group = settings_group_card(core_body, t).key("settings-cu-core-group");

    let mut page = col()
        .key("settings-computer-use-page")
        .w_full()
        .gap(22.0)
        .child(section_header("电脑控制", "", None, t))
        .child(core_group);

    // Match ZCode: only display OS permissions below while Computer Use is enabled.
    if cu_enabled {
        let (scr_st, ax_st) = match &cu_pane.permissions {
            Some(p) => (p.screen_capture, p.accessibility),
            None => (
                PermissionState::NotDetermined,
                PermissionState::NotDetermined,
            ),
        };

        let awaiting_kind = cu_pane.awaiting_permission;
        let ax_granted = matches!(
            ax_st,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let scr_granted = matches!(
            scr_st,
            PermissionState::Granted | PermissionState::NotApplicable
        );

        let perms_refresh_btn = if awaiting_kind.is_some() {
            row()
                .gap(12.0)
                .center_y()
                .child(status_dot_label(
                    Some(t.primary_bg),
                    "自动检测中…",
                    t.text_secondary,
                    t,
                ))
                .child(quiet_text_btn(
                    "settings-cu-refresh-perms",
                    "重新检测",
                    t.text_secondary,
                    t,
                    |s| {
                        s.workbench.computer_use_pane.refresh_environment();
                        s.show_toast("已刷新系统权限状态");
                    },
                ))
        } else {
            quiet_text_btn(
                "settings-cu-refresh-perms",
                "重新检测",
                t.text_secondary,
                t,
                |s| {
                    s.workbench.computer_use_pane.refresh_environment();
                    s.show_toast("已刷新系统权限状态");
                },
            )
        };

        let perm_status_control =
            |btn_key: &'static str, st: PermissionState, kind: OsPermissionKind| {
                if matches!(
                    st,
                    PermissionState::Granted | PermissionState::NotApplicable
                ) {
                    el().px(10.0)
                        .py(5.0)
                        .radius(8.0)
                        .fill(t.settings_badge_bg)
                        .child(status_dot_label(
                            Some(t.success),
                            "已授权",
                            t.text_secondary,
                            t,
                        ))
                } else {
                    let is_waiting = awaiting_kind == Some(kind);
                    let (dot_color, status_text, btn_label) = if is_waiting {
                        (t.primary_bg, "等待开启…", "打开系统设置")
                    } else if matches!(st, PermissionState::Denied) {
                        (t.danger, permission_state_label(st), "去授权")
                    } else {
                        (t.text_muted, permission_state_label(st), "去授权")
                    };
                    row()
                        .gap(10.0)
                        .center_y()
                        .child(status_dot_label(
                            Some(dot_color),
                            status_text,
                            t.text_muted,
                            t,
                        ))
                        .child(pill_secondary_btn(
                            btn_key,
                            btn_label,
                            None,
                            false,
                            t,
                            move |s| {
                                let msg = s.workbench.computer_use_pane.request_permission(kind);
                                s.show_toast(msg);
                            },
                        ))
                }
            };

        let mut perms_body = col()
            .w_full()
            .child(settings_flat_row(
                "辅助功能 (Accessibility)",
                "读取/驱动 UI 元素 + 合成键鼠输入",
                perm_status_control(
                    "settings-cu-grant-ax",
                    ax_st,
                    OsPermissionKind::Accessibility,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "屏幕录制 (Screen Recording)",
                "截屏",
                perm_status_control(
                    "settings-cu-grant-screen",
                    scr_st,
                    OsPermissionKind::ScreenCapture,
                ),
                t,
            ));

        // Only shown while at least one core permission is missing; disappears cleanly once granted.
        if !ax_granted || !scr_granted {
            let target = &cu_pane.permission_target;
            let target_name = target.display_name.clone();
            let target_path_str = target.app_path.display().to_string();
            let copy_path_str = target_path_str.clone();
            let copy_name = target_name.clone();
            let mode_badge = if target.is_dev_host_app {
                "开发模式宿主应用"
            } else {
                "应用程序"
            };

            let mut guide_col = col()
                .key("settings-cu-perm-guide")
                .w_full()
                .px(16.0)
                .py(12.0)
                .gap(6.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            text(format!("授权对象：{target_name}"))
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        )
                        .child(quiet_badge(mode_badge, t.text_secondary, t)),
                );

            #[cfg(target_os = "macos")]
            {
                if target.is_dev_host_app {
                    guide_col = guide_col.child(
                        text(format!(
                            "当前通过「{target_name}」以开发模式启动，macOS 会向该宿主应用而非裸二进制授权。"
                        ))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                    );
                }

                guide_col = guide_col
                    .child(
                        text(format!(
                            "1. 点击上方「去授权」，系统会自动将「{target_name}」注册进隐私列表并打开系统设置；"
                        ))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                    )
                    .child(
                        text(format!(
                            "2. 在列表中打开「{target_name}」开关；若列表未出现，点下方「在访达中显示」拖入列表或点左下角 + 选择；"
                        ))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                    )
                    .child(
                        text(format!(
                            "3. 开启后页面会自动变绿生效（首次开启「屏幕录制」时，若系统提示重启，请重启「{target_name}」）。"
                        ))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                    )
                    .child(
                        row()
                            .w_full()
                            .pt(4.0)
                            .gap(10.0)
                            .center_y()
                            .child(pill_secondary_btn(
                                "settings-cu-reveal-target-app",
                                format!("在访达中显示「{target_name}」"),
                                Some(&icons::FOLDER_OPEN),
                                false,
                                t,
                                |s| {
                                    let msg =
                                        s.workbench.computer_use_pane.reveal_permission_target();
                                    s.show_toast(msg);
                                },
                            ))
                            .child(quiet_text_btn(
                                "settings-cu-copy-target-path",
                                "复制应用路径",
                                t.text_primary,
                                t,
                                move |s| {
                                    match pigcode_computer_use_native::write_system_clipboard(
                                        &copy_path_str,
                                    ) {
                                        Ok(()) => s.show_toast(format!(
                                            "已复制「{copy_name}」路径（在添加应用弹窗按 ⌘⇧G 可直接粘贴定位）"
                                        )),
                                        Err(err) => s.show_toast(format!("复制失败：{err}")),
                                    }
                                },
                            ))
                            .child(
                                text(target_path_str)
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .grow(1.0)
                                    .truncate(),
                            ),
                    );
            }
            #[cfg(not(target_os = "macos"))]
            {
                guide_col = guide_col
                    .child(
                        text("请点击上方「去授权」完成当前操作系统的辅助访问与屏幕采集授权，完成后页面会自动刷新。")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap(),
                    )
                    .child(
                        row()
                            .w_full()
                            .pt(4.0)
                            .gap(10.0)
                            .center_y()
                            .child(pill_secondary_btn(
                                "settings-cu-reveal-target-app",
                                format!("定位「{target_name}」"),
                                Some(&icons::FOLDER_OPEN),
                                false,
                                t,
                                |s| {
                                    let msg =
                                        s.workbench.computer_use_pane.reveal_permission_target();
                                    s.show_toast(msg);
                                },
                            ))
                            .child(quiet_text_btn(
                                "settings-cu-copy-target-path",
                                "复制应用路径",
                                t.text_primary,
                                t,
                                move |s| {
                                    match pigcode_computer_use_native::write_system_clipboard(
                                        &copy_path_str,
                                    ) {
                                        Ok(()) => s.show_toast(format!("已复制「{copy_name}」路径")),
                                        Err(err) => s.show_toast(format!("复制失败：{err}")),
                                    }
                                },
                            ))
                            .child(
                                text(target_path_str)
                                    .font(t.ty_small)
                                    .color(t.text_muted)
                                    .grow(1.0)
                                    .truncate(),
                            ),
                    );
            }

            perms_body = perms_body
                .child(hairline(t.hairline).w_full())
                .child(guide_col);
        }

        let perms_group =
            settings_group_section("系统权限", Some(perms_refresh_btn), perms_body, t)
                .key("settings-cu-perms-group");
        page = page.child(perms_group);
    }

    page
}
