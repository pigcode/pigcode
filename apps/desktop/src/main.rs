//! Pigcode native GPU desktop shell & M0 Gate PoC (Chinese IME + Embedded PTY Terminal + Frosted Sidebar).

mod composer;
mod terminal_view;

use std::sync::Arc;

use pigcode_client::ClientStore;
use pigcode_host::{HostConfig, HostRuntime};
use pigcode_protocol::{
    HostEvent, PermissionMode, ProjectId, ThreadId, ThreadStatus, ThreadSummary,
};
use rune::{App, AppSpec, Color, Cx, El, Ime, SystemMaterial, Tx, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Divider, Kit, Switch};

use crate::composer::{ComposerState, build_composer_pane};
use crate::terminal_view::{TerminalViewState, build_terminal_pane};

struct DesktopState {
    store: ClientStore,
    composer: ComposerState,
    terminal: TerminalViewState,
    sidebar_frosted: bool,
    pty_status: String,
}

impl Default for DesktopState {
    fn default() -> Self {
        let host = HostRuntime::new(HostConfig::local_default());
        let host_summary = host.summary();
        let mut store = ClientStore::new();
        store.register_host(host_summary.clone());
        store.apply_event(HostEvent::ThreadChanged {
            thread: ThreadSummary {
                id: ThreadId("th_gate_poc".into()),
                host_id: host_summary.id,
                project_id: ProjectId("proj_local".into()),
                title: "M0 门禁：IME + PTY 终端".into(),
                status: ThreadStatus::Running,
                pinned: false,
                archived: false,
                unread: false,
                read_seq: 0,
                latest_seq: 0,
                default_agent_id: "claude".into(),
                default_instance_id: None,
                last_agent_id: None,
                last_model_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                last_run_id: None,
                worktree_id: None,
                pending_kind: None,
                updated_at: "2026-11-30T00:00:00Z".into(),
            },
        });
        Self {
            store,
            composer: ComposerState::default(),
            terminal: TerminalViewState::default(),
            sidebar_frosted: true,
            pty_status: "Headless 确定性仿真器".into(),
        }
    }
}

impl DesktopState {
    fn focus_terminal(&mut self, tx: &mut Tx) {
        self.composer.edit.focused = false;
        self.terminal.focused = true;
        tx.focus("terminal_surface", false);
    }

    fn on_ime(&mut self, ime: &Ime, _tx: &mut Tx) -> bool {
        self.terminal.handle_ime(ime)
    }
}

fn view(state: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let mut layer: Vec<El> = Vec::new();
    let host_count = state.store.hosts().count();

    let mut sidebar = col()
        .key("sidebar")
        .w(232.0)
        .h_full()
        .padding(14.0)
        .gap(12.0);

    if state.sidebar_frosted {
        sidebar = sidebar
            .fill(k.c.layer_01.alpha(0.68))
            .system_material(SystemMaterial::Sidebar);
    } else {
        sidebar = sidebar.fill(k.c.layer_01);
    }

    sidebar = sidebar
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(text("Pigcode").font(k.ty.ui_medium).color(k.c.text_base))
                .child(Badge::new("M0 PoC").variant(BadgeVariant::Accent).build(&k)),
        )
        .child(
            text(format!("主机：{host_count} · {}", state.pty_status))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        )
        .child(Divider::horizontal().build(&k))
        .child(
            col()
                .key("thread_list")
                .w_full()
                .gap(6.0)
                .child(
                    text("活动会话")
                        .font(k.ty.ui_compact)
                        .color(k.c.text_faint),
                )
                .children(state.store.threads().map(|th| {
                    col()
                        .key(format!("thread_{}", th.id.0))
                        .w_full()
                        .padding(10.0)
                        .gap(4.0)
                        .radius(k.radius.md)
                        .fill(k.c.layer_02)
                        .border(1.0, k.c.border_muted)
                        .child(
                            text(th.title.clone())
                                .font(k.ty.ui_compact)
                                .color(k.c.text_base),
                        )
                        .child(
                            text("本地主机 · Rune 门禁验证")
                                .font(k.ty.ui_compact)
                                .color(k.c.text_faint),
                        )
                })),
        )
        .child(el().grow(1.0))
        .child(Divider::horizontal().build(&k))
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    Switch::new(state.sidebar_frosted)
                        .label("侧栏系统磨砂")
                        .on_toggle(|s: &mut DesktopState| {
                            s.sidebar_frosted = !s.sidebar_frosted;
                        })
                        .build(&k),
                ),
        );

    let composer_pane = build_composer_pane::<DesktopState>(
        &k,
        &state.composer,
        &mut layer,
        |s| &mut s.composer,
        DesktopState::focus_terminal,
    );

    let terminal_pane = build_terminal_pane::<DesktopState>(
        &k,
        &state.terminal,
        |s| &mut s.terminal,
        DesktopState::focus_terminal,
    );

    let body = row()
        .key("workbench_root")
        .w_full()
        .h_full()
        .fill(if state.sidebar_frosted {
            Color::TRANSPARENT
        } else {
            k.c.bg_base
        })
        .child(sidebar)
        .child(Divider::vertical().build(&k))
        .child(composer_pane)
        .child(Divider::vertical().build(&k))
        .child(terminal_pane);

    rune_kit::root(body, layer)
}

