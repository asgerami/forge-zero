//! Capability manifest (v0.5).
//!
//! A JSON file a run may be given with `--caps caps.json`:
//! ```json
//! {
//!   "fs": {"allowed_dir": "./guest-data", "read": true, "write": true},
//!   "network": {"allowed_hosts": ["example.com"]},
//!   "env": {"allowed": ["FORGE_MODE"]}
//! }
//! ```
//! Every section is optional. Anything not listed is denied:
//! no manifest means no filesystem, no network, no env — the
//! behaviour of v0.4 and earlier.
//!
//! Network in v0.5: `host.http_fetch` exists and enforces the
//! allow-list, but it only speaks plain `http://` (no TLS, no
//! dependencies). A guest asking for a host that is not listed
//! gets -1; asking for `https://` gets -2. A full HTTPS fetch
//! is deferred to v0.6.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Caps {
    pub fs: Option<FsCaps>,
    pub network: Option<NetworkCaps>,
    pub env: Option<EnvCaps>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct FsCaps {
    pub allowed_dir: Option<PathBuf>,
    pub read: bool,
    pub write: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct NetworkCaps {
    pub allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct EnvCaps {
    pub allowed: Vec<String>,
}

impl Caps {
    pub fn load(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read caps file {path}: {e}"))?;
        Self::load_json(&text)
    }

    pub fn load_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| format!("cannot parse caps: {e}"))
    }

    pub fn fs_read_allowed(&self) -> bool {
        self.fs.as_ref().map(|f| f.read).unwrap_or(false)
    }

    pub fn fs_write_allowed(&self) -> bool {
        self.fs.as_ref().map(|f| f.write).unwrap_or(false)
    }

    pub fn env_allowed(&self, name: &str) -> bool {
        self.env
            .as_ref()
            .map(|e| e.allowed.iter().any(|n| n == name))
            .unwrap_or(false)
    }

    pub fn host_allowed(&self, host: &str) -> bool {
        let host = host.strip_prefix("www.").unwrap_or(host);
        self.network
            .as_ref()
            .map(|n| {
                n.allowed_hosts.iter().any(|h| {
                    let h = h.strip_prefix("www.").unwrap_or(h);
                    h.eq_ignore_ascii_case(host)
                })
            })
            .unwrap_or(false)
    }

    /// Canonical allowed directory, if fs is configured. Errors
    /// when the directory does not exist, so a typo fails loudly
    /// at run start instead of silently denying every access.
    pub fn allowed_dir_canonical(&self) -> Result<Option<PathBuf>, String> {
        match &self.fs {
            Some(f) => match &f.allowed_dir {
                Some(d) => std::fs::canonicalize(d).map(Some).map_err(|e| {
                    format!("caps fs allowed_dir {} does not exist: {e}", d.display())
                }),
                None => Ok(None),
            },
            None => Ok(None),
        }
    }
}

/// Resolve a guest-supplied relative path against the canonical
/// allowed directory. Rejects absolute paths and any `..` that
/// would escape the directory, lexically and by canonicalizing
/// the deepest part of the path that exists, so a symlink inside
/// the dir (to a directory or a missing file outside it) cannot
/// smuggle a read or a write outside it either.
pub fn resolve_fs_path(base: &Path, guest_path: &str) -> Result<PathBuf, String> {
    if guest_path.is_empty() || guest_path.contains('\0') {
        return Err("empty fs path".to_string());
    }
    if Path::new(guest_path).is_absolute() {
        return Err(format!("absolute fs path denied: {guest_path}"));
    }
    let mut rel = PathBuf::new();
    for comp in Path::new(guest_path).components() {
        match comp {
            Component::Normal(c) => rel.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                if !rel.pop() {
                    return Err(format!("fs path escapes allowed dir: {guest_path}"));
                }
            }
            _ => return Err(format!("fs path denied: {guest_path}")),
        }
    }
    if rel.as_os_str().is_empty() {
        return Err("fs path is the allowed dir itself".to_string());
    }
    let joined = base.join(&rel);
    let escapes = || format!("fs path escapes allowed dir: {guest_path}");
    // Walk up to the deepest entry that is really on disk.
    // `symlink_metadata` does not follow a final symlink, so a
    // dangling link counts as present here (and then fails to
    // canonicalize below) rather than being mistaken for a
    // free name. `base` exists, so the walk always stops.
    let mut existing = joined.as_path();
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent().ok_or_else(escapes)?;
            }
            Err(_) => return Err(escapes()),
        }
    }
    // Resolve every symlink in the part that exists and check it
    // is still inside the allowed dir. The rest of the path does
    // not exist yet, so a caller creating it creates plain
    // directories under a checked parent.
    let canon = std::fs::canonicalize(existing).map_err(|_| escapes())?;
    if !canon.starts_with(base) {
        return Err(escapes());
    }
    let rest = joined.strip_prefix(existing).map_err(|_| escapes())?;
    Ok(if rest.as_os_str().is_empty() {
        canon
    } else {
        canon.join(rest)
    })
}

