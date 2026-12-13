//! Host-driven, two-column driver picker. Selection is a draft operation.
use super::*;
use pigcode_protocol::methods::AgentDriverInfo;

type Provider = MultiInstanceProvider;
type SourceTab = AddAgentMoreSourceTab;

fn choice(driver: &AgentDriverInfo, p: Provider, selected: bool, t: &PigcodeTheme) -> El {
    let mut item = row()
        .key(format!("new-instance-provider-{}", p.slug_prefix()))
        .role("button")
        .label(format!("选择 {}", driver.label))
        .cursor(t.interactive_cursor())
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h(46.0)
        .px(13.0)
        .gap(10.0)
        .center_y()
        .radius(12.0)
        .fill(if selected {
            t.selected
        } else {
            t.settings_card_bg
        })
        .border(
            1.0,
            if selected {
                t.primary_bg
            } else {
                t.settings_card_border
            },
        )
        .on_press(move |s: &mut DesktopState| {
            s.select_new_instance_provider(p);
            s.settings.add_agent_wizard.more_sources_tab = SourceTab::OfficialRegistry;
            s.settings.custom_acp.open = false;
        })
        .child(icons::agent_brand_icon(
            p.brand_id(),
            Some(p.brand_id()),
            &driver.label,
            20.,
            t,
        ))
        .child(
            text(driver.label.clone())
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0)
                .min_w(0.)
                .truncate(),
        )
        .children(
            driver
                .early_access
                .then(|| quiet_badge("抢先体验", t.warning, t)),
        )
        .children(selected.then(|| {
            el().size(18., 18.)
                .radius(9.)
                .center()
                .fill(t.primary_bg)
                .child(icon(&icons::CHECK, 11.).color(t.primary_fg))
        }));
    if !selected {
        item = item.hover(t.hover).press(t.selected)
    }
    instant_interactive(item)
}

fn grid(state: &DesktopState, t: &PigcodeTheme, all: &[AgentDriverInfo], featured: bool) -> El {
    let selected = state.settings.new_instance_draft.provider;
    let wizard = &state.settings.add_agent_wizard;
    let has_source =
        wizard.more_sources_open && wizard.more_sources_tab != SourceTab::OfficialRegistry;
    let drivers: Vec<_> = all
        .iter()
        .filter(|d| d.featured == featured && d.driver_kind != "acpRegistry")
        .filter_map(|d| Some((d, Provider::from_driver(&d.driver_kind)?)))
        .collect();
    let columns = if state.window_size[0] < 540. { 1 } else { 2 };
    let mut grid = col()
        .key(if featured {
            "new-instance-provider-bar"
        } else {
            "wizard-extra-providers"
        })
        .w_full()
        .gap(9.);
    for pair in drivers.chunks(columns) {
        let mut line = row().w_full().gap(10.);
        for &(d, p) in pair {
            line = line.child(choice(d, p, !has_source && selected == p, t));
        }
        if pair.len() < columns {
            line = line.child(el().w(0.).grow(1.).a11y_hidden())
        }
        grid = grid.child(line);
    }
    grid
}

