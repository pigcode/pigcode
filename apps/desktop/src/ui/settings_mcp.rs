//! `Settings → MCP` view strictly following `agents/desktop-settings-style.md` (RFC 04 U10):
//! - Zero outer bordered cards; three flat hairline groups directly on `content_bg`.
//! - Header (`MCP` + subtitle + `导入 JSON` / `+ 添加服务器` capsule buttons).
//! - Quiet inline scope filter (`全部` / `全局` / `项目`) + capsule project dropdown.
//! - Expandable server rows displaying probed tools, diagnostics, and sealed secret key names.
//! - Flat modals for adding/editing managed MCP servers and importing standard/OpenCode JSON.

use pigcode_protocol::{McpServerEntry, McpServerScope, McpServerSource, McpTransport};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, Switch, TextArea, popover, scrim};

use crate::composer::{deduplicate_mcp_entries, format_mcp_display_body, mcp_source_badge};
use crate::state::{
    DesktopState, McpModal, McpScopeFilter, McpTransportChoice, ProjectUiItem, SecretKvRow,
};
use crate::ui::icons;
use crate::ui::settings::{
    build_inline_choice_pill, instant_interactive, mount_settings_modal, pill_primary_btn,
    pill_secondary_btn, quiet_badge, quiet_text_btn, section_header, settings_field_input,
    settings_flat_row, settings_group_section, status_dot_label,
};
use crate::ui::theme::PigcodeTheme;

