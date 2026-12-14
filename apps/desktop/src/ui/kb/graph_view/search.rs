//! Keyboard and pointer paths share the same source lookup. Unresolved
//! nodes lead to a reference in an existing note, never a new blank file.
use super::{
    GraphTarget, KbGraphCanvasState, KbGraphNode, KbGraphResult, graph_kb_id, graph_state_mut,
};
use crate::{
    host_bridge::KbReveal,
    state::DesktopState,
    ui::{
        icons,
        kb::{ICON_SPLIT_H, chrome},
        theme::PigcodeTheme,
    },
};
use rune::{El, Key, KeyEvent, Tx, row, text};

impl KbGraphCanvasState {
    pub(super) fn selected_hit(&self) -> Option<usize> {
        self.matches.get(self.match_position).copied()
    }

    pub(super) fn center_hit(&mut self) {
        if let Some(i) = self.selected_hit()
            && let Some([x, y]) = self.positions.get(i)
        {
            self.zoom = self.zoom.max(0.8);
            self.pan = [-x * self.zoom, -y * self.zoom];
        }
    }

    pub(in crate::ui::kb) fn update_matches(&mut self) {
        let q = self.search_query.text.trim().to_lowercase();
        self.matches.clear();
        self.match_position = 0;
        if q.is_empty() {
            if let Some((zoom, pan)) = self.search_origin.take() {
                self.zoom = zoom;
                self.pan = pan;
            }
            return;
        }
        let Some(result) = self.result.as_ref() else {
            return;
        };
        self.search_origin.get_or_insert((self.zoom, self.pan));
        let mut ranked = Vec::new();
        for (index, node) in result.nodes.iter().enumerate() {
            let label = node.label.to_lowercase();
            let path = node.rel_path.as_deref().unwrap_or_default().to_lowercase();
            let rank = if label == q || path == q {
                0
            } else if label.starts_with(&q) {
                1
            } else if label.contains(&q) {
                2
            } else if path.contains(&q) {
                3
            } else {
                continue;
            };
            ranked.push((rank, node.is_ghost, index));
        }
        ranked.sort_unstable();
        self.matches = ranked.into_iter().map(|row| row.2).collect();
        self.center_hit();
    }

    fn advance(&mut self, previous: bool) {
        let len = self.matches.len();
        if len == 0 {
            return;
        }
        self.match_position = (self.match_position + if previous { len - 1 } else { 1 }) % len;
        self.hovered_idx = None;
        self.center_hit();
    }
}

fn destination<'a>(
    result: &'a KbGraphResult,
    node: &'a KbGraphNode,
) -> Option<(&'a str, Option<KbReveal>)> {
    if let Some(path) = node.rel_path.as_deref() {
        return Some((path, None));
    }
    if !node.is_ghost {
        return None;
    }
    let source = result
        .edges
        .iter()
        .find(|e| e.target == node.id)?
        .source
        .as_str();
    let path = result
        .nodes
        .iter()
        .find(|n| n.id == source)?
        .rel_path
        .as_deref()?;
    Some((path, Some(KbReveal::Reference(node.label.clone()))))
}

pub(super) fn open(
    s: &mut DesktopState,
    target: &GraphTarget,
    index: usize,
    beside: bool,
    tx: &mut Tx,
) {
    let Some(kb) = graph_kb_id(s, target) else {
        return;
    };
    let Some(host) = s.kb.kb_by_id(&kb).map(|k| k.host_id.clone()) else {
        return;
    };
    let pane = match target {
        GraphTarget::LocalInspector => s.kb.active_pane,
        GraphTarget::GlobalTab { pane_idx, .. } => *pane_idx,
    };
    let Some(result) = graph_state_mut(s, target).and_then(|g| g.result.as_ref()) else {
        return;
    };
    let Some(node) = result.nodes.get(index) else {
        return;
    };
    let Some((path, mark)) = destination(result, node) else {
        s.show_toast("找不到来源笔记，请刷新图谱或打开链接检查");
        return;
    };
    let path = path.to_owned();
    tx.focus("kb-workspace-root", false);
    let dest = s.kb_destination(pane, beside);
    s.kb_open_at(host, kb, path, dest, false, mark);
    tx.instant();
}