pub(super) fn select(state: &DesktopState, t: &PigcodeTheme) -> (El, El) {
    let setup = &state.settings.agent_setup;
    let wizard = &state.settings.add_agent_wizard;
    let mut footer = row()
        .w_full()
        .center_y()
        .gap(8.)
        .child(quiet_text_btn(
            "wizard-cancel-btn",
            "取消",
            t.text_secondary,
            t,
            DesktopState::close_add_agent_wizard,
        ))
        .child(el().grow(1.));
    let mut body = col().key("wizard-step-select-type").w_full().gap(11.);
    if let Some(message) = &setup.error {
        return (
            body.child(
                text(message.clone())
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
            ),
            footer.child(pill_primary_btn(
                "wizard-reload",
                "重试",
                t,
                DesktopState::request_agent_catalog,
            )),
        );
    }
    let Some(catalog) = &setup.catalog else {
        return (
            body.child(
                text("正在读取主机支持的 Agent…")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            ),
            footer,
        );
    };
    let selected = state.settings.new_instance_draft.provider;
    let registry = catalog
        .drivers
        .iter()
        .any(|driver| driver.driver_kind == "acpRegistry");
    let extra = catalog
        .drivers
        .iter()
        .any(|driver| !driver.featured && driver.driver_kind != "acpRegistry");
    let can_configure = catalog
        .drivers
        .iter()
        .any(|d| d.driver_kind == selected.driver_kind())
        && selected != Provider::Acp;
    let open = wizard.more_sources_open;
    let local = state.agent_setup_is_local();
    let manual = registry && open && wizard.more_sources_tab == SourceTab::ManualId;
    let mut manual_action = None;
    if catalog.drivers.iter().any(|d| d.featured) {
        body = body
            .child(
                text("选择 Agent 类型")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
            .child(grid(state, t, &catalog.drivers, true));
    } else if !extra && !registry {
        body = body.child(
            text("当前主机未提供可添加的 Agent")
                .font(t.ty_caption)
                .color(t.text_secondary),
        );
    }
    if extra || registry {
        let disclosure = instant_interactive(
            row()
                .key("wizard-more-sources-toggle")
                .role("button")
                .label(if open {
                    "收起更多"
                } else {
                    "更多类型与 ACP 扩展"
                })
                .cursor(t.interactive_cursor())
                .h(30.)
                .px(6.)
                .gap(6.)
                .center_y()
                .radius(7.)
                .hover(t.hover)
                .press(t.selected)
                .on_press(|s: &mut DesktopState| s.wizard_toggle_more_sources())
                .child(
                    icon(
                        if open {
                            &icons::CHEVRON_UP
                        } else {
                            &icons::CHEVRON_DOWN
                        },
                        12.,
                    )
                    .color(t.text_muted),
                )
                .child(
                    text(if open {
                        "收起更多"
                    } else {
                        "更多类型与 ACP 扩展"
                    })
                    .font(t.ty_caption)
                    .color(t.text_secondary),
                ),
        );
        body = body.child(row().w_full().child(disclosure));
        if open {
            if extra {
                body = body.child(grid(state, t, &catalog.drivers, false));
            }
            if registry {
                body = body.child(hairline(t.hairline).w_full()).child(
                    row()
                        .w_full()
                        .center_y()
                        .flex_wrap()
                        .gap(8.)
                        .child(
                            text("ACP 扩展")
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .grow(1.),
                        )
                        .child(build_inline_choice_pill(
                            "wizard-more-sources-tabs",
                            &[
                                ("搜索目录", SourceTab::OfficialRegistry),
                                ("手动输入 ID", SourceTab::ManualId),
                                ("本地命令", SourceTab::CustomCommand),
                            ],
                            wizard.more_sources_tab,
                            t,
                            DesktopState::wizard_select_more_sources_tab,
                        )),
                );
                body = body.child(match wizard.more_sources_tab {
                    SourceTab::OfficialRegistry => build_acp_registry_group(state, t),
                    SourceTab::ManualId => {
                        let (form, action) = manual_entry(state, t);
                        manual_action = action;
                        form
                    }
                    SourceTab::CustomCommand => local_form(state, t),
                });
            }
        }
    }
    if let Some(err) = &state.settings.new_instance_draft.error {
        body = body.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
    }
    if setup.preparing.is_some() || setup.loading.is_some() || wizard.awaiting_creation {
        let status = if setup.preparing.is_some() {
            "正在准备运行时…"
        } else if wizard.awaiting_creation {
            "正在添加…"
        } else {
            "正在读取目录…"
        };
        footer = footer.child(text(status).font(t.ty_caption).color(t.text_secondary));
    } else if manual {
        if let Some(action) = manual_action {
            footer = footer.child(action);
        }
    } else if local {
        footer = footer.child(pill_primary_btn(
            "custom-acp-save",
            "下一步",
            t,
            DesktopState::wizard_confirm_local_acp,
        ));
    } else if can_configure && selected == Provider::Codex {
        if setup.supports_managed_codex() {
            footer = footer.flex_wrap().child(quiet_text_btn(
                "wizard-managed-codex",
                "改用 ChatGPT 账号",
                t.text_secondary,
                t,
                DesktopState::open_managed_codex,
            ));
        }
        footer = footer
            .child(pill_secondary_btn(
                "wizard-next-btn",
                "手动配置",
                None,
                false,
                t,
                DesktopState::wizard_confirm_agent_type,
            ))
            .child(pill_primary_btn(
                "wizard-login-codex",
                "登录 Codex",
                t,
                DesktopState::quick_codex_login,
            ));
    } else if can_configure {
        footer = footer.child(pill_primary_btn(
            "wizard-next-btn",
            "下一步",
            t,
            DesktopState::wizard_confirm_agent_type,
        ));
    }
    (body, footer)
}

pub(super) fn managed_account(state: &DesktopState, t: &PigcodeTheme) -> (El, El) {
    let draft = state
        .settings
        .agent_setup
        .managed
        .as_ref()
        .expect("managed account route");
    let field = el()
        .w(216.)
        .h(32.)
        .px(10.)
        .radius(8.)
        .center_y()
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextInput::new(&draft.name)
                .plain()
                .label("账号名称")
                .placeholder("个人或工作")
                .text_style(t.ty_caption)
                .height(26.)
                .width(None)
                .on_edit(|s: &mut DesktopState| {
                    &mut s
                        .settings
                        .agent_setup
                        .managed
                        .as_mut()
                        .expect("active account")
                        .name
                })
                .on_change(|s: &mut DesktopState, _: &mut Tx| {
                    s.settings.new_instance_draft.error = None
                })
                .on_key(|s: &mut DesktopState, ev: &KeyEvent, _: &mut Tx| {
                    if ev.key == Key::Enter
                        && !ev.mods.shift
                        && s.settings
                            .agent_setup
                            .managed
                            .as_ref()
                            .is_some_and(|a| !a.name.is_composing())
                    {
                        s.create_managed_codex();
                        return true;
                    }
                    false
                })
                .build(&t.kit)
                .key("wizard-account-name"),
        );
    let mut body = col()
        .key("wizard-account")
        .w_full()
        .gap(12.)
        .child(
            text("添加 ChatGPT 账号")
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        )
        .child(settings_group_card(
            col()
                .w_full()
                .child(settings_flat_row(
                    "账号名称",
                    "用于区分多个 ChatGPT 账号",
                    field,
                    t,
                ))
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(
                    "显示名称",
                    "添加后仍可修改",
                    text(format!("ChatGPT - {}", draft.name.text.trim()))
                        .max_w(240.)
                        .truncate()
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                    t,
                )),
            t,
        ))
        .child(
            text("首次登录需下载并校验约 200 MB 的官方 Codex。账号独立保存，不影响终端中的登录。")
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    if let Some(error) = &state.settings.new_instance_draft.error {
        body = body.child(
            text(error.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap(),
        );
    }
    let mut footer = row()
        .w_full()
        .center_y()
        .gap(8.)
        .child(quiet_text_btn(
            "wizard-back-btn",
            "上一步",
            t.text_secondary,
            t,
            |s| s.wizard_go_to_step(AddAgentWizardStep::SelectType),
        ))
        .child(el().grow(1.));
    footer = footer.child(if state.settings.add_agent_wizard.awaiting_creation {
        text("正在添加账号…")
            .font(t.ty_caption)
            .color(t.text_secondary)
    } else {
        pill_primary_btn(
            "wizard-account-create",
            "添加并登录",
            t,
            DesktopState::create_managed_codex,
        )
    });
    (body, footer)
}

fn manual_entry(state: &DesktopState, t: &PigcodeTheme) -> (El, Option<El>) {
    let setup = &state.settings.agent_setup;
    let id = setup.manual_id.text.trim();
    let mut rows = col().w_full().child(settings_flat_row(
        "目录 ID",
        "输入完整 ID，核对来源后再准备",
        settings_field_input(
            Some(230.),
            10.,
            &setup.manual_id,
            "目录 ID",
            "例如 goose",
            t,
            |s| &mut s.settings.agent_setup.manual_id,
        ),
        t,
    ));
    if id.is_empty() || setup.manual_id.is_composing() {
        return (settings_group_card(rows, t), None);
    }
    let entry = state
        .settings
        .acp_registry_entries
        .iter()
        .find(|entry| entry.id == id);
    let builtin = setup.catalog.as_ref().and_then(|catalog| {
        catalog
            .drivers
            .iter()
            .find(|d| d.registry_aliases.iter().any(|a| a == id))
    });
    let quiet = |label: &str| {
        text(label.to_owned())
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap()
    };
    let refresh = || {
        pill_secondary_btn(
            "wizard-refresh-manual",
            "刷新目录",
            Some(&icons::REFRESH),
            false,
            t,
            |s| s.refresh_acp_registry(true),
        )
    };
    let (status, action) = if state.settings.acp_registry_loading {
        (quiet("正在读取所选主机的目录…"), None)
    } else if let Some(instance) = entry.and_then(|e| e.installed_instance_id.as_ref()) {
        let instance = instance.clone();
        (
            quiet(&format!("已添加到此主机 · {instance}")),
            Some(pill_primary_btn(
                "wizard-open-manual-installed",
                "查看实例",
                t,
                move |s| {
                    s.close_add_agent_wizard();
                    s.select_agent_instance(&instance)
                },
            )),
        )
    } else if let Some(driver) = builtin
        && let Some(p) = Provider::from_driver(&driver.driver_kind)
    {
        (
            quiet(&format!(
                "该条目对应内置的 {}，可以直接添加。",
                driver.label
            )),
            Some(pill_primary_btn(
                "wizard-use-manual-builtin",
                format!("选择 {}", driver.label),
                t,
                move |s| {
                    s.select_new_instance_provider(p);
                    s.settings.add_agent_wizard.more_sources_tab = SourceTab::OfficialRegistry;
                    s.settings.add_agent_wizard.more_sources_open = !p.definition().info().featured;
                },
            )),
        )
    } else if let Some(entry) = entry {
        let install = match entry.distribution_kind {
            AcpDistributionKind::Binary => "下载并校验程序",
            AcpDistributionKind::Npx => "检查 npx，启动时获取软件包",
            AcpDistributionKind::Uvx => "检查 uvx，启动时获取软件包",
            AcpDistributionKind::Unsupported => "当前主机不支持",
        };
        let source = entry
            .repository
            .as_ref()
            .or(entry.homepage.as_ref())
            .map_or("未标注来源", String::as_str);
        let license = entry.license.as_deref().unwrap_or("未标注许可证");
        let preview = col()
            .w_full()
            .gap(4.)
            .child(
                text(format!("{} · {} · {install}", entry.name, entry.version))
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .wrap(),
            )
            .child(quiet(&format!("{license} · {source}")));
        let button = if entry.distribution_kind == AcpDistributionKind::Unsupported {
            refresh()
        } else {
            let id = entry.id.clone();
            pill_primary_btn("wizard-prepare-manual", "准备安装", t, move |s| {
                s.wizard_pick_registry_entry(&id)
            })
        };
        (preview, Some(button))
    } else {
        let label = state
            .settings
            .acp_registry_warning
            .as_deref()
            .unwrap_or("没有找到该 ID，请核对拼写或刷新目录。");
        (quiet(label), Some(refresh()))
    };
    rows = rows.child(hairline(t.hairline).w_full()).child(
        col()
            .key("wizard-manual-preview")
            .w_full()
            .px(16.)
            .py(10.)
            .child(status),
    );
    (settings_group_card(rows, t), action)
}

fn local_form(state: &DesktopState, t: &PigcodeTheme) -> El {
    let setup = &state.settings.agent_setup;
    let draft = &state.settings.custom_acp;
    let mut fields = col()
        .w_full()
        .child(settings_flat_row(
            "可执行文件",
            "所选主机上的程序名或路径",
            settings_field_input(
                Some(246.),
                10.,
                &draft.command_edit,
                "可执行文件",
                "例如 goose",
                t,
                |s| &mut s.settings.custom_acp.command_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "启动参数",
            "每行一个参数，按原样传递",
            pill_secondary_btn(
                "wizard-add-argument",
                "添加参数",
                Some(&icons::PLUS),
                false,
                t,
                |s| {
                    s.settings
                        .agent_setup
                        .local_args
                        .push(rune::TextEdit::default())
                },
            ),
            t,
        ));
    for (idx, arg) in setup.local_args.iter().enumerate() {
        fields = fields.child(hairline(t.hairline).w_full()).child(
            row()
                .w_full()
                .px(16.)
                .py(9.)
                .center_y()
                .gap(10.)
                .child(
                    text(format!("参数 {}", idx + 1))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    settings_field_input(
                        None,
                        10.,
                        arg,
                        "参数",
                        "保留空格和引号",
                        t,
                        move |s| &mut s.settings.agent_setup.local_args[idx],
                    )
                    .grow(1.)
                    .shrink(),
                )
                .child(quiet_text_btn(
                    format!("wizard-remove-argument-{idx}"),
                    "移除",
                    t.text_secondary,
                    t,
                    move |s| {
                        if idx < s.settings.agent_setup.local_args.len() {
                            s.settings.agent_setup.local_args.remove(idx);
                        }
                    },
                )),
        );
    }
    fields = fields
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "环境变量",
            "将敏感值标为密钥",
            pill_secondary_btn(
                "wizard-add-local-env",
                "添加变量",
                Some(&icons::PLUS),
                false,
                t,
                DesktopState::add_custom_acp_env_row,
            ),
            t,
        ));
    for (idx, kv) in draft.env_rows.iter().enumerate() {
        fields = fields.child(hairline(t.hairline).w_full()).child(
            build_env_kv_row(
                "custom-acp-env",
                idx,
                kv,
                t,
                |s, i| &mut s.settings.custom_acp.env_rows[i].key_edit,
                |s, i| &mut s.settings.custom_acp.env_rows[i].value_edit,
                |s, id| s.toggle_custom_acp_env_secret(id),
                |s, id| s.toggle_custom_acp_env_clear_secret(id),
                |s, id| s.remove_custom_acp_env_row(id),
            )
            .px(16.)
            .py(9.),
        );
    }
    settings_group_card(fields, t)
}

