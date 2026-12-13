//! `Settings → 子代理` view following Pigcode's flat hairline Settings layout:
//! - Ultra-clean flat hairline layout with zero tag-soup on list rows.
//! - Single-screen editor with a unified two-column Model Picker (matching the conversation's
//!   `ModelPicker` + one-click `自动继承`), native permission dropdown + inline isolation toggle,
//!   single-border System Prompt textarea, and collapsed-by-default `高级选项`.

use pigcode_protocol::{AgentInstanceOption, SubagentProfile};
use rune::{Color, El, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextArea, TextInput, popover, scrim};

use crate::state::{DesktopState, SUBAGENT_TOOL_OPTIONS, SubagentEditorMenu};
use crate::ui::icons;
use crate::ui::model_picker::{FAVORITES_TAB, format_context_window};
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, pill_primary_btn, pill_secondary_btn,
    quiet_text_btn, section_header, settings_back_btn, settings_field_input, settings_flat_row,
    settings_group_section,
};
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};
use crate::ui::transcript::{compact_model_label, display_agent_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IsolationChoice {
    Shared,
    Worktree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PermissionChoice {
    Inherit,
    Plan,
    ApprovalRequired,
    AutoAcceptEdits,
    FullAccess,
}

impl PermissionChoice {
    const ALL: &'static [Self] = &[
        Self::Inherit,
        Self::Plan,
        Self::ApprovalRequired,
        Self::AutoAcceptEdits,
        Self::FullAccess,
    ];

    fn from_wire(raw: &str, read_only: bool) -> Self {
        match raw.trim() {
            "plan" => Self::Plan,
            "approval-required" => Self::ApprovalRequired,
            "auto-accept-edits" => Self::AutoAcceptEdits,
            "full-access" => Self::FullAccess,
            "" if read_only => Self::Plan,
            _ => Self::Inherit,
        }
    }

    const fn as_wire(self) -> &'static str {
        match self {
            Self::Inherit => "",
            Self::Plan => "plan",
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::FullAccess => "full-access",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "继承主会话",
            Self::Plan => "只读规划",
            Self::ApprovalRequired => "需要审批",
            Self::AutoAcceptEdits => "接受编辑",
            Self::FullAccess => "完全访问",
        }
    }

    const fn short_desc(self) -> &'static str {
        match self {
            Self::Inherit => "跟随当前会话权限（默认）",
            Self::Plan => "只读分析，不修改代码",
            Self::ApprovalRequired => "修改与命令均需人工确认",
            Self::AutoAcceptEdits => "自动改文件，命令需确认",
            Self::FullAccess => "受父会话权限上限收敛",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolsScopeChoice {
    All,
    Custom,
}

fn settings_host_enabled_agents(state: &DesktopState) -> Vec<AgentInstanceOption> {
    let host_id = state.settings_target_host_id();
    let Some(slot) = state.store.host_slot(&host_id) else {
        return Vec::new();
    };
    let installed: Vec<AgentInstanceOption> = slot
        .agents
        .iter()
        .filter(|a| a.enabled && a.available)
        .cloned()
        .collect();
    if !installed.is_empty() {
        return installed;
    }
    slot.agents.iter().filter(|a| a.enabled).cloned().collect()
}

fn find_host_agent<'a>(
    options: &'a [AgentInstanceOption],
    agent_id: &str,
    instance_id: &str,
) -> Option<&'a AgentInstanceOption> {
    if !instance_id.is_empty()
        && let Some(found) = options.iter().find(|a| a.id == instance_id)
    {
        return Some(found);
    }
    if !agent_id.is_empty() {
        return options
            .iter()
            .find(|a| a.agent_id.eq_ignore_ascii_case(agent_id));
    }
    None
}

fn resolve_model_display_name(
    options: &[AgentInstanceOption],
    agent_id: &str,
    instance_id: &str,
    model_id: &str,
) -> String {
    if let Some(inst) = find_host_agent(options, agent_id, instance_id)
        && let Some(model) = inst.models.iter().find(|m| m.id == model_id)
    {
        return model.display_name.clone();
    }
    if let Some(model) = options
        .iter()
        .flat_map(|a| a.models.iter())
        .find(|m| m.id == model_id)
    {
        return model.display_name.clone();
    }
    compact_model_label(model_id).to_owned()
}

fn concise_profile_meta(profile: &SubagentProfile, host_agents: &[AgentInstanceOption]) -> String {
    let mut parts: Vec<String> = Vec::new();
    match profile.permission_mode.as_deref() {
        Some("plan") => parts.push("只读".to_owned()),
        Some("approval-required") => parts.push("需审批".to_owned()),
        Some("auto-accept-edits") => parts.push("接受编辑".to_owned()),
        Some("full-access") => parts.push("完全访问".to_owned()),
        _ if profile.read_only => parts.push("只读".to_owned()),
        _ => {}
    }
    if profile.isolation == "worktree" {
        parts.push("Worktree".to_owned());
    }
    if let Some(ref agent_id) = profile.target_agent_id {
        let inst_id = profile.target_instance_id.as_deref().unwrap_or("");
        let agent_name = find_host_agent(host_agents, agent_id, inst_id)
            .map(|a| a.display_name.as_str())
            .unwrap_or_else(|| display_agent_name(agent_id));
        let mut route = agent_name.to_owned();
        if let Some(ref model) = profile.target_model_id
            && !model.trim().is_empty()
        {
            route.push_str(" · ");
            route.push_str(&resolve_model_display_name(
                host_agents,
                agent_id,
                inst_id,
                model.trim(),
            ));
        }
        parts.push(route);
    }
    parts.join(" · ")
}

