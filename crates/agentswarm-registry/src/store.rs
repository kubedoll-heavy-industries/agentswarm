//! Sled-backed agent registry handle.
//!
//! Storage layout (sled trees mirror the eventual lattica record namespaces):
//!
//! - tree `agents`        — key = `meta/<alias>` → JSON `AgentRecord` minus bindings
//! - tree `agents`        — key = `binding/<alias>/<binding_id>` → JSON `RuntimeBindingV1`
//! - tree `did_to_alias`  — key = DID, value = UTF-8 alias bytes
//! - tree `aliases`       — key = alias, value = empty (set semantics)
//! - tree `tombstones`    — key = alias, value = deletion timestamp
//!
//! Why sled directly instead of lattica: lattica's transitive deps are
//! currently unbuildable on a fresh resolve (beetswap 0.5.0 →
//! multihash-codetable 0.1.x → core2 ^0.4.0, all yanked). Sled is what lattica
//! uses internally for the same record-store role, so the persistence shape
//! and durability properties are equivalent. When lattica is buildable we
//! introduce a `Backend` trait and slot a `LatticaBackend` in; the public
//! `AgentRegistry` API and the JSON record bodies do not change.

use std::path::Path;
use std::sync::Arc;

use sled::Tree;
use tokio::sync::Mutex;

use crate::error::{RegistryError, Result};
use crate::record::{AgentRecord, ResolvedTarget, RuntimeBindingV1};
use agentswarm_runtime::identity::AgentIdentity;

const AGENTS_TREE: &str = "agents";
const DID_INDEX_TREE: &str = "did_to_alias";
const ALIASES_TREE: &str = "aliases";
const TOMBSTONES_TREE: &str = "tombstones";

#[derive(Clone)]
pub struct AgentRegistry {
    inner: Arc<Inner>,
}

struct Inner {
    db: sled::Db,
    agents: Tree,
    did_index: Tree,
    aliases: Tree,
    tombstones: Tree,
    /// Serializes mutating operations so read-modify-write sequences stay
    /// coherent. Reads bypass the lock — last-write-wins under contention.
    write_lock: Mutex<()>,
}

impl AgentRegistry {
    /// Open or create a registry under `state_dir`. The on-disk layout is
    /// `<state_dir>/registry.sled/`.
    pub async fn open(state_dir: impl AsRef<Path>) -> Result<Self> {
        let state_dir = state_dir.as_ref();
        std::fs::create_dir_all(state_dir)?;
        let db_path = state_dir.join("registry.sled");
        let db = sled::open(&db_path).map_err(|e| RegistryError::Storage(e.to_string()))?;
        let agents = db
            .open_tree(AGENTS_TREE)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        let did_index = db
            .open_tree(DID_INDEX_TREE)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        let aliases = db
            .open_tree(ALIASES_TREE)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        let tombstones = db
            .open_tree(TOMBSTONES_TREE)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;

        Ok(Self {
            inner: Arc::new(Inner {
                db,
                agents,
                did_index,
                aliases,
                tombstones,
                write_lock: Mutex::new(()),
            }),
        })
    }

    pub async fn register_agent(
        &self,
        alias: &str,
        identity: AgentIdentity,
        policy: crate::record::AgentPolicy,
        first_binding: RuntimeBindingV1,
    ) -> Result<()> {
        self.register_agent_with_display_name(alias, identity, policy, first_binding, None)
            .await
    }

    pub async fn register_agent_with_display_name(
        &self,
        alias: &str,
        identity: AgentIdentity,
        policy: crate::record::AgentPolicy,
        first_binding: RuntimeBindingV1,
        display_name: Option<String>,
    ) -> Result<()> {
        let _guard = self.inner.write_lock.lock().await;

        if self.read_meta(alias)?.is_some() {
            return Err(RegistryError::AlreadyExists {
                alias: alias.to_string(),
            });
        }
        if let Some(existing_alias) = self.read_did_index(&identity.did)? {
            return Err(RegistryError::DidAlreadyExists {
                did: identity.did.clone(),
                alias: existing_alias,
            });
        }

        let now = chrono::Utc::now().to_rfc3339();
        let record = AgentRecord {
            identity: identity.clone(),
            bindings: vec![],
            policy,
            display_name,
            created_at: Some(now.clone()),
            updated_at: Some(now),
            scope: crate::record::RecordScope::Local,
        };

        self.write_meta(alias, &record)?;
        self.write_binding(alias, &first_binding)?;
        self.write_did_index(&identity.did, alias)?;
        self.write_alias(alias)?;
        self.delete_tombstone(alias)?;
        self.flush()?;
        Ok(())
    }

