//! The property bar and table use the same lossless value conversions.
use super::state::is_internal_kb_property;
use crate::state::DesktopState;
use pigcode_protocol::kb::{KbFieldDef, KbFieldKind};
use serde_json::Value;

pub(super) fn display_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items)
            if items.iter().all(|item| {
                item.as_str()
                    .is_some_and(|s| !s.contains([',', '，', '\n']) && s.trim() == s)
            }) =>
        {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        }
        other => other.to_string(),
    }
}

pub(super) fn parse_value(
    key: &str,
    raw: &str,
    old: Option<&Value>,
    field: Option<&KbFieldDef>,
) -> Result<Value, &'static str> {
    let text = raw.trim();
    if let Some(old) = old
        && raw == display_value(old)
    {
        return Ok(old.clone());
    }
    if text.is_empty() {
        return Ok(Value::Null);
    }
    let kind = field.map(|f| f.kind);
    let multiple = matches!(key, "tags" | "aliases")
        || field.is_some_and(|f| f.multiple || f.kind == KbFieldKind::MultiSelect)
        || old.is_some_and(Value::is_array);
    if multiple {
        if text.starts_with('[') {
            let list = serde_json::from_str::<Vec<Value>>(text)
                .map_err(|_| "请输入有效列表，或用逗号分隔各项")?;
            if (matches!(key, "tags" | "aliases") || kind == Some(KbFieldKind::MultiSelect))
                && list.iter().any(|v| !v.is_string())
            {
                return Err("请为列表中的每个值填写文本");
            }
            return Ok(Value::Array(list));
        }
        if old
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|v| !v.is_string()))
        {
            return Err("此字段包含非文本值，请按 JSON 数组编辑");
        }
        return Ok(Value::Array(
            text.split([',', '，'])
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(|s| Value::String(s.to_owned()))
                .collect(),
        ));
    }
    if old.is_some_and(Value::is_object) {
        return serde_json::from_str::<serde_json::Map<String, Value>>(text)
            .map(Value::Object)
            .map_err(|_| "请输入有效的 JSON 对象");
    }
    if kind == Some(KbFieldKind::Boolean) || old.is_some_and(Value::is_boolean) {
        return match text.to_ascii_lowercase().as_str() {
            "true" | "1" | "是" => Ok(Value::Bool(true)),
            "false" | "0" | "否" => Ok(Value::Bool(false)),
            _ => Err("布尔属性只能输入 true 或 false"),
        };
    }
    if kind == Some(KbFieldKind::Number) || old.is_some_and(Value::is_number) {
        return text
            .parse::<serde_json::Number>()
            .map(Value::Number)
            .map_err(|_| "请输入有效数字");
    }
    if kind.is_some() || old.is_some_and(Value::is_string) {
        return Ok(Value::String(raw.to_owned()));
    }
    // A new untyped property may be a literal. Preserve codes such as 001.
    if let Ok(value) = serde_json::from_str::<Value>(text)
        && !value.is_null()
    {
        return Ok(value);
    }
    Ok(Value::String(text.to_owned()))
}

impl super::state::KbTabState {
    pub(super) fn has_property_draft(&self) -> bool {
        let draft = &self.prop_draft;
        (draft.adding_open
            && (!draft.adding_key.text.is_empty()
                || !draft.adding_val.text.is_empty()
                || draft.adding_key.preedit().is_some()
                || draft.adding_val.preedit().is_some()))
            || draft.editing_key.as_ref().is_some_and(|key| {
                draft.editing_val.preedit().is_some()
                    || draft.editing_val.text
                        != display_value(
                            self.pending_properties
                                .get(key)
                                .or_else(|| self.properties.get(key))
                                .unwrap_or(&Value::Null),
                        )
            })
    }
}

