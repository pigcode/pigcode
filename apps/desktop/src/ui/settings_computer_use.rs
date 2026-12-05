//! `Settings → 桌面与浏览器` (`SettingsSection::ComputerUse`) view strictly following
//! `agents/desktop-settings-style.md` (ChatGPT 2026 flat hairline style):
//! - Zero outer bordered cards or nested card boxes; two flat hairline groups on `content_bg`.
//! - Aligns with Codex Desktop Computer Use settings (master switch, OS TCC permissions,
//!   Always-allow app rules, kill-switch hotkey, self-capture exclusion) and Orca built-in
//!   browser settings (CEF 156 status, isolated vs shared profile, agent browser routing, homepage).

use pigcode_browser_engine::{discover_cef_sidecar_executable, probe_cef_runtime};
use pigcode_computer_use::{AllowDeny, PermissionState};
use pigcode_computer_use_native::OsPermissionKind;
use rune::{El, col, hairline, icon, row, text};
use rune_kit::Switch;

use crate::computer_use_pane::permission_state_label;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, pill_secondary_btn, quiet_badge, quiet_text_btn, section_header,
    settings_field_input, settings_flat_row, settings_group_header, status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

pub fn build_computer_use_section(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cu_enabled = state.is_builtin_mcp_enabled("builtin:computer-use");
    let bu_enabled = state.is_builtin_mcp_enabled("builtin:browser-use");
    let cu_pane = &state.workbench.computer_use_pane;
    let bp = &state.workbench.browser_pane;
    let cef_probe = probe_cef_runtime();
    let cef_bin = discover_cef_sidecar_executable();

    let cu_group_right = row()
        .gap(12.0)
        .center_y()
        .child(status_dot_label(
            Some(if cu_enabled { t.success } else { t.text_muted }),
            if cu_enabled { "已启用" } else { "未启用" },
            t.text_secondary,
            t,
        ))
        .child(pill_secondary_btn(
            "settings-cu-open-pane-btn",
            "打开桌面接管",
            Some(&icons::LAPTOP),
            false,
            t,
            |s| s.open_workbench_computer_use(),
        ));

    let bu_group_right = row()
        .gap(12.0)
        .center_y()
        .child(status_dot_label(
            Some(if bu_enabled { t.success } else { t.text_muted }),
            if bu_enabled { "已启用" } else { "未启用" },
            t.text_secondary,
            t,
        ))
        .child(pill_secondary_btn(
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
        ));

    // ------------------------------------------------------------------------
    // Group 1: Computer Use (桌面接管)
    // ------------------------------------------------------------------------
    let (scr_st, ax_st, inp_st) = match &cu_pane.permissions {
        Some(p) => (p.screen_capture, p.accessibility, p.input_injection),
        None => (
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
        ),
    };

    let perm_action =
        |key: &'static str, label: &'static str, st: PermissionState, kind: OsPermissionKind| {
            let dot = match st {
                PermissionState::Granted | PermissionState::NotApplicable => t.success,
                PermissionState::Denied => t.danger,
                PermissionState::NotDetermined => t.text_muted,
            };
            let needs_grant = !matches!(
                st,
                PermissionState::Granted | PermissionState::NotApplicable
            );
            let mut r = row().gap(6.0).center_y().child(status_dot_label(
                Some(dot),
                format!("{label}：{}", permission_state_label(st)),
                if needs_grant {
                    t.text_primary
                } else {
                    t.text_secondary
                },
                t,
            ));
            if needs_grant {
                r = r.child(quiet_text_btn(
                    key,
                    "去授权",
                    t.primary_bg,
                    t,
                    move |s| {
                        let msg = s.workbench.computer_use_pane.request_permission(kind);
                        s.show_toast(msg);
                        s.workbench.computer_use_pane.refresh_environment();
                    },
                ));
            }
            r
        };

    let perms_refresh_btn = quiet_text_btn(
        "settings-cu-refresh-perms",
        "重新检测",
        t.text_secondary,
        t,
        |s| s.workbench.computer_use_pane.refresh_environment(),
    );

    let perms_strip = row()
        .w_full()
        .pb(12.0)
        .gap(20.0)
        .center_y()
        .flex_wrap()
        .child(perm_action(
            "settings-cu-grant-screen",
            "录屏",
            scr_st,
            OsPermissionKind::ScreenCapture,
        ))
        .child(perm_action(
            "settings-cu-grant-ax",
            "辅助功能",
            ax_st,
            OsPermissionKind::Accessibility,
        ))
        .child(perm_action(
            "settings-cu-grant-input",
            "输入监控",
            inp_st,
            OsPermissionKind::InputMonitoring,
        ));

    let default_access_pill = build_inline_choice_pill(
        "settings-cu-default-access",
        &[
            ("允许（首次确认）", AllowDeny::Allow),
            ("默认拒绝", AllowDeny::Deny),
        ],
        state.settings.cu_config.default_app_access,
        t,
        |s, choice| {
            s.settings.cu_config.default_app_access = choice;
            s.save_computer_use_settings_to_disk();
            s.show_toast("已保存默认应用控制策略并即时生效");
        },
    );

    let hotkey_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(168.0),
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
                s.save_computer_use_settings_to_disk();
                s.show_toast("已更新急停快捷键配置");
            },
        ));

    let allow_input_placeholder = if cfg!(target_os = "macos") {
        "如 com.apple.Notes"
    } else if cfg!(target_os = "windows") {
        "输入 AUMID 或应用名"
    } else {
        "如 org.gnome.Calculator.desktop"
    };

    let allow_add_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(210.0),
            16.0,
            &state.settings.cu_allow_app_edit,
            "始终允许的应用标识",
            allow_input_placeholder,
            t,
            |s| &mut s.settings.cu_allow_app_edit,
        ))
        .child(pill_secondary_btn(
            "settings-cu-add-allow-app",
            "添加",
            None,
            false,
            t,
            |s| s.add_computer_use_allow_app(),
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

    let mut cu_group = col()
        .key("settings-cu-group")
        .w_full()
        .child(settings_group_header(
            "Computer Use（桌面接管）",
            Some(cu_group_right),
            t,
        ))
        .child(settings_flat_row(
            "启用桌面接管能力（builtin:computer-use）",
            "允许 Agent 通过 /computer 命令或 $pigcode-computer-use 调用 Appshot、语义 AX 与受控键鼠操作",
            Switch::new(cu_enabled)
                .flat()
                .label("启用桌面接管能力")
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:computer-use");
                    s.toggle_mcp_server("builtin:computer-use", next);
                    s.show_toast(if next {
                        "已启用 Computer Use（桌面接管）"
                    } else {
                        "已停用 Computer Use（桌面接管）"
                    });
                })
                .build(&t.kit)
                .key("settings-cu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "本机系统权限",
            "macOS 需授予录屏与辅助功能权限；高危操作仍由主机审批网关强制拦截确认",
            perms_refresh_btn,
            t,
        ))
        .child(perms_strip)
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认应用访问策略",
            "写入 <profileDir>/computer-use.json 并实时生效；如存在企业 requirements.toml 则以企业策略优先",
            default_access_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "防自拍隐藏 Pigcode 窗口",
            "调用系统窗口采集排除 API，防止 Agent 截屏或点击到 Pigcode 自身造成递归",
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
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "硬件急停快捷键",
            "触碰物理鼠标或按下急停组合键时毫秒级中断桌面动作（不与普通 Esc 冲突）",
            hotkey_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "始终允许的应用（Always allow）",
            "已加入列表的非高危应用可免去首次确认；终端、钥匙串、密码管理器与 Pigcode 自身永久硬阻断",
            allow_add_control,
            t,
        ));

    if !current_os_rules.is_empty() {
        let mut list = col().w_full().pb(8.0).gap(4.0);
        for (app_id, decision) in current_os_rules {
            let remove_key = app_id.clone();
            let badge_label = match decision {
                AllowDeny::Allow => "始终允许",
                AllowDeny::Deny => "已禁止",
            };
            list = list.child(
                row()
                    .w_full()
                    .h(34.0)
                    .px(4.0)
                    .gap(8.0)
                    .center_y()
                    .child(
                        text(app_id)
                            .font(t.ty_cv_mono)
                            .color(t.text_primary)
                            .grow(1.0)
                            .truncate(),
                    )
                    .child(quiet_badge(badge_label, t.text_secondary, t))
                    .child(quiet_text_btn(
                        format!("settings-cu-rm-app-{remove_key}"),
                        "移除",
                        t.danger,
                        t,
                        move |s| s.remove_computer_use_app_rule(&remove_key),
                    )),
            );
        }
        cu_group = cu_group.child(list);
    }

    // ------------------------------------------------------------------------
    // Group 2: Built-in Browser (Browser Use & CEF 156)
    // ------------------------------------------------------------------------
    let cef_ready = cef_bin.is_some() && cef_probe.cef_feature_compiled;
    let cef_desc = match &cef_bin {
        Some(path) => {
            let rendered = path.display().to_string();
            let short = std::env::var("HOME")
                .ok()
                .and_then(|h| rendered.strip_prefix(&h).map(|rest| format!("~{rest}")))
                .unwrap_or(rendered);
            format!("已就绪（proprietary_codecs=false · 零端口 CDP）：{short}")
        }
        None => {
            "未检测到已安装引擎，请运行 ./apps/cef-sidecar/scripts/install-local.sh 安装 CEF 156"
                .to_owned()
        }
    };

    let profile_pill = build_inline_choice_pill(
        "settings-bu-profile-mode",
        &[("隔离无痕", false), ("共享登录态", true)],
        bp.shared_profile,
        t,
        |s, shared| {
            if s.workbench.browser_pane.shared_profile != shared {
                s.workbench.browser_pane.toggle_profile();
            }
            s.save_computer_use_settings_to_disk();
            s.show_toast(if shared {
                "内置浏览器已切换至共享 Profile（复用登录态与人工接管）"
            } else {
                "内置浏览器已切换至隔离无痕 Profile"
            });
        },
    );

    let homepage_control = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(220.0),
            16.0,
            &state.settings.browser_homepage_edit,
            "内置浏览器默认起始网址",
            "https://www.baidu.com",
            t,
            |s| &mut s.settings.browser_homepage_edit,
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
                s.save_computer_use_settings_to_disk();
                s.open_workbench_browser(Some(&url));
            },
        ));

    let bu_group = col()
        .key("settings-bu-group")
        .w_full()
        .child(settings_group_header(
            "内置浏览器（Browser Use & CEF 156）",
            Some(bu_group_right),
            t,
        ))
        .child(settings_flat_row(
            "启用内置浏览器控制（builtin:browser-use）",
            "允许 Agent 通过 /browser 命令或 $pigcode-browser-use 驱动内置 Chromium、获取 AX 快照、录制 SKILL.md 并支持人工接管登录",
            Switch::new(bu_enabled)
                .flat()
                .label("启用内置浏览器控制")
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| {
                    let next = !s.is_builtin_mcp_enabled("builtin:browser-use");
                    s.toggle_mcp_server("builtin:browser-use", next);
                    s.show_toast(if next {
                        "已启用 Browser Use（内置浏览器控制）"
                    } else {
                        "已停用 Browser Use（内置浏览器控制）"
                    });
                })
                .build(&t.kit)
                .key("settings-bu-master-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "Chromium (CEF 156) 渲染引擎",
            cef_desc,
            status_dot_label(
                Some(if cef_ready { t.success } else { t.warning }),
                if cef_ready { "已安装" } else { "待安装" },
                t.text_secondary,
                t,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认浏览器 Profile 模式",
            "隔离无痕用于自动化调研防污染；共享登录态用于人工接管登录、2FA 与验证码后交还 Agent",
            profile_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "Agent 网页任务优先使用内置浏览器",
            "开启后网页操作优先走零端口 CDP 内置 CEF，不抢占系统外部浏览器焦点（保留原生 Computer Use 给桌面应用）",
            Switch::new(state.settings.browser_route_agent_to_builtin)
                .flat()
                .label("Agent 网页任务优先使用内置浏览器")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.browser_route_agent_to_builtin =
                        !s.settings.browser_route_agent_to_builtin;
                    s.save_computer_use_settings_to_disk();
                    s.show_toast(if s.settings.browser_route_agent_to_builtin {
                        "已开启：Agent 网页任务优先使用内置浏览器"
                    } else {
                        "已关闭：Agent 网页任务不再强制路由到内置浏览器"
                    });
                })
                .build(&t.kit)
                .key("settings-bu-route-toggle"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "默认启动网址",
            "输入裸域名（如 baidu.com）自动补全 https://，localhost 保留 http://",
            homepage_control,
            t,
        ));

    // Quick usage hint footer
    let footer_hint = row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SPARK, 13.0).color(t.text_muted))
        .child(
            text("快捷调用：输入框键入 `/computer`、`/browser` 或 `$pigcode-computer-use` / `$pigcode-browser-use`，也可按 ⌘K 搜索打开。")
                .font(t.ty_small)
                .color(t.text_muted)
                .wrap(),
        );

    col()
        .key("settings-computer-use-page")
        .w_full()
        .gap(22.0)
        .child(section_header(
            "桌面与浏览器",
            "配置当前主机的 Computer Use 桌面接管策略、系统权限与内置浏览器",
            None,
            t,
        ))
        .child(cu_group)
        .child(bu_group)
        .child(footer_hint)
}
