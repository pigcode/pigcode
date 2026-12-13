//! Contextual shortcuts for the new-conversation workspace.
use rune::{El, Icon, Tx, col, icon, row, text};

use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::settings::{instant_interactive, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;

pub(super) fn setup_needed(s: &DesktopState) -> bool {
    s.live_mode && s.selected_project_id.is_none() && s.local_host_error.is_none()
}

pub(super) fn agent_hint(s: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    if !s.live_mode || s.selected_project_id.is_none() || s.local_host_error.is_some() {
        return None;
    }
    let host = s.host_meta(&s.selected_host_id)?;
    if !host.online {
        let id = host.id.clone();
        return Some(pill_secondary_btn(
            "new-thread-reconnect",
            "主机离线，重新连接",
            Some(&icons::REFRESH),
            false,
            t,
            move |s| s.reconnect_remote_host(&id),
        ));
    }
    if s.composer_agent_options()
        .iter()
        .any(|agent| agent.is_selectable())
    {
        return None;
    }
    Some(pill_secondary_btn(
        "new-thread-agent-setup",
        "为当前项目配置 Agent",
        Some(&icons::SLIDERS),
        false,
        t,
        open_current_agent_settings,
    ))
}

fn open_current_agent_settings(s: &mut DesktopState) {
    s.open_agent_settings_on(&s.selected_host_id.clone());
}

type Action = fn(&mut DesktopState, &mut Tx);

fn actions() -> [(&'static str, &'static Icon, &'static str, Action); 4] {
    [
        (
            "start-add-project",
            &icons::FOLDER_PLUS,
            "添加项目",
            |s, _| s.pick_and_add_project(),
        ),
        ("start-agent", &icons::BOT, "配置 Agent", |s, _| {
            open_current_agent_settings(s)
        }),
        ("start-host", &icons::HOST_NODE, "连接主机", |s, tx| {
            s.open_add_remote_host_dialog(Some(tx))
        }),
        (
            "start-terminal",
            &icons::TERMINAL,
            "打开终端",
            |s, _| s.toggle_terminal_drawer(),
        ),
    ]
}

fn append_prompt(s: &mut DesktopState, tx: &mut Tx, prompt: &str) {
    if s.composer.is_composing() {
        return;
    }
    let editor = &mut s.composer.edit;
    editor.set_caret(editor.text.len());
    if !editor.text.is_empty() && !editor.text.ends_with('\n') {
        editor.insert("\n");
    }
    editor.insert(prompt);
    editor.focused = true;
    s.sync_composer_after_change();
    tx.focus_when_shown("composer_input", false);
}

fn prompts() -> [(&'static str, &'static Icon, &'static str, Action); 4] {
    [
        ("pill-intro", &icons::BOT, "介绍项目", |s, tx| {
            append_prompt(s, tx, "帮我梳理一下这个仓库的模块结构与核心入口")
        }),
        ("pill-fix", &icons::REFRESH, "修复问题", |s, tx| {
            append_prompt(s, tx, "帮我排查当前分支里最可能出问题的边界条件")
        }),
        ("pill-test", &icons::SLIDERS, "补测试", |s, tx| {
            append_prompt(s, tx, "为核心状态机补充单元与回归测试")
        }),
        ("pill-review", &icons::CHECK, "检查改动", |s, tx| {
            append_prompt(s, tx, "检查当前工作区改动是否符合规范与测试要求")
        }),
    ]
}

pub(super) fn shortcuts(state: &DesktopState, t: &PigcodeTheme) -> El {
    let setup = setup_needed(state);
    let options = if setup { actions() } else { prompts() };
    let caption = t.ty_caption.size;
    let compact = state.main_col_width < 48.0 + 24.0 + 4.0 * (43.0 + caption * 5.0);
    let padding = if compact { 10.0 } else { 12.0 };
    let mut grid = col()
        .key("new-thread-quick-pills")
        .w_full()
        .min_w(0.)
        .gap(8.)
        .items_center();
    for group in options.chunks(if compact { 2 } else { 4 }) {
        let mut line = row()
            .key(format!("new-thread-shortcuts-{}", group[0].0))
            .w_full()
            .min_w(0.)
            .gap(8.)
            .center_y()
            .justify_center()
            .flex_wrap();
        for &(key, glyph, label, action) in group {
            let mut button = row()
                .key(key)
                .role("button")
                .label(label)
                .cursor(t.interactive_cursor())
                .h((caption + 14.0).max(28.0))
                .px(padding)
                .gap(6.0)
                .center_y()
                .justify_center()
                .radius((caption + 14.0).max(28.0) / 2.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(action)
                .child(icon(glyph, 13.0).color(t.text_secondary))
                .child(text(label).font(t.ty_caption).color(t.text_body));
            if compact {
                button = button.w((42.0 + caption * 5.0)
                    .min((state.main_col_width - 56.0) * 0.5)
                    .max(90.0));
            }
            line = line.child(instant_interactive(button));
        }
        grid = grid.child(line);
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{HomeView, PrimaryNav, SettingsSection};
    use rune::{Env, Runtime};
    #[test]
    fn first_run_shortcuts_work_in_a_tight_column_and_preserve_text() {
        let mut s = DesktopState::new_live();
        crate::scene_home_first_use_light(&mut s);
        s.composer.edit.replace_text("无需清空的草稿");
        let mut rt = Runtime::new(s, crate::view, (960., 620.), Env::new(false, 1.));
        rt.frame(0.);
        rt.frame(0.2);
        let (x, y) = rt.find("start-agent").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.3);
        assert_eq!(rt.state.nav, PrimaryNav::Settings);
        assert_eq!(rt.state.settings.section, SettingsSection::Agents);
        assert_eq!(rt.state.settings.active_host_id, "local");
        assert_eq!(rt.state.composer.edit.text, "无需清空的草稿");
    }

    #[test]
    fn prompts_append_without_replacing_an_existing_draft() {
        let mut s = DesktopState {
            home_view: HomeView::NewThread,
            ..Default::default()
        };
        s.composer.edit.replace_text("已有需求");
        let mut rt = Runtime::new(s, crate::view, (1280., 740.), Env::new(false, 1.));
        rt.frame(0.);
        let (x, y) = rt.find("pill-test").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.1);
        assert_eq!(
            rt.state.composer.edit.text,
            "已有需求\n为核心状态机补充单元与回归测试"
        );
    }

    #[test]
    fn wide_restored_workbench_keeps_long_model_and_send_controls_inside() {
        let mut s = DesktopState::default();
        crate::scene_wave14_files_syntax_light(&mut s);
        s.appearance.ui_font_size = 18;
        s.selected_agent_label =
            "长名称 Agent · A very long remote model name for a preview".into();
        s.selected_plan_mode = true;
        s.composer.edit.replace_text("看一下这个实现");
        let mut rt = Runtime::new(s, crate::view, (1360., 860.), Env::new(false, 1.0));
        for w in [1360., 1190., 1100., 1430.] {
            rt.set_viewport((w, 860.), 1.);
            for _ in 0..4 {
                rt.frame(0.1);
            }
            rt.settle_all();
            rt.frame(0.);
            let (column, _) = rt.presented("home-main-column").unwrap();
            assert!(
                column[2] >= crate::state::MAIN_MIN_W - 1.,
                "too narrow: {column:?}"
            );
            let (card, _) = rt.presented("composer_box").unwrap();
            let mut previous = card[0];
            for key in [
                "composer-attach-btn",
                "composer-agent-chip",
                "composer-send-btn",
            ] {
                let (button, _) = rt.presented(key).unwrap_or_else(|| panic!("{key} missing"));
                assert!(
                    button[0] >= previous - 0.5
                        && button[0] + button[2] <= card[0] + card[2] + 0.5
                        && button[2] >= 22.0,
                    "{key} at {button:?}, outside {card:?}"
                );
                previous = button[0] + button[2];
            }
        }
    }
}
