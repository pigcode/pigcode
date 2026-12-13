//! Persist paired remote hosts without writing plaintext relay tokens. Keep
//! the existing array and all unknown fields, including during migration.

use std::collections::HashMap;

use pigcode_client::RemoteHostCredentials;
use pigcode_host::{crypto::MasterKey, settings::SettingsStore};
use pigcode_protocol::{
    HostId,
    noise::{StaticKeypair, StaticPrivateKey},
};
use serde_json::Value;

use super::{KEY_DESKTOP_CLIENT_KEY, KEY_DESKTOP_REMOTE_HOSTS};

const SEALED_TOKEN: &str = "sealedRelayToken";

pub(super) struct RemoteProfiles {
    key: MasterKey,
    pub identity: StaticPrivateKey,
    sealed_identity: String,
    pub hosts: HashMap<HostId, RemoteHostCredentials>,
    stored: Option<Value>,
}

impl RemoteProfiles {
    pub fn load(store: &SettingsStore, key: MasterKey) -> Result<Self, String> {
        let doc = store.load().map_err(|_| "无法读取远程主机配置")?.document;
        let previous = doc.get_raw(KEY_DESKTOP_REMOTE_HOSTS);
        let mut entries = match previous {
            None => Vec::new(),
            Some(Value::Array(entries)) => entries.clone(),
            _ => return Err("远程主机列表格式无效，已保留原配置".into()),
        };
        let mut migrate = false;
        let mut hosts = HashMap::new();
        for entry in &mut entries {
            let mut host: RemoteHostCredentials = serde_json::from_value(entry.clone())
                .map_err(|_| "远程主机记录无法读取，已保留原配置")?;
            if let Some(sealed) = entry.get(SEALED_TOKEN) {
                if host.relay_token.is_some() {
                    return Err("远程主机的中继令牌记录冲突，已保留原配置".into());
                }
                let raw = key
                    .unseal_str(sealed.as_str().ok_or("中继凭据格式无效")?)
                    .map_err(|_| "无法解密中继凭据，请检查此配置目录的主密钥")?;
                host.relay_token = Some(raw.to_string());
            } else if let Some(token) = &host.relay_token {
                seal_token(entry, &key, token)?;
                migrate = true;
            }
            if hosts.insert(host.host_id.clone(), host).is_some() {
                return Err("存在重复的远程主机记录，已保留原配置".into());
            }
        }

        let existing = doc
            .get_typed::<String>(KEY_DESKTOP_CLIENT_KEY)
            .map_err(|_| "桌面端身份密钥格式无效，已保留原配置")?;
        let creating_identity = existing.is_none();
        let (identity, sealed_identity) = if let Some(sealed) = existing {
            let raw = key
                .unseal_bytes(&sealed)
                .map_err(|_| "无法解密桌面端身份，请检查此配置目录的主密钥")?;
            let bytes = raw
                .as_slice()
                .try_into()
                .map_err(|_| "桌面端身份密钥长度无效")?;
            (StaticPrivateKey::from_bytes(bytes), sealed)
        } else {
            if !hosts.is_empty() {
                return Err("已配对主机缺少原桌面端身份，请恢复原配置".into());
            }
            let kp = StaticKeypair::generate().map_err(|_| "无法生成桌面端身份")?;
            let sealed = key
                .seal_bytes(kp.private.as_bytes())
                .map_err(|_| "无法保护桌面端身份")?;
            (kp.private, sealed)
        };

        let stored = if migrate {
            Some(Value::Array(entries))
        } else {
            previous.cloned()
        };
        if migrate || creating_identity {
            let applied = store
                .update_if(
                    |current| {
                        current.get_raw(KEY_DESKTOP_REMOTE_HOSTS) == previous
                            && current.get_raw(KEY_DESKTOP_CLIENT_KEY)
                                == doc.get_raw(KEY_DESKTOP_CLIENT_KEY)
                    },
                    |current| {
                        if creating_identity {
                            current.set_raw(KEY_DESKTOP_CLIENT_KEY, sealed_identity.clone().into());
                        }
                        if let Some(entries) = &stored {
                            current.set_raw(KEY_DESKTOP_REMOTE_HOSTS, entries.clone());
                        }
                    },
                )
                .map_err(|_| "无法保存桌面端身份或迁移远程主机凭据")?;
            if !applied {
                return Err("远程主机配置已变化，请重新加载".into());
            }
        }
        Ok(Self {
            key,
            identity,
            sealed_identity,
            hosts,
            stored,
        })
    }

