//! First-launch 3-step Onboarding Modal Wizard (`Welcome -> SetupAgent -> AddProject`).
//!
//! Styled in exact parity with the centered 4-step Add Agent Modal (`mount_settings_modal`)
//! and `agents/desktop-settings-style.md` (flat hairline rows, zero nested cards, fixed
//! `TextStyle` on every interactive control, instant hover/press feedback, and live pointer cursor).

use rune::{Cursor, El, ScrollSpec, col, el, hairline, icon, row, text};

use crate::app_update::{CURRENT_APP_VERSION, current_arch_badge};
use crate::state::{DesktopState, OnboardingStep};
use crate::ui::icons;
use crate::ui::settings::{
    instant_interactive, mount_settings_modal, pill_primary_btn, pill_secondary_btn, quiet_badge,
    quiet_text_btn, status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

/// Mounts the centered 3-step Onboarding modal into the root overlay layer when active.
pub fn mount_onboarding_modal(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    if !state.onboarding.open {
        return;
    }

    let cursor = t.interactive_cursor();
    let title = match state.onboarding.step {
        OnboardingStep::Welcome => "欢迎使用 Pigcode",
        OnboardingStep::SetupAgent => "确认可用 Agent",
        OnboardingStep::AddProject => "添加第一个项目",
    };

    let header = row()
        .key("onboarding-modal-header")
        .w_full()
        .px(22.0)
        .pt(18.0)
        .pb(10.0)
        .center_y()
        .gap(12.0)
        .child(
            text(title)
                .font(t.ty_page_title)
                .color(t.text_primary)
                .grow(1.0),
        )
        .child(instant_interactive(
            el().key("onboarding-close-btn")
                .role("button")
                .label("关闭新手引导")
                .cursor(cursor)
                .size(28.0, 28.0)
                .radius(14.0)
                .center()
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.skip_onboarding())
                .child(icon(&icons::CLOSE, 14.0).color(t.text_secondary)),
        ));

    let breadcrumb = build_onboarding_breadcrumb(state.onboarding.step, t, cursor);

    let (step_body, footer) = match state.onboarding.step {
        OnboardingStep::Welcome => build_step_welcome(state, t),
        OnboardingStep::SetupAgent => build_step_setup_agent(state, t),
        OnboardingStep::AddProject => build_step_add_project(state, t, cursor),
    };

    let modal_body = col()
        .key("onboarding-modal-body")
        .w_full()
        .child(header)
        .child(breadcrumb)
        .child(hairline(t.hairline).w_full())
        .child(col().w_full().px(22.0).py(18.0).gap(14.0).child(step_body))
        .child(hairline(t.hairline).w_full())
        .child(
            row()
                .key("onboarding-modal-footer")
                .w_full()
                .px(22.0)
                .py(14.0)
                .gap(8.0)
                .center_y()
                .child(footer),
        );

    mount_settings_modal(
        "onboarding-modal",
        560.0,
        true,
        |s| s.skip_onboarding(),
        modal_body,
        t,
        layer,
    );
}

fn build_onboarding_breadcrumb(current: OnboardingStep, t: &PigcodeTheme, cursor: Cursor) -> El {
    let steps = [
        (OnboardingStep::Welcome, "欢迎"),
        (OnboardingStep::SetupAgent, "确认 Agent"),
        (OnboardingStep::AddProject, "添加项目"),
    ];
    let mut bar = row()
        .key("onboarding-breadcrumb")
        .w_full()
        .px(18.0)
        .pb(12.0)
        .gap(5.0)
        .center_y()
        .flex_wrap();

    let mut completed = true;
    for (idx, (step, label)) in steps.into_iter().enumerate() {
        if idx > 0 {
            bar = bar.child(el().size(18.0, 1.0).fill(t.hairline).a11y_hidden());
        }
        let active = current == step;
        if active {
            completed = false;
        }
        let ink = if active {
            t.text_primary
        } else {
            t.text_secondary
        };
        let marker = el()
            .size(18.0, 18.0)
            .radius(9.0)
            .center()
            .fill(if active { t.primary_bg } else { t.selected })
            .a11y_hidden();
        let marker = if completed {
            marker.child(icon(&icons::CHECK, 11.0).color(t.success))
        } else {
            marker.child(
                text((idx + 1).to_string())
                    .font(t.ty_small)
                    .color(if active {
                        t.primary_fg
                    } else {
                        t.text_secondary
                    }),
            )
        };
        let mut crumb = row()
            .key(format!("onboarding-crumb-{idx}"))
            .center_y()
            .gap(6.0)
            .px(4.0)
            .h(28.0)
            .child(marker)
            .child(text(label).font(t.ty_caption).color(ink));
        if completed {
            crumb = instant_interactive(
                crumb
                    .role("button")
                    .label(format!("返回{label}"))
                    .cursor(cursor)
                    .radius(6.0)
                    .hover(t.hover)
                    .press(t.selected)
                    .on_press(move |s: &mut DesktopState| s.onboarding_go_to_step(step)),
            );
        }
        bar = bar.child(crumb);
    }
    bar
}