fn tool_short_hint(tool: &str) -> &'static str {
    match tool {
        "Read" => "读文件",
        "Grep" => "搜内容",
        "Glob" => "找路径",
        "Bash" => "执行命令",
        "Edit" => "改文件",
        "Write" => "写文件",
        "WebFetch" => "抓网页",
        "WebSearch" => "联网搜",
        "TodoWrite" => "任务清单",
        _ => "",
    }
}

pub fn build_subagents_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    if state.subagent_editor.editing_id.is_some() {
        return build_subagent_editor_view(state, t, layer);
    }

    let query = state.subagent_search.text.trim().to_ascii_lowercase();
    let total_count = state.subagent_profiles.len();
    let show_search = total_count > 6 || !query.is_empty();

    let matches_query = |p: &&SubagentProfile| -> bool {
        if query.is_empty() {
            return true;
        }
        p.name.to_ascii_lowercase().contains(&query)
            || p.description.to_ascii_lowercase().contains(&query)
            || p.target_agent_id
                .as_deref()
                .is_some_and(|a| a.to_ascii_lowercase().contains(&query))
    };

    let builtins: Vec<&SubagentProfile> = state
        .subagent_profiles
        .iter()
        .filter(|p| p.builtin)
        .filter(matches_query)
        .collect();
    let customs: Vec<&SubagentProfile> = state
        .subagent_profiles
        .iter()
        .filter(|p| !p.builtin)
        .filter(matches_query)
        .collect();

    let header = section_header(
        "子代理",
        "Agent 可自动分配任务。也可以输入 @ 或 / 指定子代理。",
        Some(pill_primary_btn(
            "settings-subagents-new-btn",
            "+ 新建",
            t,
            |s| s.open_subagent_editor_new(),
        )),
        t,
    );

    let host_agents = settings_host_enabled_agents(state);

    let mut builtin_body = col().w_full().min_w(0.0);
    for (idx, profile) in builtins.iter().enumerate() {
        if idx > 0 {
            builtin_body = builtin_body.child(hairline(t.hairline).w_full());
        }
        builtin_body = builtin_body.child(build_profile_row(profile, &host_agents, t));
    }
    if builtins.is_empty() {
        builtin_body = builtin_body.child(
            el().w_full().px(16.0).py(16.0).child(
                text(if total_count == 0 {
                    "正在加载内置子代理…"
                } else {
                    "无匹配的内置子代理"
                })
                .font(t.ty_caption)
                .color(t.text_muted),
            ),
        );
    }

    let mut custom_body = col().w_full().min_w(0.0);
    if customs.is_empty() {
        custom_body = custom_body.child(
            el().w_full().px(16.0).py(16.0).child(
                text(if !query.is_empty() {
                    "无匹配的自定义子代理"
                } else {
                    "还没有自定义子代理。点击「+ 新建」即可添加。"
                })
                .font(t.ty_caption)
                .color(t.text_muted),
            ),
        );
    } else {
        for (idx, profile) in customs.iter().enumerate() {
            if idx > 0 {
                custom_body = custom_body.child(hairline(t.hairline).w_full());
            }
            custom_body = custom_body.child(build_profile_row(profile, &host_agents, t));
        }
    }

    let mut root = col()
        .key("settings-subagents-page")
        .w_full()
        .min_w(0.0)
        .gap(20.0)
        .child(header);

    if show_search {
        root = root.child(
            row()
                .key("settings-subagents-toolbar")
                .w_full()
                .justify_end()
                .child(settings_field_input(
                    Some(240.0),
                    16.0,
                    &state.subagent_search,
                    "搜索子代理",
                    "搜索名称或描述…",
                    t,
                    |s| &mut s.subagent_search,
                )),
        );
    }

    root.child(settings_group_section("内置", None, builtin_body, t))
        .child(settings_group_section("自定义", None, custom_body, t))
}