pub fn build_mcp_section(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cursor = t.interactive_cursor();
    let host_projects = state.settings_host_projects();

    let header_actions = row()
        .gap(8.0)
        .center_y()
        .child(pill_secondary_btn(
            "settings-mcp-import-btn",
            "导入 JSON",
            Some(&icons::DOWNLOAD),
            state.settings.mcp_modal == Some(McpModal::ImportJson),
            t,
            |s| s.open_mcp_import_modal(),
        ))
        .child(pill_primary_btn(
            "settings-mcp-add-btn",
            "+ 添加服务器",
            t,
            |s| s.open_mcp_create_modal(),
        ));

    // Quiet inline scope filter + optional project picker dropdown.
    let scope_filter = build_inline_choice_pill(
        "settings-mcp-scope-filter",
        &[
            ("全部", McpScopeFilter::All),
            ("全局", McpScopeFilter::Global),
            ("项目", McpScopeFilter::Project),
        ],
        state.settings.mcp_scope_filter,
        t,
        |s, scope| {
            s.settings.mcp_scope_filter = scope;
        },
    );

    let mut filter_bar = row()
        .key("settings-mcp-filter-bar")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(scope_filter)
        .child(el().grow(1.0));

    if !host_projects.is_empty() {
        let selected_proj_name = state
            .settings
            .mcp_project_id
            .as_deref()
            .and_then(|pid| host_projects.iter().find(|p| p.id == pid))
            .map_or("全部项目", |p| p.name.as_str());
        let menu_open = state.settings.mcp_project_menu_open;
        let mut proj_trigger = row()
            .key("settings-mcp-project-picker")
            .role("button")
            .label("选择 MCP 项目作用域")
            .cursor(cursor)
            .h(32.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(16.0)
            .fill(if menu_open {
                t.selected
            } else {
                t.settings_control_bg
            })
            .border(0.5, t.control_border)
            .on_press(|s: &mut DesktopState| {
                s.settings.mcp_project_menu_open = !s.settings.mcp_project_menu_open;
            })
            .child(icon(&icons::FOLDER, 13.0).color(t.text_secondary))
            .child(
                text(selected_proj_name.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .max_w(160.0)
                    .truncate(),
            )
            .child(icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_muted));
        if !menu_open {
            proj_trigger = proj_trigger.hover(t.hover).press(t.selected);
        }
        filter_bar = filter_bar.child(instant_interactive(proj_trigger));

        if menu_open {
            mount_project_picker_popover(
                "settings-mcp-project-picker",
                "settings-mcp-project-popover",
                &host_projects,
                state.settings.mcp_project_id.as_deref(),
                t,
                layer,
                |s| s.settings.mcp_project_menu_open = false,
                |s, pid| s.select_mcp_project(pid),
            );
        }
    }

    filter_bar = filter_bar.child(quiet_text_btn(
        "settings-mcp-refresh-btn",
        if state.settings.mcp_loading {
            "刷新中…"
        } else {
            "刷新"
        },
        t.text_secondary,
        t,
        |s| s.refresh_settings_mcp(),
    ));

    let filter_matches = |entry: &McpServerEntry| -> bool {
        match state.settings.mcp_scope_filter {
            McpScopeFilter::All => true,
            McpScopeFilter::Global => matches!(entry.scope, McpServerScope::Global {}),
            McpScopeFilter::Project => matches!(entry.scope, McpServerScope::Project { .. }),
        }
    };

    let non_builtin_filtered: Vec<&McpServerEntry> = state
        .settings
        .mcp_servers
        .iter()
        .filter(|s| !matches!(s.source, McpServerSource::Builtin {}) && filter_matches(s))
        .collect();
    let deduped = deduplicate_mcp_entries(non_builtin_filtered);

    let mut managed: Vec<(&McpServerEntry, Vec<&McpServerEntry>)> = Vec::new();
    let mut external: Vec<(&McpServerEntry, Vec<&McpServerEntry>)> = Vec::new();
    for (primary, dups) in deduped {
        if matches!(primary.source, McpServerSource::Managed {}) {
            managed.push((primary, dups));
        } else {
            external.push((primary, dups));
        }
    }
    let builtin: Vec<&McpServerEntry> = state
        .settings
        .mcp_servers
        .iter()
        .filter(|s| matches!(s.source, McpServerSource::Builtin {}))
        .collect();

    // Group 1: Managed MCP Servers
    let mut managed_body = col().w_full();
    if managed.is_empty() {
        managed_body = managed_body.child(
            el().w_full().px(16.0).py(16.0).child(
                text("暂无托管 MCP 服务器，点击右上角「+ 添加服务器」或「导入 JSON」快速配置")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, (entry, dups)) in managed.iter().enumerate() {
            if idx > 0 {
                managed_body = managed_body.child(hairline(t.hairline).w_full());
            }
            managed_body =
                managed_body.child(build_mcp_server_row(entry, dups, &host_projects, state, t));
        }
    }
    let managed_group = settings_group_section(
        "已托管服务器",
        Some(
            text(format!("{} 项", managed.len()))
                .font(t.ty_small)
                .color(t.text_muted),
        ),
        managed_body,
        t,
    )
    .key("settings-mcp-managed-group");

    // Group 2: External Read-Only Discovery
    let mut external_body = col().w_full();
    if external.is_empty() {
        external_body = external_body.child(
            el().w_full().px(16.0).py(16.0).child(
                text("未在 .mcp.json、Claude Code、Codex、OpenCode 或 Cursor 发现外部 MCP 配置")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
        );
    } else {
        for (idx, (entry, dups)) in external.iter().enumerate() {
            if idx > 0 {
                external_body = external_body.child(hairline(t.hairline).w_full());
            }
            external_body =
                external_body.child(build_mcp_server_row(entry, dups, &host_projects, state, t));
        }
        external_body = external_body.child(hairline(t.hairline).w_full()).child(
            el().w_full().px(16.0).py(10.0).child(
                text("仅在运行时只读合并并在宿主机覆盖启停状态，绝不改写外部配置文件。")
                    .font(t.ty_small)
                    .color(t.text_muted),
            ),
        );
    }

    // Surface any file-level discovery parse diagnostics quietly without breaking the list.
    for file_diag in state
        .settings
        .mcp_discovered_files
        .iter()
        .filter(|f| f.diagnostic.is_some())
    {
        if let Some(diag) = &file_diag.diagnostic {
            let path_label = file_diag
                .path
                .as_deref()
                .unwrap_or(file_diag.source_kind.as_str());
            external_body = external_body.child(hairline(t.hairline).w_full()).child(
                row()
                    .w_full()
                    .px(16.0)
                    .py(10.0)
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.warning))
                    .child(
                        text(format!("扫描 {path_label} 时发现异常：{diag}"))
                            .font(t.ty_small)
                            .color(t.text_secondary)
                            .wrap(),
                    ),
            );
        }
    }
    let external_group = settings_group_section(
        "外部发现（只读合并）",
        Some(
            text(format!("{} 项", external.len()))
                .font(t.ty_small)
                .color(t.text_muted),
        ),
        external_body,
        t,
    )
    .key("settings-mcp-external-group");

    // Group 3: Built-in Bridge & Toggleable Built-in Capabilities
    let mut builtin_body = col().w_full();
    if builtin.is_empty() {
        builtin_body = builtin_body.child(
            row()
                .w_full()
                .min_h(54.0)
                .px(16.0)
                .py(11.0)
                .gap(16.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .gap(2.0)
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(text("pigcode").font(t.ty_ui_medium).color(t.text_primary))
                                .child(quiet_badge("内置", t.text_secondary, t)),
                        )
                        .child(
                            text("主机内置能力桥接（提问交互、工作区检查点），由主机自动注入所有兼容 Agent")
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                )
                .child(status_dot_label(Some(t.success), "运行中", t.text_secondary, t)),
        );
    } else {
        for (idx, entry) in builtin.iter().enumerate() {
            if idx > 0 {
                builtin_body = builtin_body.child(hairline(t.hairline).w_full());
            }
            builtin_body =
                builtin_body.child(build_mcp_server_row(entry, &[], &host_projects, state, t));
        }
    }
    let builtin_group = settings_group_section(
        "内置能力与桥接",
        Some(
            text("主机内置 · 支持按需启停")
                .font(t.ty_small)
                .color(t.text_muted),
        ),
        builtin_body,
        t,
    )
    .key("settings-mcp-builtin-group");

    // Mount active modal if open.
    match state.settings.mcp_modal {
        Some(McpModal::Editor) => mount_mcp_editor_modal(state, &host_projects, t, layer),
        Some(McpModal::ImportJson) => mount_mcp_import_modal(state, &host_projects, t, layer),
        None => {}
    }

    let mut page = col()
        .key("settings-mcp-page")
        .w_full()
        .gap(22.0)
        .child(section_header(
            "MCP",
            "管理当前主机的 MCP 能力插件服务器，密钥在目标主机加密存储，永不明文回传",
            Some(header_actions),
            t,
        ))
        .child(filter_bar);

    if let Some(err) = &state.settings.mcp_error {
        page = page.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 14.0).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    page.child(managed_group)
        .child(external_group)
        .child(builtin_group)
}

fn build_mcp_server_row(
    entry: &McpServerEntry,
    duplicates: &[&McpServerEntry],
    host_projects: &[ProjectUiItem],
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let cursor = t.interactive_cursor();
    let id = entry.id.clone();
    let expanded = state.settings.mcp_expanded_ids.contains(&entry.id);
    let probing = state.settings.mcp_probing_ids.contains(&entry.id);
    let is_builtin = matches!(entry.source, McpServerSource::Builtin {});
    let is_locked_builtin = entry.id == "builtin:pigcode";
    let is_managed = matches!(entry.source, McpServerSource::Managed {});

    let transport_label = match &entry.transport {
        McpTransport::Stdio { .. } => "Stdio",
        McpTransport::Http { .. } => "HTTP",
        McpTransport::Sse { .. } => "SSE",
    };

    let scope_label = match &entry.scope {
        McpServerScope::Global {} => "全局".to_owned(),
        McpServerScope::Project { project_id } => host_projects
            .iter()
            .find(|p| p.id == project_id.0)
            .map_or_else(|| "项目".to_owned(), |p| format!("项目 · {}", p.name)),
    };

    let source_badge = match &entry.source {
        McpServerSource::Builtin {} => Some("内置".to_owned()),
        McpServerSource::Managed {} => None,
        McpServerSource::ProjectFile { .. } => Some("项目 .mcp.json".to_owned()),
        McpServerSource::ExternalCli { cli, .. } => Some(format_cli_name(cli)),
    };

    let endpoint_summary = match &entry.transport {
        McpTransport::Stdio { command, args, .. } => {
            if args.is_empty() {
                command.clone()
            } else {
                format!("{command} {}", args.join(" "))
            }
        }
        McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => url.clone(),
    };

    let (dot_color, probe_caption) = if probing {
        (t.warning, Some("正在探测连接…".to_owned()))
    } else if !entry.enabled {
        let cap = match &entry.last_probe {
            Some(probe) if probe.ok => format!("{} 个工具 · 已停用", probe.tools.len()),
            _ => "已停用".to_owned(),
        };
        (t.text_muted.alpha(0.35), Some(cap))
    } else if let Some(probe) = &entry.last_probe {
        if probe.ok {
            (
                t.success,
                Some(format!(
                    "{} 个工具 · {}ms",
                    probe.tools.len(),
                    probe.latency_ms
                )),
            )
        } else {
            (
                t.danger,
                Some(probe.error.as_deref().unwrap_or("探测失败").to_owned()),
            )
        }
    } else {
        (t.text_muted.alpha(0.55), None)
    };

    let display_body = format_mcp_display_body(entry);
    let title_color = if entry.enabled {
        t.text_primary
    } else {
        t.text_muted
    };
    let mut title_row = row()
        .gap(6.0)
        .center_y()
        .flex_wrap()
        .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
        .child(
            row()
                .gap(0.0)
                .center_y()
                .child(text("mcp:").font(t.ty_ui).color(t.text_muted))
                .child(text(display_body).font(t.ty_ui_medium).color(title_color)),
        )
        .child(quiet_badge(transport_label, t.text_secondary, t))
        .child(quiet_badge(scope_label, t.text_muted, t));
    if let Some(sb) = source_badge {
        title_row = title_row.child(quiet_badge(sb, t.text_secondary, t));
    }
    if !duplicates.is_empty() {
        let dup_badge = if duplicates.len() == 1 {
            format!("另见于 {}", mcp_source_badge(&duplicates[0].source))
        } else {
            format!("另见于 {} 处", duplicates.len())
        };
        title_row = title_row.child(quiet_badge(dup_badge, t.text_muted, t));
    }
    if let Some(shadow) = &entry.shadowed_by {
        title_row = title_row.child(quiet_badge(format!("已被 {shadow} 覆盖"), t.warning, t));
    }

    let mut subtitle_parts = Vec::new();
    if !endpoint_summary.is_empty() {
        subtitle_parts.push(endpoint_summary);
    }
    if let Some(pc) = probe_caption {
        subtitle_parts.push(pc);
    }
    let subtitle_text = subtitle_parts.join(" · ");

    let toggle_expand_id = id.clone();
    let left_clickable = instant_interactive(
        row()
            .key(format!("mcp-row-expand-{}", entry.id))
            .role("button")
            .cursor(cursor)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .on_press(move |s: &mut DesktopState| {
                if s.settings.mcp_expanded_ids.contains(&toggle_expand_id) {
                    s.settings.mcp_expanded_ids.remove(&toggle_expand_id);
                } else {
                    s.settings.mcp_expanded_ids.insert(toggle_expand_id.clone());
                }
            })
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    12.0,
                )
                .color(t.text_muted),
            )
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(3.0)
                    .child(title_row)
                    .child(
                        text(subtitle_text)
                            .font(t.ty_caption)
                            .color(t.text_muted)
                            .truncate(),
                    ),
            ),
    );

    let mut controls = row().gap(6.0).center_y();
    if !is_locked_builtin {
        let probe_id = id.clone();
        controls = controls.child(quiet_text_btn(
            format!("mcp-probe-{}", entry.id),
            if probing { "探测中…" } else { "测试" },
            t.text_secondary,
            t,
            move |s| s.probe_mcp_server(&probe_id),
        ));
    }
    if is_managed {
        let edit_id = id.clone();
        let del_id = id.clone();
        controls = controls
            .child(quiet_text_btn(
                format!("mcp-edit-{}", entry.id),
                "编辑",
                t.text_secondary,
                t,
                move |s| s.open_mcp_edit_modal(&edit_id),
            ))
            .child(quiet_text_btn(
                format!("mcp-del-{}", entry.id),
                "删除",
                t.danger,
                t,
                move |s| s.delete_mcp_server(&del_id),
            ));
    } else if !is_builtin {
        let import_id = id.clone();
        controls = controls.child(pill_secondary_btn(
            format!("mcp-import-ext-{}", entry.id),
            "导入托管",
            None,
            false,
            t,
            move |s| s.import_external_mcp_to_managed(&import_id),
        ));
    }

    if is_locked_builtin {
        controls = controls.child(status_dot_label(
            Some(t.success),
            "始终开启",
            t.text_secondary,
            t,
        ));
    } else {
        let toggle_id = id.clone();
        let mut group_ids = Vec::with_capacity(1 + duplicates.len());
        group_ids.push(entry.id.clone());
        for dup in duplicates {
            group_ids.push(dup.id.clone());
        }
        let next_enabled = !entry.enabled;
        controls = controls.child(
            Switch::new(entry.enabled)
                .flat()
                .label(format!("启用 MCP {}", entry.name))
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| {
                    s.toggle_mcp_group(&toggle_id, &group_ids, next_enabled);
                })
                .build(&t.kit)
                .key(format!("mcp-toggle-{}", entry.id)),
        );
    }

    let head = row()
        .key(format!("mcp-row-{}", entry.id))
        .w_full()
        .min_h(54.0)
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .child(left_clickable)
        .child(controls);

    if !expanded {
        return head;
    }

    let mut detail = col()
        .key(format!("mcp-detail-{}", entry.id))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0);

    // Show discovery source path if present
    match &entry.source {
        McpServerSource::ProjectFile { path: Some(p) }
        | McpServerSource::ExternalCli { path: Some(p), .. } => {
            detail = detail.child(
                text(format!("配置文件：{p}"))
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .truncate(),
            );
        }
        _ => {}
    }

    if !duplicates.is_empty() {
        let mut dup_col = col()
            .key(format!("mcp-duplicates-{}", entry.id))
            .w_full()
            .gap(4.0)
            .child(
                text("其他来源（已自动去重）")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        for dup in duplicates {
            let dup_source = mcp_source_badge(&dup.source);
            let dup_endpoint = match &dup.transport {
                McpTransport::Stdio { command, args, .. } => {
                    if args.is_empty() {
                        command.clone()
                    } else {
                        format!("{command} {}", args.join(" "))
                    }
                }
                McpTransport::Http { url, .. } | McpTransport::Sse { url, .. } => url.clone(),
            };
            dup_col = dup_col.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(quiet_badge(dup_source, t.text_muted, t))
                    .child(
                        text(dup_endpoint)
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .truncate(),
                    ),
            );
        }
        detail = detail.child(dup_col);
    }

    // Show sealed secret keys (never plaintext!)
    let secret_keys: &[String] = match &entry.transport {
        McpTransport::Stdio {
            secret_env_keys, ..
        } => secret_env_keys,
        McpTransport::Http {
            secret_header_keys, ..
        }
        | McpTransport::Sse {
            secret_header_keys, ..
        } => secret_header_keys,
    };
    if !secret_keys.is_empty() {
        let mut keys_row = row()
            .gap(6.0)
            .center_y()
            .flex_wrap()
            .child(icon(&icons::SHIELD_CHECK, 12.5).color(t.text_muted))
            .child(
                text("已密封密钥（local:v1:）：")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        for key in secret_keys {
            keys_row = keys_row.child(quiet_badge(key.clone(), t.text_secondary, t));
        }
        detail = detail.child(keys_row);
    }

    // Show probe status & tools
    match &entry.last_probe {
        Some(probe) if probe.ok => {
            let server_meta = match (&probe.server_name, &probe.server_version) {
                (Some(n), Some(v)) => format!("{n} v{v}"),
                (Some(n), None) => n.clone(),
                _ => entry.name.clone(),
            };
            let proto = probe
                .protocol_version
                .as_deref()
                .map(|v| format!(" · 协议 {v}"))
                .unwrap_or_default();
            detail = detail.child(
                text(format!(
                    "探活通过：{server_meta}{proto} · {}ms · 共 {} 个工具",
                    probe.latency_ms,
                    probe.tools.len()
                ))
                .font(t.ty_small)
                .color(t.text_secondary),
            );
            if !probe.tools.is_empty() {
                let mut tools_col = col().w_full().gap(4.0);
                for tool in &probe.tools {
                    let mut tr = row().w_full().gap(8.0).center_y().child(
                        text(tool.name.clone())
                            .font(t.ty_mono)
                            .color(t.text_primary),
                    );
                    if let Some(desc) = tool.description.as_deref().filter(|d| !d.trim().is_empty())
                    {
                        tr = tr.child(
                            text(desc.to_owned())
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .truncate()
                                .grow(1.0),
                        );
                    }
                    tools_col = tools_col.child(tr);
                }
                detail = detail.child(tools_col);
            }
        }
        Some(probe) => {
            detail = detail.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::ALERT_CIRCLE, 13.0).color(t.danger))
                    .child(
                        text(
                            probe
                                .error
                                .as_deref()
                                .unwrap_or("探活失败，请检查命令、网络或凭据")
                                .to_owned(),
                        )
                        .font(t.ty_caption)
                        .color(t.danger)
                        .wrap(),
                    ),
            );
        }
        None => {
            detail = detail.child(
                text("尚未执行探活，点击右侧「测试」实时验证连接并拉取工具列表")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        }
    }

    let detail_wrap = row()
        .w_full()
        .pl(36.0)
        .pr(16.0)
        .pb(12.0)
        .gap(12.0)
        .child(el().w(1.0).h_full().fill(t.hairline).a11y_hidden())
        .child(detail);

    col().w_full().child(head).child(detail_wrap)
}

