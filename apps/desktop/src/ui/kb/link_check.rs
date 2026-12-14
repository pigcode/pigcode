//! A read-only, paged list from the unfiltered knowledge graph. Unlike the
//! visual graph, this view needs every note and never runs a force layout.
use super::{
    ICON_SPLIT_H,
    chrome::{control, toolbar_button},
    state::{KbTabState, filename_stem_from_rel_path},
};
use crate::{
    host_bridge::KbReveal,
    state::DesktopState,
    ui::{icons, theme::PigcodeTheme},
};
use pigcode_protocol::kb::{KbGraphGlobalParams, KbGraphResult, KbId};
use rune::{El, ScrollSpec, TextStyle, Tx, col, el, hairline, icon, row, text};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

const PAGE_SIZE: usize = 40;

#[derive(Default)]
pub(super) struct LinkCheck {
    report: Option<Report>,
    active: Category,
    page: usize,
    loading: bool,
    refresh_after: Option<Instant>,
    error: Option<String>,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum Category {
    #[default]
    Missing,
    Unlinked,
    Names,
}
impl Category {
    fn meta(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Missing => (
                "missing",
                "未解析",
                "点击查看引用原文。检查链接时不会自动创建笔记。",
                "没有未解析的库内链接",
            ),
            Self::Unlinked => (
                "unlinked",
                "未关联",
                "这些笔记与库内其他已有笔记之间没有链接。",
                "每篇笔记都已关联其他笔记",
            ),
            Self::Names => (
                "names",
                "同名",
                "不同目录下有同名笔记。在双链里写入目录路径可以明确指向。",
                "没有同名笔记",
            ),
        }
    }
}

#[derive(Clone)]
struct Item {
    path: String,
    label: String,
    references: u64,
}

#[derive(Default)]
struct Report {
    notes: usize,
    missing: Vec<Item>,
    unlinked: Vec<Item>,
    names: Vec<Item>,
    truncated: bool,
}

impl Report {
    fn items(&self, category: Category) -> &[Item] {
        match category {
            Category::Missing => &self.missing,
            Category::Unlinked => &self.unlinked,
            Category::Names => &self.names,
        }
    }

    fn analyze(graph: &KbGraphResult) -> Self {
        let mut report = Self {
            truncated: graph.truncated,
            ..Default::default()
        };
        let mut existing = HashMap::new();
        let mut unknown = HashMap::new();
        let mut names = HashMap::new();
        for node in &graph.nodes {
            if node.is_ghost {
                unknown.insert(&node.id, &node.label);
            } else if let Some(path) = &node.rel_path {
                existing.insert(&node.id, path);
                let name = filename_stem_from_rel_path(path).to_lowercase();
                *names.entry(name).or_insert(0_usize) += 1;
            }
        }
        report.notes = existing.len();
        let mut linked = HashSet::new();
        let mut unresolved = BTreeMap::new();
        for edge in &graph.edges {
            let Some(&path) = existing.get(&edge.source) else {
                continue;
            };
            if let Some(&label) = unknown.get(&edge.target) {
                *unresolved.entry((label, path)).or_insert(0_u64) += u64::from(edge.weight.max(1));
            } else if edge.source != edge.target && existing.contains_key(&edge.target) {
                linked.insert(&edge.source);
                linked.insert(&edge.target);
            }
        }
        report.missing = unresolved
            .into_iter()
            .map(|((label, path), references)| Item {
                path: path.clone(),
                label: label.clone(),
                references,
            })
            .collect();
        for (id, path) in existing {
            let label = filename_stem_from_rel_path(path);
            let duplicate = names[&label.to_lowercase()] > 1;
            let row = Item {
                label,
                path: path.clone(),
                references: 0,
            };
            if !graph.truncated && !linked.contains(id) {
                report.unlinked.push(row.clone());
            }
            if duplicate {
                report.names.push(row);
            }
        }
        report.unlinked.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        report
            .names
            .sort_by_cached_key(|entry| (entry.label.to_lowercase(), entry.path.clone()));
        report
    }
}

impl DesktopState {
    /// Only a visible graph or report re-reads its data. Coalesce file watcher
    /// bursts, including the writes generated while editing the other pane.
    pub(super) fn kb_poll_graph_views(&mut self, tx: &mut Tx) {
        if !self.live_mode
            || self.nav != crate::state::PrimaryNav::KnowledgeBase
            || self.kb.settings_open
        {
            return;
        }
        for pane in 0..=1 {
            if self.kb.split.zoomed && pane != self.kb.active_pane {
                continue;
            }
            let Some(tab) = self.kb.pane_active_tab(pane) else {
                continue;
            };
            let deadline = if let Some(check) = &tab.link_check {
                (!check.loading).then_some(check.refresh_after).flatten()
            } else if let Some(graph) = &tab.graph {
                (!graph.loading && graph.dragged_idx.is_none() && graph.pan_anchor.is_none())
                    .then_some(graph.refresh_after)
                    .flatten()
            } else {
                None
            };
            let Some(deadline) = deadline else {
                continue;
            };
            let delay = deadline.saturating_duration_since(Instant::now());
            if delay.is_zero() {
                let id = tab.id.clone();
                self.kb_reload_global_graph(&id);
            } else {
                tx.wake_after(delay);
            }
        }
    }
}

