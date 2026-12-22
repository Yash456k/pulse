//! HUD configuration: what lives on disk (`StoredConfig`, including the T3 bearer
//! token) versus what the webview is allowed to see (`PublicHudConfig`, no token).
//!
//! Persisted in the Pulse companion configuration directory
//! with an atomic temp-file + rename write.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::geometry::Edge;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WindowPos {
    pub x: i32,
    pub y: i32,
}

/// Everything persisted on disk. Never sent to the frontend as-is.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct StoredConfig {
    pub voice_shortcut: String,
    pub t3_base_url: String,
    pub t3_bearer_token: Option<String>,
    pub pinned_thread_id: Option<String>,
    #[serde(skip_serializing)]
    pub dock_anchor: Option<String>,
    pub edge: Edge,
    pub window_pos: Option<WindowPos>,
}

impl Default for StoredConfig {
    fn default() -> Self {
        Self {
            voice_shortcut: if cfg!(windows) { "Ctrl+Alt" } else { "F8" }.into(),
            t3_base_url: String::new(),
            t3_bearer_token: None,
            pinned_thread_id: None,
            dock_anchor: None,
            edge: Edge::Bottom,
            window_pos: None,
        }
    }
}

/// What `hud:config` and `get_initial_state` expose: the token is reduced to `paired`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublicHudConfig {
    pub t3_base_url: String,
    pub pinned_thread_id: Option<String>,
    pub edge: Edge,
    pub window_pos: Option<WindowPos>,
    pub paired: bool,
}

/// The connection parameters the T3 loop restarts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct T3Conn {
    pub base_url: String,
    pub token: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfigChange {
    pub t3_changed: bool,
    pub any: bool,
}

/// True for `localhost`, `127.0.0.0/8`, `::1`, and IPv4-mapped loopback addresses.
pub fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => false,
    }
}

fn has_non_port_colon_prefix(raw: &str) -> bool {
    if raw.starts_with('[') {
        return false;
    }
    let authority = raw.split(['/', '?', '#']).next().unwrap_or("");
    let Some((_, rest)) = authority.split_once(':') else {
        return false;
    };
    rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit())
}

/// Normalizes and validates a T3 server base URL.
///
/// - Accepts `https://` (and `wss://` mapped to `https://`) for any valid host.
/// - Accepts `http://` (and `ws://` mapped to `http://`) only for loopback hosts
///   (`localhost`, `127.0.0.0/8`, `[::1]`) so credentials are never sent in
///   cleartext over the network.
/// - When no scheme is provided, loopback hosts default to `http://` and remote
///   hosts default to `https://`.
/// - Rejects embedded credentials (`user:pass@host`) and drops path, query, and fragment.
pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a T3 server URL.".into());
    }
    if trimmed.chars().any(char::is_control) {
        return Err("The server URL contains invalid characters.".into());
    }
    let has_scheme = trimmed.contains("://");
    let mut url = if has_scheme {
        url::Url::parse(trimmed).map_err(|e| format!("Invalid URL \"{trimmed}\": {e}"))?
    } else {
        if has_non_port_colon_prefix(trimmed) {
            return Err(format!("Invalid URL \"{trimmed}\"."));
        }
        let probe = url::Url::parse(&format!("http://{trimmed}"))
            .map_err(|e| format!("Invalid URL \"{trimmed}\": {e}"))?;
        if is_loopback_host(&probe) {
            probe
        } else {
            url::Url::parse(&format!("https://{trimmed}"))
                .map_err(|e| format!("Invalid URL \"{trimmed}\": {e}"))?
        }
    };
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Remove any username or password from the server URL.".into());
    }
    if url.host().is_none() || url.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(format!("The URL \"{trimmed}\" has no host."));
    }
    let loopback = is_loopback_host(&url);
    if has_scheme {
        match url.scheme() {
            "https" => {}
            "wss" => url.set_scheme("https").map_err(|_| "Invalid URL scheme.".to_string())?,
            "http" => {
                if !loopback {
                    return Err(
                        "Use https:// for remote servers (http:// is only allowed for localhost, 127.0.0.1, or [::1])."
                            .into(),
                    );
                }
            }
            "ws" => {
                if !loopback {
                    return Err(
                        "Use wss:// or https:// for remote servers (ws:// is only allowed for localhost, 127.0.0.1, or [::1])."
                            .into(),
                    );
                }
                url.set_scheme("http").map_err(|_| "Invalid URL scheme.".to_string())?;
            }
            other => {
                return Err(format!("Unsupported URL scheme \"{other}\" (use https, or http for localhost)."));
            }
        }
    }
    url.set_query(None);
    url.set_fragment(None);
    url.set_path("");
    Ok(url.as_str().trim_end_matches('/').to_string())
}

