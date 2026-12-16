//! Fixed examples for the native --scene visual checks. Production state
//! is populated exclusively by the issuing host.
use super::*;
use crate::ui::theme::ThemeMode;

fn sample(s: &mut DesktopState, step: Step, dark: bool) {
    crate::scene_kb_distill(s);
    s.theme_mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    let d = &mut s.kb.distill;
    let kb = d.kb_id.clone().unwrap();
    let host = d.host_id.clone().unwrap();
    let thread = d.thread_id.clone().unwrap();
    let library = s.kb.kbs.iter_mut().find(|k| k.id == kb).unwrap();
    library.global_enabled = true;
    let source = &mut d.draft.as_mut().unwrap().source;
    source.partial = Some(false);
    let body = "两台设备都修改过同一条便签时，重连后必须能找回两个版本。";
    let before = "# 发布检查清单\n\n## 服务端\n\n### 离线编辑\n\n重连后先检查同步队列，保留失败原因。\n\n## 客户端\n\n### 离线编辑\n\n断网时可以继续记录，联网后检查保存状态。\n\n### 深色模式\n\n确认正文与背景有足够的对比度。\n";
    let version = "v2.4 · iOS 和 Android";
    let evidence = "离线恢复复盘，复测日志 #27";
    let steps = "两端离线编辑同一条便签，依次重连，再从原目录核对冲突副本。";
    let after=before.replace("### 深色模式",&format!("{body}\n\n- 适用版本　{version}\n- 依据　{evidence}\n- 复测步骤　{steps}\n\n### 深色模式"));
    let target = KbManualTarget {
        kb_id: kb.clone(),
        note_key: "path:手册/发布检查清单.md".into(),
        rel_path: "手册/发布检查清单.md".into(),
        content_sha256: String::new(),
        revision: 7,
    };
    let sections = [
        (
            "服务端",
            "离线编辑",
            5,
            "重连后先检查同步队列，保留失败原因。",
        ),
        (
            "客户端",
            "离线编辑",
            11,
            "断网时可以继续记录，联网后检查保存状态。",
        ),
        ("客户端", "深色模式", 15, "确认正文与背景有足够的对比度。"),
    ]
    .into_iter()
    .map(|(parent, name, line, description)| KbManualSection {
        id: format!("s-{line}"),
        headings: vec!["发布检查清单".into(), parent.into(), name.into()],
        line,
        context: description.into(),
    })
    .collect::<Vec<_>>();
    let section = sections[1].clone();
    let (diff, added, removed) = pigcode_kb::unified_diff("原手册", before, "更新后", &after, 3);
    let mut m = Panel {
        open: true,
        step,
        initial: Some(body.into()),
        section: Some(section.clone()),
        outline: Some(KbManualOutline {
            target: target.clone(),
            sections,
        }),
        page: Some(KbManualTargetsResult {
            kb_id: kb.clone(),
            page: KbSearchResult {
                hits: vec![],
                next_cursor: None,
                total_count: 0,
            },
            recent: vec![],
            excerpts: vec![KbManualExcerpt {
                seq: 33,
                text: body.into(),
                truncated: false,
            }],
            model: KbAskModel {
                name: "Qwen3 4B".into(),
                state: KbAskModelState::Ready,
                message: String::new(),
                total_bytes: 0,
                downloaded_bytes: 0,
            },
        }),
        ..Default::default()
    };
    m.body.replace_text(body);
    m.version.replace_text(version);
    m.evidence.replace_text(evidence);
    m.steps.replace_text(steps);
    if step == Step::Diff {
        m.review = Some(KbManualReview {
            key: KbManualKey {
                host_id: host,
                thread_id: thread,
                kb_id: kb,
                review_id: "example".into(),
            },
            target,
            action: KbManualAction::Append,
            headings: section.headings,
            line: section.line,
            unified_diff: diff,
            added_lines: added as u32,
            removed_lines: removed as u32,
        });
    }
    *d.manual = m;
}
pub(crate) fn sections(s: &mut DesktopState) {
    sample(s, Step::Sections, false)
}
pub(crate) fn edit(s: &mut DesktopState) {
    sample(s, Step::Edit, false)
}
pub(crate) fn light(s: &mut DesktopState) {
    sample(s, Step::Diff, false)
}
pub(crate) fn dark(s: &mut DesktopState) {
    sample(s, Step::Diff, true)
}
