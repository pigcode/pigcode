//! Board queries use the normal saved-view evaluator, returning each
//! materialized row only once. This matters for slower paired connections.
use super::{KbManagerError as Error, KnowledgeBaseManager, map_engine_error};
use crate::kb::convert::{data_view_from_wire, view_query_result_to_wire};
use pigcode_protocol::kb::*;

impl KnowledgeBaseManager {
    pub(crate) async fn board_page(&self, p: KbBoardPageParams) -> Result<KbBoardPage, Error> {
        let id = p.kb_id.clone();
        if p.view.layout != KbViewLayout::Board || p.text.chars().count() > 256 {
            return Err(Error::InvalidParams(
                "请选择看板，临时关键词限 256 字。".into(),
            ));
        }
        self.with_book(&id, move |e| {
            let mut view = data_view_from_wire(&p.view);
            if view.group_by.as_ref().is_none_or(|v| v.trim().is_empty()) {
                view.group_by = Some("$folder".into());
            }
            let page = e
                .board_page(
                    &view,
                    &p.text,
                    p.limit.unwrap_or(36) as usize,
                    p.cursor.as_deref(),
                )
                .map_err(|err| match err {
                    pigcode_kb::EngineError::InvalidQuery(message) if p.cursor.is_some() => {
                        Error::Conflict {
                            message,
                            detail: None,
                        }
                    }
                    _ => map_engine_error(&p.kb_id, None, err),
                })?;
            let data = view_query_result_to_wire(e.index(), None, page.result, None);
            let columns = data
                .groups
                .into_iter()
                .zip(page.cursors)
                .map(|(group, next_cursor)| KbBoardColumn { group, next_cursor })
                .collect();
            Ok(KbBoardPage {
                kb_id: p.kb_id,
                columns,
                total_count: data.total_count,
                source_count: page.source_count as u64,
            })
        })
        .await
    }
}
