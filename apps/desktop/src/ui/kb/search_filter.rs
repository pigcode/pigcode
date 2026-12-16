//! The search box and saved searches send the same typed conditions as views.
use super::{chrome, state::KbQuickSwitcherState};
use crate::{
    state::DesktopState,
    ui::{icons, theme::PigcodeTheme},
};
use pigcode_protocol::kb::{KbFieldKind, KbFilterExpr, KbFilterOp, KbSelectOption};
use rune::{Color, El, ScrollSpec, TextEdit, col, el, icon, row, text};
use rune_kit::{Placement, TextInput, popover, scrim};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Field {
    pub key: String,
    pub label: String,
    kind: KbFieldKind,
    multiple: bool,
    options: Vec<KbSelectOption>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Filter {
    pub field: Option<Field>,
    pub value: TextEdit,
    pub menu: bool,
}

impl Filter {
    pub fn condition(&self) -> Option<KbFilterExpr> {
        let f = self.field.as_ref()?;
        let raw = self.value.text.trim();
        if raw.is_empty() {
            return None;
        }
        let value = match f.kind {
            KbFieldKind::Number => {
                serde_json::Number::from_f64(raw.parse().ok()?).map(Value::Number)?
            }
            KbFieldKind::Boolean => Value::Bool(match raw {
                "true" | "是" => true,
                "false" | "否" => false,
                _ => return None,
            }),
            _ => Value::String(
                f.options
                    .iter()
                    .find(|o| o.label == raw || o.value == raw)
                    .map_or_else(|| raw.to_owned(), |o| o.value.clone()),
            ),
        };
        Some(KbFilterExpr::Condition {
            field: f.key.clone(),
            cmp: if f.multiple || f.kind == KbFieldKind::MultiSelect {
                KbFilterOp::Contains
            } else {
                KbFilterOp::Eq
            },
            value: Some(value),
        })
    }

    pub fn snapshot(&self) -> Option<(Field, String)> {
        Some((self.field.clone()?, self.value.text.trim().to_owned()))
    }

    pub fn restore(&mut self, saved: Option<&(Field, String)>) {
        *self = Self::default();
        if let Some((field, value)) = saved {
            self.field = Some(field.clone());
            self.value.replace_text(value);
        }
    }

    pub fn prompt(&self) -> String {
        let Some(f) = &self.field else {
            return String::new();
        };
        match f.kind {
            KbFieldKind::Boolean => "输入「是」或「否」".into(),
            KbFieldKind::Number => format!("输入{}的数值", f.label),
            _ if !f.options.is_empty() => format!(
                "可选值　{}",
                f.options
                    .iter()
                    .take(5)
                    .map(|o| o.label.as_str())
                    .collect::<Vec<_>>()
                    .join("、")
            ),
            _ => format!("输入{}，精确匹配属性值", f.label),
        }
    }
}

pub(super) fn fields(s: &DesktopState) -> Vec<Field> {
    let mut by_key = std::collections::BTreeMap::new();
    for library in &s.kb.kbs {
        if !s.kb.quick_switcher.scope_all_kbs && Some(&library.id) != s.kb.active_kb_id.as_ref() {
            continue;
        }
        let Some(cache) = s.kb.caches.get(&library.id) else {
            continue;
        };
        for field in cache.note_types.iter().flat_map(|t| &t.fields) {
            by_key.entry(field.key.clone()).or_insert_with(|| Field {
                key: field.key.clone(),
                label: field.label.clone(),
                kind: field.kind,
                multiple: field.multiple,
                options: field.options.clone(),
            });
        }
    }
    // Plain Markdown can have owner metadata even before a schema is defined.
    let owner = by_key.remove("owner").unwrap_or_else(|| Field {
        key: "owner".into(),
        label: "负责人".into(),
        kind: KbFieldKind::Text,
        multiple: false,
        options: vec![],
    });
    std::iter::once(owner).chain(by_key.into_values()).collect()
}

pub(super) fn button(q: &KbQuickSwitcherState, t: &PigcodeTheme) -> El {
    chrome::control(
        row()
            .key("kb-qs-field")
            .role("button")
            .label("筛选属性")
            .checked(q.filter.field.is_some())
            .h(23.)
            .px(9.)
            .gap(5.)
            .center_y()
            .child(text("筛选属性").font(t.ty_caption).color(t.text_primary))
            .child(
                icon(&icons::CHEVRON_DOWN, 10.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .on_press(|s: &mut DesktopState| {
                let filter = &mut s.kb.quick_switcher.filter;
                if filter.value.preedit().is_none() {
                    filter.menu = !filter.menu;
                }
            }),
        q.filter.menu || q.filter.field.is_some(),
        t,
    )
}

pub(super) fn menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let q = &state.kb.quick_switcher;
    if !q.filter.menu {
        return;
    }
    let mut items = col()
        .key("kb-qs-fields")
        .w(218.)
        .max_h(240.)
        .padding(6.)
        .gap(2.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for field in fields(state) {
        let selected = q.filter.field.as_ref().is_some_and(|f| f.key == field.key);
        items = items.child(chrome::control(
            row()
                .key(format!("kb-qs-field-{}", field.key))
                .role("menuitem")
                .label(field.label.clone())
                .h(29.)
                .w_full()
                .px(9.)
                .gap(6.)
                .center_y()
                .checked(selected)
                .child(
                    text(field.label.clone())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.)
                        .shrink()
                        .min_w(0.)
                        .truncate(),
                )
                .child(
                    text(field.key.clone())
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .max_w(83.)
                        .truncate(),
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    let q = &mut s.kb.quick_switcher;
                    if q.query.preedit().is_some() || q.filter.value.preedit().is_some() {
                        return;
                    }
                    if !selected {
                        let raw = q.query.text.trim();
                        let use_name = field.key == "owner"
                            && q.filter.field.is_none()
                            && !raw.contains(['#', ' ', '?', '？', '/'])
                            && raw.chars().count() <= 6;
                        let value = if use_name {
                            raw.to_owned()
                        } else {
                            String::new()
                        };
                        if use_name {
                            q.query.replace_text("");
                        }
                        q.filter.restore(Some(&(field.clone(), value)));
                    }
                    q.filter.menu = false;
                    s.kb_trigger_quick_switcher_search();
                    tx.focus_when_shown("kb-qs-field-input", false);
                }),
            selected,
            t,
        ));
    }
    layer.push(
        scrim::<DesktopState>("kb-qs-filter-scrim", |s| {
            s.kb.quick_switcher.filter.menu = false
        })
        .fill(Color::TRANSPARENT),
    );
    layer.push(popover::anchored(
        &t.kit,
        chrome::menu(items, t),
        "kb-qs-field",
        Placement::BottomStart,
        4.,
    ));
}

pub(super) fn input(q: &KbQuickSwitcherState, t: &PigcodeTheme) -> Option<El> {
    let field = q.filter.field.as_ref()?;
    let input = TextInput::new(&q.filter.value)
        .plain()
        .label("属性值")
        .placeholder(q.filter.prompt())
        .width(None)
        .on_edit(|s: &mut DesktopState| &mut s.kb.quick_switcher.filter.value)
        .on_key(super::quick_switcher::handle_quick_switcher_key)
        .on_change(|s: &mut DesktopState, tx| {
            s.kb_record_input();
            if s.kb.quick_switcher.filter.value.preedit().is_none() {
                s.kb_schedule_search(tx);
            }
        })
        .build(&t.kit)
        .key("kb-qs-field-input");
    Some(
        row()
            .key("kb-qs-condition")
            .h(36.)
            .w_full()
            .px(15.)
            .gap(9.)
            .center_y()
            .child(
                text(field.label.clone())
                    .max_w(130.)
                    .truncate()
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
            .child(
                text(
                    if field.multiple || field.kind == KbFieldKind::MultiSelect {
                        "包含"
                    } else {
                        "等于"
                    },
                )
                .font(t.ty_small)
                .color(t.text_muted),
            )
            .child(el().min_w(0.).grow(1.).shrink().child(input))
            .child(
                chrome::toolbar_button(
                    "kb-qs-field-remove",
                    "移除属性筛选",
                    &icons::CLOSE,
                    false,
                    t,
                )
                .on_press_tx(|s: &mut DesktopState, tx| {
                    s.kb.quick_switcher.filter = Filter::default();
                    s.kb_trigger_quick_switcher_search();
                    tx.focus("kb_quick_switcher_input", false);
                }),
            ),
    )
}
