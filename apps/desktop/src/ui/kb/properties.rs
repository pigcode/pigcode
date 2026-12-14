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

impl DesktopState {
    pub(super) fn kb_submit_property(&mut self, tab_id: &str, editing: Option<&str>) {
        let Some(tab) = self.kb.tab_by_id(tab_id) else {
            return;
        };
        let d = &tab.prop_draft;
        let (key, edit) = if let Some(key) = editing {
            if d.editing_key.as_deref() != Some(key) {
                return;
            }
            (key, &d.editing_val)
        } else {
            if !d.adding_open || d.adding_key.preedit().is_some() {
                return;
            }
            (d.adding_key.text.trim(), &d.adding_val)
        };
        if edit.preedit().is_some() {
            return;
        }
        if key.is_empty()
            || key.starts_with(['-', '?', '$'])
            || key.contains([':', '#', '\n', '\r', '"', '\''])
            || is_internal_kb_property(key)
        {
            self.show_toast("请使用有效的属性名称，避开系统保留字段");
            return;
        }
        let old = tab
            .pending_properties
            .get(key)
            .or_else(|| tab.properties.get(key));
        if editing.is_none() && old.is_some() {
            self.show_toast("已有同名属性，请点击原属性的值进行编辑");
            return;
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
                return;
            }
            Err(msg) => {
                self.show_toast(msg);
                return;
            }
        };
        let changed = Some(&parsed) != old;
        let key = key.to_owned();
        if let Some(tab) = self.kb.tab_by_id_mut(tab_id) {
            if editing.is_some() {
                tab.prop_draft.editing_key = None;
            } else {
                tab.prop_draft.adding_open = false;
            }
        }
        if changed {
            self.kb_patch_note_property(tab_id, key, parsed);
        }
    }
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
