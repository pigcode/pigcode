//! Desktop and mobile share passive reads. They never start a model session to
//! repopulate a missing catalog for providers with an explicit probe action.
use super::{
    AgentAdapter, AgentDetection, AgentLaunchConfig,
    runtime::{Fingerprint, fingerprint},
};
use chrono::Utc;
use pigcode_protocol::AgentModelOption;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::OnceCell;

type Inventory = (AgentDetection, Vec<AgentModelOption>);
type InFlight = HashMap<(String, Fingerprint), Weak<OnceCell<Inventory>>>;

const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_BYTES: usize = 2 * 1024 * 1024;

/// Optional persistence backend for passive model-inventory snapshots (e.g. encrypted on-disk
/// slots supplied by `pigcode-host`).
pub trait ProbeSnapshotStore: Send + Sync {
    /// Loads raw JSON snapshot bytes for `instance_id`, returning `None` if missing, non-regular,
    /// larger than `max_bytes`, or unreadable.
    fn load_snapshot(&self, instance_id: &str, max_bytes: usize) -> Option<Vec<u8>>;
    /// Saves raw JSON snapshot bytes for `instance_id`. Returns `false` on persistence failure.
    fn save_snapshot(&self, instance_id: &str, encoded: &[u8]) -> bool;
    /// Deletes any persisted snapshot for `instance_id`. Returns `false` on persistence failure.
    fn delete_snapshot(&self, instance_id: &str) -> bool;
}

#[derive(Default)]
pub struct AgentProbes {
    running: Mutex<InFlight>,
    writers: Mutex<HashMap<String, Weak<()>>>,
    snapshots: OnceLock<Arc<dyn ProbeSnapshotStore>>,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    fingerprint: Fingerprint,
    version: Option<String>,
    saved_at: i64,
    models: Vec<AgentModelOption>,
}

fn supports_snapshot(cfg: &AgentLaunchConfig) -> bool {
    matches!(
        cfg.extra
            .get("driverKind")
            .and_then(serde_json::Value::as_str),
        Some("opencode" | "cursor" | "pi" | "muse" | "antigravity" | "acpRegistry")
    )
}

impl AgentProbes {
    pub fn attach(&self, store: Arc<dyn ProbeSnapshotStore>) {
        self.snapshots.get_or_init(|| store);
    }

    pub async fn read(&self, adapter: &dyn AgentAdapter, cfg: &AgentLaunchConfig) -> Inventory {
        let key = (adapter.id().to_owned(), fingerprint(cfg));
        let cell = {
            let mut running = self
                .running
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            running.retain(|_, v| v.strong_count() > 0);
            if let Some(previous) = running.get(&key).and_then(Weak::upgrade) {
                previous
            } else {
                let current = Arc::new(OnceCell::new());
                running.insert(key, Arc::downgrade(&current));
                current
            }
        };
        cell.get_or_init(|| async {
            let (detection, models) =
                tokio::join!(adapter.detect(cfg), adapter.passive_models(cfg));
            let detection = detection.unwrap_or_else(|error| AgentDetection {
                reason: Some(error.to_string()),
                ..Default::default()
            });
            let mut models = models.unwrap_or_default();
            if models.is_empty()
                && detection.available
                && detection.auth.as_ref().is_none_or(|auth| auth.logged_in)
                && let Some(saved) = self.restore(cfg, detection.version.as_deref())
            {
                models = saved;
            }
            (detection, models)
        })
        .await
        .clone()
    }

    fn restore(
        &self,
        cfg: &AgentLaunchConfig,
        version: Option<&str>,
    ) -> Option<Vec<AgentModelOption>> {
        if !supports_snapshot(cfg) {
            return None;
        }
        let id = cfg.instance_id.as_deref()?;
        let store = self.snapshots.get()?;
        let bytes = store.load_snapshot(id, MAX_BYTES * 2)?;
        let snapshot = serde_json::from_slice::<Snapshot>(&bytes).ok()?;
        let age = Utc::now().timestamp().saturating_sub(snapshot.saved_at);
        (age >= 0
            && age < MAX_AGE.as_secs() as i64
            && snapshot.fingerprint == fingerprint(cfg)
            && snapshot.version.as_deref() == version)
            .then_some(snapshot.models)
    }

    /// Only the latest saved-instance probe may publish its result.
    pub fn start(&self, id: &str) -> Arc<()> {
        let mut writers = self
            .writers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        writers.retain(|_, ticket| ticket.strong_count() > 0);
        let current = Arc::new(());
        writers.insert(id.to_owned(), Arc::downgrade(&current));
        current
    }

    pub fn finish(
        &self,
        ticket: &Arc<()>,
        cfg: &AgentLaunchConfig,
        version: Option<String>,
        models: Vec<AgentModelOption>,
    ) -> bool {
        let Some(id) = cfg.instance_id.as_deref() else {
            return false;
        };
        let mut writers = self
            .writers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !writers
            .get(id)
            .is_some_and(|writer| writer.ptr_eq(&Arc::downgrade(ticket)))
        {
            return false;
        }
        writers.remove(id);
        self.detach_readers(cfg);
        if supports_snapshot(cfg)
            && let Some(store) = self.snapshots.get()
        {
            let snapshot = Snapshot {
                fingerprint: fingerprint(cfg),
                version,
                saved_at: Utc::now().timestamp(),
                models,
            };
            if let Ok(encoded) = serde_json::to_vec(&snapshot)
                && !snapshot.models.is_empty()
                && encoded.len() <= MAX_BYTES
            {
                if !store.save_snapshot(id, &encoded) {
                    tracing::warn!("failed to save local model inventory");
                }
            } else {
                let _cleanup = store.delete_snapshot(id);
            }
        }
        true
    }

    fn detach_readers(&self, cfg: &AgentLaunchConfig) {
        let fp = fingerprint(cfg);
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(_, key), _| *key != fp);
    }

    pub fn invalidate(&self, id: &str) {
        let mut writers = self
            .writers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        writers.remove(id);
        if let Some(store) = self.snapshots.get()
            && !store.delete_snapshot(id)
        {
            tracing::warn!("failed to retire local model inventory");
        }
    }
}
