//! Only an explicit pin stores a query. Opening a pin re-runs the query
//! against the selected library instead of replaying outdated result IDs.
use super::{
    chrome::{control, toolbar_button},
    tasks::Filter,
};
use crate::{
    state::DesktopState,
    ui::{icons, theme::PigcodeTheme},
};
use pigcode_protocol::{HostId, kb::KbId};
use rune::{El, Tx, col, icon, row, text};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum View {
    Notes { related: bool, all: bool },
    Tasks(Filter),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SavedSearch {
    pub(super) host: HostId,
    pub(super) kb: KbId,
    pub(super) view: View,
    pub(super) query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) property: Option<(super::search_filter::Field, String)>,
}
impl SavedSearch {
    fn title(&self) -> String {
        let query = self.property.as_ref().map_or_else(
            || self.query.clone(),
            |(field, value)| {
                let mut caption = format!("{} · {value}", field.label);
                if !self.query.is_empty() {
                    caption.push_str(&format!(" · {}", self.query));
                }
                caption
            },
        );
        let scope = match self.view {
            View::Tasks(filter) => return filter.caption(&self.query),
            View::Notes {
                all: true,
                related: false,
            } => "全部主机",
            View::Notes {
                all: true,
                related: true,
            } => "全部主机及相关",
            View::Notes {
                all: false,
                related: true,
            } => "相关",
            View::Notes {
                all: false,
                related: false,
            } => return query,
        };
        if query.is_empty() {
            scope.to_owned()
        } else {
            format!("{scope} · {query}")
        }
    }
}

impl DesktopState {
    fn kb_pin_search(&mut self, entry: SavedSearch, tx: &mut Tx) {
        if !self.kb.local.can_write() {
            self.show_toast("本机存储暂不可用，请检查本机密钥或目录权限。");
            return;
        }
        let adding = self.kb.local.toggle_search(entry);
        if adding {
            self.kb.local.searches_collapsed = false;
            tx.scroll_to_instant("kb-sections-scroll", 0., 0.);
        }
        if self.kb.quick_switcher.open {
            tx.focus("kb_quick_switcher_input", false);
        }
        tx.instant();
    }
    fn kb_replay_search(&mut self, entry: &SavedSearch, tx: &mut Tx) {
        if self
            .kb
            .active_kb()
            .is_none_or(|k| entry.host != k.host_id || entry.kb != k.id)
        {
            return;
        }
        self.kb.settings_open = false;
        match entry.view {
            View::Notes { related, all } => {
                let qs = &mut self.kb.quick_switcher;
                qs.open = true;
                qs.trigger = tx.focused().map(str::to_owned);
                qs.query.replace_text(&entry.query);
                qs.filter.restore(entry.property.as_ref());
                qs.query.focused = true;
                qs.related = related;
                qs.selected_idx = 0;
                tx.focus_when_shown("kb_quick_switcher_input", false);
                self.kb_choose_search_scope(all);
            }
            View::Tasks(filter) => self.kb_apply_task_filter(filter, &entry.query, tx),
        }
        tx.instant();
    }
}

pub(super) fn pin(
    s: &DesktopState,
    key: impl Into<String>,
    entry: SavedSearch,
    t: &PigcodeTheme,
) -> El {
    let selected = s.kb.local.searches().contains(&entry);
    let label = if selected {
        "取消固定此搜索"
    } else {
        "固定此搜索到侧栏"
    };
    toolbar_button(key, label, &icons::PIN, selected, t)
        .checked(selected)
        .on_press_tx(move |s: &mut DesktopState, tx| s.kb_pin_search(entry.clone(), tx))
}

pub(super) fn note_pin(s: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let lib = s.kb.active_kb()?;
    let qs = &s.kb.quick_switcher;
    let query = qs.query.text.trim();
    if (query.is_empty() && qs.filter.field.is_none())
        || qs.query.preedit().is_some()
        || qs.filter.value.preedit().is_some()
        || (qs.filter.field.is_some() && qs.filter.condition().is_none())
    {
        return None;
    }
    Some(pin(
        s,
        "kb-qs-pin",
        SavedSearch {
            host: lib.host_id.clone(),
            kb: lib.id.clone(),
            query: query.to_owned(),
            property: qs.filter.snapshot(),
            view: View::Notes {
                related: qs.related,
                all: qs.scope_all_kbs,
            },
        },
        t,
    ))
}

pub(super) fn sidebar(s: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let kb = s.kb.active_kb()?;
    let items =
        s.kb.local
            .searches()
            .iter()
            .rev()
            .filter(|e| e.host == kb.host_id && e.kb == kb.id);
    let count = items.clone().count();
    if count == 0 {
        return None;
    }
    let open = !s.kb.local.searches_collapsed;
    let mut section = col().key("kb-saved-searches").w_full().gap(1.).child(
        super::left_pane::build_collapsible_section_header(
            "kb-section-searches",
            "已保存的搜索",
            count,
            open,
            t,
            |s| s.kb.local.searches_collapsed = !s.kb.local.searches_collapsed,
        ),
    );
    if open {
        for (i, entry) in items.enumerate() {
            let search = entry.clone();
            let remove = entry.clone();
            let title = entry.title();
            let glyph = match entry.view {
                View::Notes { .. } => &icons::SEARCH,
                View::Tasks(_) => &super::tasks::ICON_TASK,
            };
            let button = control(
                row()
                    .key(format!("kb-search-open-{i}"))
                    .role("button")
                    .label(format!("打开搜索 {title}"))
                    .help(title.clone())
                    .h(29.)
                    .gap(7.)
                    .px(7.)
                    .center_y()
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .child(icon(glyph, 13.).color(t.text_secondary).a11y_hidden())
                    .child(
                        text(title.clone())
                            .font(t.ty_ui)
                            .color(t.text_body)
                            .min_w(0.)
                            .grow(1.)
                            .truncate(),
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| s.kb_replay_search(&search, tx)),
                false,
                t,
            );
            section = section.child(
                row()
                    .key(format!("kb-search-row-{i}"))
                    .w_full()
                    .pl(17.)
                    .center_y()
                    .child(button)
                    .child(
                        toolbar_button(
                            format!("kb-search-remove-{i}"),
                            &format!("取消固定 {title}"),
                            &icons::CLOSE,
                            false,
                            t,
                        )
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            s.kb_pin_search(remove.clone(), tx)
                        }),
                    ),
            );
        }
    }
    Some(section)
}
