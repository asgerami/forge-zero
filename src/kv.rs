//! Persistent string key-value store (v0.2).
//!
//! Storage location, in order:
//!   1. `$FORGE_KV_PATH` if set (used by tests for hermeticity).
//!   2. `<cwd>/.forge/kv.json` otherwise. The `.forge/` directory is
//!      created on first save.
//!
//! Format is a plain JSON object, `{"key": "value", ...}`, keys sorted
//! (BTreeMap) so diffs are stable. Values are strings only.
//!
//! The sandbox uses this store only when persistent KV is explicitly
//! enabled (`forge run --persistent-kv` or `FORGE_PERSISTENT_KV=1`);
//! by default sandbox KV is in-memory and tests stay hermetic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct KvStore {
    path: PathBuf,
    map: BTreeMap<String, String>,
}

impl KvStore {
    /// Resolve the persistent store path (see module docs).
    pub fn default_path() -> PathBuf {
        if let Ok(p) = std::env::var("FORGE_KV_PATH") {
            if !p.is_empty() {
                return PathBuf::from(p);
            }
        }
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".forge")
            .join("kv.json")
    }

    /// Load the store at `path`, or start empty if the file does not exist.
    pub fn open_path(path: &Path) -> Result<Self, String> {
        let map = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str::<BTreeMap<String, String>>(&text)
                .map_err(|e| format!("cannot parse KV file {}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(format!("cannot read KV file {}: {e}", path.display())),
        };
        Ok(Self {
            path: path.to_path_buf(),
            map,
        })
    }

    /// Load the store at the default path.
    pub fn open() -> Result<Self, String> {
        Self::open_path(&Self::default_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(|v| v.as_str())
    }

    /// Set a key and persist immediately, so a crash after `set`
    /// does not lose the write.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        self.map.insert(key.to_string(), value.to_string());
        self.save()
    }

    /// Replace the whole map (used by the sandbox to flush its
    /// in-memory string KV back to disk) and persist.
    pub fn replace_all(&mut self, map: &BTreeMap<String, String>) -> Result<(), String> {
        self.map = map.clone();
        self.save()
    }

    pub fn list(&self) -> Vec<(String, String)> {
        self.map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Write the store to disk atomically-ish: write a temp file in
    /// the same directory, then rename over the real file.
    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
        }
        let text = serde_json::to_string_pretty(&self.map)
            .map_err(|e| format!("cannot serialize KV: {e}"))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            format!(
                "cannot rename {} to {}: {e}",
                tmp.display(),
                self.path.display()
            )
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!("forge-zero-kv-test-{name}.json"));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn save_load_roundtrip_across_instances() {
        let path = tmp_path("roundtrip");
        {
            let mut s = KvStore::open_path(&path).unwrap();
            s.set("hello", "world").unwrap();
            s.set("answer", "42").unwrap();
            assert_eq!(s.get("hello"), Some("world"));
        }
        // A second instance, like a second process, sees the data.
        let s2 = KvStore::open_path(&path).unwrap();
        assert_eq!(s2.get("hello"), Some("world"));
        assert_eq!(s2.get("answer"), Some("42"));
        assert_eq!(s2.get("missing"), None);
        assert_eq!(s2.len(), 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_file_starts_empty_and_bad_json_errors() {
        let path = tmp_path("missing");
        let s = KvStore::open_path(&path).unwrap();
        assert!(s.is_empty());
        std::fs::write(&path, "{not json").unwrap();
        assert!(KvStore::open_path(&path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn default_path_honours_env() {
        std::env::set_var("FORGE_KV_PATH", "/tmp/forge-zero-kv-env-test.json");
        assert_eq!(
            KvStore::default_path(),
            PathBuf::from("/tmp/forge-zero-kv-env-test.json")
        );
        std::env::remove_var("FORGE_KV_PATH");
    }
}
