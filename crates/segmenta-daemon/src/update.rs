//! Self-update checker: reads the project's GitHub releases feed, compares the
//! latest stable version with the running one and keeps the phase machine the
//! clients render (Fase 0.8.1, design in `odd/tasks/segmenta-actualizacion-automatica.md`).
//!
//! The daemon owns the network and the clock; the GUI and the CLI only ever read
//! `update.status`. Nothing in this module installs anything: the download and
//! the privileged install live in later steps of the same feature, and every
//! failure here is silent by design (noted in the runtime state, retried on the
//! next cycle, never shown as an error to the user).

use serde_json::Value;

/// Repository whose releases are the only update source.
pub const REPO: &str = "wilkin-barban/Segmenta";

/// Default feed: the latest stable release (the endpoint itself excludes
/// prereleases and drafts, so "stable only" needs no client-side filter).
pub const DEFAULT_FEED_URL: &str =
    "https://api.github.com/repos/wilkin-barban/Segmenta/releases/latest";

/// API base used to build per-tag release URLs (rollback kit, helper checks).
pub const API_BASE: &str = "https://api.github.com/repos/wilkin-barban/Segmenta";

/// A startup check never runs if the previous one is younger than this: a
/// daemon that restarts often must not hammer the API (design §2.1).
pub const STARTUP_THROTTLE_MS: u64 = 6 * 60 * 60 * 1000;

/// While the daemon stays alive, checks repeat on this cadence.
pub const PERIODIC_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;

/// How long «Ahora no» silences the banner for one version (decision 4).
pub const POSTPONE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Cap of the persisted update history: the page in Preferences is a log, not
/// an archive.
pub const HISTORY_CAP: usize = 50;

/// Feed URL for this build. Debug builds may point the checker at a local fake
/// feed through `SEGMENTA_UPDATE_FEED_URL` (integration tests); release builds
/// always read the real GitHub endpoint, so the shipped daemon cannot be
/// redirected by an environment variable.
pub fn feed_url_from_env() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("SEGMENTA_UPDATE_FEED_URL") {
        if !url.trim().is_empty() {
            return url;
        }
    }
    DEFAULT_FEED_URL.to_string()
}

/// Wall clock in milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Parse a dotted numeric version (`0.8.2`, `v0.8.2`, `0.8.2-rc1`) into its
/// numeric triple. Anything else is not a version this checker can order.
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split('-').next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether `candidate` is a strictly newer version than `current`.
/// An unparseable side never wins: a garbled feed cannot trigger an update.
pub fn version_is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => false,
    }
}

/// One downloadable asset of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// File name the service shows.
    pub name: String,
    /// Direct download URL.
    pub url: String,
    /// Size in bytes the service declares.
    pub size: u64,
    /// SHA-256 the service publishes for the asset, when it does.
    pub sha256: Option<String>,
}

/// The parts of a GitHub release answer the updater needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    /// Version without the leading `v` (`0.8.2`).
    pub version: String,
    /// Release body: the "what's new" text the banner shows (decision 5).
    pub notes: String,
    /// Human page of the release, for the "see it on GitHub" fallback.
    pub html_url: String,
    /// The `.deb` asset, when the release ships one.
    pub deb: Option<ReleaseAsset>,
}

/// Parse one GitHub release answer (the `/releases/latest` and
/// `/releases/tags/<tag>` shapes are the same object).
pub fn parse_release(body: &str) -> Option<ReleaseInfo> {
    let release: Value = serde_json::from_str(body).ok()?;
    let tag = release.get("tag_name")?.as_str()?;
    let version = tag.strip_prefix('v').unwrap_or(tag).to_string();
    parse_version(&version)?;
    let notes = release
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let html_url = release
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut deb = None;
    if let Some(assets) = release.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let (Some(name), Some(url)) = (
                asset.get("name").and_then(Value::as_str),
                asset.get("browser_download_url").and_then(Value::as_str),
            ) else {
                continue;
            };
            if !name.ends_with(".deb") {
                continue;
            }
            let sha256 = asset
                .get("digest")
                .and_then(Value::as_str)
                .and_then(|value| value.strip_prefix("sha256:"))
                .map(|value| value.to_ascii_lowercase());
            deb = Some(ReleaseAsset {
                name: name.to_string(),
                url: url.to_string(),
                size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
                sha256,
            });
            break;
        }
    }
    Some(ReleaseInfo {
        version,
        notes,
        html_url,
        deb,
    })
}

