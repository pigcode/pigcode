//! Dedicated `Settings → 浏览器控制` (`SettingsSection::BrowserUse`) and
//! `Settings → 桌面控制` (`SettingsSection::ComputerUse`) views.
//!
//! Strictly follows the flat hairline settings style while keeping
//! the default views ultra-clean and focused:
//! - Zero outer card boxes or nested bordered containers; all groups sit directly on `content_bg`.
//! - Only the 4–5 essential everyday controls appear by default; power-user / enterprise options
//!   (site permissions, remote CDP, managed Chrome binary, app Allow/Deny rules, kill-switch hotkey)
//!   stay 1 click away behind a quiet `高级设置` disclosure row.

use pigcode_browser_engine::{SitePermissionDecision, SitePermissionKind};
use pigcode_computer_use::{AllowDeny, PermissionState};
use pigcode_computer_use_native::OsPermissionKind;
use pigcode_protocol::{McpServerEntry, McpServerSource, McpTransport};
use rune::{Anim, Color, El, Transition, col, hairline, icon, row, text};
use rune_kit::{Placement, Switch, popover, scrim};

use crate::computer_use_pane::permission_state_label;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, pill_secondary_btn, quiet_badge, quiet_text_btn, section_header,
    settings_field_input, settings_flat_row, settings_group_header, status_dot_label,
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
    let bp = &state.workbench.browser_pane;
    let cef_ready = state.settings.cef_runtime_ready;

    if state.is_configuring_remote_host() {
        let remote_group = col()
            .key("settings-bu-remote-group")
            .w_full()
            .child(settings_group_header("远程主机开关", None, t))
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
                            "已在所选主机启用浏览器控制（Browser Use）"
                        } else {
                            "已在所选主机关闭浏览器控制（Browser Use）"
                        });
                    })
                    .build(&t.kit)
                    .key("settings-bu-master-toggle"),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "本机专属配置已隔离",
                "内置浏览器缓存、书签、Profile 与站点权限仅作用于本机主机；如需调整请将上方「当前配置主机」切换为本机。",
                quiet_badge("仅限本机", t.text_muted, t),
                t,
            ));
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

    let open_browser_btn = pill_secondary_btn(
        "settings-bu-open-pane-btn",
        "打开内置浏览器",
        Some(&icons::GLOBE),
        false,
        t,
        |s| {
            let home = s.settings.browser_homepage_edit.text.trim().to_owned();
            let url = if home.is_empty() {
                None
            } else {
                Some(crate::ui::workbench::normalize_browser_url(&home))
            };
            s.open_workbench_browser(url.as_deref());
        },
    );

    let default_browser_pill = build_inline_choice_pill(
        "settings-bu-default-browser",
        &[("内置浏览器", true), ("本机 Chrome", false)],
        state.settings.browser_route_agent_to_builtin,
        t,
        |s, use_builtin| {
            let prev = s.settings.browser_route_agent_to_builtin;
            s.settings.browser_route_agent_to_builtin = use_builtin;
            if let Err(err) = s.save_browser_settings_to_disk() {
                s.settings.browser_route_agent_to_builtin = prev;
                s.show_toast(err);
                return;
            }
            s.show_toast(if use_builtin {
                "默认浏览器已设为「内置浏览器 (CEF 156)」"
            } else {
                "默认浏览器已设为「本机 Chrome」"
            });
        },
    );

    let default_browser_desc = if cef_ready {
        "选择 Agent 网页操作默认使用的浏览器（内置 CEF 156 渲染引擎已就绪）"
    } else {
        "选择 Agent 网页操作默认使用的浏览器（内置 CEF 156 待安装，可优先使用本机 Chrome）"
    };

    let core_group = col()
        .key("settings-bu-core-group")
        .w_full()
        .child(settings_group_header("基本设置", None, t))
        .child(settings_flat_row(
            "启用浏览器控制",
            "启用 Browser Use 能力，使会话可以操作内置浏览器或本机 Chrome",
            Switch::new(bu_enabled)
                .flat()
                .label("启用浏览器控制")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:browser-use");
                    s.toggle_mcp_server("builtin:browser-use", next);
                    s.show_toast(if next {
                        "已启用浏览器控制（Browser Use）"
                    } else {
                        "已关闭浏览器控制（Browser Use）"
                    });
                })
                .build(&t.kit)
                .key("settings-bu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认浏览器",
            default_browser_desc,
            default_browser_pill,
            t,
        ));

    // ---- 浏览器数据（书签导入 / 清除缓存 / 清除全部数据） ----
    let bm_count = state.settings.browser_bookmarks.len();
    let bm_desc = match &state.settings.browser_bookmarks_status {
        Some(status) => status.clone(),
        None if bm_count > 0 => format!("已安全导入 {bm_count} 条外部书签（点击可直接打开）"),
        None => "只读导入本机 Chrome / Edge / Brave / Arc 书签（绝不触碰密码与 Cookie）".to_owned(),
    };
    let import_bm_btn = pill_secondary_btn(
        "settings-bu-import-bookmarks-btn",
        if bm_count > 0 {
            "重新导入"
        } else {
            "导入书签"
        },
        None,
        false,
        t,
        |s| s.import_system_browser_bookmarks(),
    );

    let clear_cache_btn = pill_secondary_btn(
        "settings-bu-clear-cache-btn",
        "清除缓存",
        None,
        false,
        t,
        |s| s.clear_builtin_browser_cache(),
    );

    let clear_all_btn = quiet_text_btn(
        "settings-bu-clear-all-data-btn",
        "清除数据",
        t.danger,
        t,
        |s| s.clear_all_builtin_browser_data(),
    );

    let mut data_group = col()
        .key("settings-bu-data-group")
        .w_full()
        .child(settings_group_header("浏览器数据", None, t))
        .child(settings_flat_row(
            "导入本机浏览器书签",
            bm_desc,
            import_bm_btn,
            t,
        ));

    if !state.settings.browser_bookmarks.is_empty() {
        let mut bm_strip = row()
            .key("settings-bu-bookmarks-list")
            .w_full()
            .pb(10.0)
            .gap(6.0)
            .wrap();
        for (idx, bm) in state.settings.browser_bookmarks.iter().take(6).enumerate() {
            let url = bm.url.clone();
            let short = if bm.title.chars().count() > 24 {
                format!("{}…", bm.title.chars().take(24).collect::<String>())
            } else {
                bm.title.clone()
            };
            bm_strip = bm_strip.child(quiet_text_btn(
                format!("settings-bu-bm-open-{idx}"),
                format!("{short} ({})", bm.source),
                t.text_secondary,
                t,
                move |s| s.open_workbench_browser(Some(&url)),
            ));
        }
        data_group = data_group.child(bm_strip);
    }

    data_group = data_group
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "清除内置浏览器缓存",
            "清除 HTTP 缓存、Code Cache 与 GPU 缓存，保留登录态和站点数据",
            clear_cache_btn,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "清除全部浏览器数据",
            "清除内置浏览器中的 Cookie、站点数据、缓存和浏览记录，操作不可恢复",
            clear_all_btn,
            t,
        ));

    // ---- 可折叠高级设置（Profile 模式、起始页、Chrome 远程调试、托管/远端 CDP、站点权限） ----
    let adv_open = state.settings.browser_advanced_open;
    let adv_toggle = build_advanced_disclosure(
        "settings-bu-advanced-toggle",
        adv_open,
        "高级设置（Profile、起始页、本机 Chrome 接入、远端 CDP 与站点权限）",
        t,
        |s| s.settings.browser_advanced_open = !s.settings.browser_advanced_open,
    );

    let mut page = col()
        .key("settings-browser-use-page")
        .w_full()
        .gap(20.0)
        .child(section_header(
            "浏览器控制",
            "管理内置浏览器（CEF 156）与本机 Chrome 自动化控制",
            Some(open_browser_btn),
            t,
        ))
        .child(core_group)
        .child(data_group)
        .child(adv_toggle);

    if adv_open {
        page = page.child(build_browser_advanced_group(state, bp, t, layer));
    }

    page
}

