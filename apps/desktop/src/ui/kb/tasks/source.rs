use super::TaskList;
use crate::{
    state::DesktopState,
    ui::{
        icons,
        kb::{
            chrome::{control, toolbar_button},
            state::KbTabState,
        },
        theme::PigcodeTheme,
    },
};
use pigcode_protocol::kb::{KbTreeNode, KbTreeNodeKind};
use rune::{El, ScrollSpec, col, icon, row, text};

pub(in crate::ui::kb) fn parts(query: &str) -> (Option<&str>, &str) {
    let Some(path) = query.strip_prefix("path:") else {
        return (None, query);
    };
    let (folder, words) = if let Some(quoted) = path.strip_prefix('"') {
        let Some(pair) = quoted.split_once('"') else {
            return (None, query);
        };
        pair
    } else {
        path.split_once(char::is_whitespace).unwrap_or((path, ""))
    };
    if !folder.ends_with('/') || folder.len() == 1 {
        return (None, query);
    }
    (Some(folder.trim_end_matches('/')), words.trim())
}
impl TaskList {
    pub(super) fn joined_query(&self) -> String {
        let words = self.query.text.trim();
        self.folder.as_ref().map_or_else(
            || words.to_owned(),
            |folder| format!("path:\"{folder}/\" {words}").trim_end().to_owned(),
        )
    }
}

pub(super) fn button(tab: &KbTabState, list: &TaskList, pane: usize, t: &PigcodeTheme) -> El {
    let id = tab.id.clone();
    let hint = list.folder.as_ref().map_or_else(
        || "筛选来源目录".to_owned(),
        |name| format!("来源目录 · {name}"),
    );
    toolbar_button(
        format!("kb-task-folder-p{pane}"),
        &hint,
        &icons::FOLDER,
        list.picking || list.folder.is_some(),
        t,
    )
    .size(24., 24.)
    .on_press_tx(move |s: &mut DesktopState, tx| {
        s.kb_focus_pane(pane);
        if let Some(list) = s.tasks_mut(&id) {
            list.picking = !list.picking;
        }
        tx.instant();
    })
}

fn option(
    tab: &KbTabState,
    list: &TaskList,
    pane: usize,
    folder: Option<&str>,
    t: &PigcodeTheme,
) -> El {
    let title = folder.unwrap_or("全部目录").to_owned();
    let key = if let Some(name) = folder {
        format!("kb-task-from-p{pane}-{name}")
    } else {
        format!("kb-task-from-all-p{pane}")
    };
    let selected = list.folder.as_deref() == folder;
    let id = tab.id.clone();
    let path = folder.map(str::to_owned);
    control(
        row()
            .key(key)
            .role("button")
            .label(title.clone())
            .checked(selected)
            .w_full()
            .h(30.)
            .center_y()
            .px(9.)
            .gap(8.)
            .child(
                icon(&icons::FOLDER, 13.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(title)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .children(selected.then(|| {
                icon(&icons::CHECK, 12.)
                    .color(t.text_secondary)
                    .a11y_hidden()
            }))
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                if let Some(list) = s.tasks_mut(&id) {
                    list.folder = path.clone();
                    list.picking = false;
                    list.page = None;
                    list.offsets.clear();
                    list.error = None;
                    s.kb_load_tasks(&id);
                    tx.scroll_to_instant(super::view::scroll_key(pane, &id), 0., 0.);
                }
                tx.instant();
            }),
        selected,
        t,
    )
}
pub(super) fn chooser(
    s: &DesktopState,
    tab: &KbTabState,
    list: &TaskList,
    pane: usize,
    t: &PigcodeTheme,
) -> Option<El> {
    if !list.picking {
        let folder = list.folder.as_ref()?;
        let id = tab.id.clone();
        return Some(
            row()
                .w_full()
                .gap(7.)
                .center_y()
                .child(
                    icon(&icons::FOLDER, 13.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(format!("来源 · {folder}"))
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .shrink()
                        .min_w(0.),
                )
                .child(
                    toolbar_button(
                        format!("kb-task-folder-clear-p{pane}"),
                        "清除来源目录",
                        &icons::CLOSE,
                        false,
                        t,
                    )
                    .size(21., 21.)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        if let Some(list) = s.tasks_mut(&id) {
                            list.folder = None;
                            list.page = None;
                            list.offsets.clear();
                            s.kb_load_tasks(&id);
                        }
                        tx.instant();
                    }),
                ),
        );
    }
    fn collect<'a>(items: &'a [KbTreeNode], paths: &mut Vec<&'a str>) {
        for node in items {
            if node.kind == KbTreeNodeKind::Folder {
                if !node.rel_path.contains('"') {
                    paths.push(&node.rel_path);
                }
                collect(&node.children, paths);
            }
        }
    }
    let mut paths = Vec::new();
    if let Some(cache) = s.kb.caches.get(&tab.kb_id) {
        collect(&cache.tree, &mut paths);
    }
    let mut rows = col()
        .key(format!("kb-task-folders-p{pane}"))
        .w_full()
        .gap(2.)
        .max_h(162.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(option(tab, list, pane, None, t));
    for path in paths {
        rows = rows.child(option(tab, list, pane, Some(path), t));
    }
    Some(rows)
}