    pub fn save(
        &mut self,
        store: &SettingsStore,
        host: RemoteHostCredentials,
    ) -> Result<(), String> {
        if self.hosts.get(&host.host_id) == Some(&host) {
            return Ok(());
        }
        let mut record = serde_json::to_value(&host).map_err(|_| "无法保存远程主机资料")?;
        if let Some(token) = &host.relay_token {
            seal_token(&mut record, &self.key, token)?;
        }
        self.write_change(store, &host.host_id, Some(record))?;
        self.hosts.insert(host.host_id.clone(), host);
        Ok(())
    }

    pub fn remove(&mut self, store: &SettingsStore, id: &HostId) -> Result<(), String> {
        self.write_change(store, id, None)?;
        self.hosts.remove(id);
        Ok(())
    }

    fn write_change(
        &mut self,
        store: &SettingsStore,
        id: &HostId,
        new: Option<Value>,
    ) -> Result<(), String> {
        let mut entries = self
            .stored
            .as_ref()
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let position = entries
            .iter()
            .position(|entry| entry.get("hostId").and_then(Value::as_str) == Some(&id.0));
        if let Some(index) = position {
            if let Some(record) = new {
                replace_record(&mut entries[index], record)?;
            } else {
                entries.remove(index);
            }
        } else if let Some(record) = new {
            entries.push(record);
        }
        let next = Value::Array(entries);
        // Write before publishing in memory, and do not overwrite a list that
        // changed underneath us. The store merges unrelated settings under its lock.
        let applied = store
            .update_if(
                |doc| {
                    doc.get_raw(KEY_DESKTOP_REMOTE_HOSTS) == self.stored.as_ref()
                        && doc.get_raw(KEY_DESKTOP_CLIENT_KEY).and_then(Value::as_str)
                            == Some(self.sealed_identity.as_str())
                },
                |doc| doc.set_raw(KEY_DESKTOP_REMOTE_HOSTS, next.clone()),
            )
            .map_err(|_| "无法保存远程主机配置，请检查磁盘空间和目录权限")?;
        if !applied {
            return Err("远程主机配置已变化，请重新加载".into());
        }
        self.stored = Some(next);
        Ok(())
    }
}

fn replace_record(current: &mut Value, next: Value) -> Result<(), String> {
    // A new peer must not inherit extensions from an unrelated identity.
    if current.get("hostPublicKey") != next.get("hostPublicKey") {
        *current = next;
        return Ok(());
    }
    let (Value::Object(fields), Value::Object(updated)) = (current, next) else {
        return Err("远程主机记录格式无效".into());
    };
    // Optional fields are omitted on serialization when pairing becomes LAN-only.
    for key in [SEALED_TOKEN, "relayToken", "relayUrl", "relayRevision"] {
        fields.remove(key);
    }
    fields.extend(updated);
    Ok(())
}

fn seal_token(record: &mut Value, key: &MasterKey, token: &str) -> Result<(), String> {
    let sealed = key.seal_str(token).map_err(|_| "无法加密中继令牌")?;
    let fields = record.as_object_mut().ok_or("远程主机记录无效")?;
    fields.remove("relayToken");
    fields.insert(SEALED_TOKEN.to_owned(), Value::String(sealed));
    Ok(())
}

impl RemoteProfiles {
    /// Pairing is durable even if the first snapshot failed, was never
    /// written, or the cache was cleared. No credentials enter the UI store.
    pub(super) fn summary_for(&self, id: &HostId) -> Option<pigcode_protocol::HostSummary> {
        let host = self.hosts.get(id)?;
        Some(pigcode_protocol::HostSummary {
            id: id.clone(),
            name: host.host_name.clone(),
            is_local: false,
            protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        })
    }

    pub(super) fn restore_snapshot(
        &self,
        mut cache: pigcode_client::OfflineSnapshot,
    ) -> pigcode_client::OfflineSnapshot {
        self.filter_snapshot(&mut cache);
        let present: std::collections::HashSet<_> =
            cache.hosts.iter().map(|host| host.id.clone()).collect();
        for id in self.hosts.keys().filter(|id| !present.contains(id)) {
            if let Some(host) = self.summary_for(id) {
                cache.hosts.push(host);
            }
        }
        cache
    }

