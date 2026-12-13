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

use crate::state::{DesktopState, HomeSchedulePopover};
use crate::state_sync::{effort_short_label, permission_mode_label};
use crate::ui::icons;
use crate::ui::settings::instant_interactive;
use crate::ui::theme::{PigcodeTheme, hex_rgb, parse_hex_rgb};

pub const FAVORITES_TAB: &str = "__favorites__";
const DEFAULT_FAV_MODEL_KEY: &str = "__default__";

/// Old pickers keyed a model-less CLI favorite by display name. Toggle
/// that same entry when present so its star can actually be removed.
pub(super) fn favorite_key<'a>(
    state: &DesktopState,
    host: &str,
    id: &str,
    name: &'a str,
    model: Option<&'a str>,
) -> (&'a str, bool) {
    if let Some(key) = model {
        return (key, state.host_favorite_model(host, id, key));
    }
    if state.host_favorite_model(host, id, name) {
        return (name, true);
    }
    (
        DEFAULT_FAV_MODEL_KEY,
        state.host_favorite_model(host, id, DEFAULT_FAV_MODEL_KEY),
    )
}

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ModelPickerTarget {
    Conversation,
    AssistantCreate,
    AssistantChat,
    AssistantDefault,
    AssistantBackup,
}

impl ModelPickerTarget {
    fn host_id(self, state: &DesktopState) -> String {
        match self {
            Self::Conversation => state.selected_host_id.clone(),
            Self::AssistantCreate => state.bot_create_target_host().0,
            Self::AssistantChat | Self::AssistantDefault | Self::AssistantBackup => state
                .bots
                .selected_bot
                .as_ref()
                .map(|(h, _)| h.0.clone())
                .unwrap_or_default(),
        }
    }
    fn options(self, state: &DesktopState) -> Vec<AgentInstanceOption> {
        match self {
            Self::Conversation => state.enabled_composer_agent_options(),
            Self::AssistantCreate => state
                .bot_create_agent_options()
                .iter()
                .filter(|agent| {
                    crate::bots_types::BotCreateAgentStatus::from_instance(agent).can_create()
                })
                .cloned()
                .collect(),
            Self::AssistantChat | Self::AssistantDefault | Self::AssistantBackup => state
                .selected_bot_summary()
                .map(|bot| {
                    let project = if self == Self::AssistantChat {
                        state.current_bot_project_id()
                    } else {
                        None
                    };
                    state.scoped_picker_agents(&bot.host_id.0, project)
                })
                .unwrap_or_default(),
        }
    }

    fn selection(self, state: &DesktopState) -> (Option<String>, Option<String>) {
        match self {
            Self::Conversation => (
                state.selected_instance_id.clone(),
                state.selected_model_id.clone(),
            ),
            Self::AssistantCreate => state
                .bot_create_selected_agent()
                .map(|agent| (Some(agent.id.clone()), state.bot_create_model_id(agent)))
                .unwrap_or_default(),
            Self::AssistantChat | Self::AssistantDefault | Self::AssistantBackup => {
                let choice = state.bots.selected_bot.as_ref().and_then(|(h, b)| {
                    if self == Self::AssistantChat {
                        state
                            .current_bot_draft_key()
                            .and_then(|key| state.bot_chat_model(&key))
                    } else {
                        state.bot_default_model(h, b)
                    }
                });
                choice
                    .map(|value| (Some(value.instance_id), value.model_id))
                    .unwrap_or_default()
            }
        }
    }

    fn search(self, state: &DesktopState) -> &rune::TextEdit {
        if self == Self::Conversation {
            &state.model_picker_search
        } else {
            &state.bots.model_picker_search
        }
    }

    fn search_mut(self, state: &mut DesktopState) -> &mut rune::TextEdit {
        if self == Self::Conversation {
            &mut state.model_picker_search
        } else {
            &mut state.bots.model_picker_search
        }
    }

    fn active_tab(
        self,
        state: &DesktopState,
        options: &[AgentInstanceOption],
        current: Option<&str>,
    ) -> String {
        let requested = if self == Self::Conversation {
            &state.model_picker_tab
        } else {
            &state.bots.model_picker_tab
        };
        if requested == FAVORITES_TAB || options.iter().any(|inst| &inst.id == requested) {
            return requested.clone();
        }
        current
            .filter(|id| options.iter().any(|inst| inst.id == *id))
            .map(str::to_owned)
            .or_else(|| options.first().map(|inst| inst.id.clone()))
            .unwrap_or_else(|| FAVORITES_TAB.into())
    }