pub(super) fn enterprise_fields(state: &DesktopState, t: &PigcodeTheme, edit: bool) -> El {
    let d = &state.settings.new_instance_draft;
    let e = &state.settings.agent_detail;
    col()
        .w_full()
        .child(settings_flat_row(
            "GCP 项目",
            "Gemini Enterprise 所属项目",
            settings_field_input(
                Some(232.),
                10.,
                if edit {
                    &e.gcp_project_edit
                } else {
                    &d.gcp_project_edit
                },
                "GCP 项目",
                "项目 ID",
                t,
                move |s| {
                    if edit {
                        &mut s.settings.agent_detail.gcp_project_edit
                    } else {
                        &mut s.settings.new_instance_draft.gcp_project_edit
                    }
                },
            )
            .key(if edit {
                "detail-enterprise-project"
            } else {
                "new-instance-gcp-project-input"
            }),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "地区",
            "与项目使用的地区保持一致",
            settings_field_input(
                Some(232.),
                10.,
                if edit {
                    &e.gcp_location_edit
                } else {
                    &d.gcp_location_edit
                },
                "地区",
                "例如 us-central1",
                t,
                move |s| {
                    if edit {
                        &mut s.settings.agent_detail.gcp_location_edit
                    } else {
                        &mut s.settings.new_instance_draft.gcp_location_edit
                    }
                },
            )
            .key(if edit {
                "detail-enterprise-location"
            } else {
                "new-instance-gcp-location-input"
            }),
            t,
        ))
}

