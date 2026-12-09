//! Record & Replay -> Open `SKILL.md` compiler (RFC 05 §3.1 compliant).
//!
//! Captures human demonstrations in the built-in CEF browser (or desktop apps), automatically
//! redacts sensitive/password values, parameterizes reusable inputs, and emits a standard
//! `SKILL.md` document immediately discoverable via Pigcode's `$` Skill trigger and reusable
//! across Desktop, Mobile, and Bots without any specialized branches.

use chrono::Utc;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One recorded human interaction step captured during `Record a skill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordedAction {
    Navigate {
        url: String,
    },
    ClickElement {
        role: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector_hint: Option<String>,
    },
    InputText {
        field_name: String,
        /// Literal sample value (ignored & replaced with placeholder if `is_sensitive == true`).
        value: String,
        #[serde(default)]
        is_sensitive: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parameter_name: Option<String>,
    },
    PressKey {
        key: String,
    },
    WaitForText {
        expected_text: String,
    },
}

/// Captured recording session ready to compile into a Pigcode Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordingSession {
    pub slug: String,
    pub display_name: String,
    pub description: String,
    pub start_url: Option<String>,
    pub steps: Vec<RecordedAction>,
}

/// Compiled `SKILL.md` artifact ready to save into `<profileDir>/skills/<slug>/SKILL.md`
/// or `<projectRoot>/.agents/skills/<slug>/SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDraft {
    pub slug: String,
    pub markdown: String,
    pub parameters: Vec<String>,
}

/// Compiles a recorded workflow into an RFC 05 / `agentskills.io` compliant `SKILL.md` document.
pub fn compile_recording_to_skill_md(session: &RecordingSession) -> Result<SkillDraft, String> {
    let slug = sanitize_slug(&session.slug)?;
    let mut parameters = Vec::new();
    let mut steps_md = String::new();

    if let Some(url) = session.start_url.as_deref().filter(|u| !u.is_empty()) {
        let safe_url = strip_url_query_and_fragment(url);
        steps_md.push_str(&format!(
            "0. 调用 `browser_open` 打开 `{safe_url}`，记录返回的 `tabId` 并用于后续步骤。\n"
        ));
    }

    for (idx, step) in session.steps.iter().enumerate() {
        let num = idx + 1;
        match step {
            RecordedAction::Navigate { url } => {
                let safe_url = strip_url_query_and_fragment(url);
                steps_md.push_str(&format!(
                    "{num}. 调用 `browser_run` 执行 `navigate` 动作，将 `url` 设置为 `{safe_url}`。\n"
                ));
            }
            RecordedAction::ClickElement {
                role,
                name,
                selector_hint,
            } => {
                let hint = selector_hint
                    .as_deref()
                    .map(|h| format!("（备选定位：`{h}`）"))
                    .unwrap_or_default();
                steps_md.push_str(&format!(
                    "{num}. 调用 `browser_snapshot` 定位角色为 `{role}`、名称包含「{name}」的元素{hint}，再用其 `refId` 作为 `ref_id` 调用 `browser_run` 执行 `click` 动作。\n"
                ));
            }
            RecordedAction::InputText {
                field_name,
                value,
                is_sensitive,
                parameter_name,
            } => {
                if *is_sensitive
                    || is_sensitive_field_name(field_name)
                    || looks_like_secret_value(value)
                {
                    steps_md.push_str(&format!(
                        "{num}. 定位敏感字段「{field_name}」后，**严禁代填明文凭据**，调用 `browser_request_human` 请用户在内置浏览器中人工完成输入。\n"
                    ));
                } else if let Some(param) = parameter_name.as_deref().filter(|p| !p.is_empty()) {
                    if !parameters.iter().any(|p| p == param) {
                        parameters.push(param.to_owned());
                    }
                    steps_md.push_str(&format!(
                        "{num}. 调用 `browser_snapshot` 获取「{field_name}」输入框的 `refId`，再调用 `browser_run` 执行 `type` 动作，将其作为 `ref_id`，将参数 `{{{{{param}}}}}` 作为 `text`。\n"
                    ));
                } else {
                    steps_md.push_str(&format!(
                        "{num}. 调用 `browser_snapshot` 获取「{field_name}」输入框的 `refId`，再调用 `browser_run` 执行 `type` 动作，将其作为 `ref_id`，将 `{value}` 作为 `text`。\n"
                    ));
                }
            }
            RecordedAction::PressKey { key } => {
                steps_md.push_str(&format!(
                    "{num}. 调用 `browser_run` 执行 `press_key` 动作，将 `key` 设置为 `{key}`。\n"
                ));
            }
            RecordedAction::WaitForText { expected_text } => {
                steps_md.push_str(&format!(
                    "{num}. 执行 `browser_snapshot` 确认页面已出现预期文本「{expected_text}」，并检查附带的 Console/Network 报错增量。\n"
                ));
            }
        }
    }

    let created = Utc::now().format("%Y-%m-%d");
    let params_section = if parameters.is_empty() {
        String::new()
    } else {
        let list = parameters
            .iter()
            .map(|p| format!("- `{{{{{p}}}}}`：执行前请向用户确认或从上下文提取。\n"))
            .collect::<String>();
        format!("\n## 参数\n\n{list}")
    };

    let markdown = format!(
        "---\nname: {yaml_name}\ndescription: {yaml_desc}\ncompatibility: pigcode >= 0.1 (builtin:browser-use)\nmetadata:\n  generated_by: pigcode-record-replay\n  created_at: \"{created}\"\n---\n\n# {heading_name}\n\n{body_desc}\n{params_section}\n## 执行步骤\n\n{steps_md}\n## 安全与异常处理\n\n- 优先使用 `builtin:browser-use` 在内置 CEF 浏览器中按 ARIA `ref` 语义执行，每步核对 Console 与 Network 失败增量。\n- 遇到登录态过期、2FA 或 CAPTCHA 时，立即调用 `browser_request_human` 交由人工接管。\n",
        yaml_name = escape_yaml_scalar(&session.display_name),
        yaml_desc = escape_yaml_scalar(&session.description),
        heading_name = sanitize_markdown_inline(&session.display_name),
        body_desc = sanitize_markdown_inline(&session.description),
    );

    Ok(SkillDraft {
        slug,
        markdown,
        parameters,
    })
}