fn scene_ime_preedit(s: &mut DesktopState) {
    s.composer.edit.replace_text("请帮我重构 ");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer
        .edit
        .ime(&Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
}

fn scene_mention_popup(s: &mut DesktopState) {
    s.composer.edit.replace_text("请查看 @pig");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer.sync_after_change();
}

fn scene_terminal_50k(s: &mut DesktopState) {
    s.composer.edit.focused = false;
    s.terminal.focused = true;
    s.terminal.run_50k_stress();
}

fn main() {
    let mut spec = AppSpec::<DesktopState>::new(
        "Pigcode — M0 Gate PoC",
        (1280.0, 760.0),
        DesktopState::default,
        view,
    );
    spec.scenes = &[
        ("ime-preedit", scene_ime_preedit),
        ("mention-popup", scene_mention_popup),
        ("terminal-50k", scene_terminal_50k),
    ];
    spec.poll = Some(|s: &mut DesktopState, _now, _tx| s.terminal.poll_updates());

    let app = App::new(spec).on_ime(DesktopState::on_ime);
    let handle = app.handle();
    let wake_handle = handle.clone();

    app.on_ready(move |_| {
        let wh = wake_handle.clone();
        handle.update(move |s, _tx| {
            let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wh.wake());
            match s.terminal.attach_live_pty(wake_cb) {
                Ok(()) => s.pty_status = "本机 PTY 已就绪".into(),
                Err(err) => s.pty_status = format!("PTY 启动失败: {err}"),
            }
        });
    })
    .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    fn key(k: Key) -> KeyEvent {
        KeyEvent {
            key: k,
            mods: Mods::default(),
        }
    }

    #[test]
    fn gate1_chinese_ime_preedit_never_triggers_submit_or_popup_collision() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);

        // Type "@" to open the mention popup.
        rt.key(key(Key::Text("@".into())));
        rt.frame(0.0);
        assert!(rt.state.composer.active_trigger().is_some());
        assert!(!rt.state.composer.filtered_candidates().is_empty());

        // Start Chinese IME composition while popup trigger is active.
        rt.ime(Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
        rt.frame(0.0);
        assert!(rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.submit_count, 0);

        // Pressing Enter, Escape, or Down during Preedit must NEVER submit or change popup index.
        rt.key(key(Key::Enter));
        rt.key(key(Key::Escape));
        rt.key(key(Key::Down));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 0, "Preedit Enter must never send message");
        assert_eq!(rt.state.composer.popup_active, 0, "Preedit Down must not hijack popup selection");

        // Commit Chinese text via IME.
        rt.ime(Ime::Commit("中文".into()));
        rt.frame(0.0);
        assert!(!rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.edit.text, "@中文");

        // Clear and test @ mention insertion + Shift+Enter newline + Enter submit.
        rt.update(|s, _| {
            s.composer.edit.replace_text("检查 @ter");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.filtered_candidates().len(), 2);

        // Down selects second match, Enter inserts atomic pill.
        rt.key(key(Key::Down));
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 0, "Enter on popup chooses candidate, not submit");
        assert_eq!(rt.state.composer.edit.pills().count(), 1);

        // Shift+Enter inserts newline without submitting.
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 0);
        assert!(rt.state.composer.edit.text.contains('\n'));

        // Plain Enter now submits the message with its pill preserved.
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 1);
        let last = rt.state.composer.messages.last().expect("submitted message");
        assert_eq!(last.pills.len(), 1);
        assert!(rt.state.composer.edit.text.is_empty());
    }

    #[test]
    fn gate2_terminal_grid_renders_cjk_stress_resize_and_ctrl_c_headlessly() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        assert!(rt.find("terminal_surface").is_some());
        assert!(rt.find("terminal_grid").is_some());
        assert!(
            rt.state.terminal.resize_count >= 1,
            "on_layout should fit terminal to pane size"
        );
        let initial_size = rt.state.terminal.size;

        // Shrink window and confirm terminal cols/rows shrink cleanly without grid_el blocking flex shrink.
        rt.set_viewport((960.0, 600.0), 2.0);
        rt.frame(2.0 / 60.0);
        rt.frame(3.0 / 60.0);
        assert!(
            rt.state.terminal.size.cols < initial_size.cols
                && rt.state.terminal.size.rows < initial_size.rows,
            "expected terminal to shrink from {:?}, got {:?}",
            initial_size,
            rt.state.terminal.size
        );

        // Trigger 50k throughput burst and verify grid renders cleanly with row-level reuse on next frame.
        rt.update(|s, _| s.terminal.run_50k_stress());
        rt.frame(4.0 / 60.0);
        assert!(rt.state.terminal.snapshot.history_lines > 1000);
        let misses_after_burst = rt.state.terminal.cache_misses;
        assert!(misses_after_burst > 0);

        // Rebuilding with no new bytes hits 100% of cached Rc<GridRow> rows.
        rt.update(|s, _| s.terminal.rebuild_grid_rows());
        assert_eq!(rt.state.terminal.cache_misses, 0);
        assert_eq!(rt.state.terminal.cache_hits, rt.state.terminal.snapshot.rows);

        // Focus terminal and send Ctrl+C and Escape.
        rt.update(|s, tx| s.focus_terminal(tx));
        rt.frame(5.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        rt.key(key(Key::Escape));
        rt.frame(6.0 / 60.0);
        assert!(rt.state.terminal.sent_bytes_log.iter().any(|b| b == &[0x03]));
        assert!(rt.state.terminal.sent_bytes_log.iter().any(|b| b == &[0x1b]));

        // Verify CJK selection extraction works cleanly on the rendered grid.
        rt.update(|s, _| {
            if let terminal_view::TerminalBackend::InMemory(emu) = &mut s.terminal.backend {
                emu.feed("\x1b[2J\x1b[H你好世界 Rust\r\n".as_bytes());
            }
            s.terminal.refresh_snapshot();
            s.terminal.selection_anchor = Some((0, 0));
            s.terminal.selection_head = Some((0, 12));
            s.terminal.rebuild_grid_rows();
        });
        assert_eq!(
            rt.state.terminal.selected_text().as_deref(),
            Some("你好世界 Rust")
        );
    }
}