pub(super) fn config_fields(state: &DesktopState, t: &PigcodeTheme) -> El {
    let d = &state.settings.new_instance_draft;
    let provider = d.provider;
    let description = match provider {
        Provider::Kiro => "需使用支持 V3 的 Kiro CLI",
        Provider::Fx => "此主机上的所有 fx 实例共用登录",
        Provider::Muse => "默认沿用此主机上的 Muse 登录",
        Provider::Pi => "主机以 RPC 模式启动 Pi",
        Provider::GrokBuild => "选择 Node.js 22.13+，由独立进程加载主机上的 @cursor/sdk",
        _ => "留空时由所选主机查找",
    };
    let mut rows = col().w_full().child(settings_flat_row(
        "程序路径",
        description,
        settings_field_input(
            Some(240.),
            10.,
            &d.binary_path_edit,
            "程序路径",
            provider.binary_placeholder(),
            t,
            |s| &mut s.settings.new_instance_draft.binary_path_edit,
        )
        .key("new-instance-binary"),
        t,
    ));
    if provider == Provider::Codex {
        rows = rows
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "Shadow Home",
                "共享会话与配置，单独保存登录信息",
                settings_field_input(
                    Some(240.),
                    10.,
                    &d.shadow_home_edit,
                    "Shadow Home",
                    "按登录方式自动选择",
                    t,
                    |s| &mut s.settings.new_instance_draft.shadow_home_edit,
                ),
                t,
            ));
    }
    if provider == Provider::OpenCode {
        rows = rows
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "服务 URL",
                "留空时由主机按需启动本地服务",
                settings_field_input(
                    Some(240.),
                    10.,
                    &d.server_url_edit,
                    "服务 URL",
                    "http://127.0.0.1:4096",
                    t,
                    |s| {
                        s.settings.new_instance_draft.error = None;
                        &mut s.settings.new_instance_draft.server_url_edit
                    },
                )
                .key("wizard-server-url"),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "服务密码",
                "单独加密保存在所选主机",
                settings_secure_field_input(
                    Some(240.),
                    10.,
                    &d.server_password_edit,
                    "服务密码",
                    "未设置",
                    t,
                    |s| {
                        s.settings.new_instance_draft.error = None;
                        &mut s.settings.new_instance_draft.server_password_edit
                    },
                )
                .key("wizard-server-password"),
                t,
            ));
    }
    if provider == Provider::Pi {
        rows = rows
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "PI_CODING_AGENT_DIR",
                "使用指定目录的模型、登录和扩展",
                settings_field_input(
                    Some(240.),
                    10.,
                    &d.config_dir_edit,
                    "Pi 配置目录",
                    "可选",
                    t,
                    |s| &mut s.settings.new_instance_draft.config_dir_edit,
                ),
                t,
            ));
    }
    if matches!(
        provider,
        Provider::Kiro | Provider::Muse | Provider::GrokBuild
    ) {
        let name = match provider {
            Provider::Kiro => "KIRO_API_KEY",
            Provider::Muse => "META_API_KEY",
            _ => "CURSOR_API_KEY",
        };
        rows = rows
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                name,
                "可选，仅作用于此实例",
                settings_secure_field_input(
                    Some(240.),
                    10.,
                    &d.auth_api_key_edit,
                    name,
                    "未设置",
                    t,
                    |s| &mut s.settings.new_instance_draft.auth_api_key_edit,
                ),
                t,
            ));
    }
    if matches!(provider, Provider::Claude | Provider::Codex | Provider::Pi) {
        rows = rows
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "启动参数",
                "可选，含空格的参数用双引号包裹",
                settings_field_input(
                    Some(240.),
                    10.,
                    &d.args_edit,
                    "启动参数",
                    "例如 --verbose",
                    t,
                    |s| &mut s.settings.new_instance_draft.args_edit,
                ),
                t,
            ));
    }
    if provider == Provider::Claude && state.claude_compaction_supported() {
        rows = compaction_rows(state, rows, t, false);
    }
    settings_group_section("启动配置", None, rows, t)
}

