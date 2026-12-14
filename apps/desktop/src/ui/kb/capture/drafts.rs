use super::*;

pub(in crate::ui::kb) fn draft_button(state: &DesktopState, t: &PigcodeTheme) -> El {
    let count = state.kb.local.drafts().len();
    chrome::control(
        row()
            .key("kb-nav-drafts")
            .role("button")
            .label(format!("本机草稿 {count}"))
            .w_full()
            .h(31.)
            .px(9.)
            .gap(8.)
            .center_y()
            .child(
                icon(&icons::CLOCK, 14.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text("本机草稿")
                    .font(t.ty_ui)
                    .color(t.text_body)
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .child(text(count.to_string()).font(t.ty_small).color(
                if state.kb.local.error.is_some() {
                    t.danger
                } else {
                    t.text_secondary
                },
            ))
            .on_press_tx(|s: &mut DesktopState, tx| s.kb_open_drafts(tx)),
        false,
        t,
    )
}

pub(in crate::ui::kb) fn resume_button(
    state: &DesktopState,
    pane: usize,
    t: &PigcodeTheme,
) -> Option<El> {
    let draft = state.kb_active_capture_draft()?;
    let label = if state.kb.local.error.is_some() {
        "本机草稿未保存，请重试"
    } else if !state.kb.local.autosave() {
        "仅保留至本次退出"
    } else if state.kb.local.saving() {
        "正在保存本机草稿"
    } else if state.kb.local.recovered(&draft.token) {
        "已恢复本机草稿"
    } else {
        "有一份未提交的草稿"
    };
    let kind = if draft.task { "待办" } else { "笔记" };
    Some(chrome::control(
        row()
            .key(format!("kb-home-draft-{pane}"))
            .w_full()
            .h(38.)
            .px(9.)
            .center_y()
            .gap(8.)
            .role("button")
            .label(format!("{label} · {kind}，继续上次记录"))
            .child(
                icon(&icons::PENCIL, 14.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(format!("{label} · {kind}"))
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .child(
                text("继续上次记录")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            )
            .child(
                icon(&icons::CHEVRON_RIGHT, 12.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .on_press_tx(|s: &mut DesktopState, tx| s.kb_open_capture(false, tx)),
        false,
        t,
    ))
}

pub(super) fn drafts(s: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let header = row()
        .w_full()
        .center_y()
        .gap(8.)
        .child(
            text("本机草稿")
                .font(t.ty_ui_semibold)
                .color(t.text_primary)
                .grow(1.),
        )
        .child(
            toolbar_button("kb-drafts-close", "关闭", &icons::CLOSE, false, t)
                .on_press(|s: &mut DesktopState| s.kb.capture.hide()),
        );
    let mut items = col()
        .key("kb-drafts-items")
        .w_full()
        .max_h(306.)
        .gap(3.)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (index, d) in s.kb.local.drafts().iter().rev().enumerate() {
        let host = s
            .host_meta(&d.host.0)
            .map(|h| h.name.as_str())
            .unwrap_or("主机");
        let name = if d.library.is_empty() {
            "未命名知识库"
        } else {
            &d.library
        };
        let available = s.kb.kbs.iter().any(|k| k.id == d.kb && k.host_id == d.host);
        let kind = if d.task { "待办" } else { "笔记" };
        let mut info = format!("{kind} · {name} · {host}");
        if !available {
            info.push_str(" · 原库暂不可用，可更换位置");
        }
        let title = d
            .title
            .lines()
            .chain(d.body.lines())
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("未命名记录")
            .chars()
            .take(100)
            .collect::<String>();
        let target = (d.host.clone(), d.kb.clone());
        items = items.child(chrome::control(
            row()
                .w_full()
                .h(57.)
                .px(9.)
                .gap(10.)
                .center_y()
                .key(format!("kb-draft-open-{index}"))
                .role("button")
                .label(format!("{title}，{info}"))
                .child(
                    icon(&icons::FILE_TEXT, 15.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(3.)
                        .child(
                            text(title)
                                .font(t.ty_ui_medium)
                                .color(t.text_primary)
                                .truncate(),
                        )
                        .child(
                            text(info)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate(),
                        ),
                )
                .child(
                    icon(&icons::CHEVRON_RIGHT, 12.)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb_show_capture(target.clone(), false, tx)
                }),
            false,
            t,
        ));
    }
    let hint = if s.kb.local.drafts().is_empty() {
        "没有待处理的草稿"
    } else if !s.kb.local.autosave() {
        "自动保存已关闭，退出前请将草稿保存为笔记。"
    } else {
        "选择一份草稿继续编辑。提交前仅保存在本机。"
    };
    let inner = col()
        .w_full()
        .padding(16.)
        .gap(9.)
        .child(header)
        .child(
            text(hint)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap_anywhere(),
        )
        .children(
            s.kb.local
                .error
                .map(|msg| text(msg).font(t.ty_caption).color(t.danger).wrap_anywhere()),
        )
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(items);
    mount_card(s, t, layer, "kb-drafts-card", "本机草稿", inner);
}
