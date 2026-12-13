//! Per-instance inventories for providers whose model discovery starts a
//! service or session. A passive read never runs the provider. Invalidation
//! detaches the old slot, so an in-flight probe cannot publish into a new one.
use super::{
    AgentError, AgentLaunchConfig,
    runtime::{Fingerprint, fingerprint},
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::OnceCell;

const FRESH: Duration = Duration::from_secs(300);
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

struct Slot<T> {
    instance: Option<String>,
    result: OnceCell<(Instant, T)>,
}

pub(super) struct ModelCache<T> {
    entries: Mutex<HashMap<Fingerprint, Arc<Slot<T>>>>,
}

impl<T> Default for ModelCache<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
        }
    }
}

impl<T: Clone> ModelCache<T> {
    pub fn read(&self, cfg: &AgentLaunchConfig) -> Option<T> {
        let key = fingerprint(cfg);
        let slot = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()?;
        slot.result
            .get()
            .filter(|(at, _)| at.elapsed() < KEEP)
            .map(|(_, data)| data.clone())
    }
    pub async fn probe(
        &self,
        cfg: &AgentLaunchConfig,
        load: impl Future<Output = Result<T, AgentError>>,
    ) -> Result<T, AgentError> {
        self.probe_for(cfg, FRESH, load).await
    }
    pub async fn probe_for(
        &self,
        cfg: &AgentLaunchConfig,
        fresh: Duration,
        load: impl Future<Output = Result<T, AgentError>>,
    ) -> Result<T, AgentError> {
        let key = fingerprint(cfg);
        let slot = {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.retain(|k, slot| {
                if Arc::strong_count(slot) > 1 {
                    return true;
                }
                slot.result
                    .get()
                    .is_some_and(|(at, _)| at.elapsed() < if *k == key { fresh } else { KEEP })
            });
            Arc::clone(entries.entry(key).or_insert_with(|| {
                Arc::new(Slot {
                    instance: cfg.instance_id.clone(),
                    result: OnceCell::new(),
                })
            }))
        };
        let (_, data) = slot
            .result
            .get_or_try_init(|| async move {
                let result = load.await?;
                Ok::<_, AgentError>((Instant::now(), result))
            })
            .await?;
        Ok(data.clone())
    }

    pub fn invalidate(&self, cfg: Option<&AgentLaunchConfig>) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match cfg {
            Some(config) if config.instance_id.is_some() => {
                entries.retain(|_, slot| slot.instance != config.instance_id)
            }
            Some(config) => {
                entries.remove(&fingerprint(config));
            }
            None => entries.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn config(id: &str) -> AgentLaunchConfig {
        AgentLaunchConfig {
            instance_id: Some(id.to_owned()),
            ..Default::default()
        }
    }
    #[tokio::test]
    async fn coalesces_concurrent_probes_in_one_account_only() {
        let cache = ModelCache::default();
        let a = config("one");
        let b = config("two");
        let calls = AtomicUsize::new(0);
        let load = || async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(1)
        };
        let (one, again, two) = tokio::join!(
            cache.probe(&a, load()),
            cache.probe(&a, load()),
            cache.probe(&b, load())
        );
        assert_eq!((one.unwrap(), again.unwrap(), two.unwrap()), (1, 1, 1));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        cache.invalidate(Some(&a));
        assert_eq!(cache.read(&a), None);
        assert_eq!(cache.read(&b), Some(1));
        let updated = AgentLaunchConfig {
            account_fingerprint: Some("changed".into()),
            ..b
        };
        assert_eq!(cache.read(&updated), None);
    }
    #[tokio::test]
    async fn stale_probe_cannot_overwrite_new_inventory() {
        let cache = ModelCache::default();
        let cfg = config("test");
        let (sent, wait) = tokio::sync::oneshot::channel();
        let (release, ready) = tokio::sync::oneshot::channel();
        let old = cache.probe(&cfg, async {
            sent.send(()).unwrap();
            ready.await.unwrap();
            Ok("stale")
        });
        let new = async {
            wait.await.unwrap();
            cache.invalidate(Some(&cfg));
            let models = cache.probe(&cfg, async { Ok("latest") }).await.unwrap();
            release.send(()).unwrap();
            models
        };
        let (old, new) = tokio::join!(old, new);
        assert_eq!((old.unwrap(), new), ("stale", "latest"));
        assert_eq!(cache.read(&cfg), Some("latest"));
    }
}
