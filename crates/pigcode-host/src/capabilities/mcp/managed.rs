//! Managed servers publish immutable credential slots together with their
//! settings. Readers see the previous complete configuration until publication.
use super::*;

type Values = BTreeMap<String, String>;

fn fields(transport: &mut McpTransport) -> (&mut Values, &mut Vec<String>) {
    match transport {
        McpTransport::Stdio {
            env,
            secret_env_keys,
            ..
        } => (env, secret_env_keys),
        McpTransport::Http {
            headers,
            secret_header_keys,
            ..
        }
        | McpTransport::Sse {
            headers,
            secret_header_keys,
            ..
        } => (headers, secret_header_keys),
    }
}

fn remove_key(values: &mut Values, key: &str, header: bool) {
    if header {
        values.retain(|name, _| !name.eq_ignore_ascii_case(key));
    } else {
        values.remove(key);
    }
}

fn same_key(a: &str, b: &str, header: bool) -> bool {
    if header {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn missing_keys(transport: &mut McpTransport, available: &Values) -> Vec<String> {
    let header = !matches!(transport, McpTransport::Stdio { .. });
    fields(transport)
        .1
        .iter()
        .filter(|name| !available.keys().any(|key| same_key(key, name, header)))
        .cloned()
        .collect()
}

pub(super) fn overlay_values(dest: &mut Values, source: Values, header: bool) {
    for (key, value) in source {
        remove_key(dest, &key, header);
        dest.insert(key, value);
    }
}

/// Older editors could put a token into the ordinary env/header map. Never
/// return it to a client, even before the next successful settings write.
fn take_credentials(transport: &mut McpTransport) -> Values {
    let header = !matches!(transport, McpTransport::Stdio { .. });
    let (plain, keys) = fields(transport);
    let mut hidden = Values::new();
    plain.retain(|key, value| {
        let protected = keys.iter().find(|name| same_key(name, key, header));
        let canonical = if let Some(name) = protected {
            name.clone()
        } else if pigcode_protocol::credentials::is_agent_secret_env_key(key) {
            keys.push(key.clone());
            key.clone()
        } else {
            return true;
        };
        hidden.insert(canonical, std::mem::take(value));
        false
    });
    hidden
}

impl StoredMcpServer {
    pub(super) fn visible_transport(&self) -> McpTransport {
        let mut visible = self.transport.clone();
        take_credentials(&mut visible);
        visible
    }
}

impl McpManager {
    fn read_slot(&self, server: &StoredMcpServer) -> Result<Values, McpError> {
        match &server.secret_slot_id {
            None => Ok(Values::new()),
            Some(id) => Ok(self.inner.secret_store.unseal_map(id)?),
        }
    }

    pub(super) fn merge_credentials(
        &self,
        old: Option<&StoredMcpServer>,
        transport: &mut McpTransport,
        explicit: Values,
    ) -> Result<Values, McpError> {
        let header = !matches!(transport, McpTransport::Stdio { .. });
        let mut merged = Values::new();
        let auto = take_credentials(transport);
        if let Some(old) = old {
            // An environment variable must not turn into an HTTP header (or
            // vice versa) merely because the editor changed transport.
            let old_is_header = !matches!(old.transport, McpTransport::Stdio { .. });
            if header == old_is_header {
                let mut previous = old.transport.clone();
                merged = take_credentials(&mut previous);
                overlay_values(&mut merged, self.read_slot(old)?, header);
                for name in missing_keys(&mut previous, &merged) {
                    // A missing file is not the same as an intentional clear.
                    if !explicit.keys().any(|k| same_key(k.trim(), &name, header))
                        && !auto
                            .iter()
                            .any(|(k, v)| same_key(k, &name, header) && !v.is_empty())
                    {
                        return Err(McpError::InvalidParams(format!(
                            "找不到已保存的密钥「{name}」，请重新输入或明确清空。"
                        )));
                    }
                }
            }
        }
        let (plain, _) = fields(transport);
        for key in plain.keys() {
            remove_key(&mut merged, key, header);
        }
        for (key, value) in auto {
            if !value.is_empty() {
                remove_key(&mut merged, &key, header);
                merged.insert(key, value);
            }
        }
        // The explicit map has final say. A missing entry preserves an
        // existing value and an explicit empty string removes it.
        for (key, value) in explicit {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            remove_key(plain, key, header);
            remove_key(&mut merged, key, header);
            if !value.is_empty() {
                merged.insert(key.to_owned(), value);
            }
        }
        Ok(merged)
    }

    pub(super) fn persist_managed(
        &self,
        state: &mut StoredMcpState,
        mut edited: Option<(usize, Values)>,
    ) -> Result<(), McpError> {
        let mut staged = Vec::new();
        let mut replaced = HashSet::new();
        let commit = (|| -> Result<(), McpError> {
            for (idx, server) in state.servers.iter_mut().enumerate() {
                let (values, missing) =
                    if let Some((_, values)) = edited.take_if(|(i, _)| *i == idx) {
                        (values, Vec::new())
                    } else {
                        let mut legacy = take_credentials(&mut server.transport);
                        if legacy.is_empty() {
                            continue;
                        }
                        let header = !matches!(server.transport, McpTransport::Stdio { .. });
                        overlay_values(&mut legacy, self.read_slot(server)?, header);
                        // Migrate what is recoverable without interpreting a missing
                        // slot on an unrelated server as the user's request to clear it.
                        let missing = missing_keys(&mut server.transport, &legacy);
                        (legacy, missing)
                    };
                if let Some(old) = server.secret_slot_id.take() {
                    replaced.insert(old);
                }
                let (_, keys) = fields(&mut server.transport);
                *keys = values.keys().cloned().chain(missing).collect();
                if !values.is_empty() {
                    // Slot identities do not depend on user-chosen server IDs.
                    let slot = format!("mcp-{}", Uuid::new_v4().simple());
                    self.inner.secret_store.seal_map(&slot, &values)?;
                    staged.push(slot.clone());
                    server.secret_slot_id = Some(slot);
                }
            }
            self.inner
                .settings_store
                .try_update(|doc| doc.set_typed(KEY_CAPABILITIES_MCP, state))?;
            Ok(())
        })();

        if commit.is_err() {
            // The old settings still reference their original slots.
            for slot in staged {
                self.remove_slot(&slot);
            }
        } else {
            for slot in replaced {
                self.retire_slot(state, &slot);
            }
        }
        commit
    }

    pub(super) fn retire_slot(&self, state: &StoredMcpState, slot: &str) {
        if slot.starts_with("mcp-")
            && !state
                .servers
                .iter()
                .any(|s| s.secret_slot_id.as_deref() == Some(slot))
        {
            self.remove_slot(slot);
        }
    }

    fn remove_slot(&self, slot: &str) {
        if let Err(error) = self.inner.secret_store.delete_slot(slot) {
            warn!(%error,"could not remove unreferenced MCP credential slot");
        }
    }
}