impl DesktopState {
    /// Validate and stage without dispatching: a single host update must
    /// carry the current body and all pending property edits together.
    fn kb_stage_property(&mut self, tab_id: &str, editing: Option<&str>) -> bool {
        let Some(tab) = self.kb.tab_by_id(tab_id) else {
            return false;
        };
        let d = &tab.prop_draft;
        let (key, edit) = if let Some(key) = editing {
            if d.editing_key.as_deref() != Some(key) {
                return false;
            }
            (key, &d.editing_val)
        } else {
            if !d.adding_open || d.adding_key.preedit().is_some() {
                return false;
            }
            (d.adding_key.text.trim(), &d.adding_val)
        };
        if edit.preedit().is_some() {
            return false;
        }
        if key.is_empty()
            || key.starts_with(['-', '?', '$'])
            || key.contains([':', '#', '\n', '\r', '"', '\''])
            || key == "type"
            || is_internal_kb_property(key)
        {
            self.show_toast("请使用有效的属性名称，避开系统保留字段");
            return false;
        }
        let old = tab
            .pending_properties
            .get(key)
            .or_else(|| tab.properties.get(key));
        if editing.is_none() && old.is_some() {
            self.show_toast("已有同名属性，请点击原属性的值进行编辑");
            return false;
        }
        let schema = self
            .kb
            .caches
            .get(&tab.kb_id)
            .and_then(|cache| {
                cache
                    .note_types
                    .iter()
                    .find(|t| Some(&t.slug) == tab.note_type.as_ref())
            })
            .and_then(|nt| nt.fields.iter().find(|f| f.key == key));
        let parsed = match parse_value(key, &edit.text, old, schema) {
            Ok(value) if !value.is_null() || editing.is_some() => value,
            Ok(_) => {
                self.show_toast("请填写属性值");
                return false;
            }
            Err(msg) => {
                self.show_toast(msg);
                return false;
            }
        };
        let changed = Some(&parsed) != old;
        let key = key.to_owned();
        if let Some(tab) = self.kb.tab_by_id_mut(tab_id) {
            if editing.is_some() {
                tab.prop_draft.editing_key = None;
            } else {
                tab.prop_draft.adding_open = false;
                tab.prop_draft.adding_key = Default::default();
                tab.prop_draft.adding_val = Default::default();
            }
        }
        if changed && let Some(tab) = self.kb.tab_by_id_mut(tab_id) {
            tab.pending_properties.insert(key, parsed);
            tab.dirty = true;
            tab.close_after_ack = None;
        }
        true
    }

    pub(super) fn kb_submit_property(&mut self, tab_id: &str, editing: Option<&str>) {
        if self.kb_stage_property(tab_id, editing) {
            self.kb_save_tab_now(tab_id);
        }
    }

    pub(super) fn kb_stage_property_inputs(&mut self, id: &str) -> bool {
        let Some(tab) = self.kb.tab_by_id(id) else {
            return false;
        };
        let d = &tab.prop_draft;
        if d.editing_val.preedit().is_some()
            || d.adding_key.preedit().is_some()
            || d.adding_val.preedit().is_some()
        {
            self.show_toast("请先完成输入法选词");
            return false;
        }
        let adding =
            d.adding_open && (!d.adding_key.text.is_empty() || !d.adding_val.text.is_empty());
        let key = d.editing_key.clone();
        if let Some(key) = key
            && !self.kb_stage_property(id, Some(&key))
        {
            return false;
        }
        !adding || self.kb_stage_property(id, None)
    }

    pub(super) fn kb_finish_property_inputs(&mut self, id: &str) -> bool {
        if !self.kb_stage_property_inputs(id) {
            return false;
        }
        if self
            .kb
            .tab_by_id(id)
            .is_some_and(|t| !t.pending_properties.is_empty())
        {
            self.kb_save_tab_now(id);
        }
        true
    }
}