pub(super) fn literal_args(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut rows = col().w_full().child(settings_flat_row(
        "启动参数",
        "每行按原样传递一个参数",
        pill_secondary_btn(
            "agent-add-argument",
            "添加参数",
            Some(&icons::PLUS),
            false,
            t,
            |s| {
                s.settings
                    .agent_detail
                    .literal_args
                    .push(rune::TextEdit::default())
            },
        ),
        t,
    ));
    for (idx, entry) in state.settings.agent_detail.literal_args.iter().enumerate() {
        rows = rows.child(hairline(t.hairline).w_full()).child(
            row()
                .w_full()
                .px(16.)
                .py(9.)
                .gap(10.)
                .center_y()
                .child(
                    text(format!("参数 {}", idx + 1))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                )
                .child(
                    settings_field_input(
                        None,
                        10.,
                        entry,
                        "参数",
                        "保留空格和引号",
                        t,
                        move |s| {
                            s.settings
                                .agent_detail
                                .literal_args
                                .get_mut(idx)
                                .unwrap_or(&mut s.settings.agent_auth_scratch_edit)
                        },
                    )
                    .grow(1.)
                    .shrink(),
                )
                .child(quiet_text_btn(
                    format!("agent-remove-argument-{idx}"),
                    "移除",
                    t.text_secondary,
                    t,
                    move |s| {
                        if idx < s.settings.agent_detail.literal_args.len() {
                            s.settings.agent_detail.literal_args.remove(idx);
                        }
                    },
                )),
        );
    }
    rows
}

