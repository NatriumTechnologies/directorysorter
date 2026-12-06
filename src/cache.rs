use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::heuristic::Classification;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ClassificationCache {
    entries: HashMap<String, Classification>,
}

impl ClassificationCache {
    pub fn load() -> Self {
        let path = AppConfig::cache_path();
        if !path.exists() {
            return Self::default();
        }
        fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn make_key(namespace: &str, fingerprint: &str) -> String {
        format!("{}::{}", namespace, fingerprint)
    }

    pub fn get(&self, namespace: &str, fingerprint: &str) -> Option<&Classification> {
        let key = Self::make_key(namespace, fingerprint);
        self.entries.get(&key)
    }

    pub fn insert(&mut self, namespace: &str, fingerprint: &str, value: Classification) {
        let key = Self::make_key(namespace, fingerprint);
        self.entries.insert(key, value);
    }

    pub fn save(&self) -> Result<()> {
        let path = AppConfig::cache_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let data = serde_json::to_string_pretty(self)?;
        fs::write(&tmp, data)?;
        fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn clear() -> Result<PathBuf> {
        let path = AppConfig::cache_path();
        if path.exists() {
            fs::remove_file(&path)?;
        }
        Ok(path)
    }
}