fn mount_mcp_editor_modal(
    state: &DesktopState,
    host_projects: &[ProjectUiItem],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let draft = &state.settings.mcp_editor;
    let is_edit = draft.editing_id.is_some();
    let title = if is_edit {
        "编辑 MCP 服务器"
    } else {
        "添加 MCP 服务器"
    };
    let is_stdio = draft.transport == McpTransportChoice::Stdio;

    let scope_pill = build_inline_choice_pill(
        "mcp-editor-scope",
        &[("全局", false), ("项目", true)],
        draft.scope_is_project,
        t,
        |s, is_proj| {
            s.settings.mcp_editor.scope_is_project = is_proj;
            if is_proj && s.settings.mcp_editor.project_id.is_none() {
                s.settings.mcp_editor.project_id = s.settings.mcp_project_id.clone();
            }
        },
    );

    let transport_pill = build_inline_choice_pill(
        "mcp-editor-transport",
        &[
            ("Stdio", McpTransportChoice::Stdio),
            ("HTTP", McpTransportChoice::Http),
            ("SSE", McpTransportChoice::Sse),
        ],
        draft.transport,
        t,
        |s, tr| {
            s.settings.mcp_editor.transport = tr;
        },
    );

    let mut form = col()
        .w_full()
        .px(22.0)
        .py(20.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .center_y()
                .pb(8.0)
                .child(
                    text(title)
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(quiet_text_btn(
                    "mcp-editor-close",
                    "关闭",
                    t.text_muted,
                    t,
                    |s| s.close_mcp_modal(),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "名称",
            "唯一标识（不能为保留名 pigcode）",
            settings_field_input(
                Some(280.0),
                10.0,
                &draft.name_edit,
                "MCP 服务器名称",
                "例如 filesystem 或 linear",
                t,
                |s| &mut s.settings.mcp_editor.name_edit,
            ),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "作用域",
            "全局对本主机所有项目生效；项目仅绑定单个项目",
            scope_pill,
            t,
        ));

    if draft.scope_is_project && !host_projects.is_empty() {
        let mut proj_pills = row().gap(6.0).flex_wrap();
        for proj in host_projects {
            let pid = proj.id.clone();
            let active = draft.project_id.as_deref() == Some(proj.id.as_str());
            let mut pill = el()
                .key(format!("mcp-editor-proj-{}", proj.id))
                .role("button")
                .cursor(t.interactive_cursor())
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .center()
                .fill(if active { t.selected } else { t.content_bg })
                .border(0.5, t.control_border)
                .on_press(move |s: &mut DesktopState| {
                    s.settings.mcp_editor.project_id = Some(pid.clone());
                })
                .child(text(proj.name.clone()).font(t.ty_small).color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }));
            if !active {
                pill = pill.hover(t.hover);
            }
            proj_pills = proj_pills.child(instant_interactive(pill));
        }
        form = form.child(row().w_full().pb(8.0).justify_end().child(proj_pills));
    }

    form = form
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "传输方式",
            "本地子进程选 Stdio；远程服务选 HTTP / SSE",
            transport_pill,
            t,
        ))
        .child(hairline(t.hairline).w_full());

    if is_stdio {
        form = form
            .child(settings_flat_row(
                "启动命令",
                "可执行文件名或绝对路径",
                settings_field_input(
                    Some(280.0),
                    10.0,
                    &draft.command_edit,
                    "启动命令",
                    "例如 npx 或 uvx",
                    t,
                    |s| &mut s.settings.mcp_editor.command_edit,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "参数",
                "空格分隔，含空格的参数请用双引号包裹",
                settings_field_input(
                    Some(280.0),
                    10.0,
                    &draft.args_edit,
                    "启动参数",
                    "-y @modelcontextprotocol/server-filesystem /path",
                    t,
                    |s| &mut s.settings.mcp_editor.args_edit,
                ),
                t,
            ))
            .child(hairline(t.hairline).w_full())
            .child(settings_flat_row(
                "工作目录（可选）",
                "留空默认使用会话工作区目录",
                settings_field_input(
                    Some(280.0),
                    10.0,
                    &draft.cwd_edit,
                    "工作目录",
                    "/path/to/workdir",
                    t,
                    |s| &mut s.settings.mcp_editor.cwd_edit,
                ),
                t,
            ));
    } else {
        form = form.child(settings_flat_row(
            "服务 URL",
            "Streamable HTTP 或 SSE 端点地址",
            settings_field_input(
                Some(280.0),
                10.0,
                &draft.url_edit,
                "MCP 服务 URL",
                "https://mcp.example.com/mcp",
                t,
                |s| &mut s.settings.mcp_editor.url_edit,
            ),
            t,
        ));
    }

    // Dynamic Env / Headers rows with Secret toggle
    let kv_title = if is_stdio {
        "环境变量 (Env)"
    } else {
        "请求头 (Headers)"
    };
    let kv_add_label = if is_stdio {
        "+ 添加变量"
    } else {
        "+ 添加请求头"
    };
    let mut kv_section = col().w_full().pt(10.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(
                text(kv_title)
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0),
            )
            .child(quiet_text_btn(
                "mcp-editor-add-kv",
                kv_add_label,
                t.text_secondary,
                t,
                |s| s.add_mcp_kv_row(),
            )),
    );

    if draft.kv_rows.is_empty() {
        kv_section = kv_section.child(
            text("点击右侧添加普通或加密（local:v1: 密封）键值对")
                .font(t.ty_small)
                .color(t.text_muted),
        );
    } else {
        for (idx, kv) in draft.kv_rows.iter().enumerate() {
            kv_section = kv_section.child(build_mcp_kv_row(idx, kv, is_stdio, t));
        }
    }

    form = form.child(hairline(t.hairline).w_full()).child(kv_section);

    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .pt(8.0)
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.5).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    let footer = row()
        .w_full()
        .pt(14.0)
        .gap(8.0)
        .justify_end()
        .center_y()
        .child(quiet_text_btn(
            "mcp-editor-cancel",
            "取消",
            t.text_secondary,
            t,
            |s| s.close_mcp_modal(),
        ))
        .child(pill_secondary_btn(
            "mcp-editor-save",
            "仅保存",
            None,
            false,
            t,
            |s| s.save_mcp_editor(false),
        ))
        .child(pill_primary_btn(
            "mcp-editor-save-probe",
            "保存并测试",
            t,
            |s| s.save_mcp_editor(true),
        ));

    form = form
        .child(hairline(t.hairline).w_full().mt(8.0))
        .child(footer);

    let is_dirty = !draft.name_edit.text.trim().is_empty()
        || !draft.command_edit.text.trim().is_empty()
        || !draft.url_edit.text.trim().is_empty();
    mount_settings_modal(
        "settings-mcp-editor-modal",
        580.0,
        !is_dirty,
        |s| s.close_mcp_modal(),
        form,
        t,
        layer,
    );
}

