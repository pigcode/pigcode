//! Probe results are tied to both the project (the working directory for
//! stdio) and the version of the configuration that initiated the request.
use super::*;

#[derive(Default)]
pub(super) struct ProbeCache {
    slots: Mutex<HashMap<ProbeKey, ProbeSlot>>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ProbeKey {
    id: String,
    project_id: Option<ProjectId>,
}

impl ProbeKey {
    fn new(id: &str, project_id: Option<&ProjectId>) -> Self {
        Self {
            id: id.to_owned(),
            project_id: project_id.cloned(),
        }
    }
}

struct ProbeSlot {
    request: Uuid,
    result: Option<McpProbeSummary>,
}

/// The guard never holds a mutex while talking to a server. Dropping a probe
/// during resolution or I/O also discards its unfinished slot.
pub(super) struct PendingProbe<'a> {
    cache: &'a ProbeCache,
    key: ProbeKey,
    request: Uuid,
}

impl ProbeCache {
    pub(super) fn begin(&self, id: &str, project_id: Option<&ProjectId>) -> PendingProbe<'_> {
        let key = ProbeKey::new(id, project_id);
        let request = Uuid::new_v4();
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.insert(
            key.clone(),
            ProbeSlot {
                request,
                result: None,
            },
        );
        PendingProbe {
            cache: self,
            key,
            request,
        }
    }

    pub(super) fn get(&self, id: &str, project_id: Option<&ProjectId>) -> Option<McpProbeSummary> {
        self.slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&ProbeKey::new(id, project_id))?
            .result
            .clone()
    }

    pub(super) fn invalidate(&self, id: &str) {
        self.slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|key, _| key.id != id);
    }
}

impl PendingProbe<'_> {
    pub(super) fn complete(&self, result: &McpProbeSummary) {
        let mut slots = self.cache.slots.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slot) = slots.get_mut(&self.key)
            && slot.request == self.request
        {
            slot.result = Some(result.clone());
        }
    }
}

impl Drop for PendingProbe<'_> {
    fn drop(&mut self) {
        let mut slots = self.cache.slots.lock().unwrap_or_else(|p| p.into_inner());
        if slots
            .get(&self.key)
            .is_some_and(|slot| slot.request == self.request && slot.result.is_none())
        {
            slots.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_probe_never_replaces_a_newer_probe_or_recreates_a_removed_slot() {
        let cache = ProbeCache::default();
        let old = cache.begin("a", None);
        let latest = cache.begin("a", None);
        let mut summary = McpProbeSummary {
            ok: true,
            protocol_version: None,
            server_name: None,
            server_version: None,
            tools: vec![],
            latency_ms: 1,
            error: None,
            probed_at_ms: 1,
        };
        latest.complete(&summary);
        summary.ok = false;
        old.complete(&summary);
        drop(old);
        assert!(cache.get("a", None).unwrap().ok);
        cache.invalidate("a");
        latest.complete(&summary);
        assert!(cache.get("a", None).is_none());
        drop(cache.begin("cancelled", None));
        assert!(cache.slots.lock().unwrap().is_empty());
    }
}