impl StoredConfig {
    pub fn public(&self) -> PublicHudConfig {
        PublicHudConfig {
            t3_base_url: self.t3_base_url.clone(),
            pinned_thread_id: self.pinned_thread_id.clone(),
            edge: self.edge,
            window_pos: self.window_pos,
            paired: self.is_paired(),
        }
    }

    pub fn is_paired(&self) -> bool {
        self.t3_conn().token.is_some()
    }

    pub fn t3_conn(&self) -> T3Conn {
        let base_url = normalize_base_url(&self.t3_base_url).unwrap_or_default();
        let token = if base_url.is_empty() {
            None
        } else {
            self.t3_bearer_token.as_deref().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
        };
        T3Conn { base_url, token }
    }

    /// Repairs values a hand edit (or an older version) may have broken.
    pub fn sanitized(mut self) -> Self {
        self.t3_base_url = normalize_base_url(&self.t3_base_url).unwrap_or_default();
        if let Some(anchor) = self.dock_anchor.take() {
            self.edge = match anchor.as_str() {
                "top-center" | "top-right" => Edge::Top,
                _ => Edge::Bottom,
            };
        }
        self.pinned_thread_id = self.pinned_thread_id.filter(|s| !s.trim().is_empty());
        // Never keep an orphaned token without a valid server URL.
        self.t3_bearer_token = if self.t3_base_url.is_empty() {
            None
        } else {
            self.t3_bearer_token.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
        };
        self
    }
}

pub fn diff(before: &StoredConfig, after: &StoredConfig) -> ConfigChange {
    let t3_changed = before.t3_conn() != after.t3_conn();
    ConfigChange { t3_changed, any: before != after }
}

pub fn default_config_path() -> Option<PathBuf> {
    // Do not share ~/.config/pulse with PulseAudio.
    directories::ProjectDirs::from("com", "yash456k", "pulse-companion")
        .map(|dir| dir.config_dir().join("config.json"))
}

pub fn legacy_config_path() -> Option<PathBuf> {
    directories::ProjectDirs::from("com", "yash456k", "t3-pulse-hud")
        .map(|dir| dir.config_dir().join("config.json"))
}

fn load_default_from(path: Option<&Path>, legacy_path: Option<&Path>) -> StoredConfig {
    if let Some(p) = path {
        if p.exists() {
            return load_from(p);
        }
    }
    if let Some(legacy) = legacy_path {
        if legacy.exists() {
            let cfg = load_from(legacy);
            if let Some(p) = path {
                let _ = save_to(p, &cfg);
            }
            return cfg;
        }
    }
    StoredConfig::default()
}

/// Missing file: defaults. Unreadable or corrupt file: defaults, and the bad file is
/// kept next to it as `config.json.corrupt` so nothing is silently lost.
pub fn load_from(path: &Path) -> StoredConfig {
    match fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<StoredConfig>(&text) {
            Ok(cfg) => cfg.sanitized(),
            Err(e) => {
                eprintln!("pulse: config at {} is not valid JSON ({e}); using defaults", path.display());
                let _ = fs::copy(path, path.with_extension("json.corrupt"));
                StoredConfig::default()
            }
        },
        Err(_) => StoredConfig::default(),
    }
}