    /// An old cache (including one queued just before removal) cannot restore
    /// devices that no longer have an entry in the authorized host list.
    pub(super) fn filter_snapshot(&self, snapshot: &mut pigcode_client::OfflineSnapshot) {
        snapshot
            .hosts
            .retain(|host| !host.is_local && self.hosts.contains_key(&host.id));
        let ids: std::collections::HashSet<_> = snapshot.hosts.iter().map(|h| &h.id).collect();
        snapshot.projects.retain(|(id, _)| ids.contains(id));
        snapshot
            .threads
            .retain(|thread| ids.contains(&thread.host_id));
        let threads: std::collections::HashSet<_> =
            snapshot.threads.iter().map(|t| &t.id.0).collect();
        snapshot.timelines.retain(|id, _| threads.contains(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_client::OfflineSnapshot;
    use pigcode_protocol::{HostSummary, ProjectId, ProjectSummary};
    use serde_json::json;

    fn credential(id: &str) -> RemoteHostCredentials {
        RemoteHostCredentials {
            host_id: HostId(id.into()),
            host_name: id.into(),
            host_public_key: "fixture".into(),
            lan_addresses: vec!["ws://127.0.0.1:9000/ws".into()],
            relay_url: Some("wss://relay.example.com/ws/v1/connect".into()),
            relay_token: Some(format!("fixture-secret-{id}")),
            relay_revision: Some("r1".into()),
            allow_insecure_loopback: true,
        }
    }

    #[test]
    fn legacy_tokens_migrate_once_without_replacing_metadata_or_identity() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([5; 32]);
        let original = RemoteProfiles::load(&store, key.clone()).unwrap();
        let host = credential("legacy");
        let mut legacy = json!([host]);
        legacy[0]["futureValue"] = json!(true);
        store
            .update(|doc| {
                doc.set_raw(KEY_DESKTOP_REMOTE_HOSTS, legacy);
                doc.set_raw("unrelated", json!(123));
            })
            .unwrap();
        let mut loaded = RemoteProfiles::load(&store, key.clone()).unwrap();
        assert_eq!(loaded.identity.as_bytes(), original.identity.as_bytes());
        assert_eq!(loaded.hosts.get(&host.host_id), Some(&host));
        assert!(!format!("{host:?}").contains("fixture-secret"));
        let next = credential("second");
        loaded.save(&store, next.clone()).unwrap();
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains("fixture-secret"));
        let doc: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(doc["unrelated"], 123);
        let record = &doc[KEY_DESKTOP_REMOTE_HOSTS][0];
        assert_eq!(record["futureValue"], true);
        assert!(record.get("relayToken").is_none());
        assert!(
            record[SEALED_TOKEN]
                .as_str()
                .unwrap()
                .starts_with("local:v1:")
        );
        let reopened = RemoteProfiles::load(&store, key).unwrap();
        assert_eq!(reopened.hosts, loaded.hosts);
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), raw);
    }

    #[test]
    fn pairing_again_preserves_extensions_and_clears_obsolete_relay_fields_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([9; 32]);
        RemoteProfiles::load(&store, key.clone()).unwrap();
        let mut first = credential("first");
        let second = credential("second");
        let extra = json!({"label": "工作站", "enabled": false});
        let mut entries = json!([first, second]);
        entries[0]["futureValue"] = extra.clone();
        store
            .update(|doc| doc.set_raw(KEY_DESKTOP_REMOTE_HOSTS, entries))
            .unwrap();
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();

        first.host_name = "新名称".into();
        first.relay_token = Some("fixture-secret-rotated".into());
        first.relay_revision = Some("r2".into());
        profiles.save(&store, first.clone()).unwrap();
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();
        assert_eq!(profiles.hosts[&first.host_id], first);
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains("fixture-secret"));
        let doc: Value = serde_json::from_str(&raw).unwrap();
        let prior = &doc[KEY_DESKTOP_REMOTE_HOSTS];
        assert_eq!(prior[0]["hostId"], "first");
        assert_eq!(prior[0]["futureValue"], extra);

        first.relay_url = None;
        first.relay_token = None;
        first.relay_revision = None;
        first.allow_insecure_loopback = false;
        profiles.save(&store, first.clone()).unwrap();
        let reopened = RemoteProfiles::load(&store, key).unwrap();
        assert_eq!(reopened.hosts[&first.host_id], first);
        let saved = reopened.stored.unwrap();
        assert_eq!(saved[0]["futureValue"], extra);
        assert_eq!(saved[1], prior[1]);
        for name in [SEALED_TOKEN, "relayToken", "relayUrl", "relayRevision"] {
            assert!(saved[0].get(name).is_none());
        }

        first.host_public_key = "different-peer".into();
        profiles.save(&store, first).unwrap();
        let saved = profiles.stored.unwrap();
        assert!(saved[0].get("futureValue").is_none());
        assert_eq!(saved[0]["hostPublicKey"], "different-peer");
        assert_eq!(saved[1], prior[1]);
    }

    #[test]
    fn changed_desktop_identity_invalidates_pending_host_edits() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([6; 32]);
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();
        let first = credential("first");
        profiles.save(&store, first.clone()).unwrap();
        let other = StaticKeypair::generate().unwrap();
        let replacement = key.seal_bytes(other.private.as_bytes()).unwrap();
        store
            .update(|doc| doc.set_raw(KEY_DESKTOP_CLIENT_KEY, json!(replacement)))
            .unwrap();
        let before = std::fs::read(store.path()).unwrap();
        assert!(profiles.save(&store, credential("other")).is_err());
        assert!(profiles.remove(&store, &first.host_id).is_err());
        assert_eq!(profiles.hosts.len(), 1);
        assert_eq!(profiles.hosts[&first.host_id], first);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
    }

    #[test]
    fn wrong_key_or_broken_entry_cannot_rotate_identity_or_erase_saved_hosts() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([1; 32]);
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();
        let host = credential("a");
        profiles.save(&store, host.clone()).unwrap();
        let raw = std::fs::read(store.path()).unwrap();
        assert!(RemoteProfiles::load(&store, MasterKey::from_bytes([2; 32])).is_err());
        assert_eq!(std::fs::read(store.path()).unwrap(), raw);
        store
            .update(|doc| doc.set_raw(KEY_DESKTOP_REMOTE_HOSTS, json!([host, {"invalid":true}])))
            .unwrap();
        let broken = std::fs::read(store.path()).unwrap();
        assert!(RemoteProfiles::load(&store, key).is_err());
        assert!(profiles.remove(&store, &host.host_id).is_err());
        assert!(profiles.hosts.contains_key(&host.host_id));
        assert_eq!(std::fs::read(store.path()).unwrap(), broken);
    }

    #[test]
    fn failed_persistence_does_not_publish_changed_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let mut profiles = RemoteProfiles::load(&store, MasterKey::from_bytes([7; 32])).unwrap();
        let host = credential("a");
        profiles.save(&store, host.clone()).unwrap();
        let backup = temp.path().join("original");
        std::fs::rename(store.path(), &backup).unwrap();
        std::fs::create_dir(store.path()).unwrap();
        assert!(profiles.save(&store, credential("b")).is_err());
        assert!(profiles.remove(&store, &host.host_id).is_err());
        assert_eq!(profiles.hosts.len(), 1);
        assert!(profiles.hosts.contains_key(&host.host_id));
        assert!(backup.is_file());
    }

    #[test]
    fn missing_cache_does_not_hide_a_saved_host_or_expose_its_token() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([4; 32]);
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();
        let entry = credential("cold");
        profiles.save(&store, entry.clone()).unwrap();
        let profiles = RemoteProfiles::load(&store, key).unwrap();
        let restored = profiles.restore_snapshot(OfflineSnapshot::default());
        let restored = profiles.restore_snapshot(restored);
        assert_eq!(restored.hosts.len(), 1);
        assert!(
            !serde_json::to_string(&restored)
                .unwrap()
                .contains("fixture-secret")
        );
        let mut ui = pigcode_client::ClientStore::new();
        ui.load_offline_snapshot(restored);
        let slot = ui.host_slot(&entry.host_id).unwrap();
        assert!(!slot.online && !slot.summary.is_local);
        assert_eq!(slot.summary.name, "cold");
    }

    #[test]
    fn removing_a_host_prevents_a_delayed_snapshot_from_restoring_it() {
        let temp = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_profile_dir(temp.path());
        let key = MasterKey::from_bytes([3; 32]);
        let mut profiles = RemoteProfiles::load(&store, key.clone()).unwrap();
        let mut cache = OfflineSnapshot::default();
        for name in ["a", "b"] {
            let host = credential(name);
            cache.hosts.push(HostSummary {
                id: host.host_id.clone(),
                name: name.into(),
                is_local: false,
                protocol_version: 1,
            });
            cache.projects.push((
                host.host_id.clone(),
                ProjectSummary {
                    id: ProjectId(name.into()),
                    name: name.into(),
                    root_path: None,
                    created_at: "2026-01-01T00:00:00Z".into(),
                    is_git: None,
                    archived_at: None,
                },
            ));
            profiles.save(&store, host).unwrap();
        }
        profiles.remove(&store, &HostId("a".into())).unwrap();
        let profiles = RemoteProfiles::load(&store, key).unwrap();
        profiles.filter_snapshot(&mut cache);
        assert_eq!(cache.hosts.len(), 1);
        assert_eq!(cache.projects.len(), 1);
        assert_eq!(cache.hosts[0].id.0, "b");
        assert_eq!(cache.projects[0].0.0, "b");
    }
}
