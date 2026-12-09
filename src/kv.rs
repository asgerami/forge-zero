//! Persistent key-value store (v0.2 strings, v0.4 numbers).
//!
//! Storage location, in order:
//!   1. `$FORGE_KV_PATH` if set (used by tests for hermeticity).
//!   2. `<cwd>/.forge/kv.json` otherwise. The `.forge/` directory is
//!      created on first save.
//!
//! Format is a plain JSON object with two sections, keys sorted
//! (BTreeMap) so diffs are stable:
//!   `{"numbers": {"3": 99}, "strings": {"hello": "world"}}`
//! Numbers are stored as JSON numbers under string keys (JSON
//! object keys are always strings).
//!
//! Migration: v0.2/v0.3 files were a flat `{"key": "value"}` object
//! of strings only. Those load as the strings section with an
//! empty numbers section, and are rewritten in the new format on
//! the next save. A file that is neither the old nor the new format
//! is an error, not silently emptied.
//!
//! The sandbox uses this store only when persistent KV is explicitly
//! enabled (`forge run --persistent-kv` or `FORGE_PERSISTENT_KV=1`);
//! by default sandbox KV is in-memory and tests stay hermetic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The store's contents: (string pairs, numeric pairs).
type KvData = (BTreeMap<String, String>, BTreeMap<i32, i32>);

pub struct KvStore {
    path: PathBuf,
    map: BTreeMap<String, String>,
    num_map: BTreeMap<i32, i32>,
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
        let (map, num_map) = match std::fs::read_to_string(path) {
            Ok(text) => parse_kv_text(&text, path)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (BTreeMap::new(), BTreeMap::new())
            }
            Err(e) => return Err(format!("cannot read KV file {}: {e}", path.display())),
        };
        Ok(Self {
            path: path.to_path_buf(),
            map,
            num_map,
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

    /// Replace the whole string map (used by the sandbox to flush its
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
        self.map.is_empty() && self.num_map.is_empty()
    }

    // -- numeric KV (v0.4) -------------------------------------------------

    pub fn get_num(&self, key: i32) -> Option<i32> {
        self.num_map.get(&key).copied()
    }

    /// Set a numeric pair and persist immediately.
    pub fn set_num(&mut self, key: i32, value: i32) -> Result<(), String> {
        self.num_map.insert(key, value);
        self.save()
    }

    /// Replace the whole numeric map (sandbox flush) and persist.
    pub fn replace_num_all(&mut self, map: &BTreeMap<i32, i32>) -> Result<(), String> {
        self.num_map = map.clone();
        self.save()
    }

    pub fn list_num(&self) -> Vec<(i32, i32)> {
        self.num_map.iter().map(|(k, v)| (*k, *v)).collect()
    }

    pub fn len_num(&self) -> usize {
        self.num_map.len()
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
        let text = serde_json::to_string_pretty(&self.to_json())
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

    fn to_json(&self) -> serde_json::Value {
        let mut numbers = serde_json::Map::new();
        for (k, v) in &self.num_map {
            numbers.insert(k.to_string(), serde_json::Value::from(*v));
        }
        let mut strings = serde_json::Map::new();
        for (k, v) in &self.map {
            strings.insert(k.clone(), serde_json::Value::from(v.clone()));
        }
        serde_json::json!({"numbers": numbers, "strings": strings})
    }
}

/// Parse KV file text, handling both the v0.4 two-section format
/// and the v0.2/v0.3 flat string-object format.
fn parse_kv_text(text: &str, path: &Path) -> Result<KvData, String> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("cannot parse KV file {}: {e}", path.display()))?;
    let obj = value
        .as_object()
        .ok_or_else(|| format!("KV file {} is not a JSON object", path.display()))?;
    // New format: {"numbers": {...}, "strings": {...}}.
    if obj.contains_key("numbers") || obj.contains_key("strings") {
        let mut strings = BTreeMap::new();
        let mut numbers = BTreeMap::new();
        if let Some(s) = obj.get("strings") {
            let m: BTreeMap<String, String> = serde_json::from_value(s.clone())
                .map_err(|e| format!("KV file {}: bad strings section: {e}", path.display()))?;
            strings = m;
        }
        if let Some(n) = obj.get("numbers") {
            let m: BTreeMap<String, i64> = serde_json::from_value(n.clone())
                .map_err(|e| format!("KV file {}: bad numbers section: {e}", path.display()))?;
            for (k, v) in m {
                let key: i32 = k
                    .parse()
                    .map_err(|_| format!("KV file {}: bad numeric key {k:?}", path.display()))?;
                let val: i32 = i32::try_from(v).map_err(|_| {
                    format!(
                        "KV file {}: numeric value {v} out of i32 range",
                        path.display()
                    )
                })?;
                numbers.insert(key, val);
            }
        }
        return Ok((strings, numbers));
    }
    // Old format: flat {"key": "value"} strings only. Any
    // non-string value here is a corrupt file, not the new format.
    let strings: BTreeMap<String, String> = serde_json::from_value(value)
        .map_err(|e| format!("cannot parse KV file {}: {e}", path.display()))?;
    Ok((strings, BTreeMap::new()))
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
    fn numeric_roundtrip_across_instances() {
        let path = tmp_path("num-roundtrip");
        {
            let mut s = KvStore::open_path(&path).unwrap();
            s.set_num(3, 99).unwrap();
            s.set_num(-7, -1).unwrap();
            s.set("hello", "world").unwrap();
            assert_eq!(s.get_num(3), Some(99));
        }
        let s2 = KvStore::open_path(&path).unwrap();
        assert_eq!(s2.get_num(3), Some(99));
        assert_eq!(s2.get_num(-7), Some(-1));
        assert_eq!(s2.get_num(4), None);
        assert_eq!(s2.get("hello"), Some("world"));
        assert_eq!(s2.list_num(), vec![(-7, -1), (3, 99)]);
        assert_eq!(s2.len_num(), 2);
        // The file on disk is the new two-section format.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"numbers\""), "{text}");
        assert!(text.contains("\"strings\""), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn old_flat_format_migrates_to_new_format() {
        let path = tmp_path("migrate");
        std::fs::write(&path, "{\"hello\": \"world\", \"n\": \"42\"}").unwrap();
        let mut s = KvStore::open_path(&path).unwrap();
        assert_eq!(s.get("hello"), Some("world"));
        assert_eq!(s.get_num(3), None);
        // Next save rewrites it in the new format; data survives.
        s.set_num(3, 99).unwrap();
        let s2 = KvStore::open_path(&path).unwrap();
        assert_eq!(s2.get("hello"), Some("world"));
        assert_eq!(s2.get_num(3), Some(99));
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