impl LinkCheck {
    pub(super) fn invalidate(&mut self) {
        self.refresh_after = Some(Instant::now() + Duration::from_millis(400));
    }

    pub(super) fn begin(&mut self, kb_id: KbId, live: bool) -> Option<KbGraphGlobalParams> {
        if self.loading {
            return None;
        }
        self.error = None;
        self.refresh_after = None;
        self.loading = live;
        Some(KbGraphGlobalParams {
            kb_id,
            include_ghosts: Some(true),
            note_types: Vec::new(),
            tags: Vec::new(),
            folder_prefix: None,
            max_nodes: None,
        })
    }
    pub(super) fn finish(&mut self, id: &KbId, result: Result<Box<KbGraphResult>, String>) {
        self.loading = false;
        let report = match result {
            Ok(graph) if &graph.kb_id == id => Report::analyze(&graph),
            Err(error) => {
                self.error = Some(format!("检查失败 · {error}"));
                return;
            }
            _ => {
                self.error = Some("知识库已切换，请重新检查".into());
                return;
            }
        };
        self.page = self
            .page
            .min(report.items(self.active).len().saturating_sub(1) / PAGE_SIZE);
        self.report = Some(report);
    }
}

fn change_page(
    s: &mut DesktopState,
    id: &str,
    pane: usize,
    active: Category,
    page: usize,
    tx: &mut Tx,
) {
    if let Some(check) = s.kb.tab_by_id_mut(id).and_then(|t| t.link_check.as_mut()) {
        check.active = active;
        check.page = page;
        tx.scroll_to_instant(format!("kb-check-scroll-p{pane}"), 0., 0.);
        tx.instant();
    }
}

pub(super) fn build(tab: &KbTabState, pane: usize, width: f32, t: &PigcodeTheme) -> El {
    let Some(check) = tab.link_check.as_deref() else {
        return el();
    };
    let compact = width < 500.;
    let tid = tab.id.clone();
    let retry = toolbar_button(
        format!("kb-check-refresh-p{pane}"),
        "重新检查",
        &icons::REFRESH,
        false,
        t,
    )
    .on_press_tx(move |s: &mut DesktopState, tx| {
        s.kb_focus_pane(pane);
        s.kb_reload_global_graph(&tid);
        tx.instant();
    });
    let summary = if check.loading {
        "正在检查笔记间的链接…".into()
    } else if check.error.is_some() {
        "暂时无法完成检查".into()
    } else if let Some(report) = &check.report {
        if report.truncated {
            "结果不完整，暂不判断未关联笔记".into()
        } else {
            format!("已检查 {} 篇笔记", report.notes)
        }
    } else {
        "等待检查".into()
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(10.)
        .child(
            text("链接检查")
                .font(TextStyle::new(if compact { 20. } else { 24. }, 650.))
                .color(t.text_primary),
        )
        .child(
            text(summary)
                .key(format!("kb-check-summary-p{pane}"))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .truncate(),
        )
        .child(retry);
    let mut body = col()
        .key(format!("kb-check-body-p{pane}"))
        .w_full()
        .max_w(784.)
        .px(if compact { 16. } else { 36. })
        .pt(if compact { 20. } else { 32. })
        .pb(40.)
        .gap(16.)
        .child(header);
    if let Some(error) = &check.error {
        body = body.child(
            text(error.clone())
                .font(t.ty_caption)
                .color(t.danger)
                .wrap_anywhere(),
        );
    } else if let Some(report) = &check.report {
        let mut tabs = row()
            .w_full()
            .center_y()
            .gap(4.)
            .flex_wrap()
            .role("tablist")
            .label("链接检查分类");
        for category in [Category::Missing, Category::Unlinked, Category::Names] {
            let (key, name, ..) = category.meta();
            let count = report.items(category).len();
            let active = check.active == category;
            let id = tab.id.clone();
            tabs = tabs.child(control(
                row()
                    .key(format!("kb-check-{key}-p{pane}"))
                    .role("tab")
                    .label(format!("{name} {count}"))
                    .checked(active)
                    .px(if compact { 7. } else { 10. })
                    .h(29.)
                    .gap(6.)
                    .center_y()
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        change_page(s, &id, pane, category, 0, tx)
                    })
                    .child(text(name).font(t.ty_ui_medium).color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }))
                    .child(
                        text(count.to_string())
                            .font(t.ty_caption)
                            .color(t.text_secondary),
                    ),
                active,
                t,
            ));
        }
        let category = check.active;
        let (_, _, hint, empty) = category.meta();
        let items = report.items(category);
        body = body.child(tabs);
        if items.is_empty() {
            let empty = if report.truncated {
                "仅取得部分结果，请重新检查"
            } else if report.notes == 0 {
                "知识库中还没有笔记"
            } else {
                empty
            };
            body = body.child(
                col()
                    .w_full()
                    .py(35.)
                    .gap(10.)
                    .items_center()
                    .child(
                        icon(
                            if report.truncated || report.notes == 0 {
                                &icons::INFO_CIRCLE
                            } else {
                                &icons::CHECK
                            },
                            19.,
                        )
                        .color(t.text_secondary)
                        .a11y_hidden(),
                    )
                    .child(
                        text(empty)
                            .font(t.ty_ui)
                            .color(t.text_secondary)
                            .wrap_anywhere(),
                    ),
            );
        } else {
            let mut list = col().w_full().key(format!("kb-check-list-p{pane}"));
            let begin = (check.page * PAGE_SIZE).min(items.len());
            let end = items.len().min(begin + PAGE_SIZE);
            for (idx, entry) in items[begin..end].iter().enumerate() {
                if idx > 0 {
                    list = list.child(hairline(t.hairline).w_full().a11y_hidden());
                }
                list = list.child(item(tab, pane, idx + begin, entry, t));
            }
            body = body
                .child(
                    text(hint)
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap_anywhere(),
                )
                .child(list);
            if items.len() > PAGE_SIZE {
                let page = check.page;
                let button = |next: bool| {
                    let id = tab.id.clone();
                    let (key, label, glyph, to) = if next {
                        ("next", "下一页", &icons::CHEVRON_RIGHT, page + 1)
                    } else {
                        (
                            "prev",
                            "上一页",
                            &icons::CHEVRON_LEFT,
                            page.saturating_sub(1),
                        )
                    };
                    toolbar_button(format!("kb-check-{key}-p{pane}"), label, glyph, false, t)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            change_page(s, &id, pane, category, to, tx)
                        })
                };
                body = body.child(
                    row()
                        .w_full()
                        .center()
                        .gap(6.)
                        .children((page > 0).then(|| button(false)))
                        .child(
                            text(format!("{}–{end} / {}", begin + 1, items.len()))
                                .font(t.ty_caption)
                                .color(t.text_secondary),
                        )
                        .children((end < items.len()).then(|| button(true))),
                );
            }
        }
    }
    col()
        .key(format!("kb-check-scroll-p{pane}"))
        .grow(1.)
        .shrink()
        .min_h(0.)
        .w_full()
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(body)
}