/// Cap for a downloaded package: the real `.deb` is ~12 MB, so anything wildly
/// bigger is not our release and the download aborts instead of filling the disk.
pub const MAX_DEB_BYTES: u64 = 256 * 1024 * 1024;

/// The daemon's state directory (`$XDG_STATE_HOME/segmenta`, or
/// `~/.local/state/segmenta`), where the update artifacts live.
pub fn state_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|value| !value.is_empty())
                .map(|home| std::path::PathBuf::from(home).join(".local/state"))
        })?;
    Some(base.join("segmenta"))
}

/// Where staged packages and the rollback kit live.
pub fn updates_dir() -> Option<std::path::PathBuf> {
    state_dir().map(|dir| dir.join("updates"))
}

/// File name under which a version's package is staged.
pub fn deb_file_name(version: &str) -> String {
    format!("segmenta-{version}.deb")
}

/// SHA-256 of a file, lowercase hex — the same form the GitHub API publishes
/// in the asset `digest`.
pub fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::Digest;
    let mut file = std::fs::File::open(path)
        .map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let mut hasher = sha2::Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    Ok(hex::encode(hasher.finalize()))
}

/// Live phase of the updater, kept in memory: it describes what the daemon is
/// doing *now*, while everything durable (last check, latest known, history)
/// lives in the settings store.
#[derive(Debug, Clone)]
pub struct UpdateRuntime {
    /// `idle`, `checking`, `available`, `downloading`, `ready`, `installing`,
    /// `installed` or `failed`.
    pub phase: String,
    /// Bytes of the `.deb` already on disk while `phase == downloading`.
    pub downloaded: u64,
    /// Bytes the service declared for that `.deb`.
    pub total: u64,
    /// Last failure worth showing on the Updates page, when any.
    pub last_error: Option<String>,
    /// Whether this process already ran its startup check.
    pub startup_check_done: bool,
    /// A check is running right now: checks are serialized, because two at
    /// once would each compare against the same stale "previous latest" and
    /// record the find (and start the download) twice.
    pub check_in_flight: bool,
}

impl Default for UpdateRuntime {
    fn default() -> Self {
        UpdateRuntime {
            phase: "idle".to_string(),
            downloaded: 0,
            total: 0,
            last_error: None,
            startup_check_done: false,
            check_in_flight: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_not_lexically() {
        assert!(version_is_newer("0.8.2", "0.8.1"));
        assert!(version_is_newer("0.10.0", "0.9.9"));
        assert!(version_is_newer("v1.0.0", "0.99.99"));
        assert!(!version_is_newer("0.8.1", "0.8.1"));
        assert!(!version_is_newer("0.8.0", "0.8.1"));
        assert!(!version_is_newer("garbage", "0.8.1"));
        assert!(!version_is_newer("0.8.2", "garbage"));
    }

    #[test]
    fn a_release_answer_yields_version_notes_and_the_deb_digest() {
        let body = r###"{
            "tag_name": "v0.8.2",
            "name": "Segmenta 0.8.2",
            "body": "## Novedades\n\n- Todo se actualiza solo.",
            "html_url": "https://github.com/wilkin-barban/Segmenta/releases/tag/v0.8.2",
            "assets": [
                {"name": "segmenta-extension-0.8.2.zip", "browser_download_url": "https://example.test/ext.zip", "size": 100, "digest": "sha256:AAAA"},
                {"name": "segmenta_0.8.2-1_amd64.deb", "browser_download_url": "https://example.test/segmenta.deb", "size": 12088100, "digest": "sha256:EAB32D1B"}
            ]
        }"###;
        let release = parse_release(body).expect("release parses");
        assert_eq!(release.version, "0.8.2");
        assert!(release.notes.contains("se actualiza solo"));
        let deb = release.deb.expect("deb asset found");
        assert_eq!(deb.size, 12088100);
        assert_eq!(deb.sha256.as_deref(), Some("eab32d1b"));
    }

    #[test]
    fn a_release_without_a_deb_still_parses() {
        let body = r###"{"tag_name": "v0.9.0", "body": "", "html_url": "", "assets": []}"###;
        let release = parse_release(body).expect("release parses");
        assert_eq!(release.version, "0.9.0");
        assert!(release.deb.is_none());
    }

    #[test]
    fn garbage_is_not_a_release() {
        assert!(parse_release("not json").is_none());
        assert!(parse_release("{}").is_none());
        assert!(parse_release(r#"{"tag_name": "nightly"}"#).is_none());
    }
}