fn build_browser_advanced_group(
    state: &DesktopState,
    bp: &crate::browser_pane::BrowserPaneState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let profile_pill = build_inline_choice_pill(
        "settings-bu-profile-mode",
        &[("隔离无痕", false), ("共享登录态", true)],
        bp.shared_profile,
        t,
        |s, want_shared| {
            if s.workbench.browser_pane.shared_profile != want_shared {
                let prev = s.workbench.browser_pane.shared_profile;
                s.workbench.browser_pane.shared_profile = want_shared;
                if let Err(err) = s.save_browser_settings_to_disk() {
                    s.workbench.browser_pane.shared_profile = prev;
                    s.show_toast(err);
                    return;
                }
                s.show_toast(if want_shared {
                    "内置浏览器已切换为「共享登录态」Profile"
                } else {
                    "内置浏览器已切换为「隔离无痕」Profile"
                });
            }
        },
    );

    let local_chrome_ready = state.settings.local_chrome_devtools_ready;
    let local_chrome_control = row()
        .gap(10.0)
        .center_y()
        .child(status_dot_label(
            Some(if local_chrome_ready {
                t.success
            } else {
                t.text_muted
            }),
            if local_chrome_ready {
                "已就绪"
            } else {
                "未开启"
            },
            t.text_secondary,
            t,
        ))
        .child(quiet_text_btn(
            "settings-bu-copy-chrome-inspect",
            "复制开关地址",
            t.text_primary,
            t,
            |s| match pigcode_computer_use_native::write_system_clipboard(
                "chrome://inspect/#remote-debugging",
            ) {
                Ok(()) => s.show_toast(
                    "已复制 chrome://inspect/#remote-debugging，粘贴到 Chrome 地址栏开启即可",
                ),
                Err(err) => s.show_toast(format!("复制失败：{err}")),
            },
        ));

    let homepage_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(210.0),
            16.0,
            &state.settings.browser_homepage_edit,
            "内置浏览器默认起始网址",
            "https://www.baidu.com",
            t,
            |s| &mut s.settings.browser_homepage_edit,
        ))
        .child(quiet_text_btn(
            "settings-bu-save-home",
            "保存",
            t.text_primary,
            t,
            |s| {
                let raw = s.settings.browser_homepage_edit.text.trim().to_owned();
                let normalized = crate::ui::workbench::normalize_browser_url(if raw.is_empty() {
                    "https://www.baidu.com"
                } else {
                    &raw
                });
                s.settings.browser_homepage_edit.replace_text(&normalized);
                match s.save_browser_settings_to_disk() {
                    Ok(()) => s.show_toast(format!("默认起始网址已更新为 {normalized}")),
                    Err(err) => s.show_toast(err),
                }
            },
        ))
        .child(quiet_text_btn(
            "settings-bu-open-home",
            "打开",
            t.text_primary,
            t,
            |s| {
                let raw = s.settings.browser_homepage_edit.text.trim().to_owned();
                let url = crate::ui::workbench::normalize_browser_url(if raw.is_empty() {
                    "https://www.baidu.com"
                } else {
                    &raw
                });
                if let Err(err) = s.save_browser_settings_to_disk() {
                    s.show_toast(err);
                    return;
                }
                s.open_workbench_browser(Some(&url));
            },
        ));

    let managed_binary_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(220.0),
            16.0,
            &state.settings.browser_managed_binary_edit,
            "Chrome 可执行文件",
            "绝对路径（留空自动发现）",
            t,
            |s| &mut s.settings.browser_managed_binary_edit,
        ))
        .child(quiet_text_btn(
            "settings-bu-save-managed-binary",
            "保存",
            t.text_primary,
            t,
            |s| match s.save_browser_settings_to_disk() {
                Ok(()) => s.show_toast("托管 Chrome 路径已保存"),
                Err(err) => s.show_toast(err),
            },
        ));

    let remote_cdp_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(220.0),
            16.0,
            &state.settings.browser_remote_cdp_edit,
            "远端浏览器 CDP 地址",
            "https://browser.example",
            t,
            |s| &mut s.settings.browser_remote_cdp_edit,
        ))
        .child(quiet_text_btn(
            "settings-bu-save-connections",
            "保存",
            t.text_primary,
            t,
            |s| match s.save_browser_settings_to_disk() {
                Ok(()) => s.show_toast("远端 CDP 地址已保存"),
                Err(err) => s.show_toast(err),
            },
        ));

    let mut group = col()
        .key("settings-bu-advanced-group")
        .w_full()
        .child(settings_flat_row(
            "默认 Profile 模式",
            "隔离无痕用于自动化防污染；共享登录态用于人工接管登录与 2FA 复用",
            profile_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认启动网址",
            "支持裸域名（如 baidu.com）自动补全 https://，localhost 保留 http://",
            homepage_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "本机 Chrome 144+ 远程调试",
            "通过 /chrome 或 browser_attach_chrome 附着已登录标签页（需开启 chrome://inspect/#remote-debugging）",
            local_chrome_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "托管 Chrome 路径",
            "使用独立临时配置启动本机 Chrome / Edge / Brave / Arc，留空自动探测",
            managed_binary_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "远端 CDP 地址",
            "填写受信任远端浏览器调试地址，每次连接仍需人工审批确认",
            remote_cdp_control,
            t,
        ))
        .child(hairline(t.hairline).w_full());

    group = append_site_permissions_rows(group, state, t, layer);
    group
}