fn sanitize_slug(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(format!(
            "Skill slug `{raw}` 不合法（仅允许 `[a-z0-9-_]` 且非空）"
        ));
    }
    Ok(trimmed)
}

fn strip_url_query_and_fragment(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut parsed) => {
            parsed.set_username("").ok();
            parsed.set_password(None).ok();
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => raw.split(['?', '#']).next().unwrap_or(raw).to_owned(),
    }
}

fn is_sensitive_field_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "passcode",
        "authorization",
        "otp",
        "2fa",
        "cvv",
        "密码",
        "口令",
        "验证码",
        "私钥",
        "密钥",
        "秘钥",
        "令牌",
    ]
    .iter()
    .any(|kw| low.contains(kw))
    {
        return true;
    }
    low.split(|c: char| !c.is_alphanumeric())
        .any(|word| word == "pin")
}

fn looks_like_secret_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("bearer ")
        || trimmed.starts_with("sk-")
        || trimmed.starts_with("ghp_")
        || trimmed.starts_with("gho_")
        || trimmed.starts_with("github_pat_")
        || trimmed.starts_with("AKIA")
        || trimmed.starts_with("xoxb-")
        || trimmed.starts_with("xoxp-")
    {
        return true;
    }
    // JWT shape (`eyJ... . eyJ... . ...`)
    trimmed.starts_with("eyJ") && trimmed.matches('.').count() == 2 && trimmed.len() >= 36
}

fn sanitize_markdown_inline(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if matches!(c, '\r' | '\n' | '\u{0085}' | '\u{2028}' | '\u{2029}') || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn escape_yaml_scalar(raw: &str) -> String {
    let cleaned = sanitize_markdown_inline(raw);
    let trimmed = cleaned.as_str();
    let needs_quote = trimmed.is_empty()
        || trimmed.starts_with([
            '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%',
            '@', '`',
        ])
        || trimmed.contains([':', '#', '"', '\\', '\t', '{', '}', '[', ']'])
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~"
        );
    if needs_quote {
        serde_json::to_string(trimmed).unwrap_or_else(|_| "\"\"".to_owned())
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_recording_into_valid_skill_md_and_redacts_secrets() {
        let rec = RecordingSession {
            slug: "deploy-preview-check".to_owned(),
            display_name: "Preview Smoke Check".to_owned(),
            description: "打开预览站点并检查发布结果".to_owned(),
            start_url: Some("http://localhost:5173".to_owned()),
            steps: vec![
                RecordedAction::Navigate {
                    url: "http://localhost:5173/results".to_owned(),
                },
                RecordedAction::PressKey {
                    key: "Enter".to_owned(),
                },
                RecordedAction::InputText {
                    field_name: "搜索框".to_owned(),
                    value: "order-123".to_owned(),
                    is_sensitive: false,
                    parameter_name: Some("order_id".to_owned()),
                },
                RecordedAction::InputText {
                    field_name: "密码".to_owned(),
                    value: "SuperSecretPass!".to_owned(),
                    is_sensitive: true,
                    parameter_name: None,
                },
                RecordedAction::ClickElement {
                    role: "button".to_owned(),
                    name: "查询".to_owned(),
                    selector_hint: None,
                },
                RecordedAction::WaitForText {
                    expected_text: "已完成".to_owned(),
                },
            ],
        };

        let draft = compile_recording_to_skill_md(&rec).expect("compile skill");
        assert_eq!(draft.slug, "deploy-preview-check");
        assert_eq!(draft.parameters, vec!["order_id"]);
        assert!(
            draft
                .markdown
                .starts_with("---\nname: Preview Smoke Check\n")
        );
        assert!(draft.markdown.contains("{{order_id}}"));
        assert!(!draft.markdown.contains("SuperSecretPass!"));
        assert!(draft.markdown.contains("browser_request_human"));
        assert!(
            draft
                .markdown
                .contains("调用 `browser_run` 执行 `navigate` 动作")
        );
        assert!(
            draft
                .markdown
                .contains("调用 `browser_run` 执行 `press_key` 动作")
        );
        assert!(
            draft
                .markdown
                .contains("compatibility: pigcode >= 0.1 (builtin:browser-use)")
        );
        assert!(!draft.markdown.contains("pigcode-browser-use"));
        assert!(!draft.markdown.contains("`browser_navigate`"));
        assert!(!draft.markdown.contains("`browser_press_key`"));
    }
}