fn build_mcp_kv_row(idx: usize, kv: &SecretKvRow, is_stdio: bool, t: &PigcodeTheme) -> El {
    let row_id = kv.id;
    let clearing = kv.clear_existing_secret && kv.value_edit.text.trim().is_empty();
    let value_placeholder = if kv.has_existing_secret {
        if clearing {
            "保存后将清除此密钥"
        } else {
            "已密封（留空保留，输入新值更新）"
        }
    } else if kv.is_secret {
        "输入密钥值（写入后加密密封）"
    } else if is_stdio {
        "变量值"
    } else {
        "Header 值"
    };

    let mut secret_pill = el()
        .key(format!("mcp-kv-secret-{row_id}"))
        .role("button")
        .cursor(t.interactive_cursor())
        .h(28.0)
        .px(8.0)
        .radius(6.0)
        .center()
        .fill(if kv.is_secret {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .border(0.5, t.control_border)
        .on_press(move |s: &mut DesktopState| s.toggle_mcp_kv_secret(row_id))
        .child(
            text(if kv.is_secret { "密钥 ✓" } else { "密钥" })
                .font(t.ty_small)
                .color(if kv.is_secret {
                    t.text_primary
                } else {
                    t.text_muted
                }),
        );
    if !kv.is_secret {
        secret_pill = secret_pill.hover(t.hover);
    }
    secret_pill = instant_interactive(secret_pill);

    let mut r = row()
        .key(format!("mcp-kv-row-{row_id}"))
        .w_full()
        .gap(6.0)
        .center_y()
        .child(settings_field_input(
            Some(148.0),
            8.0,
            &kv.key_edit,
            "键名",
            if is_stdio { "API_KEY" } else { "Authorization" },
            t,
            move |s| &mut s.settings.mcp_editor.kv_rows[idx].key_edit,
        ))
        .child(settings_field_input(
            None,
            8.0,
            &kv.value_edit,
            "键值",
            value_placeholder,
            t,
            move |s| &mut s.settings.mcp_editor.kv_rows[idx].value_edit,
        ))
        .child(secret_pill);

    if kv.has_existing_secret {
        r = r.child(quiet_text_btn(
            format!("mcp-kv-clear-{row_id}"),
            if clearing { "撤销清空" } else { "清空" },
            t.warning,
            t,
            move |s| s.toggle_mcp_kv_clear_secret(row_id),
        ));
    }

    r.child(instant_interactive(
        el().key(format!("mcp-kv-del-{row_id}"))
            .role("button")
            .label("移除该项")
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| s.remove_mcp_kv_row(row_id))
            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
    ))
}

fn mount_mcp_import_modal(
    state: &DesktopState,
    host_projects: &[ProjectUiItem],
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let draft = &state.settings.mcp_import;
    let scope_pill = build_inline_choice_pill(
        "mcp-import-scope",
        &[("全局", false), ("项目", true)],
        draft.scope_is_project,
        t,
        |s, is_proj| {
            s.settings.mcp_import.scope_is_project = is_proj;
            if is_proj && s.settings.mcp_import.project_id.is_none() {
                s.settings.mcp_import.project_id = s.settings.mcp_project_id.clone();
            }
        },
    );

    let json_area = el()
        .w_full()
        .h(180.0)
        .px(10.0)
        .py(8.0)
        .radius(10.0)
        .fill(t.content_bg)
        .border(0.5, t.control_border)
        .child(
            TextArea::new(&draft.json_edit)
                .plain()
                .label("MCP JSON 配置")
                .placeholder("{\n  \"mcpServers\": {\n    \"filesystem\": { \"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/path\"] }\n  }\n}")
                .width(None)
                .rows(8)
                .on_edit(|s: &mut DesktopState| &mut s.settings.mcp_import.json_edit)
                .build(&t.kit),
        );

    let mut form = col()
        .w_full()
        .px(22.0)
        .py(20.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .center_y()
                .pb(6.0)
                .child(
                    text("导入 MCP JSON")
                        .font(t.ty_heading)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(quiet_text_btn(
                    "mcp-import-close",
                    "关闭",
                    t.text_muted,
                    t,
                    |s| s.close_mcp_modal(),
                )),
        )
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "导入作用域",
            "支持标准 {\"mcpServers\": {...}} 与 OpenCode {\"mcp\": {...}} 格式，自动提取敏感字段密封",
            scope_pill,
            t,
        ));

    if draft.scope_is_project && !host_projects.is_empty() {
        let mut proj_pills = row().gap(6.0).flex_wrap();
        for proj in host_projects {
            let pid = proj.id.clone();
            let active = draft.project_id.as_deref() == Some(proj.id.as_str());
            let mut pill = el()
                .key(format!("mcp-import-proj-{}", proj.id))
                .role("button")
                .cursor(t.interactive_cursor())
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .center()
                .fill(if active { t.selected } else { t.content_bg })
                .border(0.5, t.control_border)
                .on_press(move |s: &mut DesktopState| {
                    s.settings.mcp_import.project_id = Some(pid.clone());
                })
                .child(text(proj.name.clone()).font(t.ty_small).color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                }));
            if !active {
                pill = pill.hover(t.hover);
            }
            proj_pills = proj_pills.child(instant_interactive(pill));
        }
        form = form.child(row().w_full().pb(6.0).justify_end().child(proj_pills));
    }

    form = form
        .child(hairline(t.hairline).w_full())
        .child(settings_flat_row(
            "覆盖同名服务器",
            "关闭时遇到同名托管服务器将跳过",
            Switch::new(draft.overwrite)
                .flat()
                .label("覆盖同名服务器")
                .hide_label()
                .on_toggle(|s: &mut DesktopState| {
                    s.settings.mcp_import.overwrite = !s.settings.mcp_import.overwrite;
                })
                .build(&t.kit),
            t,
        ))
        .child(hairline(t.hairline).w_full())
        .child(el().w_full().pt(6.0).child(json_area));

    if let Some(err) = &draft.error {
        form = form.child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::ALERT_CIRCLE, 13.5).color(t.danger))
                .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap()),
        );
    }

    form = form.child(hairline(t.hairline).w_full().mt(6.0)).child(
        row()
            .w_full()
            .pt(12.0)
            .gap(8.0)
            .justify_end()
            .child(quiet_text_btn(
                "mcp-import-cancel",
                "取消",
                t.text_secondary,
                t,
                |s| s.close_mcp_modal(),
            ))
            .child(pill_primary_btn(
                "mcp-import-submit",
                "解析并导入",
                t,
                |s| s.submit_mcp_import_json(),
            )),
    );

    mount_settings_modal(
        "settings-mcp-import-modal",
        560.0,
        draft.json_edit.text.trim().is_empty(),
        |s| s.close_mcp_modal(),
        form,
        t,
        layer,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mount_project_picker_popover(
    anchor_key: &'static str,
    popover_key: &'static str,
    projects: &[ProjectUiItem],
    selected_id: Option<&str>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    on_close: impl Fn(&mut DesktopState) + 'static,
    on_select: fn(&mut DesktopState, Option<String>),
) {
    let cursor = t.interactive_cursor();
    let mut list = col()
        .key(popover_key)
        .w(232.0)
        .max_h(260.0)
        .padding(6.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    for proj in projects {
        let pid = proj.id.clone();
        let active = selected_id == Some(proj.id.as_str());
        let mut item = row()
            .key(format!("{popover_key}-{}", proj.id))
            .role("menuitemradio")
            .cursor(cursor)
            .w_full()
            .h(30.0)
            .px(10.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| on_select(s, Some(pid.clone())))
            .child(icon(&icons::FOLDER, 13.0).color(if active {
                t.text_primary
            } else {
                t.text_muted
            }))
            .child(
                text(proj.name.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .grow(1.0)
                    .truncate(),
            )
            .children(active.then(|| icon(&icons::CHECK, 13.0).color(t.text_primary)));
        if !active {
            item = item.hover(t.hover);
        }
        list = list.child(instant_interactive(item));
    }

    layer.push(
        scrim::<DesktopState>(format!("{popover_key}-scrim"), on_close).fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, list, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        anchor_key,
        Placement::BottomEnd,
        6.0,
    ));
}

fn format_cli_name(cli: &str) -> String {
    match cli.to_ascii_lowercase().as_str() {
        "claude" => "Claude Code".into(),
        "claude-plugin" => "Claude 插件".into(),
        "codex" => "Codex".into(),
        "opencode" => "OpenCode".into(),
        "cursor" => "Cursor".into(),
        other if !other.is_empty() => other.to_owned(),
        _ => "外部 CLI".into(),
    }
}