fn item(tab: &KbTabState, pane: usize, idx: usize, entry: &Item, t: &PigcodeTheme) -> El {
    let target = entry.references > 0;
    let open = |beside: bool| {
        let host = tab.host_id.clone();
        let library = tab.kb_id.clone();
        let entry = entry.clone();
        move |s: &mut DesktopState, tx: &mut Tx| {
            let dest = s.kb_destination(pane, beside || tx.mods().cmd || tx.mods().ctrl);
            s.kb_open_at(
                host.clone(),
                library.clone(),
                entry.path.clone(),
                dest,
                false,
                target.then(|| KbReveal::Reference(entry.label.clone())),
            );
            tx.instant();
        }
    };
    let label = if target {
        format!("在 {} 中查看对 {} 的引用", entry.path, entry.label)
    } else {
        format!("打开 {}", entry.path)
    };
    let subtitle = if target {
        format!("来源 · {}", entry.path)
    } else {
        entry.path.clone()
    };
    let details = col()
        .grow(1.)
        .shrink()
        .min_w(0.)
        .gap(2.)
        .child(
            text(entry.label.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .truncate()
                .help_when_truncated(entry.label.clone()),
        )
        .child(
            text(subtitle.clone())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .help_when_truncated(subtitle),
        );
    let main = control(
        row()
            .key(format!("kb-check-item-p{pane}-{idx}"))
            .role("button")
            .label(label.clone())
            .help(label)
            .grow(1.)
            .shrink()
            .min_w(0.)
            .px(7.)
            .py(9.)
            .gap(10.)
            .center_y()
            .on_press_tx(open(false))
            .child(
                icon(
                    if target {
                        &icons::LINK
                    } else {
                        &icons::FILE_TEXT
                    },
                    14.,
                )
                .color(t.text_secondary)
                .a11y_hidden(),
            )
            .child(details)
            .children((entry.references > 1).then(|| {
                text(format!("{} 处", entry.references))
                    .font(t.ty_small)
                    .color(t.text_secondary)
            })),
        false,
        t,
    );
    row().w_full().center_y().gap(4.).py(3.).child(main).child(
        toolbar_button(
            format!("kb-check-beside-p{pane}-{idx}"),
            "在另一侧打开",
            &ICON_SPLIT_H,
            false,
            t,
        )
        .label(format!("在另一侧打开 {}", entry.path))
        .on_press_tx(open(true)),
    )
}