/// True when `path` resolves to a location inside `base`.
/// `fs_write` uses it after creating parent directories, so a
/// symlink swapped in between the check and the write is caught.
pub fn is_inside(base: &Path, path: &Path) -> bool {
    std::fs::canonicalize(path)
        .map(|p| p.starts_with(base))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_caps_deny_everything() {
        let c = Caps::default();
        assert!(!c.fs_read_allowed());
        assert!(!c.fs_write_allowed());
        assert!(!c.env_allowed("HOME"));
        assert!(!c.host_allowed("example.com"));
    }

    #[test]
    fn parse_caps_json() {
        let c = Caps::load_json(
            r#"{"fs": {"allowed_dir": "./guest-data", "read": true, "write": true},
                "network": {"allowed_hosts": ["example.com"]},
                "env": {"allowed": ["FORGE_MODE"]}}"#,
        )
        .unwrap();
        assert!(c.fs_read_allowed());
        assert!(c.fs_write_allowed());
        assert!(c.env_allowed("FORGE_MODE"));
        assert!(!c.env_allowed("HOME"));
        assert!(c.host_allowed("example.com"));
        assert!(c.host_allowed("www.example.com"));
        assert!(!c.host_allowed("evil.com"));
    }

    #[test]
    fn fs_path_resolution() {
        let base = std::env::temp_dir().join("forge-zero-caps-test-base");
        let _ = std::fs::create_dir_all(&base);
        let base = std::fs::canonicalize(&base).unwrap();
        assert!(resolve_fs_path(&base, "a/b.txt")
            .unwrap()
            .starts_with(&base));
        assert!(resolve_fs_path(&base, "a/../b.txt").is_ok());
        assert!(resolve_fs_path(&base, "../escape.txt").is_err());
        assert!(resolve_fs_path(&base, "/etc/passwd").is_err());
        assert!(resolve_fs_path(&base, "a/../../escape.txt").is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Regression: a symlink in the allowed dir must not let a
    /// path escape when the rest of the path does not exist yet,
    /// nor when the link itself points at a missing file.
    #[cfg(unix)]
    #[test]
    fn fs_path_symlink_escapes_denied() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join("forge-zero-caps-symlink");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("allowed/sub")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        let root = std::fs::canonicalize(&root).unwrap();
        let base = root.join("allowed");
        symlink(root.join("outside"), base.join("link")).unwrap();
        symlink(root.join("outside/missing.txt"), base.join("dangling")).unwrap();
        symlink(base.join("sub"), base.join("inner")).unwrap();

        // Through a link to a directory outside, existing or not.
        assert!(resolve_fs_path(&base, "link").is_err());
        assert!(resolve_fs_path(&base, "link/x.txt").is_err());
        assert!(resolve_fs_path(&base, "link/new/x.txt").is_err());
        assert!(resolve_fs_path(&base, "link/a/b/c/x.txt").is_err());
        // A dangling link to a file outside.
        assert!(resolve_fs_path(&base, "dangling").is_err());
        // A link that stays inside is still fine, and resolves to
        // the real location.
        assert_eq!(
            resolve_fs_path(&base, "inner/new/x.txt").unwrap(),
            base.join("sub/new/x.txt")
        );
        assert_eq!(
            resolve_fs_path(&base, "fresh/dir/x.txt").unwrap(),
            base.join("fresh/dir/x.txt")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
