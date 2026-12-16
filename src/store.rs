use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Lightweight JSON-backed key-value store for plugins to persist refreshed tokens/cookies/state.
#[derive(Debug, Clone)]
pub struct KvStore {
    path: PathBuf,
    data: Arc<Mutex<HashMap<String, String>>>,
}

impl KvStore {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("failed to create data dir: {}", data_dir.display()))?;
        let path = data_dir.join("store.json");
        let map = if path.exists() {
            let content = std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read store: {}", path.display()))?;
            serde_json::from_str(&content).unwrap_or_default()
        } else {
            HashMap::new()
        };
        Ok(Self {
            path,
            data: Arc::new(Mutex::new(map)),
        })
    }

    pub fn get(&self, namespace: &str, key: &str) -> Option<String> {
        let full_key = format!("{namespace}:{key}");
        self.data.lock().ok()?.get(&full_key).cloned()
    }

    pub fn set(&self, namespace: &str, key: &str, value: String) -> Result<()> {
        let full_key = format!("{namespace}:{key}");
        let snapshot = {
            let mut guard = self.data.lock().expect("store mutex poisoned");
            guard.insert(full_key, value);
            guard.clone()
        };
        self.persist(&snapshot)
    }

    pub fn delete(&self, namespace: &str, key: &str) -> Result<()> {
        let full_key = format!("{namespace}:{key}");
        let snapshot = {
            let mut guard = self.data.lock().expect("store mutex poisoned");
            guard.remove(&full_key);
            guard.clone()
        };
        self.persist(&snapshot)
    }

    fn persist(&self, snapshot: &HashMap<String, String>) -> Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        let serialized = serde_json::to_string_pretty(snapshot)?;
        std::fs::write(&tmp, serialized)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}