pub(super) fn label<'a>(key: &'a str, field: Option<&'a KbFieldDef>) -> &'a str {
    field
        .map(|f| f.label.as_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(match key {
            "tags" => "标签",
            "aliases" => "别名",
            "owner" => "负责人",
            "status" => "状态",
            "priority" => "优先级",
            _ => key,
        })
}

pub(super) fn option_label<'a>(field: &'a KbFieldDef, value: &'a Value) -> &'a str {
    let key = value.as_str().unwrap_or("");
    field
        .options
        .iter()
        .find(|o| o.value == key)
        .map_or(if key.is_empty() { "未设置" } else { key }, |o| {
            o.label.as_str()
        })
}

pub(super) fn option_picker(
    pane: usize,
    tab: &super::state::KbTabState,
    field: &KbFieldDef,
    value: &Value,
    t: &crate::ui::theme::PigcodeTheme,
    layer: &mut Vec<rune::El>,
) -> rune::El {
    use crate::ui::{icons, settings::instant_interactive};
    use rune::{Color, ScrollSpec, col, icon, row, text};
    use rune_kit::{Placement, popover, scrim};

    let trigger = format!("kb-prop-val-p{pane}-{}", field.key);
    let open = tab.prop_draft.open_choice.as_ref() == Some(&field.key);
    let current = option_label(field, value);
    let id = tab.id.clone();
    let key = field.key.clone();
    let mut button = instant_interactive(
        row()
            .key(trigger.clone())
            .role("button")
            .label(format!(
                "选择{}，当前值{current}",
                label(&field.key, Some(field))
            ))
            .cursor(t.interactive_cursor())
            .h(28.)
            .px(8.)
            .gap(6.)
            .radius(7.)
            .center_y()
            .shrink()
            .min_w(0.)
            .fill(if open { t.selected } else { t.field_bg })
            .on_press(move |s: &mut DesktopState| {
                s.kb.active_pane = pane;
                if let Some(tab) = s.kb.tab_by_id_mut(&id) {
                    tab.prop_draft.open_choice = (!open).then(|| key.clone());
                }
            })
            .child(
                text(current.to_owned())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 12.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            ),
    );
    if !open {
        button = button.hover(t.hover);
    }
    if open {
        let mut menu = col()
            .key("kb-prop-choice-menu")
            .w(220.)
            .max_h(260.)
            .padding(5.)
            .gap(2.)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        let choices = field
            .options
            .iter()
            .map(|opt| (opt.value.clone(), opt.label.clone()))
            .chain((!field.required).then(|| (String::new(), "清除属性".into())));
        for (idx, (raw, name)) in choices.enumerate() {
            let active = value.as_str().unwrap_or("") == raw;
            let id = tab.id.clone();
            let key = field.key.clone();
            let mut item = instant_interactive(
                row()
                    .key(format!("kb-prop-choice-{idx}"))
                    .role("menuitem")
                    .label(format!("设为{name}"))
                    .cursor(t.interactive_cursor())
                    .w_full()
                    .h(31.)
                    .center_y()
                    .gap(6.)
                    .px(8.)
                    .radius(6.)
                    .fill(if active {
                        t.selected
                    } else {
                        Color::TRANSPARENT
                    })
                    .on_press(move |s: &mut DesktopState| {
                        if let Some(tab) = s.kb.tab_by_id_mut(&id) {
                            tab.prop_draft.open_choice = None;
                        }
                        if !active {
                            let next = if raw.is_empty() {
                                Value::Null
                            } else {
                                Value::String(raw.clone())
                            };
                            s.kb_patch_note_property(&id, key.clone(), next);
                        }
                    })
                    .child(
                        text(name)
                            .font(t.ty_ui)
                            .color(t.text_primary)
                            .grow(1.)
                            .shrink()
                            .min_w(0.)
                            .truncate(),
                    )
                    .children(
                        active
                            .then(|| icon(&icons::CHECK, 13.).color(t.text_primary).a11y_hidden()),
                    ),
            );
            if !active {
                item = item.hover(t.hover);
            }
            menu = menu.child(item);
        }
        let id = tab.id.clone();
        layer.push(
            scrim::<DesktopState>("kb-prop-choice-scrim", move |s| {
                if let Some(tab) = s.kb.tab_by_id_mut(&id) {
                    tab.prop_draft.open_choice = None;
                }
            })
            .fill(Color::TRANSPARENT),
        );
        let pop = super::chrome::menu(menu, t);
        layer.push(popover::anchored(
            &t.kit,
            pop,
            &trigger,
            Placement::BottomStart,
            4.,
        ));
    }
    button
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserving_yaml_types_in_the_editor_and_table() {
        for value in [
            json!("001"),
            json!("true"),
            json!(["a", "b"]),
            json!(["a, b", "b"]),
            json!({"ref":7}),
            json!(true),
            json!([7, 2]),
        ] {
            assert_eq!(
                parse_value("field", &display_value(&value), Some(&value), None).unwrap(),
                value
            );
        }
        assert_eq!(
            parse_value("tags", "研发， 架构, 001", None, None).unwrap(),
            json!(["研发", "架构", "001"])
        );
        assert_eq!(
            parse_value("owner", "001", Some(&json!("user")), None).unwrap(),
            json!("001")
        );
        assert_eq!(
            parse_value("aliases", "[\"a,b\",\"c\"]", None, None).unwrap(),
            json!(["a,b", "c"])
        );
        assert!(parse_value("count", "abc", Some(&json!(2)), None).is_err());
        assert!(parse_value("status", "broken", Some(&json!({"one":true})), None).is_err());
    }
}