    pub async fn get_agent(&self, alias: &str) -> Result<Option<AgentRecord>> {
        let Some(mut record) = self.read_meta(alias)? else {
            return Ok(None);
        };
        record.bindings = self.read_bindings(alias)?;
        Ok(Some(record))
    }

    pub async fn get_agent_by_did(&self, did: &str) -> Result<Option<AgentRecord>> {
        let Some(alias) = self.read_did_index(did)? else {
            return Ok(None);
        };
        self.get_agent(&alias).await
    }

    pub async fn list_agents(&self) -> Result<Vec<AgentRecord>> {
        let aliases = self.list_aliases()?;
        let mut out = Vec::with_capacity(aliases.len());
        for alias in aliases {
            if let Some(record) = self.get_agent(&alias).await? {
                out.push(record);
            }
        }
        Ok(out)
    }

    pub async fn unregister_agent(&self, alias: &str) -> Result<bool> {
        let _guard = self.inner.write_lock.lock().await;

        let Some(record) = self.read_meta(alias)? else {
            self.write_tombstone(alias)?;
            self.flush()?;
            return Ok(false);
        };

        let bindings = self.read_bindings(alias)?;
        for binding in &bindings {
            self.delete_binding(alias, &binding.id)?;
        }
        self.delete_meta(alias)?;
        self.delete_did_index(&record.identity.did)?;
        self.delete_alias(alias)?;
        self.write_tombstone(alias)?;
        self.flush()?;
        Ok(true)
    }

    pub async fn is_tombstoned(&self, alias: &str) -> Result<bool> {
        self.read_tombstone(alias)
    }

    pub async fn add_binding(&self, alias: &str, binding: RuntimeBindingV1) -> Result<()> {
        let _guard = self.inner.write_lock.lock().await;

        let mut record = self
            .read_meta(alias)?
            .ok_or_else(|| RegistryError::NotFound {
                alias: alias.to_string(),
            })?;

        self.write_binding(alias, &binding)?;
        record.updated_at = Some(chrono::Utc::now().to_rfc3339());
        self.write_meta(alias, &record)?;
        self.flush()?;
        Ok(())
    }