/// An inline disclosure keeps every project's segmented control in the same
/// grouped card. The host toggle is still visible with all projects collapsed.
pub(super) fn project_availability(
    state: &DesktopState,
    agent: &AgentConfigItem,
    mut body: El,
    t: &PigcodeTheme,
) -> El {
    let setup = &state.settings.agent_setup;
    if !setup
        .catalog
        .as_ref()
        .is_some_and(|c| c.supports_project_availability)
    {
        return body;
    }
    let projects = state.settings_host_projects();
    if projects.is_empty() {
        return body;
    }
    let defaults = state
        .agent_defaults_by_host
        .get(&state.settings.active_host_id);
    let choice = |project: &str| {
        defaults
            .and_then(|d| d.project_availability.get(project))
            .and_then(|map| map.get(&agent.id))
            .copied()
    };
    let count = projects.iter().filter(|p| choice(&p.id).is_some()).count();
    let desc = if count == 0 {
        format!("全部 {} 个项目跟随主机", projects.len())
    } else {
        format!("{count} 个项目单独设置，其他项目跟随主机")
    };
    let open = setup.projects_expanded_for.as_deref() == Some(agent.id.as_str());
    let iid = agent.id.clone();
    body = body
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "项目启停",
            desc,
            pill_secondary_btn(
                "agent-projects-toggle",
                if open { "收起" } else { "管理" },
                None,
                false,
                t,
                move |s| {
                    s.settings.agent_setup.projects_expanded_for = (!open).then(|| iid.clone())
                },
            ),
            t,
        ));
    if open {
        for project in projects {
            let id = project.id;
            let instance = agent.id.clone();
            let current = choice(&id);
            let key = format!("agent-project-{id}");
            let switch = build_inline_choice_pill(
                &key,
                &[
                    ("跟随主机", None),
                    ("启用", Some(true)),
                    ("停用", Some(false)),
                ],
                current,
                t,
                move |s, mode| {
                    if current != mode {
                        s.set_project_instance_availability(&id, &instance, mode);
                    }
                },
            );
            let description = match (current, agent.enabled) {
                (Some(true), _) => "已在此项目启用",
                (Some(false), _) => "已在此项目停用",
                (None, true) => "跟随主机，当前启用",
                (None, false) => "跟随主机，当前停用",
            };
            body = body
                .child(hairline(t.hairline).w_full())
                .child(settings_flat_row(project.name, description, switch, t));
        }
    }
    body
}