fn build_step_welcome(state: &DesktopState, t: &PigcodeTheme) -> (El, El) {
    let feature_row = |glyph: &'static rune::Icon, title: &'static str, desc: &'static str| {
        row()
            .w_full()
            .py(10.0)
            .gap(12.0)
            .center_y()
            .child(
                el().size(32.0, 32.0)
                    .radius(9.0)
                    .center()
                    .fill(t.field_bg)
                    .child(icon(glyph, 17.0).color(t.text_secondary)),
            )
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
                    .child(text(desc).font(t.ty_caption).color(t.text_muted).wrap()),
            )
    };

    let local_ready =
        !state.live_mode || (state.local_host_id.is_some() && state.local_host_error.is_none());
    let host_status_el = if let Some(err) = &state.local_host_error {
        status_dot_label(Some(t.danger), err.clone(), t.danger, t)
    } else if local_ready {
        status_dot_label(Some(t.success), "本地主机已就绪", t.success, t)
    } else {
        status_dot_label(Some(t.warning), "正在启动本地主机…", t.text_secondary, t)
    };

    let status_strip = row()
        .key("onboarding-welcome-status")
        .w_full()
        .pt(6.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(
            text(format!("Pigcode v{CURRENT_APP_VERSION}"))
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .child(quiet_badge(current_arch_badge(), t.text_muted, t))
        .child(el().grow(1.0))
        .child(host_status_el);

    let body = col()
        .key("onboarding-step-welcome")
        .w_full()
        .gap(6.0)
        .child(
            text("在一个窗口里管理本机和远程主机上的编程任务。")
                .font(t.ty_ui)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(el().h(4.0))
        .child(feature_row(
            &icons::HOST_NODE,
            "项目留在你的主机上",
            "在工作台查看会话、审阅改动，或从检查点恢复文件。",
        ))
        .child(hairline(t.hairline).w_full())
        .child(feature_row(
            &icons::BOT,
            "同时使用多个 Agent",
            "为不同任务选择模型和账号，分别跟进运行进度。",
        ))
        .child(hairline(t.hairline).w_full())
        .child(feature_row(
            &icons::SMARTPHONE,
            "在手机上跟进",
            "配对后，离开电脑也能查看会话、处理审批和接收通知。",
        ))
        .child(hairline(t.hairline).w_full())
        .child(status_strip);

    let footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(quiet_text_btn(
            "onboarding-skip-btn",
            "跳过引导",
            t.text_secondary,
            t,
            |s| s.skip_onboarding(),
        ))
        .child(el().grow(1.0))
        .child(pill_primary_btn(
            "onboarding-start-btn",
            "开始配置",
            t,
            |s| s.onboarding_next(),
        ));

    (body, footer)
}

pub(crate) fn classify_onboarding_agent_status(
    agent: &crate::state::AgentConfigItem,
    t: &PigcodeTheme,
) -> (
    Option<rune::Color>,
    &'static str,
    rune::Color,
    bool,
    bool,
    bool,
) {
    if !agent.installed {
        return (Some(t.warning), "未安装", t.text_muted, false, false, false);
    }
    if !agent.enabled {
        return (None, "已停用", t.text_muted, false, false, false);
    }
    match agent.auth_state {
        Some(
            pigcode_protocol::AgentAuthState::Authenticated
            | pigcode_protocol::AgentAuthState::Configured,
        ) => (Some(t.success), "已就绪", t.success, true, false, false),
        Some(
            pigcode_protocol::AgentAuthState::Unauthenticated
            | pigcode_protocol::AgentAuthState::NeedsReauth,
        ) => (Some(t.warning), "待认证", t.warning, false, true, false),
        Some(pigcode_protocol::AgentAuthState::Unknown) | None => (
            Some(t.text_muted),
            "暂无法验证",
            t.text_muted,
            false,
            false,
            true,
        ),
    }
}

pub(crate) fn onboarding_agent_summary_text(
    agents: &[crate::state::AgentConfigItem],
    t: &PigcodeTheme,
) -> String {
    let mut ready_count = 0usize;
    let mut needs_auth_count = 0usize;
    let mut unverified_count = 0usize;
    for agent in agents {
        let (_, _, _, is_ready, is_needs_auth, is_unverified) =
            classify_onboarding_agent_status(agent, t);
        if is_ready {
            ready_count += 1;
        } else if is_needs_auth {
            needs_auth_count += 1;
        } else if is_unverified {
            unverified_count += 1;
        }
    }
    let total_count = agents.len();

    if ready_count > 0 {
        if needs_auth_count > 0 {
            format!(
                "当前已就绪 {ready_count} / {total_count} 个 Agent 实例（另有 {needs_auth_count} 个待认证），随时可开启会话。"
            )
        } else {
            format!("当前已就绪 {ready_count} / {total_count} 个 Agent 实例，随时可开启会话。")
        }
    } else if needs_auth_count > 0 {
        format!(
            "已检测到 {needs_auth_count} 个已安装但待认证的 Agent CLI，请前往「Agent 设置」登录后再开启会话。"
        )
    } else if unverified_count > 0 {
        format!(
            "已检测到 {unverified_count} 个 Agent CLI（当前暂无法验证登录状态），可在 Agent 设置中确认配置或直接测试连接。"
        )
    } else if total_count > 0 {
        "尚未检测到可直接启动的 Agent CLI，可在 Agent 设置页配置路径、登录或一键安装。".into()
    } else {
        "尚未发现 Agent 实例，可点击重新扫描或前往 Agent 设置页添加。".into()
    }
}

fn build_step_setup_agent(state: &DesktopState, t: &PigcodeTheme) -> (El, El) {
    let summary_text = onboarding_agent_summary_text(&state.settings.agents, t);

    let top_bar = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            text(summary_text)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(pill_secondary_btn(
            "onboarding-rescan-agents-btn",
            "重新扫描",
            Some(&icons::REFRESH),
            false,
            t,
            |s| s.onboarding_rescan_agents(),
        ));

    let brand_tuples: Vec<(&str, Option<&str>, &str)> = state
        .settings
        .agents
        .iter()
        .map(|a| (a.agent_id.as_str(), Some(a.id.as_str()), a.name.as_str()))
        .collect();

    let mut list_col = col().key("onboarding-agent-list").w_full();
    if state.settings.agents.is_empty() {
        list_col = list_col.child(
            el().w_full().py(20.0).child(
                text("未找到可用的 Agent。你可以前往 Agent 设置添加。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        for (idx, agent) in state.settings.agents.iter().enumerate() {
            if idx > 0 {
                list_col = list_col.child(hairline(t.hairline).w_full());
            }
            let same_brand = icons::count_same_brand(
                &agent.agent_id,
                Some(&agent.id),
                &agent.name,
                brand_tuples.iter().copied(),
            );
            let show_badge =
                icons::should_show_instance_badge(same_brand, agent.accent_color.as_deref());
            let brand_icon = icons::agent_instance_icon(
                &agent.agent_id,
                Some(&agent.id),
                &agent.name,
                agent.accent_color.as_deref(),
                show_badge,
                18.0,
                t.elevated_bg,
                t,
            );
            let version_label = agent
                .version
                .as_deref()
                .filter(|v| !v.trim().is_empty())
                .map(|v| {
                    let trimmed = v.trim();
                    if trimmed.starts_with('v') || trimmed.starts_with('V') {
                        trimmed.to_owned()
                    } else {
                        format!("v{trimmed}")
                    }
                });

            let (dot_color, status_text, text_color, _, _, _) =
                classify_onboarding_agent_status(agent, t);

            let mut title_row = row().gap(8.0).center_y().child(
                text(agent.name.clone())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate(),
            );
            if let Some(ver) = version_label {
                title_row = title_row.child(quiet_badge(ver, t.text_muted, t));
            }

            let row_el = row()
                .key(format!("onboarding-agent-row-{}", agent.id))
                .w_full()
                .min_h(44.0)
                .py(8.0)
                .gap(10.0)
                .center_y()
                .child(brand_icon)
                .child(el().grow(1.0).shrink().min_w(0.0).child(title_row))
                .child(status_dot_label(dot_color, status_text, text_color, t));
            list_col = list_col.child(row_el);
        }
    }

    let scroll_list = col()
        .w_full()
        .max_h(248.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list_col);

    let body = col()
        .key("onboarding-step-agent")
        .w_full()
        .gap(10.0)
        .child(top_bar)
        .child(hairline(t.hairline).w_full())
        .child(scroll_list);

    let footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(pill_secondary_btn(
            "onboarding-open-agent-settings-btn",
            "前往 Agent 设置",
            Some(&icons::SLIDERS),
            false,
            t,
            |s| s.onboarding_open_agent_settings(),
        ))
        .child(el().grow(1.0))
        .child(pill_secondary_btn(
            "onboarding-prev-btn",
            "上一步",
            None,
            false,
            t,
            |s| s.onboarding_prev(),
        ))
        .child(pill_primary_btn(
            "onboarding-next-btn",
            "下一步",
            t,
            |s| s.onboarding_next(),
        ));

    (body, footer)
}

fn build_step_add_project(state: &DesktopState, t: &PigcodeTheme, cursor: Cursor) -> (El, El) {
    let pick_btn = instant_interactive(
        row()
            .key("onboarding-pick-folder-btn")
            .role("button")
            .label("选择本地目录")
            .cursor(cursor)
            .h(34.0)
            .px(14.0)
            .gap(7.0)
            .center_y()
            .radius(17.0)
            .fill(t.primary_bg)
            .on_press(|s: &mut DesktopState| s.onboarding_pick_first_project())
            .child(icon(&icons::FOLDER_PLUS, 14.0).color(t.primary_fg))
            .child(text("选择本地目录").font(t.ty_caption).color(t.primary_fg)),
    );

    let mut body = col()
        .key("onboarding-step-project")
        .w_full()
        .gap(12.0)
        .child(
            text("选择项目文件夹后，Pigcode 会读取文件列表和 Git 分支。")
                .font(t.ty_ui)
                .color(t.text_secondary)
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .py(4.0)
                .gap(10.0)
                .center_y()
                .child(pick_btn)
                .child(
                    text("不会修改或移动你的原有项目文件")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );

    if state.projects.is_empty() {
        body = body.child(hairline(t.hairline).w_full()).child(
            el().w_full().py(10.0).child(
                text("也可以先进入工作台，稍后从侧栏添加本地或远程项目。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            ),
        );
    } else {
        let mut proj_list = col().key("onboarding-added-projects").w_full();
        for (idx, proj) in state.projects.iter().take(4).enumerate() {
            if idx > 0 {
                proj_list = proj_list.child(hairline(t.hairline).w_full());
            }
            let path_text = proj.root_path.clone().unwrap_or_else(|| "本地项目".into());
            proj_list = proj_list.child(
                row()
                    .key(format!("onboarding-proj-{}", proj.id))
                    .w_full()
                    .min_h(44.0)
                    .py(8.0)
                    .gap(10.0)
                    .center_y()
                    .child(icon(&icons::FOLDER, 15.0).color(t.text_secondary))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(proj.name.clone())
                                    .font(t.ty_ui_medium)
                                    .color(t.text_primary)
                                    .truncate(),
                            )
                            .child(
                                text(path_text)
                                    .font(t.ty_caption)
                                    .color(t.text_muted)
                                    .truncate(),
                            ),
                    )
                    .child(status_dot_label(Some(t.success), "已添加", t.success, t)),
            );
        }
        body = body.child(hairline(t.hairline).w_full()).child(proj_list);
    }

    let footer = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(el().grow(1.0))
        .child(pill_secondary_btn(
            "onboarding-prev-3-btn",
            "上一步",
            None,
            false,
            t,
            |s| s.onboarding_prev(),
        ))
        .child(pill_primary_btn(
            "onboarding-finish-btn",
            "进入工作台",
            t,
            |s| s.complete_onboarding(),
        ));

    (body, footer)
}