pub(super) fn input(s: &mut DesktopState, t: &GraphTarget, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(g) = graph_state_mut(s, t) else {
        return false;
    };
    if g.search_query.preedit().is_some() || g.search_query.text.is_empty() {
        return false;
    }
    match ev.key {
        Key::Escape => {
            g.search_query.replace_text("");
            g.update_matches();
        }
        Key::Up | Key::Down => g.advance(ev.key == Key::Up),
        Key::Enter => {
            if let Some(index) = g.selected_hit() {
                open(s, t, index, ev.mods.cmd || ev.mods.ctrl, tx);
            }
        }
        _ => return false,
    }
    tx.instant();
    true
}

pub(super) fn bar(
    graph: &KbGraphCanvasState,
    id: &str,
    pane: usize,
    t: &PigcodeTheme,
) -> Option<El> {
    if graph.search_query.text.trim().is_empty() {
        return None;
    }
    let target = GraphTarget::GlobalTab {
        pane_idx: pane,
        tab_id: id.to_owned(),
    };
    let mut content = row()
        .key(format!("kb-graph-search-info-p{pane}"))
        .w_full()
        .h(34.)
        .px(12.)
        .gap(5.)
        .center_y();
    if let Some(index) = graph.selected_hit()
        && let Some(res) = graph.result.as_ref()
        && let Some(node) = res.nodes.get(index)
    {
        let label = match destination(res, node) {
            Some((p, Some(_))) => format!("{} · 来源 {p}", node.label),
            Some((p, None)) => p.to_owned(),
            None => node.label.clone(),
        };
        let count = format!("{} / {}", graph.match_position + 1, graph.matches.len());
        let go = target.clone();
        content = content
            .child(text(count).font(t.ty_small).color(t.text_secondary))
            .child(chrome::control(
                row()
                    .key(format!("kb-graph-result-p{pane}"))
                    .role("button")
                    .label(format!("打开 {label}"))
                    .help(format!("{label} · 回车打开"))
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .px(6.)
                    .h(26.)
                    .center_y()
                    .child(
                        text(label)
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .min_w(0.)
                            .shrink()
                            .truncate(),
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        open(s, &go, index, tx.mods().cmd || tx.mods().ctrl, tx)
                    }),
                false,
                t,
            ));
        if graph.matches.len() > 1 {
            for (prev, key, label, icon) in [
                (true, "prev", "上一个匹配", &icons::CHEVRON_UP),
                (false, "next", "下一个匹配", &icons::CHEVRON_DOWN),
            ] {
                let find = target.clone();
                content = content.child(
                    chrome::toolbar_button(
                        format!("kb-graph-{key}-p{pane}"),
                        label,
                        icon,
                        false,
                        t,
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        if let Some(g) = graph_state_mut(s, &find) {
                            g.advance(prev);
                        }
                        tx.focus(format!("kb-graph-search-p{pane}"), false);
                        tx.instant();
                    }),
                );
            }
        }
        let go = target.clone();
        content = content.child(
            chrome::toolbar_button(
                format!("kb-graph-beside-p{pane}"),
                "在另一侧打开",
                &ICON_SPLIT_H,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| open(s, &go, index, true, tx)),
        );
    } else {
        content = content.child(
            text(if graph.loading {
                "正在读取图谱…"
            } else {
                "当前图谱没有匹配节点"
            })
            .key(format!("kb-graph-no-hit-p{pane}"))
            .font(t.ty_caption)
            .color(t.text_secondary)
            .grow(1.)
            .min_w(0.)
            .shrink()
            .truncate(),
        );
    }
    Some(
        content.child(
            chrome::toolbar_button(
                format!("kb-graph-search-clear-p{pane}"),
                "清除图谱搜索",
                &icons::CLOSE,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                if let Some(g) = graph_state_mut(s, &target) {
                    g.search_query.replace_text("");
                    g.update_matches();
                }
                tx.focus(format!("kb-graph-search-p{pane}"), false);
                tx.instant();
            }),
        ),
    )
}