pub(super) fn removal_summary(
    state: &DesktopState,
    agent: &AgentConfigItem,
    blocked: bool,
    t: &PigcodeTheme,
) -> El {
    let setup = &state.settings.agent_setup;
    let mut links = Vec::new();
    let mut threads = 0;
    if let Some(r) = setup.references(&agent.id) {
        threads = r.threads;
        if r.global_default {
            links.push("全局默认".to_owned());
        }
        if r.fallback {
            links.push("额度备用".to_owned());
        }
        for (count, kind) in [
            (r.project_defaults, "个项目默认"),
            (r.bots, "个 Bot"),
            (r.routines, "个定时任务"),
            (r.subagents, "个子代理"),
            (threads, "条历史会话"),
        ] {
            if count > 0 {
                links.push(format!("{count} {kind}"));
            }
        }
    }
    let label = if setup.loading.is_some() {
        "正在检查实例引用…".to_owned()
    } else if links.is_empty() {
        format!("实例 ID · {}", agent.id)
    } else {
        links.join(" · ")
    };
    let description = if blocked {
        "请先将使用此实例的默认选择、Bot 或任务改为其他实例。"
    } else if !agent.disappears_on_reset() {
        "将恢复主机 CLI 配置并清理此实例独占的托管凭据。已有会话和项目开关将保留。"
    } else if threads > 0 {
        "会话记录和实例 ID 将保留。此实例独占的托管目录和登录凭据将被清理。"
    } else {
        "将移除此实例的配置、独占的托管目录和登录凭据。自行安装的程序与外部目录将保留。"
    };
    let content = col()
        .key("agent-removal-summary")
        .w_full()
        .px(16.)
        .py(12.)
        .gap(6.)
        .child(
            text(label)
                .font(t.ty_ui_medium)
                .color(if blocked { t.warning } else { t.text_primary })
                .wrap_anywhere(),
        )
        .child(
            text(description)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    settings_group_card(content, t)
}

pub(super) fn cli_account(agent: &AgentConfigItem, t: &PigcodeTheme) -> Option<El> {
    if !agent.enabled || !agent.installed {
        return None;
    }
    let has_secret = |name: &str| {
        agent
            .config_summary
            .as_ref()
            .is_some_and(|cfg| cfg.secret_env_keys.iter().any(|s| s == name))
    };
    let (title, help, command) = match agent.driver_kind.as_deref()? {
        "kiro" if has_secret("KIRO_API_KEY") => (
            "实例密钥",
            "已单独保存 KIRO_API_KEY，可在启动与环境中更换。",
            None,
        ),
        "kiro" => (
            "Kiro CLI",
            "在所选主机执行 kiro-cli login，登录后重新扫描。也可为此实例配置 KIRO_API_KEY。",
            Some("kiro-cli login"),
        ),
        "fx" => (
            "共享主机登录",
            "在所选主机执行 fx login。Google、Codex、Grok 可用 fx login 加后端名称分别登录。",
            Some("fx login"),
        ),
        "pi" => (
            "Pi 账号",
            "在所选主机运行 pi 并输入 /login。使用独立目录时，请选择相同的 PI_CODING_AGENT_DIR。",
            None,
        ),
        "muse" if has_secret("META_API_KEY") => (
            "实例密钥",
            "已单独保存 META_API_KEY，优先使用此实例的密钥。",
            None,
        ),
        "muse" => (
            "Muse Code 登录",
            "在所选主机执行 muse login。此程序不提供登录状态查询，也可配置实例密钥 META_API_KEY。",
            Some("muse login"),
        ),
        "opencode"
            if agent
                .config_summary
                .as_ref()
                .is_some_and(|s| s.server_url.is_some()) =>
        {
            (
                "外部服务",
                "服务账号由外部主机管理。Pigcode 只连接服务，不会启动、升级或关闭它。",
                None,
            )
        }
        "opencode" => (
            "本地服务",
            "主机按需启动 OpenCode。模型和登录沿用所选主机的 OpenCode 配置。",
            None,
        ),
        _ => return None,
    };
    let action = if let Some(command) =
        command.filter(|_| agent.auth_state != Some(AgentAuthState::Authenticated))
    {
        instant_interactive(
            row()
                .key("agent-copy-login-command")
                .role("button")
                .label(format!("复制登录命令 {command}"))
                .help(command)
                .center_y()
                .h(28.)
                .px(12.)
                .gap(6.)
                .radius(14.)
                .cursor(t.interactive_cursor())
                .fill(t.settings_control_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(command);
                    s.show_toast("已复制登录命令");
                })
                .child(icon(&icons::COPY, 12.).color(t.text_secondary))
                .child(text("复制命令").font(t.ty_caption).color(t.text_primary)),
        )
    } else {
        el()
    };
    Some(
        settings_group_section(
            "账号与连接",
            None,
            settings_flat_row(title, help, action, t),
            t,
        )
        .key("agent-cli-account"),
    )
}