    fn set_tab(self, state: &mut DesktopState, tab: &str) {
        if self == Self::Conversation {
            state.model_picker_tab = tab.to_owned();
            state.model_picker_permission_open = false;
        } else {
            state.bots.model_picker_tab = tab.to_owned();
        }
    }

    fn select(self, state: &mut DesktopState, agent: &str, instance: &str, model: Option<String>) {
        match self {
            Self::Conversation => state.select_composer_agent_keep_open(instance, model),
            Self::AssistantCreate => {
                let draft = &mut state.bots.create_draft;
                if draft.submitting {
                    return;
                }
                draft.error = None;
                if draft.instance_id.as_deref() != Some(instance) || draft.model_id != model {
                    draft.effort = None;
                }
                draft.instance_id = Some(instance.to_owned());
                draft.model_id = model;
            }
            Self::AssistantChat => {
                if let Some(key) = state.current_bot_draft_key() {
                    let previous = state.bot_chat_model(&key);
                    let effort = previous
                        .filter(|p| p.instance_id == instance && p.model_id == model)
                        .and_then(|p| p.effort);
                    state.bots.topic_models.insert(
                        key,
                        crate::bots_types::BotChatModel {
                            instance_id: instance.into(),
                            model_id: model,
                            effort,
                        },
                    );
                    state.persist_ui_prefs();
                }
            }
            Self::AssistantDefault => {
                state.set_bot_primary_model(agent.to_owned(), Some(instance.to_owned()), model)
            }
            Self::AssistantBackup => state.add_bot_backup_model(BotBackupModel {
                agent_id: agent.into(),
                instance_id: Some(instance.into()),
                model_id: model,
                effort: None,
            }),
        }
    }

    fn effort(self, state: &DesktopState) -> Option<String> {
        match self {
            Self::Conversation => state.effective_selected_effort(),
            Self::AssistantCreate => state.bots.create_draft.effort.clone(),
            Self::AssistantChat => state
                .current_bot_draft_key()
                .and_then(|key| state.bot_chat_model(&key))
                .and_then(|choice| choice.effort),
            Self::AssistantDefault => state
                .bots
                .selected_bot
                .as_ref()
                .and_then(|(h, b)| state.bot_default_model(h, b))
                .and_then(|choice| choice.effort),
            Self::AssistantBackup => None,
        }
    }

    fn set_effort(self, state: &mut DesktopState, value: Option<String>) {
        match self {
            Self::Conversation => state.set_composer_effort(value),
            Self::AssistantCreate => state.bots.create_draft.effort = value,
            Self::AssistantChat => {
                if let Some(key) = state.current_bot_draft_key()
                    && let Some(mut choice) = state.bot_chat_model(&key)
                {
                    choice.effort = value;
                    state.bots.topic_models.insert(key, choice);
                    state.persist_ui_prefs();
                }
            }
            Self::AssistantDefault => state.update_bot_policy_patch(|params, detail| {
                detail.default_effort.clone_from(&value);
                params.default_effort = Some(value);
            }),
            Self::AssistantBackup => {}
        }
    }

    fn close(self, state: &mut DesktopState) {
        if self == Self::Conversation {
            state.agent_picker_open = false;
            state.model_picker_permission_open = false;
        } else {
            state.close_all_bot_popovers();
        }
    }
}

pub(super) fn model_chip(key: &'static str, label: String, open: bool, t: &PigcodeTheme) -> El {
    let chip = row()
        .key(key)
        .role("button")
        .label(label)
        .h(26.0)
        .px(7.0)
        .gap(5.0)
        .center_y()
        .radius(13.0)
        .cursor(t.interactive_cursor());
    if open {
        chip.fill(t.selected)
    } else {
        chip.hover(t.hover).press(t.selected)
    }
}

