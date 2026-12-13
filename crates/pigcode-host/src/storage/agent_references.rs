//! A read-only view over existing v1 data. The queue and session tables are
//! authoritative even if the settings entry has already been removed.
use std::collections::BTreeMap;

use pigcode_protocol::methods::AgentInstanceReferences;

use super::{StorageError, StorageHandle};

impl StorageHandle {
    pub(crate) async fn agent_references(
        &self,
    ) -> Result<BTreeMap<String, AgentInstanceReferences>, StorageError> {
        self.run(|conn| {
            // Count a thread once even if it has multiple sessions. Never scan
            // the (potentially very large) message payload and event tables.
            let mut statement=conn.prepare_cached(r#"
                WITH history(instance,thread) AS (
                    SELECT coalesce(default_instance_id,default_agent_id),id FROM threads
                    UNION SELECT coalesce(last_instance_id,last_agent_id),id FROM threads
                    UNION SELECT coalesce(instance_id,agent_id),thread_id FROM agent_sessions
                    UNION SELECT target_instance_id,child_thread_id FROM delegated_tasks
                ), bot_targets(instance,bot) AS (
                    SELECT coalesce(default_instance_id,default_agent_id),id FROM bots WHERE archived_at IS NULL
                    UNION SELECT coalesce(json_extract(item.value,'$.instanceId'),json_extract(item.value,'$.agentId')), b.id
                    FROM bots b, json_each(b.backup_models_json) item WHERE b.archived_at IS NULL
                ), links(instance,threads,bots,routines) AS (
                    SELECT instance,count(*),0,0 FROM history GROUP BY instance
                    UNION ALL SELECT instance,0,count(*),0 FROM bot_targets GROUP BY instance
                    UNION ALL SELECT coalesce(r.instance_id,r.agent_id),0,0,count(*)
                    FROM bot_routines r JOIN bots b ON b.id=r.bot_id
                    WHERE b.archived_at IS NULL GROUP BY coalesce(r.instance_id,r.agent_id)
                )
                SELECT instance,sum(threads),sum(bots),sum(routines) FROM links
                WHERE instance IS NOT NULL AND instance!='' GROUP BY instance
            "#)?;
            let rows=statement.query_map([],|row| {
                let instance_id:String=row.get(0)?;
                Ok((instance_id.clone(),AgentInstanceReferences{
                    instance_id,threads:row.get(1)?,bots:row.get(2)?,routines:row.get(3)?,..Default::default()
                }))
            })?;
            Ok(rows.collect::<Result<BTreeMap<_,_>,_>>()?)
        }).await
    }
}