/// Atomic write: temp file in the same directory, fsync, rename over the target.
pub fn save_to(path: &Path, cfg: &StoredConfig) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| "The config path has no parent directory.".to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let json = serde_json::to_vec_pretty(cfg).map_err(|e| format!("Cannot encode the config: {e}"))?;
    let tmp = dir.join(format!(".config.json.tmp-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
    let result = (|| -> std::io::Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.open(&tmp)?;
        f.write_all(&json)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Cannot save {}: {e}", path.display()));
    }
    Ok(())
}

/// Shared, persisted config plus the watch channel the network loop restarts on.
pub struct ConfigStore {
    path: Option<PathBuf>,
    cfg: RwLock<StoredConfig>,
    t3_tx: watch::Sender<T3Conn>,
}

impl ConfigStore {
    pub fn load_default() -> Self {
        let path = default_config_path();
        let legacy = legacy_config_path();
        let cfg = load_default_from(path.as_deref(), legacy.as_deref());
        Self::new(path, cfg)
    }

    pub fn new(path: Option<PathBuf>, cfg: StoredConfig) -> Self {
        let cfg = cfg.sanitized();
        let (t3_tx, _) = watch::channel(cfg.t3_conn());
        Self { path, cfg: RwLock::new(cfg), t3_tx }
    }

    pub fn snapshot(&self) -> StoredConfig {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn public(&self) -> PublicHudConfig {
        self.snapshot().public()
    }

    /// Fires whenever the T3 base URL or token changes.
    pub fn subscribe_t3(&self) -> watch::Receiver<T3Conn> {
        self.t3_tx.subscribe()
    }

    /// Mutates under the lock, persists if anything changed, then notifies watchers.
    /// A failed save rolls the in-memory change back.
    pub fn update<F: FnOnce(&mut StoredConfig)>(&self, f: F) -> Result<(PublicHudConfig, ConfigChange), String> {
        let (public, change, t3_conn) = {
            let mut guard = self.cfg.write().unwrap_or_else(|e| e.into_inner());
            let before = guard.clone();
            f(&mut guard);
            // Never carry an existing bearer token across a server URL change or into an invalid URL.
            let before_origin = normalize_base_url(&before.t3_base_url).ok();
            let after_origin = normalize_base_url(&guard.t3_base_url).ok();
            match after_origin {
                Some(normalized) => {
                    guard.t3_base_url = normalized;
                    if before_origin.as_deref() != Some(guard.t3_base_url.as_str())
                        && before.t3_bearer_token.is_some()
                        && guard.t3_bearer_token == before.t3_bearer_token
                    {
                        guard.t3_bearer_token = None;
                    }
                }
                None => {
                    guard.t3_base_url.clear();
                    guard.t3_bearer_token = None;
                }
            }
            guard.t3_bearer_token = guard
                .t3_bearer_token
                .take()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            guard.pinned_thread_id = guard
                .pinned_thread_id
                .take()
                .filter(|s| !s.trim().is_empty());

            let change = diff(&before, &guard);
            if change.any {
                if let Some(path) = &self.path {
                    if let Err(e) = save_to(path, &guard) {
                        *guard = before;
                        return Err(e);
                    }
                }
            }
            (guard.public(), change, guard.t3_conn())
        };
        if change.t3_changed {
            self.t3_tx.send_replace(t3_conn);
        }
        Ok((public, change))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pulse-cfg-test-{name}-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn defaults_match_frontend_contract() {
        let c = StoredConfig::default();
        assert_eq!(c.t3_base_url, "");
        assert_eq!(c.voice_shortcut, if cfg!(windows) { "Ctrl+Alt" } else { "F8" });
        assert_eq!(c.edge, Edge::Bottom);
        assert!(!c.is_paired());
        assert!(!c.public().paired);
        assert_eq!(c.t3_conn(), T3Conn { base_url: String::new(), token: None });
    }

    #[test]
    fn public_config_never_contains_the_token() {
        let c = StoredConfig {
            t3_base_url: "https://server.example:3773".into(),
            t3_bearer_token: Some("secret-abc".into()),
            ..Default::default()
        };
        let json = serde_json::to_string(&c.public()).unwrap();
        assert!(!json.contains("secret-abc"));
        assert!(!json.contains("t3BearerToken"));
        assert!(!json.contains("tracksBaseUrl"));
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["paired"], true);
        for key in ["t3BaseUrl", "pinnedThreadId", "edge", "windowPos", "paired"] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        assert_eq!(v.as_object().unwrap().len(), 5);
    }

    #[test]
    fn stored_config_round_trips_camel_case_with_token() {
        let c = StoredConfig {
            voice_shortcut: "F8".into(),
            t3_base_url: "https://server.example:3773".into(),
            t3_bearer_token: Some("tok".into()),
            pinned_thread_id: Some("thr-1".into()),
            window_pos: Some(WindowPos { x: -10, y: 20 }),
            ..Default::default()
        };
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("\"t3BearerToken\":\"tok\""));
        assert!(json.contains("\"t3BaseUrl\":\"https://server.example:3773\""));
        assert!(json.contains("\"windowPos\":{\"x\":-10,\"y\":20}"));
        assert!(!json.contains("tracksBaseUrl"));
        let back: StoredConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn partial_and_old_files_fill_defaults_and_drop_tracks() {
        let c = serde_json::from_str::<StoredConfig>(
            r#"{"tracksBaseUrl":"https://legacy-tracks.example:9000","autoExpand":false,"unknownKey":1}"#,
        )
        .unwrap()
        .sanitized();
        assert_eq!(c.edge, Edge::Bottom);
        assert_eq!(c.t3_base_url, "");
        assert!(!c.is_paired());
        let v = serde_json::to_value(c).unwrap();
        assert!(v.get("tracksBaseUrl").is_none());
    }

    #[test]
    fn migrates_existing_configured_paired_users_and_old_anchors() {
        for (old, expected) in [
            ("top-center", Edge::Top),
            ("top-right", Edge::Top),
            ("bottom-center", Edge::Bottom),
            ("bottom-right", Edge::Bottom),
        ] {
            let old = serde_json::json!({
                "tracksBaseUrl": "https://legacy-tracks.example:9000",
                "t3BaseUrl": "https://server.example:3773/",
                "dockAnchor": old,
                "windowPos": {"x": -500, "y": 2},
                "t3BearerToken": "test-token",
                "autoExpand": true
            });
            let c = serde_json::from_value::<StoredConfig>(old).unwrap().sanitized();
            assert!(c.is_paired());
            assert_eq!(c.t3_base_url, "https://server.example:3773");
            assert_eq!(c.edge, expected);
            assert_eq!(c.window_pos, Some(WindowPos { x: -500, y: 2 }));
            let v = serde_json::to_value(c).unwrap();
            assert!(v.get("dockAnchor").is_none());
            assert!(v.get("autoExpand").is_none());
            assert!(v.get("tracksBaseUrl").is_none());
        }
    }

    #[test]
    fn ignores_old_drop_offset_while_retaining_monitor_and_pairing() {
        let c = serde_json::from_value::<StoredConfig>(serde_json::json!({
            "edge": "right",
            "edgeOffset": 350,
            "windowPos": {"x": -316, "y": 2},
            "t3BaseUrl": "http://127.0.0.1:3773",
            "t3BearerToken": "test-token"
        }))
        .unwrap()
        .sanitized();
        assert_eq!(c.edge, Edge::Right);
        assert!(c.is_paired());
        assert_eq!(c.t3_base_url, "http://127.0.0.1:3773");
        assert_eq!(c.window_pos, Some(WindowPos { x: -316, y: 2 }));
        assert!(serde_json::to_value(c.public()).unwrap().get("edgeOffset").is_none());
    }

    #[test]
    fn token_without_valid_base_url_is_never_paired() {
        for raw in [
            serde_json::json!({"t3BearerToken": "orphan"}),
            serde_json::json!({"t3BaseUrl": "", "t3BearerToken": "orphan"}),
            serde_json::json!({"t3BaseUrl": "http://remote.example:3773", "t3BearerToken": "orphan"}),
        ] {
            let c = serde_json::from_value::<StoredConfig>(raw).unwrap().sanitized();
            assert!(!c.is_paired());
            assert_eq!(c.t3_base_url, "");
            assert_eq!(c.t3_bearer_token, None);
            assert_eq!(c.t3_conn(), T3Conn { base_url: String::new(), token: None });
        }
    }

    #[test]
    fn normalize_base_url_cases() {
        assert_eq!(normalize_base_url(" https://server.example:3773/ ").unwrap(), "https://server.example:3773");
        assert_eq!(normalize_base_url("server.example:3773/path?x=1#y").unwrap(), "https://server.example:3773");
        assert_eq!(normalize_base_url("wss://server.example").unwrap(), "https://server.example");
        assert_eq!(normalize_base_url("http://127.0.0.1:3773").unwrap(), "http://127.0.0.1:3773");
        assert_eq!(normalize_base_url("http://localhost:3773/").unwrap(), "http://localhost:3773");
        assert_eq!(normalize_base_url("http://[::1]:3773/").unwrap(), "http://[::1]:3773");
        assert_eq!(normalize_base_url("ws://127.0.0.1:3773").unwrap(), "http://127.0.0.1:3773");
        assert_eq!(normalize_base_url("127.0.0.1:3773").unwrap(), "http://127.0.0.1:3773");
        assert_eq!(normalize_base_url("localhost:3773/pair").unwrap(), "http://localhost:3773");
        assert_eq!(normalize_base_url("[::1]:3773").unwrap(), "http://[::1]:3773");
        assert_eq!(normalize_base_url("https://localhost:3773").unwrap(), "https://localhost:3773");
        for bad in [
            "",
            "   ",
            "ftp://server.example",
            "http://server.example:3773",
            "http://10.0.0.2:3773",
            "ws://server.example:3773",
            "http://localhost.evil.example:3773",
            "https://user:pass@server.example:3773",
            "https://trusted.example@evil.example:3773",
            "file:/etc/passwd",
            "javascript:alert(1)",
            "https://",
        ] {
            assert!(normalize_base_url(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn atomic_save_and_load() {
        let dir = tmp_dir("save");
        let path = dir.join("nested").join("config.json");
        let c = StoredConfig {
            t3_base_url: "https://server.example:3773".into(),
            t3_bearer_token: Some("tok".into()),
            ..Default::default()
        };
        save_to(&path, &c).unwrap();
        assert_eq!(load_from(&path), c);
        // Overwrite works and leaves no temp files behind.
        let c2 = StoredConfig { edge: Edge::Right, ..c };
        save_to(&path, &c2).unwrap();
        assert_eq!(load_from(&path), c2);
        let names: Vec<_> = fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        fs::write(&path, "{not json").unwrap();
        assert_eq!(load_from(&path), StoredConfig::default());
        assert!(path.with_extension("json.corrupt").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn store_notifies_watchers_and_never_carries_token_to_new_host() {
        let dir = tmp_dir("store");
        let store = ConfigStore::new(Some(dir.join("config.json")), StoredConfig::default());
        let mut t3_rx = store.subscribe_t3();
        t3_rx.borrow_and_update();

        store.update(|c| c.edge = Edge::Top).unwrap();
        assert!(!t3_rx.has_changed().unwrap());

        let (public, ch) = store
            .update(|c| {
                c.t3_base_url = "https://server-a.example:3773".into();
                c.t3_bearer_token = Some("tok-a".into());
            })
            .unwrap();
        assert!(public.paired && ch.t3_changed);
        assert!(t3_rx.has_changed().unwrap());
        assert_eq!(
            t3_rx.borrow_and_update().clone(),
            T3Conn { base_url: "https://server-a.example:3773".into(), token: Some("tok-a".into()) }
        );

        // Changing the URL without issuing a new token clears the old token so it
        // can never be sent to an unintended host.
        let (public, ch) = store.update(|c| c.t3_base_url = "https://server-b.example:3773".into()).unwrap();
        assert!(!public.paired && ch.t3_changed);
        assert_eq!(
            t3_rx.borrow_and_update().clone(),
            T3Conn { base_url: "https://server-b.example:3773".into(), token: None }
        );
        let on_disk = load_from(&dir.join("config.json"));
        assert_eq!(on_disk.t3_base_url, "https://server-b.example:3773");
        assert_eq!(on_disk.t3_bearer_token, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn migrates_legacy_config_only_when_new_path_is_missing() {
        let dir = tmp_dir("legacy-migrate");
        let new_path = dir.join("pulse-companion").join("config.json");
        let legacy_path = dir.join("t3-pulse-hud").join("config.json");
        let legacy_cfg = StoredConfig {
            voice_shortcut: "F9".into(),
            t3_base_url: "https://server.example:3773".into(),
            t3_bearer_token: Some("legacy-tok".into()),
            edge: Edge::Right,
            ..Default::default()
        };
        save_to(&legacy_path, &legacy_cfg).unwrap();

        let loaded = load_default_from(Some(&new_path), Some(&legacy_path));
        assert_eq!(loaded, legacy_cfg);
        assert!(new_path.exists(), "should write migrated config to new path");
        assert_eq!(load_from(&new_path), legacy_cfg);

        // Once the new path exists, it takes precedence over the legacy file.
        let newer = StoredConfig {
            edge: Edge::Top,
            ..legacy_cfg.clone()
        };
        save_to(&new_path, &newer).unwrap();
        assert_eq!(load_default_from(Some(&new_path), Some(&legacy_path)), newer);

        let _ = fs::remove_dir_all(dir);
    }
}
