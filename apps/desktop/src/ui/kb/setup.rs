//! Two quick starts with the exact host, path and scope visible before confirmation.
use super::chrome;
use crate::{
    host_bridge::{
        BridgeCommand,
        kb_setup::{Command, Reply},
    },
    state::{DesktopState, PrimaryNav},
    ui::{
        icons,
        settings::{pill_primary_btn as primary, pill_secondary_btn as secondary},
        theme::PigcodeTheme,
    },
};
use pigcode_protocol::{HostId, ProjectId, kb::*};
use rune::{Color, El, ScrollSpec, col, el, hairline, icon, row, text};
use rune_kit::{Placement, popover, scrim};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Host,
    Project,
}
pub(crate) struct Panel {
    request: KbSetupPreviewParams,
    plan: Option<KbSetupPlan>,
    flight: Option<Uuid>,
    saving: bool,
    error: Option<String>,
    menu: Option<Menu>,
}
impl DesktopState {
    pub(super) fn kb_setup_example(&mut self) {
        self.start_setup(KbSetupKind::Example, None, None)
    }
    pub(super) fn kb_setup_docs(&mut self) {
        self.start_setup(KbSetupKind::ProjectDocs, None, None)
    }
    fn start_setup(&mut self, kind: KbSetupKind, host: Option<HostId>, project: Option<ProjectId>) {
        if self.kb.setup.as_ref().is_some_and(|p| p.saving) {
            return;
        }
        let Some(host_id) = host
            .or_else(|| self.kb.setup.as_ref().map(|p| p.request.host_id.clone()))
            .or_else(|| self.kb.active_host_id.clone())
            .or_else(|| self.local_host_id.clone())
        else {
            self.show_toast("请先连接主机。");
            return;
        };
        self.kb.kb_switcher_open = false;
        let project_id = if kind == KbSetupKind::ProjectDocs {
            let options: Vec<_> = self
                .projects
                .iter()
                .filter(|p| p.host_id == host_id.0)
                .map(|p| ProjectId(p.id.clone()))
                .collect();
            project
                .or_else(|| {
                    self.active_composer_project_id()
                        .map(ProjectId)
                        .filter(|id| options.contains(id))
                })
                .or_else(|| (options.len() == 1).then(|| options[0].clone()))
        } else {
            None
        };
        let request = KbSetupPreviewParams {
            host_id: host_id.clone(),
            project_id,
            kind,
        };
        let open = kind == KbSetupKind::Example || request.project_id.is_some();
        let id = Uuid::new_v4();
        self.kb.setup = Some(Box::new(Panel {
            request: request.clone(),
            plan: None,
            menu: None,
            flight: open.then_some(id),
            error: None,
            saving: false,
        }));
        if open {
            self.send_bridge(BridgeCommand::KbSetup {
                host_id,
                id,
                request: Command::Preview(request),
            })
        }
    }
    fn setup_confirm(&mut self) {
        let Some(p) = self.kb.setup.as_mut().filter(|p| p.flight.is_none()) else {
            return;
        };
        let Some(plan) = p.plan.as_ref().filter(|v| v.request == p.request) else {
            return;
        };
        let id = Uuid::new_v4();
        let host_id = p.request.host_id.clone();
        let params = KbSetupConfirmParams {
            host_id: host_id.clone(),
            ticket: plan.ticket.clone(),
            confirm: true,
        };
        p.saving = true;
        p.menu = None;
        p.error = None;
        p.flight = Some(id);
        self.send_bridge(BridgeCommand::KbSetup {
            host_id,
            id,
            request: Command::Confirm(params),
        });
    }
    pub(crate) fn kb_setup_close(&mut self) {
        if let Some(p) = &mut self.kb.setup
            && p.menu.take().is_none()
            && !p.saving
        {
            self.kb.setup = None;
        }
    }
    pub(super) fn kb_setup_receive(
        &mut self,
        host: HostId,
        id: Uuid,
        r: Result<Box<Reply>, String>,
    ) {
        let Some(p) = self
            .kb
            .setup
            .as_mut()
            .filter(|p| p.request.host_id == host && p.flight == Some(id))
        else {
            return;
        };
        p.flight = None;
        let writing = std::mem::take(&mut p.saving);
        let result = match r {
            Ok(r) => *r,
            Err(msg) => {
                p.error = Some(msg);
                return;
            }
        };
        match result {
            Reply::Preview(plan) if !writing && plan.request == p.request => p.plan = Some(plan),
            Reply::Done(done)
                if writing
                    && done.kb.host_id == host
                    && p.plan.as_ref().is_some_and(|plan| {
                        done.kb.root_path.as_ref() == Some(&plan.root_path)
                            && done.kb.global_enabled == plan.global_enabled
                            && done.entry.as_ref().is_none_or(|n| plan.notes.contains(n))
                            && plan.request.project_id.as_ref().is_none_or(|pid| {
                                done.kb
                                    .mounted_projects
                                    .iter()
                                    .any(|m| &m.project_id == pid)
                            })
                    }) =>
            {
                self.kb.setup = None;
                let kb = done.kb;
                let id = kb.id.clone();
                self.kb.kbs.retain(|k| k.id != id || k.host_id != host);
                self.kb.kbs.push(kb);
                self.kb_refresh_all_hosts();
                if self.nav == PrimaryNav::KnowledgeBase {
                    self.kb_switch_library(id.clone());
                    if let Some(entry) = done.entry {
                        self.kb_open_note(host, id, entry, self.kb.active_pane, true, None);
                    }
                }
            }
            _ => p.error = Some("预览和返回的目录或项目不一致，请刷新知识库。".into()),
        }
    }
}
fn hint(label: impl Into<String>, t: &PigcodeTheme) -> El {
    text(label.into())
        .font(t.ty_caption)
        .color(t.text_secondary)
        .wrap_anywhere()
}
fn picker(key: &'static str, caption: String, which: Menu, t: &PigcodeTheme) -> El {
    chrome::control(
        row()
            .key(key)
            .role("button")
            .label(caption.clone())
            .help(caption.clone())
            .h(30.)
            .grow(1.)
            .shrink()
            .min_w(0.)
            .px(9.)
            .gap(5.)
            .center_y()
            .child(
                text(caption)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.)
                    .shrink()
                    .min_w(0.)
                    .truncate(),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 12.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .on_press(move |s: &mut DesktopState| {
                if let Some(p) = &mut s.kb.setup
                    && !p.saving
                {
                    p.menu = Some(which)
                }
            }),
        false,
        t,
    )
}
fn choices(s: &DesktopState, p: &Panel, which: Menu, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let host = &p.request.host_id;
    let items = match which {
        Menu::Host => s
            .store
            .host_slots()
            .filter(|h| h.online)
            .map(|h| (h.summary.id.0.clone(), h.summary.name.clone()))
            .collect::<Vec<_>>(),
        Menu::Project => s
            .projects
            .iter()
            .filter(|pr| pr.host_id == host.0)
            .map(|pr| (pr.id.clone(), pr.name.clone()))
            .collect(),
    };
    let mut list = col()
        .w(275.)
        .max_h(265.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if items.is_empty() {
        list = list.child(hint(
            if which == Menu::Project {
                "这台主机还没有项目。请先在主机上打开项目文件夹。"
            } else {
                "暂无在线主机。"
            },
            t,
        ));
    }
    for (i, (id, label)) in items.into_iter().enumerate() {
        let selected = match which {
            Menu::Host => id == host.0,
            Menu::Project => p.request.project_id.as_ref().is_some_and(|v| v.0 == id),
        };
        let kind = p.request.kind;
        list = list.child(chrome::control(
            row()
                .role("menuitem")
                .key(format!("kb-setup-choice-{i}"))
                .label(label.clone())
                .px(8.)
                .w_full()
                .h(30.)
                .center_y()
                .child(
                    text(label)
                        .min_w(0.)
                        .grow(1.)
                        .shrink()
                        .truncate()
                        .font(t.ty_caption)
                        .color(t.text_primary),
                )
                .children(selected.then(|| icon(&icons::CHECK, 12.).color(t.text_secondary)))
                .on_press(move |s: &mut DesktopState| match which {
                    Menu::Host => s.start_setup(kind, Some(HostId(id.clone())), None),
                    Menu::Project => s.start_setup(kind, None, Some(ProjectId(id.clone()))),
                }),
            selected,
            t,
        ));
    }
    layer.push(
        scrim::<DesktopState>("kb-setup-menu-scrim", DesktopState::kb_setup_close)
            .fill(Color::TRANSPARENT),
    );
    layer.push(popover::anchored(
        &t.kit,
        chrome::menu(list, t),
        if which == Menu::Project {
            "kb-setup-project"
        } else {
            "kb-setup-host"
        },
        Placement::BottomStart,
        4.,
    ));
}

pub(crate) fn mount(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some(p) =
        s.kb.setup
            .as_deref()
            .filter(|_| s.nav == PrimaryNav::KnowledgeBase)
    else {
        return;
    };
    let sample = p.request.kind == KbSetupKind::Example;
    let name = s
        .host_meta(&p.request.host_id.0)
        .map_or_else(|| "本机".to_string(), |h| h.name.clone());
    let host = picker("kb-setup-host", format!("主机   {name}"), Menu::Host, t);
    let project = p
        .request
        .project_id
        .as_ref()
        .and_then(|id| s.project_by_id(&id.0))
        .map_or("请选择项目", |p| p.name.as_str());
    let mut body = col()
        .key("kb-setup-scroll")
        .w_full()
        .grow(1.)
        .shrink()
        .min_h(0.)
        .gap(10.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    if let Some(error) = &p.error {
        body = body.child(hint(error, t).color(t.danger).key("kb-setup-error"));
    }
    if let Some(plan) = &p.plan {
        body=body.child(text(if sample{"将创建独立副本"}else{"将使用现有文件夹"}).font(t.ty_ui_semibold).color(t.text_primary))
            .child(hint(&plan.root_path,t).color(t.text_primary).key("kb-setup-path"))
            .child(hint(if sample{"主机上的全部项目可引用。Agent 默认只读。你可以直接编辑这份副本，不影响示例原件。"}
                else{"仅此项目可引用，Agent 只读。挂载不会改写文件。你和已配对的设备编辑后会保存到项目原文。"},t))
            .child(hairline(t.hairline).w_full())
            .child(text(if sample{"6 篇笔记、发布看板、任务类型和模板"}else{"文档预览"}).font(t.ty_ui_semibold).color(t.text_primary));
        if let Some(first) = plan.notes.first() {
            body = body.child(
                col()
                    .w_full()
                    .padding(12.)
                    .gap(6.)
                    .radius(8.)
                    .fill(t.field_bg)
                    .child(hint(first, t).color(t.text_primary))
                    .child(hint(&plan.excerpt, t).max_lines(5)),
            );
            if plan.notes.len() > 1 {
                body = body.child(hint(plan.notes[1..].join("   ·   "), t));
            }
        } else {
            body = body.child(hint("预览范围内没有找到 Markdown 笔记。", t))
        }
        if plan.more {
            body = body.child(hint("仅预览部分文件，挂载后可浏览完整目录。", t));
        }
    } else if p.flight.is_none() && p.error.is_none() {
        body = body.child(hint(
            "请选择本次要挂载的项目。只使用项目根目录下已有的 docs 文件夹。",
            t,
        ));
    }
    let mut actions = row().w_full().center_y().gap(8.);
    if p.flight.is_some() {
        actions = actions.child(hint(
            if p.saving {
                "正在准备知识库和索引…"
            } else {
                "正在读取预览…"
            },
            t,
        ));
    }
    actions = actions.child(el().grow(1.));
    if !p.saving {
        actions = actions.child(secondary(
            "kb-setup-cancel",
            "取消",
            None,
            false,
            t,
            DesktopState::kb_setup_close,
        ));
        if p.error.is_some() {
            let req = p.request.clone();
            actions = actions.child(secondary(
                "kb-setup-reload",
                "重新预览",
                None,
                false,
                t,
                move |s| s.start_setup(req.kind, Some(req.host_id.clone()), req.project_id.clone()),
            ));
        }
        if p.flight.is_none() && p.plan.is_some() {
            actions = actions.child(primary(
                "kb-setup-confirm",
                if sample {
                    "创建并打开副本"
                } else {
                    "确认挂载"
                },
                t,
                DesktopState::setup_confirm,
            ));
        }
    }
    let card = col()
        .role("dialog")
        .label("知识库入门")
        .key("kb-setup-dialog")
        .modal(true, DesktopState::kb_setup_close)
        .w((s.window_size[0] - 44.).clamp(340., 590.))
        .h((s.window_size[1] - 56.).clamp(350., 548.))
        .padding(20.)
        .gap(12.)
        .clip_rounded(14.)
        .radius(14.)
        .fill(t.elevated_bg.alpha(1.))
        .border(0.5, t.hairline)
        .box_shadow(t.overlay_shadow_key)
        .on_press(|_: &mut DesktopState| {})
        .child(
            text("打开知识库")
                .font(t.ty_page_title)
                .color(t.text_primary),
        )
        .child(
            row()
                .w_full()
                .gap(7.)
                .center_y()
                .child(secondary(
                    "kb-setup-example",
                    "试用发布手册",
                    Some(&super::ICON_BOOK_OPEN),
                    sample,
                    t,
                    DesktopState::kb_setup_example,
                ))
                .child(secondary(
                    "kb-setup-docs",
                    "挂载项目 docs",
                    Some(&icons::FOLDER_OPEN),
                    !sample,
                    t,
                    DesktopState::kb_setup_docs,
                )),
        )
        .child(row().w_full().gap(8.).center_y().child(host).children(
            (!sample).then(|| picker("kb-setup-project", project.to_owned(), Menu::Project, t)),
        ))
        .child(hairline(t.hairline).w_full())
        .child(body)
        .child(hairline(t.hairline).w_full())
        .child(actions);
    layer.push(
        el().absolute(0., 0.)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(if t.dark { 0.48 } else { 0.22 }))
            .on_press(DesktopState::kb_setup_close)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("kb-setup-overlay")
            .absolute(0., 0.)
            .w_full()
            .h_full()
            .center()
            .child(card),
    );
    if let Some(which) = p.menu {
        choices(s, p, which, t, layer);
    }
}

pub(crate) fn start(s: &mut DesktopState) {
    crate::scene_kb_workspace_light(s);
    s.kb.kbs.clear();
    s.kb.active_kb_id = None;
    s.kb.tabs.clear();
    s.kb.inspector.open = false;
    for pane in &mut s.kb.panes {
        pane.tab_ids.clear();
        pane.active_tab_id = None;
    }
}
pub(crate) fn preview(s: &mut DesktopState) {
    start(s);
    s.theme_mode = crate::ui::theme::ThemeMode::Dark;
    let Some(host) = s.local_host_id.clone() else {
        return;
    };
    let request = KbSetupPreviewParams {
        host_id: host,
        project_id: None,
        kind: KbSetupKind::Example,
    };
    let plan=KbSetupPlan{request:request.clone(),ticket:"example".into(),name:"小团队发布手册".into(),root_path:"~/知识库/小团队发布手册".into(),global_enabled:true,
        notes:vec!["从这里开始.md".into(),"手册/发布检查清单.md".into(),"任务/验证离线恢复.md".into(),"任务/核对更新说明.md".into(),"任务/复查深色模式.md".into(),"复盘/草稿为什么消失了.md".into()],
        excerpt:"这里用一款便签应用的发布做练习。团队已经写好了更新说明，但还要验证离线编辑和深色模式。你可以直接改动这份示例。".into(),more:false};
    s.kb.setup = Some(Box::new(Panel {
        request,
        plan: Some(plan),
        flight: None,
        error: None,
        menu: None,
        saving: false,
    }));
}

pub(crate) fn transfer(s: &mut DesktopState) {
    crate::scene_kb_workspace_light(s);
    if let Some(id) = s.kb.active_kb_id.clone() {
        s.kb_open_unregister_modal(id);
    }
}
pub(crate) fn transfer_dark(s: &mut DesktopState) {
    transfer(s);
    s.theme_mode = crate::ui::theme::ThemeMode::Dark;
}
