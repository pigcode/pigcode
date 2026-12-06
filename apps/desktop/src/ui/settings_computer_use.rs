//! `Settings → 桌面与浏览器` (`SettingsSection::ComputerUse`) view strictly following
//! `agents/desktop-settings-style.md` (ChatGPT 2026 flat hairline style):
//! - Zero outer bordered cards or nested card boxes; two flat hairline groups on `content_bg`.
//! - Aligns with Codex Desktop Computer Use settings (master switch, OS TCC permissions,
//!   Always-allow app rules, kill-switch hotkey, self-capture exclusion) and Orca built-in
//!   browser settings (CEF 156 status, isolated vs shared profile, agent browser routing, homepage).

use pigcode_browser_engine::{
    SitePermissionDecision, SitePermissionKind, discover_cef_sidecar_executable, probe_cef_runtime,
};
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
            if cfg!(target_os = "macos") {
                "按急停组合键可中断后台桌面动作。定向输入会核对目标窗口与前台归属"
            } else {
                "触碰物理鼠标或按下急停组合键时毫秒级中断桌面动作（不与普通 Esc 冲突）"
            },
            hotkey_control,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "应用访问规则（Allow / Deny）",
            "可为指定应用配置始终允许或显式禁止；终端、钥匙串、密码管理器与 Pigcode 自身永久硬阻断",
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
        None => "未找到配套 CEF 引擎，请安装 Pigcode 完整发布包".to_owned(),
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

    let local_chrome_ready = pigcode_host::computer_use::has_local_chrome_devtools_port();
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
            Some(200.0),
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
            t.text_secondary,
            t,
            |s| match s.save_browser_settings_to_disk() {
                Ok(()) => s.show_toast("已保存默认启动网址"),
                Err(error) => s.show_toast(error),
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
            "本机 Chrome 144+（远程调试接入）",
            "通过 /chrome 或 browser_attach_chrome 附着已登录标签页（需在 Chrome 打开 chrome://inspect/#remote-debugging）",
            local_chrome_control,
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
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "托管 Chrome",
            "使用独立临时配置，留空时自动发现系统安装的 Chrome / Edge / Brave / Arc。",
            row()
                .gap(8.0)
                .center_y()
                .child(settings_field_input(
                    Some(210.0),
                    16.0,
                    &state.settings.browser_managed_binary_edit,
                    "Chrome 可执行文件",
                    "可执行文件的绝对路径",
                    t,
                    |s| &mut s.settings.browser_managed_binary_edit,
                ))
                .child(quiet_text_btn(
                    "settings-bu-save-managed-binary",
                    "保存",
                    t.text_primary,
                    t,
                    |s| match s.save_browser_settings_to_disk() {
                        Ok(()) => s.show_toast("已保存托管 Chrome 路径"),
                        Err(error) => s.show_toast(error),
                    },
                )),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row("远端 CDP","填写受信任浏览器的地址。每次运行仍需批准连接并选择标签页。",row().gap(8.0).center_y()
            .child(settings_field_input(Some(220.0),16.0,&state.settings.browser_remote_cdp_edit,"远端浏览器 CDP 地址","https://browser.example",t,|s|&mut s.settings.browser_remote_cdp_edit))
            .child(quiet_text_btn("settings-bu-save-connections","保存连接设置",t.text_primary,t,|s|{match s.save_browser_settings_to_disk(){
                Ok(())=>s.show_toast("浏览器连接设置已保存"),Err(error)=>s.show_toast(error)
            }})),t))
        .child(hairline(t.hairline).w_full())
        .child(build_site_permissions_block(state, t))
        .child(hairline(t.hairline).w_full())
        .child(build_bookmarks_import_block(state, t));

    // Quick usage hint footer
    let footer_hint = row()
        .w_full()
        .pt(2.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SPARK, 13.0).color(t.text_muted))
        .child(
            text("快捷调用：输入框键入 `/computer`、`/browser`、`/chrome` 或 `$pigcode-computer-use` / `$pigcode-browser-use`，也可按 ⌘K 搜索打开。")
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

fn build_site_permissions_block(state: &DesktopState, t: &PigcodeTheme) -> El {
    let perm_kind_pill = build_inline_choice_pill(
        "settings-bu-perm-kind",
        &[
            ("摄像头", SitePermissionKind::Camera),
            ("麦克风", SitePermissionKind::Microphone),
            ("定位", SitePermissionKind::Geolocation),
            ("通知", SitePermissionKind::Notifications),
            ("剪贴板", SitePermissionKind::Clipboard),
        ],
        state.settings.browser_perm_kind,
        t,
        |s, kind| {
            s.settings.browser_perm_kind = kind;
        },
    );

    let add_controls = row()
        .gap(8.0)
        .center_y()
        .child(settings_field_input(
            Some(190.0),
            16.0,
            &state.settings.browser_perm_origin_edit,
            "站点源地址",
            "https://example.com",
            t,
            |s| &mut s.settings.browser_perm_origin_edit,
        ))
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

    let mut block = col()
        .key("settings-bu-site-permissions")
        .w_full()
        .child(settings_flat_row(
            "站点设备与隐私权限",
            "持久化到 browser-site-permissions.json，由内置 CEF 156 PermissionHandler 实时执行；未配置站点默认拒绝以保障安全",
            add_controls,
            t,
        ))
        .child(
            row()
                .w_full()
                .pb(10.0)
                .center_y()
                .gap(8.0)
                .child(text("权限类别").font(t.ty_caption).color(t.text_muted))
                .child(perm_kind_pill),
        );

    let rules = &state.settings.browser_site_permissions.rules;
    if !rules.is_empty() {
        let mut list = col().w_full().pb(8.0);
        for (idx, rule) in rules.iter().take(12).enumerate() {
            let origin_for_rm = rule.origin.clone();
            let perm_for_rm = rule.permission;
            let (badge_text, badge_color) = match rule.decision {
                SitePermissionDecision::Allow => ("允许", t.success),
                SitePermissionDecision::Deny => ("拒绝", t.danger),
                SitePermissionDecision::Ask => ("询问", t.text_muted),
            };
            list = list.child(
                row()
                    .key(format!("settings-bu-perm-rule-{idx}"))
                    .w_full()
                    .min_h(34.0)
                    .py(4.0)
                    .gap(12.0)
                    .center_y()
                    .child(
                        text(format!(
                            "{} · {}",
                            rule.origin,
                            rule.permission.display_label()
                        ))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                    )
                    .child(quiet_badge(badge_text, badge_color, t))
                    .child(quiet_text_btn(
                        format!("settings-bu-perm-rm-{idx}"),
                        "移除",
                        t.text_muted,
                        t,
                        move |s| s.remove_browser_site_permission(&origin_for_rm, perm_for_rm),
                    )),
            );
        }
        block = block.child(list);
    }
    block
}

fn build_bookmarks_import_block(state: &DesktopState, t: &PigcodeTheme) -> El {
    let count = state.settings.browser_bookmarks.len();
    let desc = match &state.settings.browser_bookmarks_status {
        Some(msg) => msg.clone(),
        None if count > 0 => format!("已保存 {count} 条外部浏览器书签（只读解析 Bookmarks JSON，不读取密码或 Cookie 库）"),
        None => "只读导入本机 Chrome / Edge / Brave / Arc 的 HTTP(S) 书签（绝不触碰加密密码与 Cookie 数据库）".to_owned(),
    };

    let import_btn = pill_secondary_btn(
        "settings-bu-import-bookmarks-btn",
        if count > 0 { "重新导入书签" } else { "导入外部书签" },
        Some(&icons::GLOBE),
        false,
        t,
        |s| s.import_system_browser_bookmarks(),
    );

    let mut block = col()
        .key("settings-bu-bookmarks-import")
        .w_full()
        .child(settings_flat_row(
            "外部浏览器书签导入",
            desc,
            import_btn,
            t,
        ));

    if !state.settings.browser_bookmarks.is_empty() {
        let mut strip = row()
            .w_full()
            .pb(10.0)
            .gap(8.0)
            .flex_wrap()
            .center_y();
        for (idx, bm) in state.settings.browser_bookmarks.iter().take(6).enumerate() {
            let target_url = bm.url.clone();
            strip = strip.child(quiet_text_btn(
                format!("settings-bu-bm-open-{idx}"),
                format!("{} ({})", bm.title, bm.source),
                t.text_secondary,
                t,
                move |s| s.open_workbench_browser(Some(&target_url)),
            ));
        }
        block = block.child(strip);
    }
    block
}