pub(super) fn compaction_rows(
    state: &DesktopState,
    rows: El,
    t: &PigcodeTheme,
    detail: bool,
) -> El {
    use pigcode_protocol::domain::ClaudeIdleCompaction as Mode;
    let draft = if detail {
        &state.settings.agent_detail.claude_compaction
    } else {
        &state.settings.new_instance_draft.claude_compaction
    };
    let idle_help = match draft.idle {
        Mode::OnReturn => "超过 20 万 token 且缓存过期后，在会话中提示压缩。",
        Mode::BeforeCacheExpires => "测试功能。超过 20 万 token 时自动压缩，会消耗额度。",
        Mode::Off => "关闭空闲提示和到期前压缩，手动压缩仍可用。",
    };
    rows.child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "自动压缩阈值",
            "10 万至 100 万 token，留空沿用 Claude 默认值。",
            settings_field_input(
                Some(178.),
                10.,
                &draft.window,
                "自动压缩阈值",
                "例如 300000",
                t,
                move |s| {
                    if detail {
                        s.settings.agent_detail.error = None;
                        &mut s.settings.agent_detail.claude_compaction.window
                    } else {
                        s.settings.new_instance_draft.error = None;
                        &mut s.settings.new_instance_draft.claude_compaction.window
                    }
                },
            )
            .key("claude-compact-window"),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "空闲会话",
            idle_help,
            build_inline_choice_pill(
                "claude-idle-mode",
                &[
                    ("返回时提示", Mode::OnReturn),
                    ("到期前自动", Mode::BeforeCacheExpires),
                    ("关闭", Mode::Off),
                ],
                draft.idle,
                t,
                move |s, mode| {
                    if detail {
                        s.settings.agent_detail.claude_compaction.idle = mode;
                    } else {
                        s.settings.new_instance_draft.claude_compaction.idle = mode;
                    }
                },
            ),
            t,
        ))
}
