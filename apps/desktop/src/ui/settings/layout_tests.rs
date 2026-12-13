use super::*;
use rune::{Env, Runtime};

fn rendered(mut state: DesktopState, width: f32) -> Runtime<DesktopState> {
    state.appearance.ui_font_size = 18;
    let mut rt = Runtime::new(state, crate::view, (width, 620.0), Env::new(false, 1.0));
    for _ in 0..4 {
        rt.frame(0.1);
    }
    rt.settle_all();
    rt.frame(0.0);
    rt
}

#[test]
fn section_description_stays_below_actions_with_large_type() {
    for (section, action) in [
        (SettingsSection::Mcp, "settings-mcp-add-btn"),
        (SettingsSection::Skills, "settings-skills-new-btn"),
        (SettingsSection::Subagents, "settings-subagents-new-btn"),
    ] {
        let mut state = DesktopState::default();
        state.open_settings(section);
        let rt = rendered(state, 960.0);
        let (subtitle, _) = rt.presented("settings-section-subtitle").unwrap();
        let (button, _) = rt.presented(action).unwrap();
        let (page, _) = rt.presented("settings-content-column").unwrap();
        assert!(
            subtitle[1] >= button[1] + button[3],
            "{action} {button:?} vs {subtitle:?}"
        );
        assert!(subtitle[0] + subtitle[2] <= page[0] + page[2] + 0.5);
        assert!(button[0] + button[2] <= page[0] + page[2] + 0.5);
    }
}

#[test]
fn form_actions_and_validation_remain_visible_with_long_content() {
    for button in [
        "mcp-editor-save-probe",
        "mcp-import-submit",
        "skill-import-submit",
    ] {
        let mut s = DesktopState::default();
        let error = "请检查目录与配置，确认后重试。".repeat(32);
        match button {
            "mcp-editor-save-probe" => {
                s.open_settings(SettingsSection::Mcp);
                s.open_mcp_create_modal();
                for _ in 0..10 {
                    s.add_mcp_kv_row();
                }
                s.settings.mcp_editor.error = Some(error);
            }
            "mcp-import-submit" => {
                s.open_settings(SettingsSection::Mcp);
                s.open_mcp_import_modal();
                s.settings.mcp_import.error = Some(error);
            }
            _ => {
                s.open_settings(SettingsSection::Skills);
                s.open_skill_import_modal();
                s.settings.skill_import.error = Some(error);
            }
        }
        let rt = rendered(s, 960.0);
        let rect = |key: &str| {
            rt.presented(key)
                .unwrap_or_else(|| panic!("missing {key}"))
                .0
        };
        let header = rect("settings-form-header");
        let fields = rect("settings-modal-scroll");
        let warning = rect("settings-form-error");
        let action = rect(button);
        assert!(header[1] >= 23.5 && fields[1] >= header[1] + header[3] - 0.5);
        assert!(fields[3] > 150.0 && fields[1] + fields[3] <= warning[1] + 0.5);
        assert!(warning[3] > 0.0 && warning[1] + warning[3] <= action[1] + 0.5);
        assert!(action[1] + action[3] <= 596.5, "{button} {action:?}");
    }
}