/// The same model chip and picker are mounted at the chat header, creation form, and settings row.
pub(super) fn assistant_model_chip(
    target: ModelPickerTarget,
    anchor: &'static str,
    header: Option<super::bots::chat::BotHeaderModelDisplay>,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let is_header = header.is_some();
    let create = target == ModelPickerTarget::AssistantCreate;
    let open = if create {
        state.bots.create_draft.model_menu_open
    } else if is_header {
        state.bots.header_model_menu_open
    } else {
        state.bots.model_menu_open
    };
    let options = target.options(state);
    let (selected_instance, selected_model) = target.selection(state);
    let instance_id = selected_instance
        .as_deref()
        .or_else(|| header.as_ref().and_then(|h| h.instance_id.as_deref()));
    let instance = options
        .iter()
        .find(|inst| Some(inst.id.as_str()) == instance_id);
    let agent_id = instance
        .map(icons::option_key)
        .or_else(|| header.as_ref().map(|h| h.agent_id.as_str()))
        .unwrap_or("");
    let model = instance.and_then(|inst| {
        selected_model
            .as_ref()
            .or(inst.default_model_id.as_ref())
            .and_then(|id| inst.models.iter().find(|model| &model.id == id))
    });
    let name = model
        .map(|m| m.display_name.as_str())
        .or(selected_model.as_deref())
        .or_else(|| header.as_ref().map(|h| h.label.as_str()))
        .unwrap_or(if instance.is_some() {
            "跟随 CLI 默认"
        } else {
            "选择模型"
        });
    let instance_name = instance.map_or(agent_id, |inst| inst.display_name.as_str());
    let accent = instance.and_then(|inst| inst.accent_color.as_deref());
    let same_brand = icons::count_same_brand(
        agent_id,
        instance_id,
        instance_name,
        options.iter().map(|inst| {
            (
                icons::option_key(inst),
                Some(inst.id.as_str()),
                inst.display_name.as_str(),
            )
        }),
    );
    let width = super::transcript::effective_transcript_stage_width(state);
    let help = header.as_ref().map_or_else(
        || {
            if name == "选择模型" {
                name.to_owned()
            } else {
                format!("选择模型 · {name}")
            }
        },
        |h| format!("已选 {name}。{}", h.help),
    );
    let mut base = model_chip(anchor, help.clone(), open, t);
    if target == ModelPickerTarget::AssistantDefault {
        base = base
            .h(32.0)
            .px(11.0)
            .radius(16.0)
            .border(0.5, t.control_border)
            .fill(if open {
                t.selected
            } else {
                t.settings_control_bg
            });
    }
    let mut chip = base
        .help(help)
        .disabled(create && state.bots.create_draft.submitting)
        .on_press_tx(move |s: &mut DesktopState, tx| {
            if create && s.bots.create_draft.submitting {
                return;
            }
            s.close_all_bot_popovers();
            if !open {
                if create {
                    s.bots.create_draft.model_menu_open = true;
                } else if is_header {
                    s.bots.header_model_menu_open = true;
                } else {
                    s.bots.model_menu_open = true;
                }
                tx.focus_when_shown("model-picker-search-input", false);
            }
        })
        .child(icons::agent_instance_icon(
            agent_id,
            instance_id,
            instance_name,
            accent,
            icons::should_show_instance_badge(same_brand, accent),
            15.0,
            if open { t.selected } else { t.pane_bg },
            t,
        ));
    if !is_header || width >= 420.0 {
        let label_w = if is_header {
            (width * 0.22).clamp(60.0, 180.0)
        } else {
            164.0
        };
        chip = chip.child(
            text(name.to_owned())
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .max_w(label_w),
        );
        if (!is_header || width >= 560.0)
            && let Some(effort) = target.effort(state)
        {
            chip = chip.child(
                text(effort_short_label(&effort, &effort).to_owned())
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        }
    }
    if open {
        mount_model_picker(target, anchor, Placement::BottomEnd, state, t, layer);
    }
    instant_interactive(chip.child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted)))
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
            icons::option_key(inst),
            Some(inst.id.as_str()),
            inst.display_name.as_str(),
        ),
        None => (
            state.selected_instance_id.as_deref().unwrap_or(""),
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
                icons::option_key(a),
                Some(a.id.as_str()),
                a.display_name.as_str(),
            )
        }),
    );
    let chip_show_badge = icons::should_show_instance_badge(chip_same_brand, selected_accent_hex);

    let (perm_icon, perm_color) = permission_icon_and_color(state.selected_permission_mode, t);
    let open = state.agent_picker_open;

    let compact = super::transcript::effective_transcript_stage_width(state) < 460.0;
    let mut chip = model_chip(
        "composer-agent-chip",
        format!("切换 Agent 与模型：{}", state.selected_agent_label),
        open,
        t,
    )
    .shrink()
    .min_w(68.0)
    .help(state.selected_agent_label.clone())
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
    .child(if selected_agent.is_some() {
        icons::agent_instance_icon(
            chip_agent_id,
            chip_instance_id,
            chip_agent_name,
            selected_accent_hex,
            chip_show_badge,
            15.0,
            if open { t.selected } else { t.content_bg },
            t,
        )
    } else if state.project_agents.needs_choice {
        icon(&icons::ALERT_CIRCLE, 15.0).color(t.warning)
    } else {
        icon(&icons::CPU, 15.0).color(t.text_secondary)
    });
    chip = chip.child(
        text(state.selected_agent_label.clone())
            .font(t.ty_caption)
            .color(t.text_primary)
            .truncate()
            .min_w(0.0)
            .shrink()
            .max_w(164.0),
    );

    if !compact && let Some(eff) = state.effective_selected_effort() {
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
    if state.selected_plan_mode && !compact {
        chip = chip.child(text("Plan").font(t.ty_small).color(t.text_secondary));
    }

    chip = chip
        .child(icon(perm_icon, 12.5).color(perm_color))
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));

    if open {
        mount_model_picker(
            ModelPickerTarget::Conversation,
            "composer-agent-chip",
            Placement::TopEnd,
            state,
            t,
            layer,
        );
    }

    chip
}

