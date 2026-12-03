//! Dedicated `Settings → 账号` Master-Detail page (`cc-switch` + Orca inspired,
//! strictly adhering to `agents/desktop-settings-style.md` flat hairline language):
//! - Top page header (`账号`) + subtitle + trailing `刷新` pill button.
//! - Left Master pane (`w(236.0)` + `0.5px` vertical hairline): `AI 系列` (`Claude 账号` / `Codex 账号`)
//!   with official brand icon, active account label subtitle, and auth status dot.
//! - Right Detail pane (independently scrollable):
//!   - Header (`Claude 账号池` / `Codex 账号池`) + `+ 登录新账号` & `+ 添加供应商`.
//!   - Active OAuth login inline strip (`打开登录页` / `复制登录链接` / `user_code` / `取消`).
//!   - Flat hairline account rows (click any row to hot-swap active default immediately).
//!   - Inline flat `cc-switch` API Gateway editor with one-click provider preset templates.
//!   - Quiet cross-link footer (`前往 Agent 绑定实例 →`).

use pigcode_protocol::{
    AccountAuthState, AccountFamily, AccountSignInPhase, AccountSignInStatusResult,
    AgentAccountKind, AgentAccountSummary,
};
use rune::{Color, El, ScrollSpec, Tx, col, el, hairline, icon, row, text};

use crate::host_bridge::open_external_https_url;
use crate::state::{DesktopState, SettingsSection};
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_badge, quiet_text_btn, settings_field_input, settings_flat_row, settings_group_header,
    settings_secure_field_input, status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

