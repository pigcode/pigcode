//! Fixed examples for native --scene checks only.
use super::*;

fn show(s: &mut DesktopState, mode: Mode, dark: bool) {
    if dark {
        crate::scene_kb_workspace_dark(s)
    } else {
        crate::scene_kb_workspace_light(s)
    }
    let Some(kb) = s.kb.active_kb().cloned() else {
        return;
    };
    let pid = ProjectId("proj_pigcode".into());
    let scope = KbReviewScope {
        host_id: kb.host_id,
        kb_id: kb.id.clone(),
        project_id: Some(pid.clone()),
    };
    if let Some(k) = s.kb.kbs.iter_mut().find(|k| k.id == kb.id) {
        k.review_counts = vec![KbReviewCount {
            project_id: Some(pid),
            pending: 2,
            open_cases: 2,
        }];
    }
    let mut links = Vec::new();
    for (i, (name, file, version)) in [
        (
            "发布/离线同步手册.md",
            "crates/sync/src/reconnect.rs",
            "v2.4",
        ),
        (
            "客户端/草稿保存与恢复.md",
            "apps/mobile/lib/drafts.dart",
            "v2.3.1",
        ),
        ("排障/会话历史分页.md", "crates/host/src/history.rs", "v2.5"),
    ]
    .iter()
    .enumerate()
    {
        let note_key = format!("demo-{i}");
        let target = KbManualTarget {
            kb_id: kb.id.clone(),
            note_key: note_key.clone(),
            rel_path: (*name).into(),
            revision: 7,
            content_sha256: "example".into(),
        };
        let mut paths = vec![(*file).to_owned()];
        if i == 0 {
            paths.push("apps/mobile/lib/sync_queue.dart".into())
        }
        links.push(KbReviewLink {
            note_key,
            rel_path: (*name).into(),
            target: Some(target),
            token: format!("change-{i}"),
            version: (*version).into(),
            verified_at: "2026-12-12T09:28:00+08:00".into(),
            evidence: "两端断网各写一条，重连后保留两个版本。".into(),
            changed_paths: if i < 2 { paths.clone() } else { vec![] },
            paths,
            change_count: 2 - i as u64,
            changed_at: (i < 2).then(|| "2026-12-17T11:39:22+08:00".into()),
            source_changed: false,
        });
    }
    let mut p = Panel {
        open: true,
        scope: Some(scope.clone()),
        mode,
        ..Default::default()
    };
    if mode == Mode::Detail {
        let l = &links[0];
        p.focus = Some(l.note_key.clone());
        p.prefill(&l.version, &l.evidence);
        p.paths.replace_text(l.paths.join("\n"));
    }
    let cases = [
        (KbReviewCategory::NoResult, "查不到断网重连后的冲突处理步骤"),
        (KbReviewCategory::Outdated, "核对新版客户端的离线时限"),
        (
            KbReviewCategory::WrongCitation,
            "已调整手册标题，重新验证引用",
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (kind, label))| KbReviewCase {
        id: i.to_string(),
        kind,
        label: label.into(),
        note_key: (i == 1).then(|| links[0].note_key.clone()),
        rel_path: (i == 1).then(|| links[0].rel_path.clone()),
        created_at: "2026-12-15T13:15:00+08:00".into(),
        resolved_at: (i == 2).then(|| "2026-12-17T09:05:00+08:00".into()),
        token: "example".into(),
    })
    .collect();
    let target = (mode == Mode::Detail)
        .then(|| links[0].target.clone())
        .flatten();
    p.page = Some(KbReviewResult {
        scope,
        links,
        total_links: 3,
        pending: 2,
        next_offset: None,
        target,
        cases,
        total_cases: 3,
        open_cases: 2,
        next_case_offset: None,
        case_token: "example".into(),
    });
    *s.kb.review = p;
}
pub(crate) fn queue(s: &mut DesktopState) {
    show(s, Mode::Queue, false)
}
pub(crate) fn detail(s: &mut DesktopState) {
    show(s, Mode::Detail, false)
}
pub(crate) fn dark(s: &mut DesktopState) {
    show(s, Mode::Detail, true)
}
pub(crate) fn cases(s: &mut DesktopState) {
    show(s, Mode::Cases, true)
}

pub(crate) fn sidebar(s: &mut DesktopState) {
    show(s, Mode::Queue, false);
    *s.kb.review = Default::default();
    s.kb.sidebar_tags_open = true;
}

pub(crate) fn menu(s: &mut DesktopState) {
    s.load_kb_dataview_scene_fixture(KbViewLayout::Table);
    s.kb_set_split_mode(crate::ui::kb::state::KbSplitMode::Vertical);
    s.kb.pane_more_menu_open = Some(1);
}