    pub async fn remove_binding(&self, alias: &str, binding_id: &str) -> Result<bool> {
        let _guard = self.inner.write_lock.lock().await;

        let mut record = self
            .read_meta(alias)?
            .ok_or_else(|| RegistryError::NotFound {
                alias: alias.to_string(),
            })?;

        let key = binding_key(alias, binding_id);
        let existed = self
            .inner
            .agents
            .remove(key.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?
            .is_some();

        if existed {
            record.updated_at = Some(chrono::Utc::now().to_rfc3339());
            self.write_meta(alias, &record)?;
            self.flush()?;
        }
        Ok(existed)
    }

    pub async fn set_policy(&self, alias: &str, policy: crate::record::AgentPolicy) -> Result<()> {
        let _guard = self.inner.write_lock.lock().await;

        let mut record = self
            .read_meta(alias)?
            .ok_or_else(|| RegistryError::NotFound {
                alias: alias.to_string(),
            })?;

        record.policy = policy;
        record.updated_at = Some(chrono::Utc::now().to_rfc3339());
        self.write_meta(alias, &record)?;
        self.flush()?;
        Ok(())
    }

    pub async fn set_option(
        &self,
        alias: &str,
        harness: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<()> {
        let _guard = self.inner.write_lock.lock().await;

        let mut bindings = self.read_bindings(alias)?;
        let target_idx = bindings
            .iter()
            .enumerate()
            .filter(|(_, b)| b.harness == harness)
            .max_by(|(_, a), (_, b)| a.last_active.cmp(&b.last_active))
            .map(|(i, _)| i)
            .ok_or_else(|| RegistryError::NoBindingForHarness {
                alias: alias.to_string(),
                harness: harness.to_string(),
            })?;

        let binding = &mut bindings[target_idx];
        if !binding.options.is_object() {
            binding.options = serde_json::Value::Object(serde_json::Map::new());
        }
        if let Some(map) = binding.options.as_object_mut() {
            map.insert(key.to_string(), value);
        }
        let updated = binding.clone();

        self.write_binding(alias, &updated)?;

        if let Some(mut record) = self.read_meta(alias)? {
            record.updated_at = Some(chrono::Utc::now().to_rfc3339());
            self.write_meta(alias, &record)?;
        }
        self.flush()?;
        Ok(())
    }

    pub async fn touch_binding(&self, alias: &str, binding_id: &str) -> Result<String> {
        let _guard = self.inner.write_lock.lock().await;

        let mut bindings = self.read_bindings(alias)?;
        let target_idx = bindings
            .iter()
            .position(|binding| binding.id == binding_id)
            .ok_or_else(|| RegistryError::NoBindings {
                alias: alias.to_string(),
            })?;
        let touched_at = chrono::Utc::now().to_rfc3339();
        bindings[target_idx].last_active = Some(touched_at.clone());
        let updated = bindings[target_idx].clone();
        self.write_binding(alias, &updated)?;

        if let Some(mut record) = self.read_meta(alias)? {
            record.updated_at = Some(touched_at.clone());
            self.write_meta(alias, &record)?;
        }
        self.flush()?;
        Ok(touched_at)
    }

    pub async fn resolve_target(
        &self,
        alias: &str,
        preferred_harness: Option<&str>,
    ) -> Result<ResolvedTarget> {
        let record = self
            .get_agent(alias)
            .await?
            .ok_or_else(|| RegistryError::NotFound {
                alias: alias.to_string(),
            })?;

        let binding =
            match preferred_harness {
                Some(h) => record.most_recent_binding_for(h).cloned().ok_or_else(|| {
                    RegistryError::NoBindingForHarness {
                        alias: alias.to_string(),
                        harness: h.to_string(),
                    }
                })?,
                None => record.most_recent_binding().cloned().ok_or_else(|| {
                    RegistryError::NoBindings {
                        alias: alias.to_string(),
                    }
                })?,
            };

        Ok(ResolvedTarget {
            identity: record.identity,
            binding,
        })
    }

    // ---------- private sled helpers ----------

    fn read_meta(&self, alias: &str) -> Result<Option<AgentRecord>> {
        let key = meta_key(alias);
        let bytes = self
            .inner
            .agents
            .get(key.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        match bytes {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    fn write_meta(&self, alias: &str, record: &AgentRecord) -> Result<()> {
        // Persist meta WITHOUT the bindings vector — bindings live in their
        // own keyspace under `binding/<alias>/<binding_id>`.
        let mut meta_only = record.clone();
        meta_only.bindings.clear();
        let bytes = serde_json::to_vec(&meta_only)?;
        let key = meta_key(alias);
        self.inner
            .agents
            .insert(key.as_bytes(), bytes)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn delete_meta(&self, alias: &str) -> Result<()> {
        let key = meta_key(alias);
        self.inner
            .agents
            .remove(key.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn read_bindings(&self, alias: &str) -> Result<Vec<RuntimeBindingV1>> {
        let prefix = binding_prefix(alias);
        let mut out = Vec::new();
        for kv in self.inner.agents.scan_prefix(prefix.as_bytes()) {
            let (_key, value) = kv.map_err(|e| RegistryError::Storage(e.to_string()))?;
            let binding: RuntimeBindingV1 = serde_json::from_slice(&value)?;
            out.push(binding);
        }
        Ok(out)
    }

    fn write_binding(&self, alias: &str, binding: &RuntimeBindingV1) -> Result<()> {
        let bytes = serde_json::to_vec(binding)?;
        let key = binding_key(alias, &binding.id);
        self.inner
            .agents
            .insert(key.as_bytes(), bytes)
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn delete_binding(&self, alias: &str, binding_id: &str) -> Result<()> {
        let key = binding_key(alias, binding_id);
        self.inner
            .agents
            .remove(key.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn read_did_index(&self, did: &str) -> Result<Option<String>> {
        let bytes = self
            .inner
            .did_index
            .get(did.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        match bytes {
            Some(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            None => Ok(None),
        }
    }

    fn write_did_index(&self, did: &str, alias: &str) -> Result<()> {
        self.inner
            .did_index
            .insert(did.as_bytes(), alias.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn delete_did_index(&self, did: &str) -> Result<()> {
        self.inner
            .did_index
            .remove(did.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn list_aliases(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for kv in self.inner.aliases.iter() {
            let (key, _) = kv.map_err(|e| RegistryError::Storage(e.to_string()))?;
            out.push(String::from_utf8_lossy(&key).into_owned());
        }
        out.sort();
        Ok(out)
    }

    fn write_alias(&self, alias: &str) -> Result<()> {
        self.inner
            .aliases
            .insert(alias.as_bytes(), &[])
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn write_tombstone(&self, alias: &str) -> Result<()> {
        self.inner
            .tombstones
            .insert(alias.as_bytes(), chrono::Utc::now().to_rfc3339().as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn read_tombstone(&self, alias: &str) -> Result<bool> {
        self.inner
            .tombstones
            .contains_key(alias.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))
    }

    fn delete_tombstone(&self, alias: &str) -> Result<()> {
        self.inner
            .tombstones
            .remove(alias.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn delete_alias(&self, alias: &str) -> Result<()> {
        self.inner
            .aliases
            .remove(alias.as_bytes())
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }

    fn flush(&self) -> Result<()> {
        self.inner
            .db
            .flush()
            .map_err(|e| RegistryError::Storage(e.to_string()))?;
        Ok(())
    }
}

fn meta_key(alias: &str) -> String {
    format!("meta/{alias}")
}

fn binding_prefix(alias: &str) -> String {
    format!("binding/{alias}/")
}

fn binding_key(alias: &str, binding_id: &str) -> String {
    format!("binding/{alias}/{binding_id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentswarm_runtime::identity::AgentIdentity;

    fn binding(identity: &AgentIdentity, id: &str) -> RuntimeBindingV1 {
        RuntimeBindingV1 {
            id: id.to_string(),
            agent_id: identity.id.clone(),
            agent_did: identity.did.clone(),
            harness: "opencode".to_string(),
            external_id: format!("ses_{id}"),
            model: None,
            workspace: None,
            options: serde_json::Value::Null,
            last_active: None,
            workload: None,
            delegation: None,
            metadata: serde_json::Value::Null,
        }
    }

    #[tokio::test]
    async fn register_agent_fails_closed_on_alias_did_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let registry = AgentRegistry::open(dir.path()).await.unwrap();
        let original =
            AgentIdentity::new("runtime-implementer", "did:p2p:original", "peer-original");
        let replacement =
            AgentIdentity::new("runtime-implementer", "did:p2p:replacement", "peer-replacement");

        registry
            .register_agent(
                "runtime-implementer",
                original.clone(),
                crate::record::AgentPolicy::default(),
                binding(&original, "original"),
            )
            .await
            .unwrap();

        let error = registry
            .register_agent(
                "runtime-implementer",
                replacement.clone(),
                crate::record::AgentPolicy::default(),
                binding(&replacement, "replacement"),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            RegistryError::AlreadyExists {
                alias
            } if alias == "runtime-implementer"
        ));

        let fetched = registry
            .get_agent("runtime-implementer")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fetched.identity.did, "did:p2p:original");
        assert_eq!(fetched.bindings.len(), 1);
        assert_eq!(fetched.bindings[0].external_id, "ses_original");
    }

    #[tokio::test]
    async fn unregister_writes_tombstone_and_explicit_register_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let registry = AgentRegistry::open(dir.path()).await.unwrap();
        let identity = AgentIdentity::new("docs-operator", "did:p2p:docs", "peer-docs");

        registry
            .register_agent(
                "docs-operator",
                identity.clone(),
                crate::record::AgentPolicy::default(),
                binding(&identity, "docs"),
            )
            .await
            .unwrap();
        assert!(!registry.is_tombstoned("docs-operator").await.unwrap());

        assert!(registry.unregister_agent("docs-operator").await.unwrap());
        assert!(registry.is_tombstoned("docs-operator").await.unwrap());
        assert!(registry.get_agent("docs-operator").await.unwrap().is_none());

        registry
            .register_agent(
                "docs-operator",
                identity.clone(),
                crate::record::AgentPolicy::default(),
                binding(&identity, "docs-returned"),
            )
            .await
            .unwrap();
        assert!(!registry.is_tombstoned("docs-operator").await.unwrap());
        let fetched = registry.get_agent("docs-operator").await.unwrap().unwrap();
        assert_eq!(fetched.bindings[0].external_id, "ses_docs-returned");
    }
}