pub fn build_accounts_section(state: &DesktopState, t: &PigcodeTheme, _layer: &mut Vec<El>) -> El {
    let selected_family = state.settings.selected_account_family;

    let left_pane = build_accounts_master_pane(state, selected_family, t);
    let right_content = build_account_pool_pane(state, selected_family, t);

    let agent_link_footer = col()
        .w_full()
        .pt(8.0)
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .w_full()
                .py(12.0)
                .gap(12.0)
                .center_y()
                .child(
                    text("需要为特定 Agent 实例固定绑定某一个账号？")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(quiet_text_btn(
                    "accounts-goto-agents",
                    "前往 Agent 绑定实例 →",
                    t.text_secondary,
                    t,
                    |s| s.open_settings(SettingsSection::Agents),
                )),
        );

    let right_pane = col()
        .key("settings-accounts-detail-scroll")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .pl(24.0)
        .pr(6.0)
        .pt(14.0)
        .pb(32.0)
        .gap(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(right_content)
        .child(agent_link_footer);

    let body = row()
        .key("settings-accounts-master-detail")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(left_pane)
        .child(el().w(0.5).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    let top_header = row()
        .w_full()
        .pb(14.0)
        .center_y()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(text("账号").font(t.ty_page_title).color(t.text_primary))
                .child(
                    text(
                        "管理当前主机上各 AI 系列的 OAuth 登录态与第三方兼容 API 供应商，点击行即可热切换默认账号",
                    )
                    .font(t.ty_caption)
                    .color(t.text_secondary),
                ),
        )
        .child(pill_secondary_btn(
            "settings-accounts-refresh",
            "刷新",
            Some(&icons::REFRESH),
            false,
            t,
            |s| s.refresh_account_pool(),
        ));

    col()
        .key("settings-accounts-page")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(top_header)
        .child(hairline(t.hairline).w_full())
        .child(body)
}

fn build_accounts_master_pane(
    state: &DesktopState,
    selected_family: AccountFamily,
    t: &PigcodeTheme,
) -> El {
    let claude_row = build_family_master_row(
        state,
        AccountFamily::Claude,
        "Claude 账号",
        "claude",
        "claude",
        "Claude Code",
        selected_family == AccountFamily::Claude,
        t,
    );
    let codex_row = build_family_master_row(
        state,
        AccountFamily::Codex,
        "Codex 账号",
        "acp",
        "codex",
        "Codex",
        selected_family == AccountFamily::Codex,
        t,
    );

    col()
        .key("settings-accounts-master-pane")
        .w(236.0)
        .h_full()
        .min_h(0.0)
        .pr(12.0)
        .pt(12.0)
        .gap(2.0)
        .child(
            el().px(8.0)
                .pb(4.0)
                .child(text("AI 系列").font(t.ty_small).color(t.text_muted)),
        )
        .child(claude_row)
        .child(codex_row)
}

#[allow(clippy::too_many_arguments)]
fn build_family_master_row(
    state: &DesktopState,
    family: AccountFamily,
    label: &'static str,
    brand_agent_id: &'static str,
    brand_inst_id: &'static str,
    brand_name: &'static str,
    selected: bool,
    t: &PigcodeTheme,
) -> El {
    let fam_state = state.settings.account_pool.families.get(&family);
    let saved_count = fam_state.map_or(0, |f| f.accounts.len());
    let active_acct = fam_state.and_then(|f| {
        f.active_account_id
            .as_deref()
            .and_then(|aid| f.accounts.iter().find(|a| a.id == aid))
    });
    let active_summary = active_acct
        .map(|a| a.label.clone())
        .unwrap_or_else(|| "系统默认".into());
    let active_auth_state = active_acct
        .map(|a| a.auth_state)
        .or_else(|| fam_state.map(|f| f.system_default.auth_state))
        .unwrap_or(AccountAuthState::Unknown);
    let (auth_dot, _) = auth_state_indicator(active_auth_state, t);

    let key = match family {
        AccountFamily::Claude => "accounts-master-claude",
        AccountFamily::Codex => "accounts-master-codex",
    };

    let mut r = row()
        .key(key)
        .role("button")
        .label(label)
        .cursor(t.interactive_cursor())
        .w_full()
        .min_h(44.0)
        .px(8.0)
        .py(6.0)
        .gap(9.0)
        .center_y()
        .radius(8.0)
        .fill(if selected {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_account_family(family);
        })
        .child(icons::agent_brand_icon(
            brand_agent_id,
            Some(brand_inst_id),
            brand_name,
            16.0,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(label)
                        .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                        .color(t.text_primary)
                        .truncate(),
                )
                .child(
                    row()
                        .gap(5.0)
                        .center_y()
                        .child(el().size(5.5, 5.5).radius(3.0).fill(auth_dot).a11y_hidden())
                        .child(
                            text(active_summary)
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate(),
                        ),
                ),
        )
        .child(
            el().px(6.0)
                .py(1.0)
                .radius(5.0)
                .fill(if selected { t.content_bg } else { t.field_bg })
                .child(
                    text(format!("{}", 1 + saved_count))
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );
    if !selected {
        r = r.hover(t.hover).press(t.selected);
    }
    instant_interactive(r)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaudeGatewayPreset {
    Glm,
    MiniMax,
    OpenRouter,
    Anthropic,
    Custom,
}

impl ClaudeGatewayPreset {
    fn from_id(id: &str) -> Self {
        match id {
            "glm" => Self::Glm,
            "minimax" => Self::MiniMax,
            "openrouter" => Self::OpenRouter,
            "anthropic" => Self::Anthropic,
            _ => Self::Custom,
        }
    }

    const fn as_id(self) -> &'static str {
        match self {
            Self::Glm => "glm",
            Self::MiniMax => "minimax",
            Self::OpenRouter => "openrouter",
            Self::Anthropic => "anthropic",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodexGatewayPreset {
    OpenAi,
    Custom,
}

impl CodexGatewayPreset {
    fn from_id(id: &str) -> Self {
        match id {
            "openai" => Self::OpenAi,
            _ => Self::Custom,
        }
    }

    const fn as_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Custom => "custom",
        }
    }
}

pub fn build_account_pool_pane(
    state: &DesktopState,
    family: AccountFamily,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let pool = &state.settings.account_pool;
    let family_state = pool.families.get(&family);

    let (title, subtitle, brand_agent_id, brand_inst_id, brand_name) = match family {
        AccountFamily::Claude => (
            "Claude 账号池",
            "管理 OAuth 登录态与第三方兼容 API 供应商，点击行立即热切换默认账号",
            "claude",
            "claude",
            "Claude Code",
        ),
        AccountFamily::Codex => (
            "Codex 账号池",
            "管理 ChatGPT OAuth 登录态与 OpenAI / 兼容 API 供应商，点击行立即切换",
            "acp",
            "codex",
            "Codex",
        ),
    };

    let actions = row()
        .gap(8.0)
        .center_y()
        .child(pill_secondary_btn(
            "account-pool-oauth-start",
            "+ 登录新账号",
            None,
            false,
            t,
            move |s| s.start_account_sign_in(family, None, None),
        ))
        .child(pill_primary_btn(
            "account-pool-gateway-add",
            "+ 添加供应商",
            t,
            move |s| s.open_api_gateway_create(family),
        ));

    let header = row()
        .key(format!("account-pool-header-{family:?}"))
        .w_full()
        .center_y()
        .gap(12.0)
        .child(icons::agent_brand_icon(
            brand_agent_id,
            Some(brand_inst_id),
            brand_name,
            22.0,
            t,
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(text(title).font(t.ty_page_title).color(t.text_primary))
                .child(
                    text(subtitle)
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                ),
        )
        .child(actions);

    let mut pane = col()
        .key(format!("account-pool-pane-{family:?}"))
        .w_full()
        .gap(18.0)
        .child(header);

    if let Some(err) = &pool.error {
        pane = pane.child(
            row()
                .key("account-pool-error")
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.danger.alpha(0.5))
                .child(icon(&icons::ALERT_CIRCLE, 14.0).color(t.danger))
                .child(
                    text(err.clone())
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap()
                        .grow(1.0),
                ),
        );
    }

    if let Some(login) = pool.active_login.as_ref().filter(|l| l.family == family) {
        pane = pane.child(build_active_oauth_strip(login, t));
    }

    let total_count = 1 + family_state.map_or(0, |f| f.accounts.len());
    let mut accounts_group = col()
        .key("account-pool-list")
        .w_full()
        .child(settings_group_header(
            format!("可用账号（{total_count}）"),
            Some(
                text("点击行立即设为默认账号")
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
            t,
        ));

    // Row 0: Non-deletable System Default
    let active_id = family_state.and_then(|f| f.active_account_id.as_deref());
    let sys_active = active_id.is_none();
    let sys_auth_state =
        family_state.map_or(AccountAuthState::Unknown, |f| f.system_default.auth_state);
    let (sys_dot, sys_auth_label) = auth_state_indicator(sys_auth_state, t);
    let default_hint = match family {
        AccountFamily::Claude => "~/.claude",
        AccountFamily::Codex => "~/.codex",
    };
    let mut sys_sub_parts = Vec::new();
    if let Some(f) = family_state {
        if let Some(email) = &f.system_default.email {
            sys_sub_parts.push(email.clone());
        }
        if let Some(plan) = &f.system_default.plan {
            sys_sub_parts.push(plan.clone());
        }
        let hint = f
            .system_default
            .config_dir_hint
            .as_deref()
            .unwrap_or(default_hint);
        sys_sub_parts.push(hint.to_owned());
        if let Some(detail) = &f.system_default.detail
            && sys_sub_parts.len() < 3
        {
            sys_sub_parts.push(detail.clone());
        }
    } else {
        sys_sub_parts.push(format!("沿用本机 {default_hint} 默认配置"));
    }

    let mut sys_title = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(text("系统默认").font(t.ty_ui_medium).color(t.text_primary))
        .child(quiet_badge("本机默认", t.text_muted, t));
    if sys_active {
        sys_title = sys_title.child(quiet_badge("当前默认", t.text_primary, t));
    }

    let mut sys_row = row()
        .key("account-row-system-default")
        .role("button")
        .label("切换到系统默认账号")
        .cursor(cursor)
        .w_full()
        .min_h(58.0)
        .px(10.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(if sys_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_account(family, None);
        })
        .child(build_active_radio(sys_active, t))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(sys_title)
                .child(
                    text(sys_sub_parts.join(" · "))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                ),
        )
        .child(status_dot_label(
            Some(sys_dot),
            sys_auth_label,
            t.text_secondary,
            t,
        ));
    if !sys_active {
        sys_row = sys_row.hover(t.hover).press(t.selected);
    }
    accounts_group = accounts_group.child(el().py(4.0).child(instant_interactive(sys_row)));

    // Saved Isolated OAuth + API Gateway rows
    if let Some(f_state) = family_state {
        for acct in &f_state.accounts {
            accounts_group = accounts_group.child(hairline(t.hairline).w_full());
            let is_active = active_id == Some(acct.id.as_str());
            accounts_group = accounts_group.child(
                el().py(4.0)
                    .child(build_saved_account_row(state, family, acct, is_active, t)),
            );
        }
    }

    if family_state.is_none_or(|f| f.accounts.is_empty()) {
        accounts_group = accounts_group
            .child(hairline(t.hairline).w_full())
            .child(
                row()
                    .key("account-pool-empty-hint")
                    .w_full()
                    .py(16.0)
                    .px(6.0)
                    .gap(8.0)
                    .center_y()
                    .child(icon(&icons::SPARK, 14.0).color(t.text_muted))
                    .child(
                        text("还没有保存其他账号或供应商。点击右上角「+ 登录新账号」隔离登录多个 OAuth 账号，或点击「+ 添加供应商」配置第三方 API 网关。")
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .wrap()
                            .grow(1.0),
                    ),
            );
    }

    pane = pane.child(accounts_group);

    if pool.api_gateway_draft.open && pool.api_gateway_draft.family == family {
        pane = pane.child(build_api_gateway_editor(state, family, t));
    }

    pane
}

fn build_active_radio(active: bool, t: &PigcodeTheme) -> El {
    let mut ring = el().size(16.0, 16.0).radius(8.0).center().border(
        if active { 1.5 } else { 1.0 },
        if active {
            t.primary_bg
        } else {
            t.control_border
        },
    );
    if active {
        ring = ring.child(el().size(8.0, 8.0).radius(4.0).fill(t.primary_bg));
    }
    ring
}

fn build_active_oauth_strip(login: &AccountSignInStatusResult, t: &PigcodeTheme) -> El {
    let (dot_color, phase_label) = match login.phase {
        AccountSignInPhase::Starting => (t.warning, "正在初始化登录会话…"),
        AccountSignInPhase::AwaitingBrowser => (t.warning, "等待浏览器完成授权…"),
        AccountSignInPhase::Succeeded => (t.success, "登录成功，已写入账号池"),
        AccountSignInPhase::Failed => (t.danger, "登录失败"),
        AccountSignInPhase::Cancelled => (t.text_muted, "已取消登录"),
    };
    let in_progress = matches!(
        login.phase,
        AccountSignInPhase::Starting | AccountSignInPhase::AwaitingBrowser
    );

    let mut top_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(status_dot_label(
            Some(dot_color),
            phase_label,
            t.text_primary,
            t,
        ));

    if let Some(code) = login
        .user_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let code_copy = code.to_owned();
        top_row = top_row.child(instant_interactive(
            row()
                .key("account-oauth-user-code")
                .role("button")
                .label(format!("复制验证码 {code}"))
                .cursor(t.interactive_cursor())
                .h(24.0)
                .px(8.0)
                .gap(5.0)
                .center_y()
                .radius(6.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&code_copy);
                    s.show_toast("已复制设备验证码");
                })
                .child(
                    text(format!("验证码 {code}"))
                        .font(t.ty_mono)
                        .color(t.text_primary),
                )
                .child(icon(&icons::COPY, 11.0).color(t.text_muted)),
        ));
    }

    let mut actions = row().gap(6.0).center_y().flex_wrap();
    if let Some(url) = login
        .auth_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        let url_open = url.to_owned();
        let url_copy = url.to_owned();
        actions = actions
            .child(pill_primary_btn(
                "account-oauth-open-browser",
                "打开登录页",
                t,
                move |s| {
                    if let Err(err) = open_external_https_url(&url_open) {
                        s.show_toast(err);
                    }
                },
            ))
            .child(instant_interactive(
                row()
                    .key("account-oauth-copy-url")
                    .role("button")
                    .label("复制登录链接")
                    .cursor(t.interactive_cursor())
                    .h(32.0)
                    .px(12.0)
                    .gap(6.0)
                    .center_y()
                    .radius(16.0)
                    .fill(t.content_bg)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                        tx.copy(&url_copy);
                        s.show_toast("已复制登录链接");
                    })
                    .child(icon(&icons::COPY, 13.0).color(t.text_secondary))
                    .child(
                        text("复制登录链接")
                            .font(t.ty_caption)
                            .color(t.text_primary),
                    ),
            ));
    }
    if in_progress {
        actions = actions.child(quiet_text_btn(
            "account-oauth-refresh",
            "刷新状态",
            t.text_secondary,
            t,
            |s| s.poll_account_sign_in_status_now(),
        ));
    }
    actions = actions.child(quiet_text_btn(
        "account-oauth-cancel",
        if in_progress { "取消" } else { "关闭" },
        t.text_secondary,
        t,
        |s| s.cancel_account_sign_in(),
    ));

    let mut box_col = col()
        .key("account-oauth-strip")
        .w_full()
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .radius(10.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(top_row);

    if let Some(msg) = login
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        box_col = box_col.child(
            text(msg.to_owned())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    }

    box_col.child(actions)
}