pub(super) fn mount_model_picker(
    target: ModelPickerTarget,
    anchor: &'static str,
    placement: Placement,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let options = target.options(state);
    let (instance, model) = target.selection(state);
    let active_tab = target.active_tab(state, &options, instance.as_deref());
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
        .checked(fav_selected)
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
        .on_press(move |s: &mut DesktopState| target.set_tab(s, FAVORITES_TAB))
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
        let is_current = instance.as_deref() == Some(inst.id.as_str());
        let tab_id = inst.id.clone();
        let same_brand_count = icons::count_same_brand(
            icons::option_key(inst),
            Some(&inst.id),
            &inst.display_name,
            options.iter().map(|a| {
                (
                    icons::option_key(a),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let cutout_bg = if selected { t.selected } else { t.field_bg };

        let mut brand_el = icons::agent_instance_icon(
            icons::option_key(inst),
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
            .checked(selected)
            .label(instance_label(&options, inst))
            .help(instance_label(&options, inst))
            .size(34.0, 34.0)
            .radius(8.0)
            .center()
            .cursor(t.interactive_cursor())
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| target.set_tab(s, &tab_id))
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
    let query_raw = target.search(state).text.clone();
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
                TextInput::new(target.search(state))
                    .plain()
                    .label("搜索模型")
                    .placeholder("搜索模型…")
                    .width(None)
                    .on_edit(move |s: &mut DesktopState| target.search_mut(s))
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
                .on_press(move |s: &mut DesktopState| target.search_mut(s).replace_text(""))
                .child(icon(&icons::CLOSE, 10.5).color(t.text_muted)),
        );
    }

    let favorite_host = target.host_id(state);
    let rows = collect_picker_rows(state, &favorite_host, &options, &active_tab, &query);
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
                    text(
                        if target == ModelPickerTarget::Conversation
                            && state.selected_project_id.is_some()
                        {
                            "当前项目暂无可用 Agent"
                        } else {
                            "当前主机暂无可用 Agent"
                        },
                    )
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
                        .on_press(move |s: &mut DesktopState| {
                            let host = target.host_id(s);
                            target.close(s);
                            s.open_agent_settings_on(&host);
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
        let grouped = options
            .iter()
            .any(|a| a.id == active_tab && a.driver_kind.as_deref() == Some("fx"));
        let mut last_group = String::new();
        for (idx, item) in rows.into_iter().enumerate() {
            if grouped
                && let Some(group) = item.model_id.as_deref().and_then(fx_backend_label)
                && group != last_group
            {
                last_group = group.to_owned();
                list_col = list_col.child(
                    row()
                        .w_full()
                        .px(10.)
                        .pt(10.)
                        .pb(3.)
                        .child(text(group.to_owned()).font(t.ty_small).color(t.text_muted)),
                );
            }
            let is_current = if target == ModelPickerTarget::AssistantBackup {
                state.selected_bot_detail().is_some_and(|detail| {
                    detail.backup_models.iter().any(|backup| {
                        backup.agent_id == item.agent_id
                            && backup.instance_id.as_deref() == Some(&item.instance_id)
                            && backup.model_id == item.model_id
                    })
                })
            } else {
                instance.as_deref() == Some(&item.instance_id)
                    && (item.model_id.is_none() || model == item.model_id)
            };
            let agent_choose = item.agent_id.clone();
            let (fav_model_key, is_fav) = favorite_key(
                state,
                &favorite_host,
                &item.instance_id,
                &item.instance_name,
                item.model_id.as_deref(),
            );

            let iid_choose = item.instance_id.clone();
            let mid_choose = item.model_id.clone();
            let hid_fav = favorite_host.clone();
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

            let mut sub_parts = vec![instance_description(
                &options,
                &item.instance_id,
                &item.instance_name,
            )];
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
                    s.toggle_host_favorite_model(&hid_fav, &iid_fav, &mid_fav);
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
                .checked(is_current)
                .focusable(true)
                .focus_on_press()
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
                    target.select(s, &agent_choose, &iid_choose, mid_choose.clone());
                });

            if active_tab == FAVORITES_TAB {
                let fav_inst = options.iter().find(|a| a.id == item.instance_id);
                let fav_accent = fav_inst.and_then(|a| a.accent_color.as_deref());
                let fav_same = icons::count_same_brand(
                    fav_inst.map_or(item.agent_id.as_str(), icons::option_key),
                    Some(&item.instance_id),
                    &item.instance_name,
                    options.iter().map(|a| {
                        (
                            icons::option_key(a),
                            Some(a.id.as_str()),
                            a.display_name.as_str(),
                        )
                    }),
                );
                let fav_badge = icons::should_show_instance_badge(fav_same, fav_accent);
                row_el = row_el.child(icons::agent_instance_icon(
                    fav_inst.map_or(item.agent_id.as_str(), icons::option_key),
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
                text(instance_label(&options, inst))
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
        .fill(t.pane_bg)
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
    let selected = options
        .iter()
        .find(|inst| Some(inst.id.as_str()) == instance.as_deref())
        .and_then(|inst| {
            let id = model.as_ref().or(inst.default_model_id.as_ref())?;
            inst.models.iter().find(|option| &option.id == id)
        });
    let selected = if target == ModelPickerTarget::Conversation {
        state.selected_composer_model()
    } else {
        selected
    };
    let efforts = selected.map_or(&[][..], |model| model.efforts.as_slice());
    let can_inherit = target == ModelPickerTarget::AssistantChat
        && state
            .current_bot_draft_key()
            .is_some_and(|key| state.bots.topic_models.contains_key(&key));
    let show_footer = target == ModelPickerTarget::Conversation
        || can_inherit
        || (target != ModelPickerTarget::AssistantBackup && !efforts.is_empty());
    let mut frame = col()
        .key("model-picker-popover")
        .w(492.0_f32.min((state.window_size[0] - 16.0).max(160.0)))
        .h(344.0_f32.min((state.window_size[1] - 16.0).max(140.0)))
        .clip_rounded(11.0)
        .on_key_preview(handle_model_picker_key);
    if target == ModelPickerTarget::AssistantCreate && state.hosts.len() > 1 {
        let mut hosts = row()
            .key("bot-create-hosts")
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(6.0)
            .gap(4.0)
            .scroll_x()
            .scroll_edge_fade(10.0);
        for host in &state.hosts {
            let id = host.id.clone();
            hosts = hosts.child(crate::ui::settings::pill_secondary_btn(
                format!("bot-create-host-{id}"),
                host.name.clone(),
                None,
                state.bots.create_draft.host_id == id,
                t,
                move |s| {
                    if s.bots.create_draft.submitting || s.bots.create_draft.host_id == id {
                        return;
                    }
                    s.bots.create_draft.error = None;
                    s.bots.create_draft.host_id = id.clone();
                    s.bots.create_draft.instance_id = None;
                    s.bots.create_draft.model_id = None;
                    s.bots.create_draft.effort = None;
                    s.bots.model_picker_tab.clear();
                    s.bots.model_picker_search.replace_text("");
                },
            ));
        }
        frame = frame.child(hosts);
    }
    frame = frame.child(body);
    if show_footer {
        frame = frame
            .child(el().w_full().h(1.0).fill(t.hairline).a11y_hidden())
            .child(build_picker_footer(target, efforts, state, t));
    }

    layer.push(
        scrim::<DesktopState>("model-picker-scrim", move |s| target.close(s))
            .fill(Color::TRANSPARENT),
    );
    // Inset inner clipped surface by 1px so opaque rail/pane/footer fills never paint over
    // `popover::raised`'s outer 1px rounded border.
    let surface = popover::raised(&t.kit, el().padding(1.0).child(frame), 12.0).on_press(
        |s: &mut DesktopState| {
            s.model_picker_permission_open = false;
        },
    );
    layer.push(popover::anchored(&t.kit, surface, anchor, placement, 8.0));

    if target == ModelPickerTarget::Conversation && state.model_picker_permission_open {
        mount_permission_submenu(state, t, layer);
    }
}

fn build_picker_footer(
    target: ModelPickerTarget,
    model_efforts: &[pigcode_protocol::ModelEffortOption],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let effective_effort = target.effort(state);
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
            .on_press(move |s: &mut DesktopState| {
                target.set_effort(s, None);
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
                    target.set_effort(s, next_val.clone());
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

    let footer = row()
        .key("model-picker-footer")
        .w_full()
        .h(42.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .fill(t.field_bg)
        .children(effort_control);
    if target == ModelPickerTarget::AssistantChat
        && state
            .current_bot_draft_key()
            .is_some_and(|key| state.bots.topic_models.contains_key(&key))
    {
        return footer
            .child(el().grow(1.0))
            .child(crate::ui::settings::quiet_text_btn(
                "bot-model-inherit",
                "跟随助手默认",
                t.text_secondary,
                t,
                |s| {
                    if let Some(key) = s.current_bot_draft_key() {
                        s.bots.topic_models.remove(&key);
                        s.persist_ui_prefs();
                    }
                },
            ));
    }
    if target != ModelPickerTarget::Conversation {
        return footer;
    }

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

    footer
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

pub(super) fn fx_backend_label(id: &str) -> Option<&str> {
    let (provider, _) = id.split_once(':')?;
    Some(match provider {
        "gateway" => "Vercel AI Gateway",
        "google" => "Google",
        "codex" => "Codex 订阅",
        "grok" => "Grok 订阅",
        _ => provider,
    })
}

fn instance_label(options: &[AgentInstanceOption], agent: &AgentInstanceOption) -> String {
    instance_description(options, &agent.id, &agent.display_name)
}

fn instance_description(options: &[AgentInstanceOption], id: &str, name: &str) -> String {
    if options
        .iter()
        .any(|other| other.id != id && other.display_name == name)
    {
        format!("{name} · {id}")
    } else {
        name.to_owned()
    }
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
    host_id: &str,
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
                if favorite_key(state, host_id, &inst.id, &inst.display_name, None).1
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
                    if state.host_favorite_model(host_id, &inst.id, &model.id)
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
    let target =
        if state.nav == crate::state::PrimaryNav::Bots && state.bots.create_draft.model_menu_open {
            ModelPickerTarget::AssistantCreate
        } else if state.nav == crate::state::PrimaryNav::Bots && state.bots.header_model_menu_open {
            ModelPickerTarget::AssistantChat
        } else if state.nav == crate::state::PrimaryNav::Bots && state.bots.model_menu_open {
            ModelPickerTarget::AssistantDefault
        } else if state.nav == crate::state::PrimaryNav::Bots && state.bots.backup_model_menu_open {
            ModelPickerTarget::AssistantBackup
        } else if state.agent_picker_open {
            ModelPickerTarget::Conversation
        } else {
            return false;
        };
    if ev.key == Key::Escape {
        if target == ModelPickerTarget::Conversation && state.model_picker_permission_open {
            state.model_picker_permission_open = false;
        } else {
            target.close(state);
        }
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
        if select_picker_row_at(target, state, idx) {
            if target == ModelPickerTarget::Conversation {
                state.model_picker_permission_open = false;
            }
            return true;
        }
    }

    ev.key == Key::Enter
        && (target != ModelPickerTarget::Conversation || !state.model_picker_permission_open)
        && !ev.mods.shift
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && select_picker_row_at(target, state, 0)
}

fn select_picker_row_at(target: ModelPickerTarget, state: &mut DesktopState, idx: usize) -> bool {
    let options = target.options(state);
    let (instance, _) = target.selection(state);
    let active_tab = target.active_tab(state, &options, instance.as_deref());
    let query = target.search(state).text.trim().to_ascii_lowercase();
    let favorite_host = target.host_id(state);
    let rows = collect_picker_rows(state, &favorite_host, &options, &active_tab, &query);
    let Some(chosen) = rows.get(idx) else {
        return false;
    };
    target.select(
        state,
        &chosen.agent_id,
        &chosen.instance_id,
        chosen.model_id.clone(),
    );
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
        .map(icons::option_key)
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
                icons::option_key(a),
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
            icons::option_key(inst),
            Some(&inst.id),
            &inst.display_name,
            options.iter().map(|a| {
                (
                    icons::option_key(a),
                    Some(a.id.as_str()),
                    a.display_name.as_str(),
                )
            }),
        );
        let show_badge =
            icons::should_show_instance_badge(same_brand_count, inst.accent_color.as_deref());
        let cutout_bg = if selected { t.selected } else { t.field_bg };

        let mut brand_el = icons::agent_instance_icon(
            icons::option_key(inst),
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
            .label(instance_label(options, inst))
            .help(instance_label(options, inst))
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

    let rows = collect_picker_rows(state, host_id, options, &active_tab, &query);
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
                    text(if state.home_schedules.form.project_id.is_some() {
                        "当前项目暂无可用 Agent"
                    } else {
                        "当前主机暂无可用 Agent"
                    })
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
                            s.open_agent_settings_on(&s.home_schedule_active_host_id());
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
        let grouped = options
            .iter()
            .any(|a| a.id == active_tab && a.driver_kind.as_deref() == Some("fx"));
        let mut last_group = String::new();
        for (idx, item) in rows.into_iter().enumerate() {
            if grouped
                && let Some(group) = item.model_id.as_deref().and_then(fx_backend_label)
                && group != last_group
            {
                last_group = group.to_owned();
                list_col = list_col.child(
                    row()
                        .w_full()
                        .px(10.)
                        .pt(10.)
                        .pb(3.)
                        .child(text(group.to_owned()).font(t.ty_small).color(t.text_muted)),
                );
            }
            let is_current = effective_iid == Some(item.instance_id.as_str())
                && match item.model_id.as_deref() {
                    Some(mid) => effective_mid == Some(mid),
                    None => effective_mid.is_none(),
                };
            let (fav_model_key, is_fav) = favorite_key(
                state,
                host_id,
                &item.instance_id,
                &item.instance_name,
                item.model_id.as_deref(),
            );

            let hid_choose = host_id.to_owned();
            let hid_fav = host_id.to_owned();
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

            let mut sub_parts = vec![instance_description(
                options,
                &item.instance_id,
                &item.instance_name,
            )];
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
                    s.toggle_host_favorite_model(&hid_fav, &iid_fav, &mid_fav);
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
                    fav_inst.map_or(item.agent_id.as_str(), icons::option_key),
                    Some(&item.instance_id),
                    &item.instance_name,
                    options.iter().map(|a| {
                        (
                            icons::option_key(a),
                            Some(a.id.as_str()),
                            a.display_name.as_str(),
                        )
                    }),
                );
                let fav_badge = icons::should_show_instance_badge(fav_same, fav_accent);
                row_el = row_el.child(
                    icons::agent_instance_icon(
                        fav_inst.map_or(item.agent_id.as_str(), icons::option_key),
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
                text(instance_label(options, inst))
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
        .fill(t.pane_bg)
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
    let rows = collect_picker_rows(state, &host_id, &options, &active_tab, &query);
    let Some(chosen) = rows.get(idx) else {
        return false;
    };
    state.select_home_schedule_model(&host_id, &chosen.instance_id, chosen.model_id.clone());
    true
}

#[cfg(test)]
mod tests {
    use super::format_context_window;

    #[test]
    fn cli_default_favorite_honors_old_names_and_can_be_unstarred() {
        let mut state = crate::state::DesktopState::new_live();
        state.favorite_models.insert("mycli/老账号".into());
        let (old, active) = super::favorite_key(&state, "a", "mycli", "老账号", None);
        assert!(active);
        state.toggle_host_favorite_model("a", "mycli", old);
        let (new, active) = super::favorite_key(&state, "a", "mycli", "老账号", None);
        assert!(!active);
        state.toggle_host_favorite_model("a", "mycli", new);
        assert!(super::favorite_key(&state, "a", "mycli", "重命名", None).1);
        assert!(super::favorite_key(&state, "b", "mycli", "老账号", None).1);
    }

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