fn build_profile_row(
    profile: &SubagentProfile,
    host_agents: &[AgentInstanceOption],
    t: &PigcodeTheme,
) -> El {
    let id_for_edit = profile.id.clone();
    let id_for_toggle = profile.id.clone();
    let id_for_delete = profile.id.clone();

    let leading_icon = if let Some(ref agent_id) = profile.target_agent_id {
        icons::agent_brand_icon(
            agent_id,
            profile.target_instance_id.as_deref(),
            display_agent_name(agent_id),
            15.5,
            t,
        )
    } else {
        icon(&icons::FORK, 14.5).color(t.text_secondary)
    };

    let meta_text = concise_profile_meta(profile, host_agents);
    let mut title_row = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(leading_icon)
        .child(
            text(profile.name.clone())
                .help(profile.name.clone())
                .min_w(0.0)
                .shrink()
                .truncate()
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        );
    if !meta_text.is_empty() {
        title_row = title_row.child(
            text(meta_text)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    }

    let mut actions = row().gap(6.0).center_y().child(quiet_text_btn(
        format!("settings-subagent-edit-{}", profile.id),
        "编辑",
        t.text_secondary,
        t,
        move |s| s.open_subagent_editor_existing(&id_for_edit),
    ));

    if !profile.builtin {
        actions = actions.child(quiet_text_btn(
            format!("settings-subagent-del-{}", profile.id),
            "删除",
            t.danger,
            t,
            move |s| s.delete_or_reset_subagent_profile(&id_for_delete),
        ));
    }

    let enabled = profile.enabled;
    actions = actions.child(
        Switch::new(enabled)
            .flat()
            .label(format!("启用子代理 {}", profile.name))
            .hide_label()
            .on_toggle(move |s: &mut DesktopState| {
                s.toggle_subagent_profile_enabled(&id_for_toggle);
            })
            .build(&t.kit)
            .key(format!("settings-subagent-switch-{}", profile.id)),
    );

    row()
        .key(format!("settings-subagent-row-{}", profile.id))
        .w_full()
        .min_h(56.0)
        .px(16.0)
        .py(11.0)
        .gap(16.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(3.0)
                .child(title_row)
                .child(
                    text(if profile.description.trim().is_empty() {
                        "暂无描述".to_owned()
                    } else {
                        profile.description.clone()
                    })
                    .help(profile.description.clone())
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .truncate(),
                ),
        )
        .child(actions)
}

type EditorMenuItem = (String, Option<String>, bool, Box<dyn Fn(&mut DesktopState)>);

fn build_capsule_dropdown(
    anchor_key: &'static str,
    label_text: String,
    a11y_label: &'static str,
    menu_kind: SubagentEditorMenu,
    is_open: bool,
    t: &PigcodeTheme,
) -> El {
    let mut btn = instant_interactive(
        row()
            .key(anchor_key)
            .role("button")
            .label(a11y_label)
            .cursor(t.interactive_cursor())
            .h(32.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(if is_open { t.selected } else { t.content_bg })
            .border(0.5, t.control_border)
            .on_press(move |s: &mut DesktopState| {
                s.subagent_editor.open_menu = if s.subagent_editor.open_menu == Some(menu_kind) {
                    None
                } else {
                    Some(menu_kind)
                };
            })
            .child(
                text(label_text)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .max_w(168.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted)),
    );
    if !is_open {
        btn = btn.hover(t.hover).press(t.selected);
    }
    btn
}

fn mount_editor_dropdown(
    anchor_key: &'static str,
    scrim_key: &'static str,
    width: f32,
    items: Vec<EditorMenuItem>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let mut list = col().w(width).padding(5.0).gap(2.0);
    for (idx, (title, subtitle, selected, action)) in items.into_iter().enumerate() {
        let mut text_block = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
            text(title)
                .font(t.ty_caption)
                .color(if selected {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .truncate(),
        );
        if let Some(sub) = subtitle {
            text_block =
                text_block.child(text(sub).font(t.ty_small).color(t.text_muted).truncate());
        }
        let mut item = instant_interactive(
            row()
                .key(format!("{anchor_key}-opt-{idx}"))
                .role("button")
                .cursor(cursor)
                .w_full()
                .min_h(30.0)
                .px(9.0)
                .py(5.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    action(s);
                    s.subagent_editor.open_menu = None;
                })
                .child(text_block),
        );
        if selected {
            item = item.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
        } else {
            item = item.hover(t.hover).press(t.selected);
        }
        list = list.child(item);
    }

    let menu_body = el()
        .w(width)
        .max_h(280.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list);

    layer.push(
        scrim::<DesktopState>(scrim_key, |s| {
            s.subagent_editor.open_menu = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, menu_body, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
}

struct SubagentPickerRowItem {
    instance_id: String,
    agent_id: String,
    instance_name: String,
    available: bool,
    model_id: Option<String>,
    model_label: String,
    is_default: bool,
    context_window: Option<u32>,
}

fn subagent_visible_models(inst: &AgentInstanceOption) -> Vec<&pigcode_protocol::AgentModelOption> {
    inst.models
        .iter()
        .filter(|m| {
            !m.id.eq_ignore_ascii_case("default") && !inst.hidden_models.iter().any(|h| h == &m.id)
        })
        .collect()
}

fn resolve_subagent_picker_tab(state: &DesktopState, options: &[AgentInstanceOption]) -> String {
    let cur = state.subagent_editor.model_picker_tab.as_str();
    if cur == FAVORITES_TAB {
        return FAVORITES_TAB.to_owned();
    }
    if !cur.is_empty() && options.iter().any(|a| a.id == cur) {
        return cur.to_owned();
    }
    if let Some(bound) = find_host_agent(
        options,
        &state.subagent_editor.target_agent_id,
        &state.subagent_editor.target_instance_id,
    ) {
        return bound.id.clone();
    }
    options
        .first()
        .map(|a| a.id.clone())
        .unwrap_or_else(|| FAVORITES_TAB.to_owned())
}

fn collect_subagent_picker_rows(
    state: &DesktopState,
    options: &[AgentInstanceOption],
    active_tab: &str,
    query: &str,
) -> Vec<SubagentPickerRowItem> {
    let host = state.settings_target_host_id();
    let mut out = Vec::new();
    let matches_query = |label: &str, id: &str, agent_name: &str, acct: Option<&str>| {
        query.is_empty()
            || label.to_ascii_lowercase().contains(query)
            || id.to_ascii_lowercase().contains(query)
            || agent_name.to_ascii_lowercase().contains(query)
            || acct.is_some_and(|a| a.to_ascii_lowercase().contains(query))
    };

    let push_inst_rows =
        |inst: &AgentInstanceOption, only_favorites: bool, out: &mut Vec<SubagentPickerRowItem>| {
            let acct_label = state.resolve_effective_account_label(inst);
            let models = subagent_visible_models(inst);
            if models.is_empty() {
                let fav_ok = !only_favorites
                    || crate::ui::model_picker::favorite_key(
                        state,
                        &host.0,
                        &inst.id,
                        &inst.display_name,
                        None,
                    )
                    .1;
                if fav_ok
                    && matches_query(
                        "跟随 CLI 默认",
                        &inst.id,
                        &inst.display_name,
                        acct_label.as_deref(),
                    )
                {
                    out.push(SubagentPickerRowItem {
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
                    let fav_ok =
                        !only_favorites || state.host_favorite_model(&host.0, &inst.id, &model.id);
                    if fav_ok
                        && matches_query(
                            &model.display_name,
                            &model.id,
                            &inst.display_name,
                            acct_label.as_deref(),
                        )
                    {
                        out.push(SubagentPickerRowItem {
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
        };

    if !query.is_empty() {
        for inst in options {
            push_inst_rows(inst, false, &mut out);
        }
        return out;
    }

    if active_tab == FAVORITES_TAB {
        for inst in options {
            push_inst_rows(inst, true, &mut out);
        }
        return out;
    }

    if let Some(inst) = options.iter().find(|a| a.id == active_tab) {
        push_inst_rows(inst, false, &mut out);
    }
    out
}

fn mount_subagent_model_picker_popover(
    state: &DesktopState,
    options: &[AgentInstanceOption],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let ed = &state.subagent_editor;
    let is_auto_inherit = ed.target_agent_id.is_empty();
    let cur_model_raw = ed.target_model_id.text.trim();
    let active_tab = resolve_subagent_picker_tab(state, options);
    let fav_gold = if t.dark {
        hex_rgb(0xE8, 0xB3, 0x39)
    } else {
        hex_rgb(0xC9, 0x8A, 0x18)
    };

    // --- Left vertical rail: Auto Inherit + Favorites + official Agent brand icon tabs ---
    let mut auto_rail_btn = el()
        .key("settings-subagent-mp-rail-auto")
        .role("button")
        .label("自动继承当前会话")
        .help("自动继承当前会话")
        .size(34.0, 34.0)
        .radius(8.0)
        .center()
        .cursor(t.interactive_cursor())
        .fill(Color::TRANSPARENT)
        .on_press(|s: &mut DesktopState| {
            s.subagent_editor.target_agent_id.clear();
            s.subagent_editor.target_instance_id.clear();
            s.subagent_editor.target_model_id.replace_text("");
            s.subagent_editor.open_menu = None;
        })
        .child(icon(&icons::FORK, 15.0).color(if is_auto_inherit {
            t.text_primary
        } else {
            t.text_secondary
        }));
    if is_auto_inherit {
        auto_rail_btn = auto_rail_btn.child(
            el().size(6.5, 6.5)
                .radius(3.25)
                .fill(t.success)
                .border(1.5, t.field_bg)
                .pin(Some(2.0), Some(2.0), None, None)
                .a11y_hidden(),
        );
    } else {
        auto_rail_btn = auto_rail_btn.hover(t.hover).press(t.selected);
    }

    let fav_selected = active_tab == FAVORITES_TAB;
    let mut fav_btn = el()
        .key("settings-subagent-mp-rail-favorites")
        .role("tab")
        .label("收藏的模型")
        .help("收藏的模型")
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
            s.subagent_editor.model_picker_tab = FAVORITES_TAB.to_owned();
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
        .key("settings-subagent-mp-rail")
        .w(46.0)
        .h_full()
        .py(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.field_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(instant_interactive(auto_rail_btn))
        .child(instant_interactive(fav_btn))
        .child(el().w(22.0).h(1.0).my(2.0).fill(t.hairline).a11y_hidden());

    for inst in options {
        let selected = active_tab == inst.id;
        let is_bound = !is_auto_inherit
            && ((!ed.target_instance_id.is_empty() && ed.target_instance_id == inst.id)
                || (ed.target_instance_id.is_empty()
                    && ed.target_agent_id.eq_ignore_ascii_case(&inst.agent_id)));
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
        if !inst.available {
            brand_el = brand_el.opacity(0.48);
        }

        let mut tab_btn = el()
            .key(format!("settings-subagent-mp-rail-agent-{}", inst.id))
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
                s.subagent_editor.model_picker_tab = tab_id.clone();
            })
            .child(brand_el);
        if is_bound {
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

    // --- Right pane: Search header + Auto Inherit quick row + scrollable Model list ---
    let query_raw = ed.model_search.text.clone();
    let query = query_raw.trim().to_ascii_lowercase();

    let mut search_bar = row()
        .key("settings-subagent-mp-search-bar")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::SEARCH, 13.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&ed.model_search)
                    .plain()
                    .label("搜索模型")
                    .placeholder("搜索模型或 Agent…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.subagent_editor.model_search)
                    .build(&t.kit)
                    .key("settings-subagent-mp-search-input"),
            ),
        );
    if !query_raw.is_empty() {
        search_bar = search_bar.child(instant_interactive(
            el().key("settings-subagent-mp-search-clear")
                .role("button")
                .label("清空搜索")
                .size(20.0, 20.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.subagent_editor.model_search.replace_text("");
                })
                .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        ));
    }

    let show_auto_row = query.is_empty()
        || "自动继承".contains(&query)
        || "auto".contains(&query)
        || "inherit".contains(&query);

    let auto_row_section = show_auto_row.then(|| {
        let mut auto_row = row()
            .key("settings-subagent-mp-auto")
            .role("option")
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .radius(8.0)
            .cursor(t.interactive_cursor())
            .fill(if is_auto_inherit {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                s.subagent_editor.target_agent_id.clear();
                s.subagent_editor.target_instance_id.clear();
                s.subagent_editor.target_model_id.replace_text("");
                s.subagent_editor.open_menu = None;
            })
            .child(icon(&icons::FORK, 14.5).color(if is_auto_inherit {
                t.text_primary
            } else {
                t.text_secondary
            }))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(1.0)
                    .child(text("自动继承").font(t.ty_ui).color(t.text_primary))
                    .child(
                        text("跟随当前会话的 Agent 与模型")
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .truncate(),
                    ),
            );
        if is_auto_inherit {
            auto_row = auto_row.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
        } else {
            auto_row = auto_row.hover(t.hover).press(t.selected);
        }
        el().w_full()
            .px(8.0)
            .py(6.0)
            .child(instant_interactive(auto_row))
    });

    let active_agent_header = if !query.is_empty() || active_tab == FAVORITES_TAB {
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
                .key(format!("settings-subagent-mp-header-{}", inst.id))
                .w_full()
                .h(26.0)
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
                        el().px(6.0)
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

    let rows = collect_subagent_picker_rows(state, options, &active_tab, &query);
    let show_row_brand_icon = !query.is_empty() || active_tab == FAVORITES_TAB;
    let mut list_col = col()
        .key("settings-subagent-mp-list")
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
            col().w_full().grow(1.0).center().px(16.0).child(
                text("当前主机暂无可用 Agent")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else if rows.is_empty() {
        let empty_msg = if active_tab == FAVORITES_TAB && query.is_empty() {
            "暂无收藏模型，可在左侧切换 Agent 选择"
        } else {
            "没有匹配的模型"
        };
        list_col = list_col.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .px(16.0)
                .child(text(empty_msg).font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for item in rows {
            let is_current = !is_auto_inherit
                && ((!ed.target_instance_id.is_empty()
                    && ed.target_instance_id == item.instance_id)
                    || (ed.target_instance_id.is_empty()
                        && ed.target_agent_id.eq_ignore_ascii_case(&item.agent_id)))
                && match item.model_id.as_deref() {
                    Some(mid) => cur_model_raw == mid,
                    None => cur_model_raw.is_empty(),
                };

            let aid_choose = item.agent_id.clone();
            let iid_choose = item.instance_id.clone();
            let mid_choose = item.model_id.clone();
            let row_key = format!(
                "settings-subagent-mp-row-{}-{}",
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
                    s.subagent_editor.target_agent_id.clone_from(&aid_choose);
                    s.subagent_editor.target_instance_id.clone_from(&iid_choose);
                    s.subagent_editor
                        .target_model_id
                        .replace_text(mid_choose.as_deref().unwrap_or(""));
                    s.subagent_editor.open_menu = None;
                });

            if show_row_brand_icon {
                let row_inst = options.iter().find(|a| a.id == item.instance_id);
                let row_accent = row_inst.and_then(|a| a.accent_color.as_deref());
                let row_same = icons::count_same_brand(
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
                let row_badge = icons::should_show_instance_badge(row_same, row_accent);
                row_el = row_el.child(icons::agent_instance_icon(
                    &item.agent_id,
                    Some(&item.instance_id),
                    &item.instance_name,
                    row_accent,
                    row_badge,
                    16.0,
                    if is_current {
                        t.selected
                    } else {
                        t.elevated_bg
                    },
                    t,
                ));
            }

            row_el = row_el.child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(1.0)
                    .child(line1)
                    .child(line2),
            );
            if is_current {
                row_el = row_el.child(icon(&icons::CHECK, 12.5).color(t.text_primary));
            } else {
                row_el = row_el.hover(t.hover).press(t.selected);
            }
            if !item.available {
                row_el = row_el.opacity(0.65);
            }
            list_col = list_col.child(instant_interactive(row_el));
        }
    }

    let mut right_pane = col()
        .key("settings-subagent-mp-pane")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .fill(t.elevated_bg)
        .clip_rounded(0.0)
        .child(search_bar)
        .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    if let Some(auto_sec) = auto_row_section {
        right_pane = right_pane
            .child(auto_sec)
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    }
    if let Some(hdr) = active_agent_header {
        right_pane = right_pane
            .child(hdr)
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden());
    }
    let right_pane = right_pane.child(list_col);

    let frame = row()
        .key("settings-subagent-model-picker-popover")
        .w(464.0)
        .h(348.0)
        .min_h(0.0)
        .shrink()
        .fill(t.elevated_bg.alpha(1.0))
        .clip_rounded(11.0)
        .child(rail)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(right_pane);

    layer.push(
        scrim::<DesktopState>("settings-subagent-mp-scrim", |s| {
            s.subagent_editor.open_menu = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(
        &t.kit,
        col().shrink().min_h(0.0).padding(1.0).child(frame),
        12.0,
    )
    .on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        "settings-subagent-model-picker-btn",
        Placement::BottomEnd,
        6.0,
    ));
}

fn build_subagent_editor_view(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let ed = &state.subagent_editor;
    let is_new = ed.editing_id.as_deref().is_none_or(str::is_empty);
    let page_title = if is_new {
        "新建子代理".to_owned()
    } else if ed.name.text.trim().is_empty() {
        "编辑子代理".to_owned()
    } else {
        ed.name.text.trim().to_owned()
    };

    let mut header_actions = row().gap(8.0).center_y();
    if let Some(ref edit_id) = ed.editing_id
        && !edit_id.is_empty()
    {
        let target_id = edit_id.clone();
        let reset_label = if ed.is_builtin {
            "恢复默认"
        } else {
            "删除"
        };
        header_actions = header_actions.child(pill_secondary_btn(
            "settings-subagent-editor-reset",
            reset_label,
            None,
            false,
            t,
            move |s| s.delete_or_reset_subagent_profile(&target_id),
        ));
    }
    header_actions = header_actions.child(pill_primary_btn(
        "settings-subagent-editor-save",
        "保存",
        t,
        |s| s.save_subagent_editor(),
    ));

    let top_bar = row()
        .w_full()
        .center_y()
        .gap(6.0)
        .child(settings_back_btn(
            "settings-subagent-editor-back",
            "返回",
            t,
            |s| s.close_subagent_editor(),
        ))
        .child(
            text(page_title)
                .font(t.ty_page_title)
                .color(t.text_primary)
                .grow(1.0)
                .truncate(),
        )
        .child(header_actions);

    // Unified Model Picker control (same two-column experience as the conversation Model Picker
    // + one-click `自动继承`).
    let host_agents = settings_host_enabled_agents(state);
    let picker_open = ed.open_menu == Some(SubagentEditorMenu::ModelPicker);
    let pill_bg = if picker_open {
        t.selected
    } else {
        t.content_bg
    };

    let (model_trigger_icon, model_trigger_label) = if ed.target_agent_id.is_empty() {
        (
            icon(&icons::FORK, 13.5).color(t.text_secondary),
            "自动继承".to_owned(),
        )
    } else {
        let matched = find_host_agent(&host_agents, &ed.target_agent_id, &ed.target_instance_id);
        let leading = if let Some(inst) = matched {
            let same_brand = icons::count_same_brand(
                &inst.agent_id,
                Some(&inst.id),
                &inst.display_name,
                host_agents.iter().map(|a| {
                    (
                        a.agent_id.as_str(),
                        Some(a.id.as_str()),
                        a.display_name.as_str(),
                    )
                }),
            );
            let show_badge =
                icons::should_show_instance_badge(same_brand, inst.accent_color.as_deref());
            icons::agent_instance_icon(
                &inst.agent_id,
                Some(&inst.id),
                &inst.display_name,
                inst.accent_color.as_deref(),
                show_badge,
                15.0,
                pill_bg,
                t,
            )
        } else {
            icons::agent_brand_icon(
                &ed.target_agent_id,
                (!ed.target_instance_id.is_empty()).then_some(ed.target_instance_id.as_str()),
                display_agent_name(&ed.target_agent_id),
                15.0,
                t,
            )
        };
        let cur_model_raw = ed.target_model_id.text.trim();
        let label = if cur_model_raw.is_empty() {
            let agent_name = matched
                .map(|a| a.display_name.as_str())
                .unwrap_or_else(|| display_agent_name(&ed.target_agent_id));
            format!("{agent_name} · 默认模型")
        } else {
            resolve_model_display_name(
                &host_agents,
                &ed.target_agent_id,
                &ed.target_instance_id,
                cur_model_raw,
            )
        };
        (leading, label)
    };

    let mut model_picker_btn = instant_interactive(
        row()
            .key("settings-subagent-model-picker-btn")
            .role("button")
            .label(format!("选择子代理模型：{model_trigger_label}"))
            .cursor(t.interactive_cursor())
            .h(32.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(pill_bg)
            .border(0.5, t.control_border)
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                let next_open =
                    s.subagent_editor.open_menu != Some(SubagentEditorMenu::ModelPicker);
                if next_open {
                    s.subagent_editor.open_menu = Some(SubagentEditorMenu::ModelPicker);
                    s.subagent_editor.model_search.replace_text("");
                    let enabled = settings_host_enabled_agents(s);
                    let default_tab = find_host_agent(
                        &enabled,
                        &s.subagent_editor.target_agent_id,
                        &s.subagent_editor.target_instance_id,
                    )
                    .map(|a| a.id.clone())
                    .or_else(|| enabled.first().map(|a| a.id.clone()))
                    .unwrap_or_else(|| FAVORITES_TAB.to_owned());
                    s.subagent_editor.model_picker_tab = default_tab;
                    tx.focus_when_shown("settings-subagent-mp-search-input", false);
                } else {
                    s.subagent_editor.open_menu = None;
                }
            })
            .child(model_trigger_icon)
            .child(
                text(model_trigger_label)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .max_w(220.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 11.5).color(t.text_muted)),
    );
    if !picker_open {
        model_picker_btn = model_picker_btn.hover(t.hover).press(t.selected);
    }

    if picker_open {
        mount_subagent_model_picker_popover(state, &host_agents, t, layer);
    }

    // Permission Mode capsule dropdown + Isolation inline choice
    let current_perm = PermissionChoice::from_wire(&ed.permission_mode, ed.read_only);
    let perm_btn = build_capsule_dropdown(
        "settings-subagent-perm-dd",
        current_perm.label().to_owned(),
        "选择权限模式",
        SubagentEditorMenu::PermissionMode,
        ed.open_menu == Some(SubagentEditorMenu::PermissionMode),
        t,
    );
    if ed.open_menu == Some(SubagentEditorMenu::PermissionMode) {
        let opts: Vec<EditorMenuItem> = PermissionChoice::ALL
            .iter()
            .copied()
            .map(|choice| {
                (
                    choice.label().to_owned(),
                    Some(choice.short_desc().to_owned()),
                    choice == current_perm,
                    Box::new(move |s: &mut DesktopState| {
                        s.subagent_editor.permission_mode = choice.as_wire().to_owned();
                        s.subagent_editor.read_only = choice == PermissionChoice::Plan;
                    }) as Box<dyn Fn(&mut DesktopState)>,
                )
            })
            .collect();
        mount_editor_dropdown(
            "settings-subagent-perm-dd",
            "settings-subagent-perm-scrim",
            236.0,
            opts,
            t,
            layer,
        );
    }

    let current_iso = if ed.isolation == "worktree" {
        IsolationChoice::Worktree
    } else {
        IsolationChoice::Shared
    };
    let isolation_strip = build_inline_choice_pill(
        "settings-subagent-isolation",
        &[
            ("共享", IsolationChoice::Shared),
            ("Worktree", IsolationChoice::Worktree),
        ],
        current_iso,
        t,
        |s, choice| {
            s.subagent_editor.isolation = match choice {
                IsolationChoice::Shared => "shared".to_owned(),
                IsolationChoice::Worktree => "worktree".to_owned(),
            };
        },
    );

    let core_body = col()
        .w_full()
        .child(settings_flat_row(
            "名称",
            "简短角色名，对话中可用 @名称 快速呼出",
            settings_field_input(
                Some(240.0),
                10.0,
                &ed.name,
                "子代理名称",
                "例如 Reviewer / Architect",
                t,
                |s| &mut s.subagent_editor.name,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "描述",
            "告诉主 Agent 何时该自动委派给此角色",
            settings_field_input(
                Some(300.0),
                10.0,
                &ed.description,
                "子代理描述",
                "例如 只读代码审查并输出分级修复建议",
                t,
                |s| &mut s.subagent_editor.description,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "模型",
            "默认自动继承当前会话，也可指定 Agent 与模型",
            model_picker_btn,
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "权限与隔离",
            "受父会话权限上限收敛；写代码建议选 Worktree",
            row()
                .gap(8.0)
                .center_y()
                .child(perm_btn)
                .child(isolation_strip),
            t,
        ));

    // Group 2: Single-border System Prompt textarea (`settings_group_section` supplies the outer card border)
    let prompt_body = el().w_full().min_h(108.0).px(16.0).py(12.0).child(
        TextArea::new(&ed.system_prompt)
            .plain()
            .label("角色指令")
            .placeholder("描述该子代理的专业职责、输出格式与边界约束…")
            .width(None)
            .rows(4)
            .line_home_end(true)
            .on_edit(|s: &mut DesktopState| &mut s.subagent_editor.system_prompt)
            .build(&t.kit)
            .key("settings-subagent-editor-prompt"),
    );

    // Collapsible Advanced Section (custom 9-tool allowlist + enabled toggle)
    let cursor = t.interactive_cursor();
    let selected_tool_count = SUBAGENT_TOOL_OPTIONS
        .iter()
        .filter(|name| ed.allowed_tools.iter().any(|t_name| t_name == **name))
        .count();
    let adv_summary = if ed.tools_mode_custom {
        format!("已限制 {selected_tool_count} 个工具")
    } else {
        "可用工具：默认全部".to_owned()
    };

    let adv_toggle = instant_interactive(
        row()
            .key("settings-subagent-advanced-toggle")
            .role("button")
            .label("展开或收起高级选项")
            .w_full()
            .h(34.0)
            .px(6.0)
            .gap(6.0)
            .center_y()
            .radius(8.0)
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.subagent_editor.advanced_open = !s.subagent_editor.advanced_open;
            })
            .child(
                icon(
                    if ed.advanced_open {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    12.0,
                )
                .color(t.text_muted),
            )
            .child(text("高级选项").font(t.ty_caption).color(t.text_secondary))
            .child(text(adv_summary).font(t.ty_small).color(t.text_muted)),
    );

    let mut page = col()
        .key("settings-subagents-editor")
        .w_full()
        .min_w(0.0)
        .gap(18.0)
        .child(top_bar)
        .child(settings_group_section("核心配置", None, core_body, t))
        .child(settings_group_section("角色指令", None, prompt_body, t))
        .child(adv_toggle);

    if ed.advanced_open {
        let current_tools_scope = if ed.tools_mode_custom {
            ToolsScopeChoice::Custom
        } else {
            ToolsScopeChoice::All
        };
        let tools_scope_strip = build_inline_choice_pill(
            "settings-subagent-tools-scope",
            &[
                ("默认全部", ToolsScopeChoice::All),
                ("自定义工具", ToolsScopeChoice::Custom),
            ],
            current_tools_scope,
            t,
            |s, choice| {
                let custom = choice == ToolsScopeChoice::Custom;
                s.subagent_editor.tools_mode_custom = custom;
                if custom && s.subagent_editor.allowed_tools.is_empty() {
                    if s.subagent_editor.permission_mode == "plan" || s.subagent_editor.read_only {
                        s.subagent_editor.allowed_tools =
                            vec!["Read".into(), "Grep".into(), "Glob".into()];
                    } else {
                        s.subagent_editor.allowed_tools = SUBAGENT_TOOL_OPTIONS
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect();
                    }
                }
            },
        );

        let mut adv_body = col().w_full().child(settings_flat_row(
            "可用工具",
            "按需限制该子代理可调用的工具白名单",
            tools_scope_strip,
            t,
        ));

        if ed.tools_mode_custom {
            let grid_header = row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!(
                        "已选 {selected_tool_count} / {}",
                        SUBAGENT_TOOL_OPTIONS.len()
                    ))
                    .font(t.ty_small)
                    .color(t.text_muted),
                )
                .child(el().grow(1.0))
                .child(quiet_text_btn(
                    "settings-subagent-tools-readonly",
                    "仅只读",
                    t.text_secondary,
                    t,
                    |s| {
                        s.subagent_editor.allowed_tools =
                            vec!["Read".into(), "Grep".into(), "Glob".into()];
                    },
                ))
                .child(quiet_text_btn(
                    "settings-subagent-tools-all",
                    "全选",
                    t.text_secondary,
                    t,
                    |s| {
                        s.subagent_editor.allowed_tools = SUBAGENT_TOOL_OPTIONS
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect();
                    },
                ));

            let mut grid = col().w_full().gap(6.0);
            for chunk in SUBAGENT_TOOL_OPTIONS.chunks(3) {
                let mut r = row().w_full().gap(6.0);
                for tool_name in chunk {
                    let checked = ed.allowed_tools.iter().any(|item| item == *tool_name);
                    let toggle_name = (*tool_name).to_owned();
                    let hint = tool_short_hint(tool_name);
                    let mut cell = row()
                        .key(format!("settings-subagent-tool-{tool_name}"))
                        .role("button")
                        .label(format!("切换工具 {tool_name}"))
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .h(30.0)
                        .px(9.0)
                        .gap(6.0)
                        .center_y()
                        .radius(8.0)
                        .fill(if checked {
                            t.selected
                        } else {
                            t.settings_input_bg
                        })
                        .border(
                            0.5,
                            if checked {
                                t.text_primary.alpha(0.32)
                            } else {
                                t.hairline
                            },
                        )
                        .cursor(cursor)
                        .on_press(move |s: &mut DesktopState| {
                            s.toggle_subagent_editor_tool(&toggle_name);
                        })
                        .child(
                            el().size(13.0, 13.0)
                                .radius(3.5)
                                .center()
                                .fill(if checked {
                                    t.text_primary
                                } else {
                                    Color::TRANSPARENT
                                })
                                .border(
                                    0.5,
                                    if checked {
                                        t.text_primary
                                    } else {
                                        t.control_border
                                    },
                                )
                                .children(
                                    checked.then(|| icon(&icons::CHECK, 9.0).color(t.content_bg)),
                                ),
                        )
                        .child(
                            text(*tool_name)
                                .font(t.ty_caption)
                                .color(if checked {
                                    t.text_primary
                                } else {
                                    t.text_secondary
                                })
                                .truncate(),
                        )
                        .child(el().grow(1.0));
                    if !hint.is_empty() {
                        cell = cell.child(text(hint).font(t.ty_small).color(t.text_muted));
                    }
                    if !checked {
                        cell = cell.hover(t.hover).press(t.selected);
                    }
                    r = r.child(instant_interactive(cell));
                }
                grid = grid.child(r);
            }

            adv_body = adv_body.child(
                col()
                    .key("settings-subagent-tools-grid")
                    .w_full()
                    .px(16.0)
                    .pb(12.0)
                    .gap(8.0)
                    .child(grid_header)
                    .child(grid),
            );
        }

        adv_body = adv_body
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "启用此子代理",
                "关闭后不再出现在 @ / 菜单与自动调度目录中",
                Switch::new(ed.enabled)
                    .flat()
                    .label("启用此子代理")
                    .hide_label()
                    .on_toggle(|s: &mut DesktopState| {
                        s.subagent_editor.enabled = !s.subagent_editor.enabled;
                    })
                    .build(&t.kit)
                    .key("settings-subagent-editor-enabled"),
                t,
            ));

        page = page.child(settings_group_section("工具与启用", None, adv_body, t));
    }

    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn compact_settings_model_picker_shrinks_the_list_within_the_window() {
        let mut state = DesktopState::default();
        crate::scene_settings_subagents_model_picker_dark(&mut state);
        let mut rt = Runtime::new(state, crate::view, (960.0, 620.0), Env::new(true, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let (panel, _) = rt
            .presented("settings-subagent-model-picker-popover")
            .unwrap();
        let (list, _) = rt.presented("settings-subagent-mp-list").unwrap();
        assert!(panel[1] >= 8.0 && panel[1] + panel[3] <= 612.5, "{panel:?}");
        assert!(
            list[3] > 100.0 && list[1] + list[3] <= panel[1] + panel[3] + 0.5,
            "{list:?}"
        );
    }
}