// ============================================================================
// Settings → 桌面控制 (Computer Use)
// ============================================================================

fn contains_cua_driver(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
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
        let mut remote_group = col()
            .key("settings-cu-remote-group")
            .w_full()
            .child(settings_group_header("远程主机开关", None, t))
            .child(settings_flat_row(
                "启用桌面控制",
                "控制当前所选远程主机是否启用 builtin:computer-use MCP 能力",
                Switch::new(cu_enabled)
                    .flat()
                    .label("启用桌面控制")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        let next = !s.is_builtin_mcp_enabled("builtin:computer-use");
                        s.toggle_mcp_server("builtin:computer-use", next);
                        s.show_toast(if next {
                            "已在所选主机启用桌面控制（Computer Use）"
                        } else {
                            "已在所选主机关闭桌面控制（Computer Use）"
                        });
                    })
                    .build(&t.kit)
                    .key("settings-cu-master-toggle"),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "本机专属配置已隔离",
                "系统辅助功能/屏幕录制权限、硬件急停快捷键与应用黑白名单仅作用于本机主机；如需管理请将上方「当前配置主机」切换为本机。",
                quiet_badge("仅限本机", t.text_muted, t),
                t,
            ));
        remote_group = append_external_cua_conflict_rows(remote_group, state, cu_enabled, t);
        return col()
            .key("settings-computer-use-page")
            .w_full()
            .gap(20.0)
            .child(section_header(
                "桌面控制",
                "管理所选远程主机的 Computer Use 能力开关",
                None,
                t,
            ))
            .child(remote_group);
    }

    let mut core_group = col()
        .key("settings-cu-core-group")
        .w_full()
        .child(settings_group_header("基本设置", None, t))
        .child(settings_flat_row(
            "启用桌面控制",
            "启用后可操控本机桌面应用、读取语义 UI 树与后台截图",
            Switch::new(cu_enabled)
                .flat()
                .label("启用桌面控制")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:computer-use");
                    s.toggle_mcp_server("builtin:computer-use", next);
                    s.show_toast(if next {
                        "已启用桌面控制（Computer Use）"
                    } else {
                        "已关闭桌面控制（Computer Use）"
                    });
                })
                .build(&t.kit)
                .key("settings-cu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "防自拍隐藏 Pigcode 窗口",
            "系统截屏时自动排除 Pigcode 自身窗口，避免 Agent 误点或递归截屏",
            Switch::new(cu_pane.exclude_self_from_capture)
                .flat()
                .label("防自拍隐藏 Pigcode 窗口")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.workbench
                        .computer_use_pane
                        .toggle_exclude_self_from_capture();
                })
                .build(&t.kit)
                .key("settings-cu-exclude-self-toggle"),
            t,
        ));
    core_group = append_external_cua_conflict_rows(core_group, state, cu_enabled, t);

    // ---- 系统权限（辅助功能 + 屏幕录制 + 输入监控） ----
    let (scr_st, ax_st, inp_st) = match &cu_pane.permissions {
        Some(p) => (p.screen_capture, p.accessibility, p.input_monitoring),
        None => (
            PermissionState::NotDetermined,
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
                status_dot_label(Some(t.success), "已授权", t.text_secondary, t)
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

    let mut perms_group = col()
        .key("settings-cu-perms-group")
        .w_full()
        .child(settings_group_header(
            "系统权限",
            Some(perms_refresh_btn),
            t,
        ))
        .child(settings_flat_row(
            "辅助功能 (Accessibility)",
            "用于读取应用 UI 元素与后台键鼠输入",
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
            "用于截取应用窗口画面与视觉定位",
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
                                let msg = s.workbench.computer_use_pane.reveal_permission_target();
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
                                let msg = s.workbench.computer_use_pane.reveal_permission_target();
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

        perms_group = perms_group
            .child(hairline(t.hairline).w_full())
            .child(guide_col);
    }

    // ---- 可折叠高级设置（默认策略、硬件急停快捷键、应用黑白名单、输入监控） ----
    let adv_open = state.settings.cu_advanced_open;
    let adv_toggle = build_advanced_disclosure(
        "settings-cu-advanced-toggle",
        adv_open,
        "高级设置（默认策略、硬件急停快捷键与应用黑白名单）",
        t,
        |s| s.settings.cu_advanced_open = !s.settings.cu_advanced_open,
    );

    let mut page = col()
        .key("settings-computer-use-page")
        .w_full()
        .gap(20.0)
        .child(section_header(
            "桌面控制",
            "管理本机桌面操控开关与系统级辅助权限",
            None,
            t,
        ))
        .child(core_group)
        .child(perms_group)
        .child(adv_toggle);

    if adv_open {
        let input_perm_control = perm_status_control(
            "settings-cu-grant-input",
            inp_st,
            OsPermissionKind::InputMonitoring,
        );
        page = page.child(build_computer_advanced_group(state, input_perm_control, t));
    }

    page
}

fn build_computer_advanced_group(
    state: &DesktopState,
    input_perm_control: El,
    t: &PigcodeTheme,
) -> El {
    let default_access_pill = build_inline_choice_pill(
        "settings-cu-default-access",
        &[
            ("允许（首次确认）", AllowDeny::Allow),
            ("默认拒绝", AllowDeny::Deny),
        ],
        state.settings.cu_config.default_app_access,
        t,
        |s, choice| {
            let prev = s.settings.cu_config.default_app_access;
            s.settings.cu_config.default_app_access = choice;
            if let Err(err) = s.save_computer_use_config_to_disk() {
                s.settings.cu_config.default_app_access = prev;
                s.show_toast(err);
                return;
            }
            s.show_toast("已保存默认应用控制策略并即时生效");
        },
    );

    let hotkey_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(160.0),
            16.0,
            &state.settings.cu_hotkey_edit,
            "紧急停止快捷键",
            "Ctrl+Shift+Esc",
            t,
            |s| &mut s.settings.cu_hotkey_edit,
        ))
        .child(quiet_text_btn(
            "settings-cu-save-hotkey",
            "保存",
            t.text_primary,
            t,
            |s| {
                let hk = s.settings.cu_hotkey_edit.text.trim().to_owned();
                if let Err(err) = crate::state_sync::validate_kill_switch_hotkey(&hk) {
                    s.show_toast(err);
                    return;
                }
                match s.save_computer_use_config_to_disk() {
                    Ok(()) => s.show_toast(format!("已更新硬件急停快捷键为 {hk}")),
                    Err(err) => s.show_toast(err),
                }
            },
        ));

    let allow_input_placeholder = if cfg!(target_os = "macos") {
        "如 com.apple.Notes"
    } else if cfg!(target_os = "windows") {
        "输入 AUMID 或应用名"
    } else {
        "如 org.gnome.Calculator.desktop"
    };

    let add_app_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(195.0),
            16.0,
            &state.settings.cu_allow_app_edit,
            "应用标识（Allow / Deny）",
            allow_input_placeholder,
            t,
            |s| &mut s.settings.cu_allow_app_edit,
        ))
        .child(pill_secondary_btn(
            "settings-cu-add-allow-app",
            "允许",
            None,
            false,
            t,
            |s| s.add_computer_use_app_rule(AllowDeny::Allow),
        ))
        .child(quiet_text_btn(
            "settings-cu-add-deny-app",
            "禁止",
            t.danger,
            t,
            |s| s.add_computer_use_app_rule(AllowDeny::Deny),
        ));

    let current_os_rules: Vec<(String, AllowDeny)> = {
        #[cfg(target_os = "macos")]
        {
            state
                .settings
                .cu_config
                .macos
                .bundle_ids
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect()
        }
        #[cfg(target_os = "windows")]
        {
            state
                .settings
                .cu_config
                .windows
                .aumids
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect()
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            state
                .settings
                .cu_config
                .linux
                .desktop_ids
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect()
        }
    };

    let mut group = col()
        .key("settings-cu-advanced-group")
        .w_full()
        .child(settings_flat_row(
            "默认应用访问策略",
            "写入 <profileDir>/computer-use.json 并实时生效；如存在企业策略则以企业策略优先",
            default_access_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "硬件急停快捷键",
            "按急停组合键可立即中断后台桌面动作",
            hotkey_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "输入监控 (Input Monitoring)",
            "可选：用于监听全局硬件急停组合键",
            input_perm_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "应用访问规则（Allow / Deny）",
            "终端、钥匙串、密码管理器与 Pigcode 自身永久硬阻断",
            add_app_control,
            t,
        ));

    for (app_id, decision) in current_os_rules {
        let remove_key = app_id.clone();
        let (badge_label, badge_fg) = match decision {
            AllowDeny::Allow => ("始终允许", t.success),
            AllowDeny::Deny => ("禁止访问", t.danger),
        };
        group = group.child(hairline(t.hairline).w_full()).child(
            row()
                .key(format!("settings-cu-app-row-{app_id}"))
                .w_full()
                .h(42.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(app_id)
                        .font(t.ty_cv_mono)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .child(quiet_badge(badge_label, badge_fg, t))
                .child(quiet_text_btn(
                    format!("settings-cu-rm-app-{remove_key}"),
                    "移除",
                    t.text_muted,
                    t,
                    move |s| s.remove_computer_use_app_rule(&remove_key),
                )),
        );
    }

    group
}