fn build_saved_account_row(
    state: &DesktopState,
    family: AccountFamily,
    acct: &AgentAccountSummary,
    is_active: bool,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let pool = &state.settings.account_pool;
    let is_renaming = pool
        .rename_draft
        .as_ref()
        .is_some_and(|r| r.account_id == acct.id);
    let is_confirming_del = pool.pending_delete_account_id.as_deref() == Some(acct.id.as_str());

    if is_renaming && let Some(rename) = &pool.rename_draft {
        return row()
            .key(format!("account-row-rename-{}", acct.id))
            .w_full()
            .min_h(58.0)
            .px(10.0)
            .py(10.0)
            .gap(8.0)
            .center_y()
            .radius(8.0)
            .fill(t.field_bg)
            .child(settings_field_input(
                None,
                8.0,
                &rename.label_edit,
                "账号名称",
                "输入新的账号显示名称",
                t,
                |s| match s.settings.account_pool.rename_draft.as_mut() {
                    Some(draft) => &mut draft.label_edit,
                    None => &mut s.settings.account_pool.rename_scratch_edit,
                },
            ))
            .child(pill_primary_btn(
                format!("account-rename-save-{}", acct.id),
                "保存",
                t,
                |s| s.submit_rename_account(),
            ))
            .child(quiet_text_btn(
                format!("account-rename-cancel-{}", acct.id),
                "取消",
                t.text_secondary,
                t,
                |s| s.cancel_rename_account(),
            ));
    }

    let kind_badge = match acct.kind {
        AgentAccountKind::IsolatedOauth => "隔离登录",
        AgentAccountKind::ApiGateway => "API 供应商",
    };
    let (dot_color, auth_label) = auth_state_indicator(acct.auth_state, t);

    let mut title_line = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(
            text(acct.label.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        )
        .child(quiet_badge(kind_badge, t.text_secondary, t));
    if let Some(preset) = acct
        .provider_preset
        .as_deref()
        .filter(|p| !p.is_empty() && *p != "custom")
    {
        title_line = title_line.child(quiet_badge(preset.to_ascii_uppercase(), t.text_muted, t));
    }
    if is_active {
        title_line = title_line.child(quiet_badge("当前默认", t.text_primary, t));
    }

    let mut sub_parts = Vec::new();
    match acct.kind {
        AgentAccountKind::IsolatedOauth => {
            if let Some(email) = &acct.email {
                sub_parts.push(email.clone());
            }
            if let Some(plan) = &acct.plan {
                sub_parts.push(plan.clone());
            }
            if let Some(detail) = &acct.detail
                && sub_parts.is_empty()
            {
                sub_parts.push(detail.clone());
            }
            if sub_parts.is_empty() {
                sub_parts.push("独立隔离凭据目录".into());
            }
        }
        AgentAccountKind::ApiGateway => {
            if let Some(url) = &acct.base_url {
                sub_parts.push(url.clone());
            }
            if let Some(var) = &acct.auth_env_var {
                sub_parts.push(var.clone());
            }
            if acct.has_api_key {
                sub_parts.push("API Key 已加密保存".into());
            }
            if !acct.model_overrides.is_empty() {
                sub_parts.push(format!("{} 项模型映射", acct.model_overrides.len()));
            }
        }
    }

    let id_select = acct.id.clone();
    let id_edit = acct.id.clone();
    let id_rename = acct.id.clone();
    let label_rename = acct.label.clone();
    let id_reauth = acct.id.clone();
    let label_reauth = acct.label.clone();
    let id_del_req = acct.id.clone();
    let id_del_confirm = acct.id.clone();

    let mut trailing = row().gap(4.0).center_y();
    if is_confirming_del {
        trailing = trailing
            .child(pill_primary_btn(
                format!("account-delete-confirm-{}", acct.id),
                "确认删除",
                t,
                move |s| s.delete_account(&id_del_confirm),
            ))
            .child(quiet_text_btn(
                format!("account-delete-cancel-{}", acct.id),
                "取消",
                t.text_secondary,
                t,
                |s| s.settings.account_pool.pending_delete_account_id = None,
            ));
    } else {
        trailing = trailing.child(status_dot_label(
            Some(dot_color),
            auth_label,
            t.text_muted,
            t,
        ));
        match acct.kind {
            AgentAccountKind::IsolatedOauth => {
                trailing = trailing
                    .child(quiet_text_btn(
                        format!("account-rename-{}", acct.id),
                        "重命名",
                        t.text_secondary,
                        t,
                        move |s| s.start_rename_account(&id_rename, &label_rename),
                    ))
                    .child(quiet_text_btn(
                        format!("account-relogin-{}", acct.id),
                        "重新登录",
                        t.text_secondary,
                        t,
                        move |s| {
                            s.start_account_sign_in(
                                family,
                                Some(id_reauth.clone()),
                                Some(label_reauth.clone()),
                            );
                        },
                    ));
            }
            AgentAccountKind::ApiGateway => {
                trailing = trailing.child(quiet_text_btn(
                    format!("account-edit-{}", acct.id),
                    "编辑",
                    t.text_secondary,
                    t,
                    move |s| s.open_api_gateway_edit(family, &id_edit),
                ));
            }
        }
        trailing = trailing.child(quiet_text_btn(
            format!("account-delete-{}", acct.id),
            "删除",
            t.danger,
            t,
            move |s| {
                s.settings.account_pool.pending_delete_account_id = Some(id_del_req.clone());
            },
        ));
    }

    let mut r = row()
        .key(format!("account-row-{}", acct.id))
        .role("button")
        .label(format!("切换默认账号为 {}", acct.label))
        .cursor(cursor)
        .w_full()
        .min_h(58.0)
        .px(10.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .radius(8.0)
        .fill(if is_active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| {
            s.select_account(family, Some(id_select.clone()));
        })
        .child(build_active_radio(is_active, t))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(title_line)
                .child(
                    text(sub_parts.join(" · "))
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                ),
        )
        .child(trailing);
    if !is_active {
        r = r.hover(t.hover).press(t.selected);
    }
    instant_interactive(r)
}

fn build_api_gateway_editor(state: &DesktopState, family: AccountFamily, t: &PigcodeTheme) -> El {
    let draft = &state.settings.account_pool.api_gateway_draft;
    let is_edit = draft.editing_account_id.is_some();
    let title = if is_edit {
        "编辑 API 供应商"
    } else {
        "添加 API 供应商"
    };

    let preset_bar = match family {
        AccountFamily::Claude => build_inline_choice_pill(
            "account-gateway-preset-bar",
            &[
                ("GLM Coding", ClaudeGatewayPreset::Glm),
                ("MiniMax", ClaudeGatewayPreset::MiniMax),
                ("OpenRouter", ClaudeGatewayPreset::OpenRouter),
                ("Anthropic API", ClaudeGatewayPreset::Anthropic),
                ("自定义", ClaudeGatewayPreset::Custom),
            ],
            ClaudeGatewayPreset::from_id(&draft.provider_preset),
            t,
            |s, preset| s.apply_api_gateway_preset(preset.as_id()),
        ),
        AccountFamily::Codex => build_inline_choice_pill(
            "account-gateway-preset-bar",
            &[
                ("OpenAI API", CodexGatewayPreset::OpenAi),
                ("自定义兼容", CodexGatewayPreset::Custom),
            ],
            CodexGatewayPreset::from_id(&draft.provider_preset),
            t,
            |s, preset| s.apply_api_gateway_preset(preset.as_id()),
        ),
    };

    let api_key_placeholder = if is_edit && draft.has_existing_api_key {
        "已加密保存（留空则保留现有密钥）"
    } else {
        "粘贴 API Key（使用本机密钥加密保存）"
    };

    let mut form = col()
        .key("account-gateway-editor")
        .w_full()
        .px(14.0)
        .py(14.0)
        .gap(2.0)
        .radius(10.0)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(settings_group_header(
            title,
            Some(quiet_text_btn(
                "account-gateway-close",
                "收起",
                t.text_muted,
                t,
                |s| s.close_api_gateway_editor(),
            )),
            t,
        ))
        .child(
            row()
                .w_full()
                .py(10.0)
                .gap(10.0)
                .center_y()
                .flex_wrap()
                .child(text("快速预设").font(t.ty_caption).color(t.text_secondary))
                .child(preset_bar),
        )
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "供应商名称",
            "用于在账号池、Agent 绑定与模型选择器中区分",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.label_edit,
                "供应商名称",
                "例如 GLM Coding / MiniMax",
                t,
                |s| &mut s.settings.account_pool.api_gateway_draft.label_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "Base URL",
            "Anthropic / OpenAI 兼容网关基础地址（https://）",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.base_url_edit,
                "Base URL",
                "https://open.bigmodel.cn/api/anthropic",
                t,
                |s| &mut s.settings.account_pool.api_gateway_draft.base_url_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "API Key",
            if is_edit && draft.has_existing_api_key {
                "留空将保留已加密保存的原密钥，填写新值将覆盖"
            } else {
                "使用 local:v1: 加密落盘，绝不以明文返回前端"
            },
            settings_secure_field_input(
                Some(260.0),
                8.0,
                &draft.api_key_edit,
                "API Key",
                api_key_placeholder,
                t,
                |s| &mut s.settings.account_pool.api_gateway_draft.api_key_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "认证环境变量",
            "注入到 CLI 进程时的认证环境变量名",
            settings_field_input(
                Some(260.0),
                8.0,
                &draft.auth_env_var_edit,
                "认证环境变量",
                match family {
                    AccountFamily::Claude => "ANTHROPIC_AUTH_TOKEN",
                    AccountFamily::Codex => "OPENAI_API_KEY",
                },
                t,
                |s| &mut s.settings.account_pool.api_gateway_draft.auth_env_var_edit,
            ),
            t,
        ));

    if family == AccountFamily::Claude {
        let open = draft.advanced_models_open;
        form = form
            .child(hairline(t.hairline).w_full())
            .child(instant_interactive(
                row()
                    .key("account-gateway-models-toggle")
                    .role("button")
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .h(40.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| {
                        let d = &mut s.settings.account_pool.api_gateway_draft;
                        d.advanced_models_open = !d.advanced_models_open;
                    })
                    .child(
                        icon(
                            if open {
                                &icons::CHEVRON_DOWN
                            } else {
                                &icons::CHEVRON_RIGHT
                            },
                            12.0,
                        )
                        .color(t.text_muted),
                    )
                    .child(
                        text("模型映射覆盖（可选 · Sonnet / Opus / Haiku）")
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                    ),
            ));
        if open {
            form = form
                .child(settings_flat_row(
                    "Sonnet 默认映射",
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    settings_field_input(
                        Some(260.0),
                        8.0,
                        &draft.sonnet_model_edit,
                        "Sonnet 模型映射",
                        "例如 glm-5",
                        t,
                        |s| &mut s.settings.account_pool.api_gateway_draft.sonnet_model_edit,
                    ),
                    t,
                ))
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    "Opus 默认映射",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    settings_field_input(
                        Some(260.0),
                        8.0,
                        &draft.opus_model_edit,
                        "Opus 模型映射",
                        "例如 glm-5",
                        t,
                        |s| &mut s.settings.account_pool.api_gateway_draft.opus_model_edit,
                    ),
                    t,
                ))
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    "Haiku 默认映射",
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    settings_field_input(
                        Some(260.0),
                        8.0,
                        &draft.haiku_model_edit,
                        "Haiku 模型映射",
                        "例如 glm-4.5-air",
                        t,
                        |s| &mut s.settings.account_pool.api_gateway_draft.haiku_model_edit,
                    ),
                    t,
                ));
        }
    }

    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    form.child(
        row()
            .w_full()
            .pt(12.0)
            .justify_end()
            .center_y()
            .gap(8.0)
            .child(quiet_text_btn(
                "account-gateway-cancel",
                "取消",
                t.text_secondary,
                t,
                |s| s.close_api_gateway_editor(),
            ))
            .child(pill_primary_btn(
                "account-gateway-save",
                if is_edit {
                    "保存修改"
                } else {
                    "保存供应商"
                },
                t,
                |s| s.save_api_gateway_account(),
            )),
    )
}

fn auth_state_indicator(state: AccountAuthState, t: &PigcodeTheme) -> (Color, &'static str) {
    match state {
        AccountAuthState::Authenticated => (t.success, "已登录"),
        AccountAuthState::Configured => (t.success, "已配置"),
        AccountAuthState::NeedsReauth => (t.warning, "需重新登录"),
        AccountAuthState::Unauthenticated => (t.text_muted.alpha(0.55), "未登录"),
        AccountAuthState::Unknown => (t.text_muted.alpha(0.55), "状态未知"),
    }
}
