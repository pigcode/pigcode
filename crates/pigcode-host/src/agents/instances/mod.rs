//! Instance settings shared by host startup, desktop management and mobile projection.
use serde_json::{Value, json};
use tracing::warn;

use crate::settings::{KEY_HOST_IDENTITY, SettingsDocument, SettingsError, SettingsStore};

pub const KEY_AGENT_INSTANCES: &str = "agents.instances";
pub const KEY_AGENT_DEFAULTS: &str = "agents.defaults";
const CATALOG_VERSION: &str = "agents.catalogVersion";

/// Called under the profile lock before the first host identity is generated.
/// Use the original JSON records to preserve extensions from newer clients. A
/// missing record after migration means that the user has reset the instance.
pub(crate) fn initialize_catalog(
    store: &SettingsStore,
    mut doc: SettingsDocument,
) -> Result<(), SettingsError> {
    if doc.contains_key(CATALOG_VERSION) {
        return Ok(());
    }
    let existing = [KEY_HOST_IDENTITY, KEY_AGENT_INSTANCES, KEY_AGENT_DEFAULTS]
        .iter()
        .any(|key| doc.contains_key(key));
    if existing {
        let mut rows = match doc.get_raw(KEY_AGENT_INSTANCES) {
            None => Vec::new(),
            Some(Value::Array(items)) => items.clone(),
            Some(_) => {
                warn!("invalid agents.instances, leaving original settings untouched");
                return Ok(());
            }
        };
        if !rows.iter().any(|row| row["instanceId"] == "antigravity") {
            // Keep a private, atomic snapshot before adding the formerly implicit slot.
            let backup = store
                .path()
                .with_file_name("settings.before-agent-catalog.json");
            if !backup.exists() {
                SettingsStore::from_path(backup).save(&doc)?;
            }
            rows.push(json!({
                "instanceId": "antigravity", "agentId": "acp", "enabled": true,
                "extra": { "presetId": "antigravity-acp", "command": "agy" }
            }));
            doc.set_raw(KEY_AGENT_INSTANCES, Value::Array(rows));
        }
    }
    doc.set_raw(CATALOG_VERSION, json!(1));
    store.save(&doc)
}