// ============================================================================
// Shared quiet hairline helpers
// ============================================================================

fn build_advanced_disclosure(
    key: &'static str,
    open: bool,
    label: &'static str,
    t: &PigcodeTheme,
    on_toggle: fn(&mut DesktopState),
) -> El {
    let chevron = if open {
        &icons::CHEVRON_DOWN
    } else {
        &icons::CHEVRON_RIGHT
    };
    col().w_full().child(hairline(t.hairline).w_full()).child(
        row()
            .key(key)
            .role("button")
            .label(label)
            .cursor(t.interactive_cursor())
            .w_full()
            .h(44.0)
            .px(4.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(Color::TRANSPARENT)
            .hover(t.hover)
            .press(t.selected)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(on_toggle)
            .child(icon(chevron, 13.0).color(t.text_muted))
            .child(text(label).font(t.ty_caption).color(t.text_secondary)),
    )
}

fn site_permission_kind_label(kind: SitePermissionKind) -> &'static str {
    match kind {
        SitePermissionKind::Camera => "摄像头",
        SitePermissionKind::Microphone => "麦克风",
        SitePermissionKind::Geolocation => "定位",
        SitePermissionKind::Notifications => "通知",
        SitePermissionKind::Clipboard => "剪贴板",
    }
}

fn append_site_permissions_rows(
    mut group: El,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let menu_open = state.settings.browser_perm_kind_menu_open;
    let anchor_key = "settings-bu-perm-kind-dd";
    let mut kind_dd = row()
        .key(anchor_key)
        .role("button")
        .label("选择站点权限类别")
        .cursor(t.interactive_cursor())
        .h(32.0)
        .px(11.0)
        .gap(6.0)
        .center_y()
        .radius(16.0)
        .fill(if menu_open { t.selected } else { t.content_bg })
        .border(0.5, t.control_border)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.settings.browser_perm_kind_menu_open = !s.settings.browser_perm_kind_menu_open;
        })
        .child(
            text(site_permission_kind_label(state.settings.browser_perm_kind))
                .font(t.ty_caption)
                .color(t.text_primary)
                .single_line(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
    if !menu_open {
        kind_dd = kind_dd.hover(t.hover).press(t.selected);
    }

    if menu_open {
        const KINDS: [SitePermissionKind; 5] = [
            SitePermissionKind::Camera,
            SitePermissionKind::Microphone,
            SitePermissionKind::Geolocation,
            SitePermissionKind::Notifications,
            SitePermissionKind::Clipboard,
        ];
        let mut body = col()
            .key("settings-bu-perm-kind-popover")
            .w(156.0)
            .padding(6.0)
            .gap(2.0);
        for (idx, kind) in KINDS.into_iter().enumerate() {
            let selected = state.settings.browser_perm_kind == kind;
            let mut item = row()
                .key(format!("settings-bu-perm-kind-opt-{idx}"))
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
                    s.settings.browser_perm_kind = kind;
                    s.settings.browser_perm_kind_menu_open = false;
                })
                .child(
                    text(site_permission_kind_label(kind))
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
            scrim::<DesktopState>("settings-bu-perm-kind-scrim", |s| {
                s.settings.browser_perm_kind_menu_open = false;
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

    let add_perm_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(175.0),
            16.0,
            &state.settings.browser_perm_origin_edit,
            "站点源地址",
            "https://example.com",
            t,
            |s| &mut s.settings.browser_perm_origin_edit,
        ))
        .child(kind_dd)
        .child(quiet_text_btn(
            "settings-bu-perm-allow",
            "允许",
            t.success,
            t,
            |s| s.set_browser_site_permission(SitePermissionDecision::Allow),
        ))
        .child(quiet_text_btn(
            "settings-bu-perm-deny",
            "拒绝",
            t.danger,
            t,
            |s| s.set_browser_site_permission(SitePermissionDecision::Deny),
        ));

    group = group.child(settings_flat_row(
        "站点设备与隐私权限",
        "由内置 CEF 156 PermissionHandler 实时执行；未配置站点默认拒绝",
        add_perm_control,
        t,
    ));

    for (idx, rule) in state
        .settings
        .browser_site_permissions
        .rules
        .iter()
        .enumerate()
    {
        let rm_origin = rule.origin.clone();
        let rm_kind = rule.permission;
        let (badge_label, badge_fg) = match rule.decision {
            SitePermissionDecision::Allow => ("允许", t.success),
            SitePermissionDecision::Deny => ("拒绝", t.danger),
            SitePermissionDecision::Ask => ("询问", t.text_secondary),
        };
        group = group.child(hairline(t.hairline).w_full()).child(
            row()
                .key(format!("settings-bu-perm-row-{idx}"))
                .w_full()
                .h(40.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(format!(
                        "{} · {}",
                        rule.origin,
                        site_permission_kind_label(rule.permission)
                    ))
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
                )
                .child(quiet_badge(badge_label, badge_fg, t))
                .child(quiet_text_btn(
                    format!("settings-bu-perm-rm-{idx}"),
                    "移除",
                    t.text_muted,
                    t,
                    move |s| s.remove_browser_site_permission(&rm_origin, rm_kind),
                )),
        );
    }

    group
}
