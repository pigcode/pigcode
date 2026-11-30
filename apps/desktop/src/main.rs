//! Pigcode native GPU desktop shell built on `anomalyco/rune`.

use pigcode_client::ClientStore;
use pigcode_host::{HostConfig, HostRuntime};
use pigcode_protocol::{HostEvent, ThreadId, ThreadStatus, ThreadSummary};
use rune::tok::{self, type_};
use rune::{AppSpec, Cx, El, col, el, row, text};

struct DesktopState {
    store: ClientStore,
}

impl Default for DesktopState {
    fn default() -> Self {
        let host = HostRuntime::new(HostConfig::local_default());
        let host_summary = host.summary();
        let mut store = ClientStore::new();
        store.register_host(host_summary.clone());
        store.apply_event(HostEvent::ThreadUpserted {
            thread: ThreadSummary {
                id: ThreadId("th_welcome".into()),
                host_id: host_summary.id,
                title: "Pigcode Rust + Rune 工作台".into(),
                status: ThreadStatus::Idle,
                unread: false,
            },
        });
        Self { store }
    }
}

fn view(state: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    let t = tok::theme(cx.system_dark());
    let host_count = state.store.hosts().count();
    let thread_title = state
        .store
        .threads()
        .next()
        .map(|th| th.title.as_str())
        .unwrap_or("无活动会话");

    let sidebar = col()
        .key("sidebar")
        .w(240.0)
        .h_full()
        .padding(16.0)
        .gap(12.0)
        .fill(t.card)
        .child(text("Pigcode").font(type_::TITLE).color(t.text))
        .child(
            text(format!("已连接主机：{host_count}"))
                .font(type_::LABEL)
                .color(t.text_secondary),
        )
        .child(
            el().key("thread_item")
                .padding(10.0)
                .radius(8.0)
                .fill(t.bg)
                .child(text(thread_title).font(type_::BODY).color(t.text)),
        );

    let main_pane = col()
        .key("main_pane")
        .grow(1.0)
        .h_full()
        .center()
        .gap(8.0)
        .fill(t.bg)
        .child(text("Pigcode Native Desktop").font(type_::TITLE).color(t.text))
        .child(
            text("Rust Workspace + anomalyco/rune 初始骨架就绪")
                .font(type_::BODY)
                .color(t.text_secondary),
        );

    row().w_full().h_full().child(sidebar).child(main_pane)
}

fn main() {
    rune::run(AppSpec::<DesktopState>::new(
        "Pigcode",
        (1100.0, 720.0),
        DesktopState::default,
        view,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn desktop_shell_renders_sidebar_and_main_pane_headlessly() {
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(DesktopState::default(), view, (1100.0, 720.0), env);
        rt.frame(0.0);
        assert!(rt.find("sidebar").is_some());
        assert!(rt.find("main_pane").is_some());
        assert!(rt.find("thread_item").is_some());
    }
}
