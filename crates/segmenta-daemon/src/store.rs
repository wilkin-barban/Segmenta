//! SQLite persistence: the normative DDL of OpenSpec 08, idempotent migrations,
//! checkpoint updates and settings.
//!
//! The database never stores a secret: `download_secrets` and `site_logins` only keep
//! an alias into the secret store (keyring or the 0600 fallback file).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current schema version, stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i64 = 15;

const SCHEMA_SQL: &str = include_str!("schema.sql");

/// Columns schema v4 adds to `downloads` (OpenSpec 08 §4.2.2).
///
/// `quarantine_path` is where the antivirus left an infected file, and
/// `postprocess_exit` / `postprocess_message` are the record of the finalizing phase (the
/// hook of OpenSpec 12 §4 and the scan of §5). They are applied one by one, after checking
/// `pragma_table_info`, because `schema.sql` already carries them for a database created
/// from scratch while the v2/v3 rebuilds drop anything they do not copy.
/// Columns schema v5 adds to `site_logins`: the login is keyed by exact origin.
/// One stored site login: the origin it belongs to, the user name and the keyring alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteLoginRow {
    pub domain: String,
    pub username: String,
    pub alias: String,
    pub origin: String,
}

pub const V5_SITE_LOGIN_COLUMNS: [(&str, &str); 1] = [("origin", "TEXT NOT NULL DEFAULT ''")];

pub const V4_COLUMNS: [(&str, &str); 3] = [
    ("postprocess_exit", "INTEGER"),
    ("postprocess_message", "TEXT"),
    ("quarantine_path", "TEXT"),
];

/// Rebuild of `downloads` for schema v3: widens the `download_type` CHECK to accept
/// torrent and magnet, and adds torrents / torrent_files tables.
const TORRENT_REBUILD_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS downloads_v3 (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    final_url TEXT,
    final_path TEXT NOT NULL,
    temp_path TEXT,
    total_bytes INTEGER,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK(status IN (
        'pending', 'probing', 'downloading', 'paused',
        'retrying', 'verifying', 'finalizing',
        'completed', 'failed', 'cancelled'
    )),
    supports_ranges BOOLEAN NOT NULL DEFAULT 0,
    etag TEXT,
    last_modified TEXT,
    content_type TEXT,
    expected_checksum TEXT,
    error_code INTEGER,
    error_message TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    queue_name TEXT NOT NULL DEFAULT 'main' REFERENCES queues(name),
    download_type TEXT NOT NULL DEFAULT 'direct' CHECK(download_type IN (
        'direct', 'hls', 'dash', 'youtube_video', 'youtube_playlist', 'youtube_audio', 'torrent', 'magnet'
    )),
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMP,
    media_kind TEXT,
    media_format TEXT,
    playlist_title TEXT,
    playlist_count INTEGER,
    batch_id TEXT
);
INSERT OR IGNORE INTO downloads_v3 (
    id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes, status,
    supports_ranges, etag, last_modified, content_type, expected_checksum, error_code,
    error_message, retry_count, priority, queue_name, download_type, created_at,
    completed_at, media_kind, media_format, playlist_title, playlist_count, batch_id
)
SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes, status,
       supports_ranges, etag, last_modified, content_type, expected_checksum, error_code,
       error_message, retry_count, priority, queue_name, download_type, created_at,
       completed_at, media_kind, media_format, playlist_title, playlist_count, batch_id
FROM downloads;
DROP TABLE downloads;
ALTER TABLE downloads_v3 RENAME TO downloads;
CREATE INDEX IF NOT EXISTS idx_downloads_status ON downloads(status);
CREATE INDEX IF NOT EXISTS idx_downloads_queue ON downloads(queue_name, priority DESC);
CREATE INDEX IF NOT EXISTS idx_downloads_created_at ON downloads(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_downloads_batch ON downloads(batch_id);

CREATE TABLE IF NOT EXISTS torrents (
    download_id TEXT PRIMARY KEY,
    info_hash TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL,
    seed_after_complete BOOLEAN NOT NULL DEFAULT 0,
    uploaded_bytes INTEGER NOT NULL DEFAULT 0,
    peers INTEGER NOT NULL DEFAULT 0,
    files_count INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY(download_id) REFERENCES downloads(id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS torrent_files (
    download_id TEXT NOT NULL,
    file_index INTEGER NOT NULL,
    path TEXT NOT NULL,
    length INTEGER NOT NULL,
    selected BOOLEAN NOT NULL DEFAULT 1,
    PRIMARY KEY(download_id, file_index),
    FOREIGN KEY(download_id) REFERENCES downloads(id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_torrent_files_download ON torrent_files(download_id);
"#;

/// Rebuild of `downloads` for schema v2: widens the `download_type` CHECK and adds the
/// media columns. Running it twice is harmless because the whole batch is guarded by
/// `user_version`.
const MEDIA_REBUILD_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS downloads_v2 (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    final_url TEXT,
    final_path TEXT NOT NULL,
    temp_path TEXT,
    total_bytes INTEGER,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL CHECK(status IN (
        'pending', 'probing', 'downloading', 'paused',
        'retrying', 'verifying', 'finalizing',
        'completed', 'failed', 'cancelled'
    )),
    supports_ranges BOOLEAN NOT NULL DEFAULT 0,
    etag TEXT,
    last_modified TEXT,
    content_type TEXT,
    expected_checksum TEXT,
    error_code INTEGER,
    error_message TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    queue_name TEXT NOT NULL DEFAULT 'main' REFERENCES queues(name),
    download_type TEXT NOT NULL DEFAULT 'direct' CHECK(download_type IN (
        'direct', 'hls', 'dash', 'youtube_video', 'youtube_playlist', 'youtube_audio'
    )),
    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMP,
    media_kind TEXT,
    media_format TEXT,
    playlist_title TEXT,
    playlist_count INTEGER,
    batch_id TEXT
);
INSERT OR IGNORE INTO downloads_v2 (
    id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes, status,
    supports_ranges, etag, last_modified, content_type, expected_checksum, error_code,
    error_message, retry_count, priority, queue_name, download_type, created_at,
    completed_at, media_kind, media_format, playlist_title, playlist_count, batch_id
)
SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes, status,
       supports_ranges, etag, last_modified, content_type, expected_checksum, error_code,
       error_message, retry_count, priority, queue_name, download_type, created_at,
       completed_at, NULL, NULL, NULL, NULL, NULL
FROM downloads;
DROP TABLE downloads;
ALTER TABLE downloads_v2 RENAME TO downloads;
CREATE INDEX IF NOT EXISTS idx_downloads_status ON downloads(status);
CREATE INDEX IF NOT EXISTS idx_downloads_queue ON downloads(queue_name, priority DESC);
CREATE INDEX IF NOT EXISTS idx_downloads_created_at ON downloads(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_downloads_batch ON downloads(batch_id);
"#;

/// Errors raised by the persistence layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite failure.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// Filesystem failure while preparing the data directory.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    /// A settings patch was rejected; the string names the offending key.
    #[error("{0}")]
    Invalid(String),
    /// A queue operation the contract forbids.
    #[error("{0}")]
    Queue(String),
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, StoreError>;

/// Download lifecycle, exactly the CHECK list of the DDL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    /// Queued, not started.
    Pending,
    /// Probing the remote resource.
    Probing,
    /// Workers are writing bytes.
    Downloading,
    /// Stopped by the user or after a recoverable error.
    Paused,
    /// Waiting for the next retry.
    Retrying,
    /// Computing the final checksum.
    Verifying,
    /// Flushing and publishing the file.
    Finalizing,
    /// Finished and validated.
    Completed,
    /// Terminal error.
    Failed,
    /// Cancelled by the user.
    Cancelled,
}

impl DownloadStatus {
    /// The literal stored in the `status` column.
    pub fn as_str(self) -> &'static str {
        match self {
            DownloadStatus::Pending => "pending",
            DownloadStatus::Probing => "probing",
            DownloadStatus::Downloading => "downloading",
            DownloadStatus::Paused => "paused",
            DownloadStatus::Retrying => "retrying",
            DownloadStatus::Verifying => "verifying",
            DownloadStatus::Finalizing => "finalizing",
            DownloadStatus::Completed => "completed",
            DownloadStatus::Failed => "failed",
            DownloadStatus::Cancelled => "cancelled",
        }
    }

    /// Parse the stored literal.
    pub fn parse(value: &str) -> Option<DownloadStatus> {
        Some(match value {
            "pending" => DownloadStatus::Pending,
            "probing" => DownloadStatus::Probing,
            "downloading" => DownloadStatus::Downloading,
            "paused" => DownloadStatus::Paused,
            "retrying" => DownloadStatus::Retrying,
            "verifying" => DownloadStatus::Verifying,
            "finalizing" => DownloadStatus::Finalizing,
            "completed" => DownloadStatus::Completed,
            "failed" => DownloadStatus::Failed,
            "cancelled" => DownloadStatus::Cancelled,
            _ => return None,
        })
    }

    /// Whether the daemon has to reconcile this state on startup.
    pub fn is_in_flight(self) -> bool {
        matches!(
            self,
            DownloadStatus::Downloading
                | DownloadStatus::Probing
                | DownloadStatus::Verifying
                | DownloadStatus::Finalizing
                | DownloadStatus::Retrying
        )
    }
}

/// One row of `site_rules`. The headers themselves live in the secret store; only the
/// alias that points at them is persisted here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteRuleRecord {
    /// Stable identifier.
    pub id: String,
    /// Host or parent domain the rule applies to.
    pub domain_pattern: String,
    /// User agent that replaces the global one.
    pub user_agent: Option<String>,
    /// Per-host connection ceiling.
    pub max_connections: Option<i64>,
    /// Send the headers a browser sends.
    pub browser_like: bool,
    /// Alias of the headers in the secret store.
    pub headers_secret_id: Option<String>,
}

impl SiteRuleRecord {
    /// Does this rule apply to `host`? Same rule as the core matcher: the host itself or a
    /// subdomain of it, never a bare suffix of another domain.
    pub fn matches(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        let pattern = self
            .domain_pattern
            .trim()
            .trim_start_matches("*.")
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if pattern.is_empty() || host.is_empty() {
            return false;
        }
        if pattern == "*" {
            return true;
        }
        host == pattern || host.ends_with(&format!(".{pattern}"))
    }
}

/// One debrid account the daemon may use, in priority order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebridAccountRecord {
    /// Stable identifier; the keyring alias is `debrid:<id>`.
    pub id: String,
    /// Provider name, as `Provider::as_str` returns it.
    pub provider: String,
    /// Name the user sees.
    pub label: String,
    /// Lower goes first.
    pub priority: i64,
    /// Whether the account is offered when resolving.
    pub enabled: bool,
}

/// One paired phone or tablet allowed to control the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteDeviceRecord {
    /// Stable identifier used to revoke it.
    pub id: String,
    /// Name the user sees.
    pub name: String,
    /// SHA-256 of the token; the token itself is never stored.
    pub token_digest: String,
    /// When it was paired.
    pub paired_at: Option<String>,
    /// Last successful request, when it happened.
    pub last_seen_at: Option<String>,
}

/// One row of `downloads`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRecord {
    /// UUIDv4 task identifier.
    pub id: String,
    /// Original URL as given by the client.
    pub url: String,
    /// URL after redirects, once known.
    pub final_url: Option<String>,
    /// Destination path on disk.
    pub final_path: String,
    /// Temporary path when the writer needs a rename.
    pub temp_path: Option<String>,
    /// Total size, `None` while unknown.
    pub total_bytes: Option<u64>,
    /// Bytes confirmed by checkpoints.
    pub downloaded_bytes: u64,
    /// Lifecycle state.
    pub status: DownloadStatus,
    /// Whether the server honoured ranges.
    pub supports_ranges: bool,
    /// Strong validator.
    pub etag: Option<String>,
    /// Weak validator.
    pub last_modified: Option<String>,
    /// `Content-Type` as reported.
    pub content_type: Option<String>,
    /// Optional expected SHA-256.
    pub expected_checksum: Option<String>,
    /// Numeric error code of the last failure.
    pub error_code: Option<i64>,
    /// Human message of the last failure.
    pub error_message: Option<String>,
    /// Consecutive retry counter.
    pub retry_count: u32,
    /// Scheduling priority, higher first.
    pub priority: i64,
    /// Queue name.
    pub queue_name: String,
    /// `direct` for 0.0.1; `hls`/`dash` are reserved.
    pub download_type: String,
    /// Where the antivirus quarantined the file, when it found an infection.
    pub quarantine_path: Option<String>,
    /// Exit code of the post-processing hook or of the antivirus scan.
    pub postprocess_exit: Option<i32>,
    /// Bounded message of the finalizing phase.
    pub postprocess_message: Option<String>,
    /// Creation timestamp (SQLite `CURRENT_TIMESTAMP`).
    pub created_at: Option<String>,
    /// Completion timestamp.
    pub completed_at: Option<String>,
    /// Suggested name captured at add time.
    pub filename: String,
    /// Media kind of a 0.1.0 task (`video`, `playlist`, `audio`, `stream`).
    pub media_kind: Option<String>,
    /// Selected format identifier.
    pub media_format: Option<String>,
    /// Playlist title when the task is a playlist.
    pub playlist_title: Option<String>,
    /// Number of playlist entries accepted by the limit.
    pub playlist_count: Option<u32>,
    /// Groups the entries of one playlist run.
    pub batch_id: Option<String>,
    /// Moment in UTC RFC-3339 when the task is scheduled to start.
    pub scheduled_at: Option<String>,
    /// The download finished but its archive is encrypted and no known
    /// password opens it: it waits for `download.extract_password` (Fase 5,
    /// ítem 7). The task keeps its `completed` status.
    pub password_required: bool,
    /// Category resolved at add time (Fase 5, item 1); `None` when the
    /// category routing was off or the add did not classify the task.
    pub category: Option<String>,
    /// Link the user originally gave, before the Debrid resolution replaced
    /// it with a signed one (Fase 5, item 2). `None` when the resolution did
    /// not change the link (direct adds and `direct: true`): there is nothing
    /// to re-resolve for those tasks.
    pub source_url: Option<String>,
    /// Successful link refreshes of this task (Fase 5, item 2). The
    /// automatic path stops at 3.
    pub refresh_count: u32,
}

/// One row of `torrents`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentRecord {
    pub download_id: String,
    pub info_hash: String,
    pub source: String,
    pub seed_after_complete: bool,
    pub uploaded_bytes: u64,
    pub peers: u32,
    pub files_count: u32,
}

/// One row of `torrent_files`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentFileRecord {
    pub download_id: String,
    pub file_index: u32,
    pub path: String,
    pub length: u64,
    pub selected: bool,
}

/// One `torrent_files` row as the ingest path hands it to the store.
///
/// `path` is the sanitized path the torrent declares for the file, relative to the
/// task's destination directory, so a row never spells an absolute location the payload
/// does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentFileInsert {
    /// Position inside the metainfo, contiguous from 0.
    pub file_index: u32,
    /// Sanitized path of the file.
    pub path: String,
    /// Declared length in bytes.
    pub length: u64,
    /// Whether the file belongs to the download.
    pub selected: bool,
}

/// One row of `segments`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct SegmentRow {
    /// Segment identifier.
    pub id: u32,
    /// First byte, inclusive.
    pub start: u64,
    /// Last byte, inclusive.
    pub end: u64,
    /// Next byte to write.
    pub next: u64,
}

/// Everything one checkpoint writes for a task.
#[derive(Debug, Clone, Copy)]
pub struct Checkpoint<'a> {
    /// Segment table to replace the stored one.
    pub segments: &'a [SegmentRow],
    /// Bytes confirmed on disk.
    pub downloaded_bytes: u64,
    /// Total size, when it changed.
    pub total_bytes: Option<u64>,
    /// Strong validator, when it changed.
    pub etag: Option<&'a str>,
    /// Weak validator, when it changed.
    pub last_modified: Option<&'a str>,
    /// Whether the server honoured ranges.
    pub supports_ranges: bool,
}

/// One row of `queues`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueRow {
    /// Queue name.
    pub name: String,
    /// Concurrent tasks allowed.
    pub max_active: u32,
}

/// One entry of the self-update history the Updates page renders (0.8.1).
///
/// `event` is a stable machine word (`found`, `downloaded`, `verified`,
/// `installed`, `install_failed`, `postponed`, `skipped`, `extension_prepared`);
/// the clients localize around it. `detail` carries the human detail the daemon
/// recorded (an error message, a path), never a secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateHistoryEntry {
    /// Wall clock of the event, milliseconds since the epoch.
    pub at_ms: u64,
    /// Stable event word.
    pub event: String,
    /// Version the event is about (the candidate or the installed one).
    pub version: String,
    /// Free detail, may be empty.
    pub detail: String,
}

/// Settings catalog of OpenSpec 07 §3.9.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Maximum connections per download (1-128).
    pub max_connections: u32,
    /// Global speed limit in bytes per second; `None` is unlimited.
    pub global_speed_limit_bps: Option<u64>,
    /// Clipboard monitoring (extension feature, stored for 0.1.0).
    pub clip_monitor_enabled: bool,
    /// Start the daemon with the session.
    pub autostart: bool,
    /// Default download directory.
    pub download_dir: String,
    /// Category to directory overrides.
    pub category_dirs: BTreeMap<String, String>,
    /// Route new tasks into their category folder (Fase 5, item 1).
    pub categories_enabled: bool,
    /// Capture browser downloads whose extension is listed.
    pub capture_enabled: bool,
    /// Extensions captured by the browser extension.
    pub capture_extensions: Vec<String>,
    /// Capture `.torrent` downloads instead of letting the browser keep them.
    pub capture_torrents: bool,
    /// Capture `magnet:` links from the context menu and the system handler.
    pub capture_magnet: bool,
    /// Ask for confirmation (name, host and destination folder) before capturing a file.
    pub capture_confirm: bool,
    /// Domains that must never be captured.
    pub domain_denylist: Vec<String>,
    /// Scheduler start time `HH:MM`.
    pub schedule_start: Option<String>,
    /// Scheduler stop time `HH:MM`.
    pub schedule_stop: Option<String>,
    /// Action when the queue empties.
    pub action_on_complete: String,
    /// Allow loopback/private destinations.
    pub allow_local_downloads: bool,
    /// Retries before a task pauses.
    pub max_retries: u32,
    /// `system`, `none` or `manual`.
    pub proxy_mode: String,
    /// Proxy URL for manual mode.
    pub proxy_url: Option<String>,
    /// Post-processing command without a shell.
    pub postprocess_command: Vec<String>,
    /// Extract a finished archive next to itself.
    pub extract_archives: bool,
    /// Remove the archive after a successful extraction.
    pub extract_remove_source: bool,
    /// Verify archive integrity on download completion.
    pub archive_verify_on_finish: bool,
    /// Maximum archive size to verify automatically on completion.
    pub archive_verify_threshold_bytes: u64,
    /// Block system sleep while a transfer is running.
    pub inhibit_sleep: bool,
    /// Ask librqbit for the first pieces of a torrent, so playback can start early.
    pub torrent_sequential: bool,
    /// Send magnets to a Debrid provider instead of running a local BitTorrent session.
    pub torrent_via_debrid: bool,
    /// Accept Click'n'Load 2 imports on the loopback port.
    pub cnl2_enabled: bool,
    /// Debrid provider used to unrestrict links: `none`, `realdebrid`, `alldebrid` or `torbox`.
    pub debrid_provider: String,
    /// Interface every download socket is bound to; empty means the default route.
    pub vpn_interface: String,
    /// TLS fingerprint: `standard`, or `chrome` in an impersonation build.
    pub tls_profile: String,
    /// DNS transport: `system`, `doh` or `dot`.
    pub dns_mode: String,
    /// Known DoH provider: `cloudflare`, `quad9` or `google`.
    pub dns_provider: String,
    /// Custom DoH endpoint; takes precedence over the provider when set.
    pub dns_custom_url: String,
    /// Serve the remote control API.
    pub remote_enabled: bool,
    /// Port of the remote control API.
    pub remote_port: u16,
    /// Address the remote control API listens on.
    pub remote_bind: String,
    /// Run ClamAV over every finished file before publishing it as `completed`.
    pub antivirus_enabled: bool,
    /// Deadline of one scan, in seconds (1-3600, OpenSpec 12 §5).
    pub antivirus_timeout_secs: u64,
    /// Directory that receives infected files.
    pub antivirus_quarantine_dir: String,
    /// UI appearance: `system`, `light` or `dark` (S22).
    pub appearance: String,
    /// Where video downloads get their cookies: `none`, `browser` or `file`.
    pub video_cookies_source: String,
    /// Browser `yt-dlp` reads cookies from when the source is `browser`
    /// (a yt-dlp browser name: `chrome`, `chromium`, `firefox`, ...).
    pub video_cookies_browser: String,
    /// Netscape cookies file used when the source is `file`. Only the path is
    /// stored; the file contents never pass through the daemon.
    pub video_cookies_file: String,
    /// Subtitles for video downloads: `off`, `download` or `embed`.
    pub video_subtitles_mode: String,
    /// `--sub-langs` patterns for subtitle downloads, comma separated.
    pub video_subtitles_lang: String,
    /// Preferred audio language for video and audio downloads (a language
    /// code such as `es` or `es-419`); empty is no preference.
    pub video_audio_lang: String,
    /// Whether the daemon checks for a newer Segmenta release on its own (0.8.1).
    pub update_auto_check: bool,
    /// Wall clock of the last release check, milliseconds since the epoch.
    pub update_last_check_ms: u64,
    /// ETag of the last feed answer, for a conditional next check.
    pub update_feed_etag: String,
    /// Newest version the checker has seen (`0.8.2`); empty when never checked.
    pub update_latest_version: String,
    /// Body of that release: the "what's new" text the banner shows.
    pub update_latest_notes: String,
    /// Human page of that release.
    pub update_latest_url: String,
    /// Version silenced with «Ahora no», and until when (milliseconds).
    pub update_postponed_version: String,
    /// End of the postpone window, milliseconds since the epoch.
    pub update_postponed_until_ms: u64,
    /// Version silenced for good with «Saltar esta versión».
    pub update_skipped_version: String,
    /// Version the on-disk extension folder was last prepared for.
    pub update_extension_prepared_for: String,
    /// File name of the `.deb` asset of the latest known release.
    pub update_deb_name: String,
    /// Download URL of that asset.
    pub update_deb_url: String,
    /// Size in bytes the service declares for that asset.
    pub update_deb_size: u64,
    /// SHA-256 the service publishes for that asset; empty when it publishes none.
    pub update_deb_sha256: String,
    /// Version whose package is fully downloaded and verified on disk, ready to
    /// install; empty when nothing is staged.
    pub update_ready_version: String,
    /// Newest-last log of what the updater did, capped by the updater itself.
    pub update_history: Vec<UpdateHistoryEntry>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            max_connections: 16,
            global_speed_limit_bps: None,
            clip_monitor_enabled: true,
            autostart: false,
            download_dir: default_download_dir(),
            category_dirs: BTreeMap::new(),
            categories_enabled: false,
            capture_enabled: true,
            capture_torrents: true,
            capture_magnet: true,
            capture_confirm: true,
            capture_extensions: vec![
                "3gp", "7z", "aac", "ace", "aif", "apk", "appimage", "arj", "asf", "avi", "bin",
                "bz2", "deb", "epub", "exe", "gz", "gzip", "img", "iso", "jar", "lzh", "m4a",
                "m4v", "mkv", "mov", "mp3", "mp4", "mpa", "mpe", "mpeg", "mpg", "msi", "msix",
                "msu", "ogg", "ogv", "pdf", "plj", "pps", "ppt", "qt", "r0*", "r1*", "ra", "rar",
                "rm", "rmvb", "rpm", "sea", "sit", "sitx", "tar", "tif", "tiff", "vsix", "wav",
                "whl", "wma", "wmv", "xpi", "xz", "z", "zip", "pkg",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            domain_denylist: Vec::new(),
            schedule_start: None,
            schedule_stop: None,
            action_on_complete: "none".to_string(),
            allow_local_downloads: false,
            max_retries: 5,
            proxy_mode: "system".to_string(),
            proxy_url: None,
            postprocess_command: Vec::new(),
            extract_archives: false,
            extract_remove_source: false,
            archive_verify_on_finish: true,
            archive_verify_threshold_bytes: 4 * 1024 * 1024 * 1024,
            inhibit_sleep: true,
            torrent_sequential: false,
            torrent_via_debrid: false,
            cnl2_enabled: false,
            debrid_provider: "none".to_string(),
            vpn_interface: String::new(),
            tls_profile: "standard".to_string(),
            dns_mode: "system".to_string(),
            dns_provider: "cloudflare".to_string(),
            dns_custom_url: String::new(),
            remote_enabled: false,
            remote_port: 8765,
            remote_bind: "127.0.0.1".to_string(),
            antivirus_enabled: false,
            antivirus_timeout_secs: DEFAULT_ANTIVIRUS_TIMEOUT_SECS,
            antivirus_quarantine_dir: default_quarantine_dir(),
            appearance: "system".to_string(),
            video_cookies_source: "none".to_string(),
            video_cookies_browser: "chromium".to_string(),
            video_cookies_file: String::new(),
            video_subtitles_mode: "off".to_string(),
            video_subtitles_lang: "es.*,en.*".to_string(),
            video_audio_lang: String::new(),
            update_auto_check: true,
            update_last_check_ms: 0,
            update_feed_etag: String::new(),
            update_latest_version: String::new(),
            update_latest_notes: String::new(),
            update_latest_url: String::new(),
            update_postponed_version: String::new(),
            update_postponed_until_ms: 0,
            update_skipped_version: String::new(),
            update_extension_prepared_for: String::new(),
            update_deb_name: String::new(),
            update_deb_url: String::new(),
            update_deb_size: 0,
            update_deb_sha256: String::new(),
            update_ready_version: String::new(),
            update_history: Vec::new(),
        }
    }
}

/// Default deadline of one antivirus scan, in seconds (OpenSpec 12 §5).
pub const DEFAULT_ANTIVIRUS_TIMEOUT_SECS: u64 = 120;

/// Directory that receives infected files when the user never configured one.
///
/// `$XDG_DATA_HOME/segmenta/quarantine`, which is exactly [`crate::data_dir`] plus the
/// documented folder name, so the quarantine always lives next to the database and never
/// inside the download directory.
pub fn default_quarantine_dir() -> String {
    crate::data_dir()
        .join("quarantine")
        .to_string_lossy()
        .into_owned()
}

/// Download directory used when the user never configured one.
///
/// Order (S4): `XDG_DOWNLOAD_DIR`, `xdg-user-dir DOWNLOAD`, the `XDG_DOWNLOAD_DIR`
/// line of `~/.config/user-dirs.dirs`, and only then `$HOME/Downloads`.
pub fn default_download_dir() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let home = Path::new(&home);
    let env_value = std::env::var("XDG_DOWNLOAD_DIR").ok();
    let user_dir = Command::new("xdg-user-dir")
        .arg("DOWNLOAD")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
    let user_dirs = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).ok();
    resolve_download_dir(
        home,
        env_value.as_deref(),
        user_dir.as_deref(),
        user_dirs.as_deref(),
    )
    .to_string_lossy()
    .into_owned()
}

/// Pure resolver behind [`default_download_dir`], testable without touching the process
/// environment.
pub fn resolve_download_dir(
    home: &Path,
    xdg_env: Option<&str>,
    xdg_user_dir: Option<&str>,
    user_dirs_file: Option<&str>,
) -> PathBuf {
    fn accepted(candidate: &str) -> Option<PathBuf> {
        let candidate = candidate.trim();
        if candidate.is_empty() {
            return None;
        }
        let path = PathBuf::from(candidate);
        path.is_absolute().then_some(path)
    }

    if let Some(path) = xdg_env.and_then(accepted) {
        return path;
    }
    if let Some(path) = xdg_user_dir.and_then(accepted) {
        // `xdg-user-dir` prints $HOME when the entry is disabled; that is not a choice.
        if path != home {
            return path;
        }
    }
    if let Some(contents) = user_dirs_file {
        for line in contents.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
                continue;
            };
            let value = rest.trim().trim_matches('"');
            let expanded = value.replace("$HOME", &home.to_string_lossy());
            if let Some(path) = accepted(&expanded) {
                return path;
            }
        }
    }
    home.join("Downloads")
}

/// Keys accepted by `settings.update`, in catalog order.
pub const SETTING_KEYS: &[&str] = &[
    "max_connections",
    "global_speed_limit_bps",
    "clip_monitor_enabled",
    "autostart",
    "download_dir",
    "category_dirs",
    "categories_enabled",
    "capture_extensions",
    "capture_enabled",
    "capture_torrents",
    "capture_magnet",
    "capture_confirm",
    "domain_denylist",
    "schedule_start",
    "schedule_stop",
    "action_on_complete",
    "allow_local_downloads",
    "max_retries",
    "proxy_mode",
    "proxy_url",
    "postprocess_command",
    "extract_archives",
    "extract_remove_source",
    "archive_verify_on_finish",
    "archive_verify_threshold_bytes",
    "inhibit_sleep",
    "torrent_sequential",
    "torrent_via_debrid",
    "cnl2_enabled",
    "debrid_provider",
    "vpn_interface",
    "tls_profile",
    "dns_mode",
    "dns_provider",
    "dns_custom_url",
    "remote_enabled",
    "remote_port",
    "remote_bind",
    "antivirus_enabled",
    "antivirus_timeout_secs",
    "antivirus_quarantine_dir",
    "appearance",
    "video_cookies_source",
    "video_cookies_browser",
    "video_cookies_file",
    "video_subtitles_mode",
    "video_subtitles_lang",
    "video_audio_lang",
    "update_auto_check",
    "update_last_check_ms",
    "update_feed_etag",
    "update_latest_version",
    "update_latest_notes",
    "update_latest_url",
    "update_postponed_version",
    "update_postponed_until_ms",
    "update_skipped_version",
    "update_extension_prepared_for",
    "update_deb_name",
    "update_deb_url",
    "update_deb_size",
    "update_deb_sha256",
    "update_ready_version",
    "update_history",
];

/// The 24-extension default persisted by 0.1.0.
const LEGACY_CAPTURE_EXTENSIONS_0_1_0: &[&str] = &[
    "7z", "avi", "bin", "bz2", "deb", "dmg", "flac", "gz", "iso", "m4a", "mkv", "mp3", "mp4",
    "mpeg", "msi", "ogg", "pdf", "rar", "tar", "tgz", "webm", "wav", "xz", "zip",
];

/// The 54-extension default persisted by 0.1.1, before the archive and package formats of
/// 0.1.2 (`deb`, `rpm`, `appimage`, `whl`, `jar`, `epub`, `vsix`, `xpi`, `msix`, `xz`).
const LEGACY_CAPTURE_EXTENSIONS_0_1_1: &[&str] = &[
    "3gp", "7z", "aac", "ace", "aif", "apk", "arj", "asf", "avi", "bin", "bz2", "exe", "gz",
    "gzip", "img", "iso", "lzh", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "mpa", "mpe", "mpeg",
    "mpg", "msi", "msu", "ogg", "ogv", "pdf", "plj", "pps", "ppt", "qt", "r0*", "r1*", "ra", "rar",
    "rm", "rmvb", "sea", "sit", "sitx", "tar", "tif", "tiff", "wav", "wma", "wmv", "z", "zip",
    "pkg",
];

/// Whether a stored list is byte-for-byte one of the historical defaults.
fn is_legacy_capture_list(current: &[String], legacy: &[&str]) -> bool {
    current.len() == legacy.len() && current.iter().zip(legacy).all(|(token, old)| token == old)
}

/// Upgrade a historical default list to the current one without dropping tokens.
///
/// The 0.1.0 default carried formats the 0.1.2 default does not (`dmg`, `flac`, `tgz`,
/// `webm`), so replacing the list would silently stop capturing them. The upgrade is a
/// union instead: the current defaults first, then every legacy token they lack in the
/// order the stored list had it. Idempotent: applying it to its own result changes
/// nothing.
fn upgraded_capture_list(legacy: &[&str]) -> Vec<String> {
    let mut upgraded = Settings::default().capture_extensions;
    for token in legacy {
        let token = token.to_string();
        if !upgraded.contains(&token) {
            upgraded.push(token);
        }
    }
    upgraded
}

/// Whether a `--sub-langs` value is a sane comma separated pattern list.
///
/// yt-dlp treats each entry as a regular expression matched against the subtitle
/// language code; the settings boundary accepts the characters those patterns
/// are made of and rejects anything that could smuggle an extra argument.
pub fn valid_subtitle_langs(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.split(',').all(|token| {
            !token.is_empty()
                && token.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '.' | '*' | '+' | '?' | '|' | '-' | '^' | '$')
                })
        })
}

/// Whether a value is a plain language code (`es`, `eng`, `es-419`, `pt-BR`).
pub fn valid_language_code(value: &str) -> bool {
    let mut parts = value.split('-');
    let language = parts.next().unwrap_or_default();
    if !(2..=3).contains(&language.len()) || !language.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    parts.all(|part| {
        (2..=8).contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Parse an `HH:MM` value into minutes since midnight.
///
/// The workspace has a single definition of a valid wall-clock time, shared by
/// `settings.update`, `queue.schedule` and the scheduler that evaluates the window.
pub fn parse_hh_mm(value: &str) -> Option<u32> {
    let (hh, mm) = value.split_once(':')?;
    if hh.len() != 2 || mm.len() != 2 {
        return None;
    }
    match (hh.parse::<u32>(), mm.parse::<u32>()) {
        (Ok(h), Ok(m)) if h < 24 && m < 60 => Some(h * 60 + m),
        _ => None,
    }
}

/// Validate the `max_active` range shared by `queue.create` and the queue update.
fn validate_max_active(max_active: u32) -> Result<()> {
    if !(1..=8).contains(&max_active) {
        return Err(StoreError::Queue(
            "max_active must be between 1 and 8".into(),
        ));
    }
    Ok(())
}

impl Settings {
    /// Apply a JSON patch, rejecting unknown keys and out-of-range values.
    pub fn apply_patch(&mut self, patch: &serde_json::Map<String, Value>) -> Result<()> {
        let mut next = self.clone();
        for (key, value) in patch {
            if !SETTING_KEYS.contains(&key.as_str()) {
                return Err(StoreError::Invalid(format!("unknown setting `{key}`")));
            }
            let merged = serde_json::to_value(&next).unwrap_or(Value::Null);
            let mut object = match merged {
                Value::Object(object) => object,
                _ => serde_json::Map::new(),
            };
            object.insert(key.clone(), value.clone());
            next = serde_json::from_value(Value::Object(object))
                .map_err(|err| StoreError::Invalid(format!("invalid setting `{key}`: {err}")))?;
        }
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Range and format validation shared by `settings.update`.
    pub fn validate(&self) -> Result<()> {
        // The engine and the planner both cap at `MAX_CONNECTIONS`; the settings must
        // accept exactly that ceiling and reject one byte past it.
        if !(1..=segmenta_core::hostlimits::MAX_CONNECTIONS as u32).contains(&self.max_connections)
        {
            return Err(StoreError::Invalid(format!(
                "max_connections must be between 1 and {}",
                segmenta_core::hostlimits::MAX_CONNECTIONS
            )));
        }
        if let Some(limit) = self.global_speed_limit_bps {
            if limit > 1024 * 1024 * 1024 {
                return Err(StoreError::Invalid(
                    "global_speed_limit_bps must not exceed 1 GiB/s".to_string(),
                ));
            }
        }
        // Browser capture: normalize the approved list/bounds instead of trusting the UI.
        if self.capture_extensions.len() > 200 {
            return Err(StoreError::Invalid(
                "capture_extensions must not exceed 200 entries".to_string(),
            ));
        }
        for token in &self.capture_extensions {
            if segmenta_core::rules::normalize_extension(token).is_none() {
                return Err(StoreError::Invalid(format!(
                    "invalid capture extension: {token}"
                )));
            }
        }
        if self.domain_denylist.len() > 500 {
            return Err(StoreError::Invalid(
                "domain_denylist must not exceed 500 entries".to_string(),
            ));
        }
        for host in &self.domain_denylist {
            let valid = !host.is_empty()
                && host.len() <= 253
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
            if !valid {
                return Err(StoreError::Invalid(format!(
                    "invalid denylist host: {host}"
                )));
            }
        }
        if self.max_retries > 20 {
            return Err(StoreError::Invalid(
                "max_retries must be between 0 and 20".to_string(),
            ));
        }
        if segmenta_core::dns::DnsMode::parse(&self.dns_mode).is_none() {
            return Err(StoreError::Invalid(
                "dns_mode must be system, doh or dot".to_string(),
            ));
        }
        if segmenta_core::dns::DohProvider::parse(&self.dns_provider).is_none() {
            return Err(StoreError::Invalid(
                "dns_provider must be cloudflare, quad9 or google".to_string(),
            ));
        }
        if !self.dns_custom_url.is_empty() && !self.dns_custom_url.starts_with("https://") {
            return Err(StoreError::Invalid(
                "dns_custom_url must be an https endpoint".to_string(),
            ));
        }
        if self.remote_port < 1024 {
            return Err(StoreError::Invalid(
                "remote_port must be 1024 or higher".to_string(),
            ));
        }
        if !matches!(self.remote_bind.as_str(), "127.0.0.1" | "0.0.0.0") {
            return Err(StoreError::Invalid(
                "remote_bind must be 127.0.0.1 or 0.0.0.0".to_string(),
            ));
        }
        match segmenta_core::probe::TlsProfile::parse(&self.tls_profile) {
            Some(segmenta_core::probe::TlsProfile::Standard) => {}
            Some(segmenta_core::probe::TlsProfile::Chrome) => {
                // Refused at the settings boundary: a download must never discover at dial
                // time that the fingerprint it was promised does not exist in this build.
                return Err(StoreError::Invalid(
                    "tls_profile chrome needs the `impersonate` build, which this binary does                      not include"
                        .to_string(),
                ));
            }
            None => {
                return Err(StoreError::Invalid(
                    "tls_profile must be standard or chrome".to_string(),
                ));
            }
        }
        if !self.vpn_interface.is_empty()
            && segmenta_core::netguard::validate_name(&self.vpn_interface).is_err()
        {
            return Err(StoreError::Invalid(
                "vpn_interface must be a kernel network interface name".to_string(),
            ));
        }
        if self.debrid_provider != "none"
            && segmenta_core::debrid::Provider::parse(&self.debrid_provider).is_none()
        {
            return Err(StoreError::Invalid(
                "debrid_provider must be none, realdebrid, alldebrid, torbox, premiumize or megadebrid".to_string(),
            ));
        }
        if !Path::new(&self.download_dir).is_absolute() {
            return Err(StoreError::Invalid(
                "download_dir must be an absolute path".to_string(),
            ));
        }
        // Antivirus bounds (OpenSpec 12 §5): a zero-second scan would never finish and an
        // unbounded one could hold a queue slot for hours.
        if !(1..=3600).contains(&self.antivirus_timeout_secs) {
            return Err(StoreError::Invalid(
                "antivirus_timeout_secs must be between 1 and 3600".to_string(),
            ));
        }
        if !Path::new(&self.antivirus_quarantine_dir).is_absolute() {
            return Err(StoreError::Invalid(
                "antivirus_quarantine_dir must be an absolute path".to_string(),
            ));
        }
        for (category, dir) in &self.category_dirs {
            if !Path::new(dir).is_absolute() {
                return Err(StoreError::Invalid(format!(
                    "category_dirs[{category}] must be an absolute path"
                )));
            }
        }
        for (name, value) in [
            ("schedule_start", &self.schedule_start),
            ("schedule_stop", &self.schedule_stop),
        ] {
            if let Some(value) = value {
                if parse_hh_mm(value).is_none() {
                    return Err(StoreError::Invalid(format!("{name} must be HH:MM")));
                }
            }
        }
        if !matches!(
            self.action_on_complete.as_str(),
            "none" | "suspend" | "power_off" | "exit"
        ) {
            return Err(StoreError::Invalid(
                "action_on_complete must be none, suspend, power_off or exit".to_string(),
            ));
        }
        if !matches!(self.appearance.as_str(), "system" | "light" | "dark") {
            return Err(StoreError::Invalid(
                "appearance must be system, light or dark".to_string(),
            ));
        }
        // Video download options (Fase 1): the daemon resolves these into yt-dlp
        // arguments, so an unknown token must fail here and not at download time.
        if !matches!(
            self.video_cookies_source.as_str(),
            "none" | "browser" | "file"
        ) {
            return Err(StoreError::Invalid(
                "video_cookies_source must be none, browser or file".to_string(),
            ));
        }
        if !self.video_cookies_browser.is_empty()
            && !matches!(
                self.video_cookies_browser.as_str(),
                "brave"
                    | "chrome"
                    | "chromium"
                    | "edge"
                    | "firefox"
                    | "opera"
                    | "safari"
                    | "vivaldi"
                    | "whale"
            )
        {
            return Err(StoreError::Invalid(
                "video_cookies_browser must be a browser yt-dlp can read cookies from".to_string(),
            ));
        }
        if !self.video_cookies_file.is_empty() && !Path::new(&self.video_cookies_file).is_absolute()
        {
            return Err(StoreError::Invalid(
                "video_cookies_file must be an absolute path".to_string(),
            ));
        }
        if !matches!(
            self.video_subtitles_mode.as_str(),
            "off" | "download" | "embed"
        ) {
            return Err(StoreError::Invalid(
                "video_subtitles_mode must be off, download or embed".to_string(),
            ));
        }
        if !valid_subtitle_langs(&self.video_subtitles_lang) {
            return Err(StoreError::Invalid(
                "video_subtitles_lang must be comma separated language patterns such as es.*,en.*"
                    .to_string(),
            ));
        }
        if !self.video_audio_lang.is_empty() && !valid_language_code(&self.video_audio_lang) {
            return Err(StoreError::Invalid(
                "video_audio_lang must be a language code such as es or es-419".to_string(),
            ));
        }
        if !matches!(self.proxy_mode.as_str(), "system" | "none" | "manual") {
            return Err(StoreError::Invalid(
                "proxy_mode must be system, none or manual".to_string(),
            ));
        }
        if self.proxy_mode == "manual" {
            let url = self.proxy_url.as_deref().unwrap_or_default();
            if !(url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("socks5://"))
            {
                return Err(StoreError::Invalid(
                    "proxy_url must be an http(s) or socks5 URL".to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// Result of the finalizing phase of one task: the post-processing hook (OpenSpec 12 §4)
/// or the antivirus scan (§5).
///
/// Schema v4 persists it in `postprocess_exit` and `postprocess_message` of `downloads`
/// (OpenSpec 08 §4.2.2), so the record survives a daemon restart: [`Store::record_postprocess`]
/// writes it and [`Store::postprocess`] reads it back, memory first and database second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostprocessRecord {
    /// Exit code of the hook or of the scanner; `None` when it timed out, was killed,
    /// never started or never ran at all.
    pub exit_code: Option<i32>,
    /// Bounded human message: the reason plus the tail of the captured output.
    pub message: String,
}

/// In-memory record of the post-processing outcomes of the running daemon.
///
/// Bounded on purpose: a daemon that runs for weeks must not accumulate one entry per
/// finished task forever. The oldest entries are dropped once [`POSTPROCESS_LOG_LIMIT`]
/// is reached; the outcome of a task that just finished is always the newest one.
#[derive(Default)]
struct PostprocessLog {
    entries: HashMap<String, PostprocessRecord>,
    order: VecDeque<String>,
}

impl PostprocessLog {
    fn insert(&mut self, id: &str, record: PostprocessRecord) {
        if self.entries.insert(id.to_string(), record).is_none() {
            self.order.push_back(id.to_string());
        }
        while self.order.len() > POSTPROCESS_LOG_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn get(&self, id: &str) -> Option<&PostprocessRecord> {
        self.entries.get(id)
    }

    fn remove(&mut self, id: &str) {
        self.entries.remove(id);
        self.order.retain(|entry| entry != id);
    }
}

/// How many post-processing records stay in memory.
pub const POSTPROCESS_LOG_LIMIT: usize = 256;

/// Totals of `stats.summary` (Fase 5, item 4): task counts by outcome and
/// the payload bytes of the completed tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StatsTotals {
    /// Every task in the table, whatever its status.
    pub downloads: i64,
    /// Tasks with status `completed`.
    pub completed: i64,
    /// Tasks with status `failed`.
    pub failed: i64,
    /// Tasks with status `cancelled`.
    pub cancelled: i64,
    /// Sum over the completed tasks of `total_bytes` when it exists and
    /// of `downloaded_bytes` otherwise: the completed payload, in bytes.
    pub bytes_downloaded: i64,
}

/// One daily bucket of `stats.summary`: completions of one calendar day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsDay {
    /// UTC date, `YYYY-MM-DD` (SQLite `date(completed_at)`).
    pub date: String,
    /// Tasks completed that day.
    pub completed: i64,
    /// Their payload bytes, with the rule of [`StatsTotals::bytes_downloaded`].
    pub bytes: i64,
}

/// The whole `stats.summary` answer: totals, counts per status, per
/// download type and per category (a NULL category counts as `"none"`),
/// and the daily buckets of the last 30 days: only the days that saw a
/// completion, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatsSummary {
    /// Outcome totals.
    pub totals: StatsTotals,
    /// Count per status present in the table.
    pub by_status: BTreeMap<String, i64>,
    /// Count per `download_type` present in the table.
    pub by_type: BTreeMap<String, i64>,
    /// Count per category; tasks without one count under `"none"`.
    pub by_category: BTreeMap<String, i64>,
    /// Daily completion buckets of the last 30 days, ascending.
    pub last_30_days: Vec<StatsDay>,
}

/// The database handle. One connection guarded by a mutex: the daemon issues short
/// statements, and WAL keeps readers from blocking the writer.
pub struct Store {
    conn: Mutex<Connection>,
    path: PathBuf,
    postprocess: Mutex<PostprocessLog>,
}

impl Store {
    /// Open (creating if needed) the database and apply migrations.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            set_mode(parent, 0o700)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "wal_autocheckpoint", 1000)?;
        let store = Store {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
            postprocess: Mutex::new(PostprocessLog::default()),
        };
        store.migrate()?;
        set_mode(path, 0o600)?;
        Ok(store)
    }

    /// Path of the database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Apply every pending migration inside one transaction.
    pub fn migrate(&self) -> Result<i64> {
        let conn = self.lock();
        let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current >= SCHEMA_VERSION {
            return Ok(current);
        }
        let tx = conn.unchecked_transaction()?;
        if current < 1 {
            tx.execute_batch(SCHEMA_SQL)?;
        }
        if current < 2 {
            // SQLite cannot alter a CHECK constraint, so the wider `download_type` list
            // needs a table rebuild. Foreign keys are disabled for the swap; the child
            // tables keep referencing `downloads` after the rename.
            tx.execute_batch("PRAGMA foreign_keys = OFF")?;
            tx.execute_batch(MEDIA_REBUILD_SQL)?;
            tx.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        if current < 3 {
            tx.execute_batch("PRAGMA foreign_keys = OFF")?;
            tx.execute_batch(TORRENT_REBUILD_SQL)?;
            tx.execute_batch("PRAGMA foreign_keys = ON")?;
        }
        if current < 4 {
            // No CHECK constraint changes, so `ALTER TABLE ... ADD COLUMN` is enough and
            // every existing row stays where it is. The guard on `pragma_table_info`
            // covers the two paths that already have the columns: a database created from
            // `schema.sql` (whose table was rebuilt by v2/v3 without them, so they are
            // added here) and a re-run of this step after an interrupted upgrade.
            for (column, kind) in V4_COLUMNS {
                if !has_column(&tx, "downloads", column)? {
                    tx.execute_batch(&format!("ALTER TABLE downloads ADD COLUMN {column} {kind}"))?;
                }
            }
        }
        if current < 5 {
            // The login moves from "host" to "exact origin". Existing rows keep their
            // `domain` and get an empty origin: they are listed but never used to inject
            // until the user sets one, because guessing a scheme would send credentials
            // to an origin nobody chose. A v2 fixture can reach this step without the
            // table, so it is created with the current shape instead of being altered.
            let has_table = tx
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'site_logins'",
                    [],
                    |_| Ok(true),
                )
                .unwrap_or(false);
            if has_table {
                for (column, kind) in V5_SITE_LOGIN_COLUMNS {
                    if !has_column(&tx, "site_logins", column)? {
                        tx.execute_batch(&format!(
                            "ALTER TABLE site_logins ADD COLUMN {column} {kind}"
                        ))?;
                    }
                }
            } else {
                tx.execute_batch(
                    "CREATE TABLE site_logins (
                        domain TEXT PRIMARY KEY,
                        username TEXT NOT NULL,
                        keyring_secret_id TEXT NOT NULL,
                        origin TEXT NOT NULL DEFAULT ''
                    );",
                )?;
            }
        }
        if current < 6 && !has_column(&tx, "downloads", "scheduled_at")? {
            tx.execute_batch("ALTER TABLE downloads ADD COLUMN scheduled_at TEXT")?;
        }
        if current < 7 {
            // Packages are additive: an existing download gets `package_id NULL`, which
            // means "loose", and no table is rebuilt. `ON DELETE SET NULL` keeps a
            // download alive when its package disappears.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS packages (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    source TEXT NOT NULL DEFAULT 'manual',
                    source_ref TEXT,
                    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
                );",
            )?;
            if !has_column(&tx, "downloads", "package_id")? {
                tx.execute_batch(
                    "ALTER TABLE downloads ADD COLUMN package_id TEXT
                     REFERENCES packages(id) ON DELETE SET NULL",
                )?;
            }
            tx.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_downloads_package ON downloads(package_id)",
            )?;
        }
        if current < 8 {
            // RSS is additive: two new tables and nothing touched, so an existing download
            // list survives the upgrade untouched.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS rss_feeds (
                    id TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    name TEXT NOT NULL,
                    filter_regex TEXT,
                    destination TEXT NOT NULL,
                    check_interval_mins INTEGER NOT NULL DEFAULT 60,
                    last_checked_at INTEGER
                );
                CREATE TABLE IF NOT EXISTS rss_seen_items (
                    feed_id TEXT NOT NULL REFERENCES rss_feeds(id) ON DELETE CASCADE,
                    guid TEXT NOT NULL,
                    first_seen_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    PRIMARY KEY (feed_id, guid)
                );",
            )?;
        }
        if current < 12 {
            // The last RSS error per feed is additive: two nullable columns, and every
            // existing feed simply has no error recorded yet (Fase 3).
            for (column, kind) in [("last_error", "TEXT"), ("last_error_at", "INTEGER")] {
                if !has_column(&tx, "rss_feeds", column)? {
                    tx.execute_batch(&format!("ALTER TABLE rss_feeds ADD COLUMN {column} {kind}"))?;
                }
            }
        }
        if current < 11 {
            // Debrid accounts are additive. The per-provider alias keeps working when the
            // table is empty, so an existing installation loses nothing on upgrade.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS debrid_accounts (
                    id TEXT PRIMARY KEY,
                    provider TEXT NOT NULL,
                    label TEXT NOT NULL,
                    priority INTEGER NOT NULL DEFAULT 100,
                    enabled INTEGER NOT NULL DEFAULT 1
                );",
            )?;
        }
        if current < 10 {
            // Remote devices are additive: one table, and the older single-token alias keeps
            // working until the user pairs a device.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS remote_devices (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    token_digest TEXT NOT NULL UNIQUE,
                    paired_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP,
                    last_seen_at TIMESTAMP
                );",
            )?;
        }
        if current < 9 {
            // Site rules are additive: one new table, no rebuild, and the existing rows of
            // every other table stay exactly where they are.
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS site_rules (
                    id TEXT PRIMARY KEY,
                    domain_pattern TEXT NOT NULL UNIQUE,
                    user_agent TEXT,
                    max_connections INTEGER,
                    browser_like INTEGER NOT NULL DEFAULT 0,
                    headers_secret_id TEXT,
                    created_at TIMESTAMP DEFAULT CURRENT_TIMESTAMP
                );",
            )?;
        }
        if current < 13 && !has_column(&tx, "downloads", "password_required")? {
            // Fase 5, ítem 7: a finished task whose archive waits for an
            // extraction password. Additive, default false: every existing
            // task simply is not waiting.
            tx.execute_batch(
                "ALTER TABLE downloads ADD COLUMN password_required INTEGER NOT NULL DEFAULT 0",
            )?;
        }
        if current < 14 && !has_column(&tx, "downloads", "category")? {
            // Fase 5, ítem 1: the category resolved at add time. Additive and
            // nullable: every existing task simply has no category yet.
            tx.execute_batch("ALTER TABLE downloads ADD COLUMN category TEXT")?;
        }
        if current < 15 {
            // Fase 5, ítem 2: the link before the Debrid resolution and the
            // refresh counter. Additive: existing tasks have no source link
            // (nothing to re-resolve) and zero refreshes.
            if !has_column(&tx, "downloads", "source_url")? {
                tx.execute_batch("ALTER TABLE downloads ADD COLUMN source_url TEXT")?;
            }
            if !has_column(&tx, "downloads", "refresh_count")? {
                tx.execute_batch(
                    "ALTER TABLE downloads ADD COLUMN refresh_count INTEGER NOT NULL DEFAULT 0",
                )?;
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(SCHEMA_VERSION)
    }

    /// Debrid accounts, best priority first.
    pub fn debrid_accounts(&self) -> Result<Vec<DebridAccountRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, provider, label, priority, enabled
             FROM debrid_accounts ORDER BY priority, id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(DebridAccountRecord {
                    id: row.get(0)?,
                    provider: row.get(1)?,
                    label: row.get(2)?,
                    priority: row.get(3)?,
                    enabled: row.get::<_, i64>(4)? != 0,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Insert or replace one debrid account.
    pub fn upsert_debrid_account(&self, record: &DebridAccountRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO debrid_accounts (id, provider, label, priority, enabled)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                label = excluded.label,
                priority = excluded.priority,
                enabled = excluded.enabled",
            params![
                record.id,
                record.provider,
                record.label,
                record.priority,
                record.enabled as i64,
            ],
        )?;
        Ok(())
    }

    /// Remove one account; the caller deletes its keyring entry.
    pub fn remove_debrid_account(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        let removed = conn.execute("DELETE FROM debrid_accounts WHERE id = ?1", params![id])?;
        Ok(removed > 0)
    }

    /// Paired devices, oldest first.
    pub fn remote_devices(&self) -> Result<Vec<RemoteDeviceRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, token_digest, paired_at, last_seen_at
             FROM remote_devices ORDER BY paired_at, id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(RemoteDeviceRecord {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    token_digest: row.get(2)?,
                    paired_at: row.get(3)?,
                    last_seen_at: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Pair a device. Only the digest is stored.
    pub fn add_remote_device(&self, id: &str, name: &str, digest: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO remote_devices (id, name, token_digest) VALUES (?1, ?2, ?3)",
            params![id, name, digest],
        )?;
        Ok(())
    }

    /// Remove one device; the others keep working.
    pub fn remove_remote_device(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        let removed = conn.execute("DELETE FROM remote_devices WHERE id = ?1", params![id])?;
        Ok(removed > 0)
    }

    /// Device owning `digest`, when it exists.
    pub fn remote_device_by_digest(&self, digest: &str) -> Result<Option<RemoteDeviceRecord>> {
        Ok(self
            .remote_devices()?
            .into_iter()
            .find(|device| device.token_digest == digest))
    }

    /// Record that a device just used the API.
    pub fn touch_remote_device(&self, id: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE remote_devices SET last_seen_at = CURRENT_TIMESTAMP WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Every stored rule, newest pattern first is left to the caller.
    pub fn site_rules(&self) -> Result<Vec<SiteRuleRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, domain_pattern, user_agent, max_connections, browser_like,
                    headers_secret_id
             FROM site_rules
             ORDER BY domain_pattern",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(SiteRuleRecord {
                    id: row.get(0)?,
                    domain_pattern: row.get(1)?,
                    user_agent: row.get(2)?,
                    max_connections: row.get(3)?,
                    browser_like: row.get::<_, i64>(4)? != 0,
                    headers_secret_id: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Insert or replace one rule. The caller stores the headers in the secret store and
    /// passes only their alias here: the database never sees a header value.
    pub fn upsert_site_rule(&self, record: &SiteRuleRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO site_rules
                (id, domain_pattern, user_agent, max_connections, browser_like,
                 headers_secret_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                domain_pattern = excluded.domain_pattern,
                user_agent = excluded.user_agent,
                max_connections = excluded.max_connections,
                browser_like = excluded.browser_like,
                headers_secret_id = excluded.headers_secret_id",
            params![
                record.id,
                record.domain_pattern,
                record.user_agent,
                record.max_connections,
                record.browser_like as i64,
                record.headers_secret_id,
            ],
        )?;
        Ok(())
    }

    /// Remove one rule; the secret of its headers is the caller's to delete.
    pub fn delete_site_rule(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        let removed = conn.execute("DELETE FROM site_rules WHERE id = ?1", params![id])?;
        Ok(removed > 0)
    }

    /// Rule that applies to `host`, if any. The caller resolves the headers afterwards.
    pub fn site_rule_for(&self, host: &str) -> Result<Option<SiteRuleRecord>> {
        Ok(self
            .site_rules()?
            .into_iter()
            .find(|rule| rule.matches(host)))
    }

    /// Schema version of the file on disk.
    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.lock();
        Ok(conn.pragma_query_value(None, "user_version", |row| row.get(0))?)
    }

    /// Journal mode, asserted by the tests to be `wal`.
    pub fn journal_mode(&self) -> Result<String> {
        let conn = self.lock();
        Ok(conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?)
    }

    /// Insert a new task.
    pub fn insert_download(&self, record: &DownloadRecord) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO downloads (
                id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes,
                status, supports_ranges, etag, last_modified, content_type, expected_checksum,
                error_code, error_message, retry_count, priority, queue_name, download_type,
                media_kind, media_format, playlist_title, playlist_count, batch_id,
                quarantine_path, postprocess_exit, postprocess_message, scheduled_at, password_required,
                category, source_url, refresh_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
                       ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32)",
            params![
                record.id,
                record.url,
                record.final_url,
                record.final_path,
                record.temp_path,
                record.total_bytes,
                record.downloaded_bytes,
                record.status.as_str(),
                record.supports_ranges as i64,
                record.etag,
                record.last_modified,
                record.content_type,
                record.expected_checksum,
                record.error_code,
                record.error_message,
                record.retry_count,
                record.priority,
                record.queue_name,
                record.download_type,
                record.media_kind,
                record.media_format,
                record.playlist_title,
                record.playlist_count,
                record.batch_id,
                record.quarantine_path,
                record.postprocess_exit,
                record.postprocess_message,
                record.scheduled_at,
                record.password_required as i64,
                record.category,
                record.source_url,
                record.refresh_count as i64,
            ],
        )?;
        Ok(())
    }

    /// Insert a torrent metadata row.
    pub fn insert_torrent(
        &self,
        download_id: &str,
        info_hash: &str,
        source: &str,
        seed_after_complete: bool,
        files_count: u32,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO torrents (download_id, info_hash, source, seed_after_complete, files_count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![download_id, info_hash, source, seed_after_complete as i64, files_count],
        )?;
        Ok(())
    }

    /// Insert a torrent file row.
    pub fn insert_torrent_file(
        &self,
        download_id: &str,
        file_index: u32,
        path: &str,
        length: u64,
        selected: bool,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO torrent_files (download_id, file_index, path, length, selected)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                download_id,
                file_index,
                path,
                length as i64,
                selected as i64
            ],
        )?;
        Ok(())
    }

    /// Insert every `torrent_files` row of one task in a single transaction, so a torrent
    /// is either fully enumerated or not enumerated at all.
    pub fn insert_torrent_files(
        &self,
        download_id: &str,
        files: &[TorrentFileInsert],
    ) -> Result<()> {
        let conn = self.lock();
        let tx = conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO torrent_files (download_id, file_index, path, length, selected)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for file in files {
                stmt.execute(params![
                    download_id,
                    file.file_index,
                    file.path,
                    file.length as i64,
                    file.selected as i64
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Get torrent record by download ID.
    pub fn get_torrent(&self, download_id: &str) -> Result<Option<TorrentRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT download_id, info_hash, source, seed_after_complete, uploaded_bytes, peers, files_count
             FROM torrents WHERE download_id = ?1"
        )?;
        let row = stmt
            .query_row(params![download_id], |row| {
                Ok(TorrentRecord {
                    download_id: row.get(0)?,
                    info_hash: row.get(1)?,
                    source: row.get(2)?,
                    seed_after_complete: row.get::<_, i64>(3)? != 0,
                    uploaded_bytes: row.get::<_, i64>(4)? as u64,
                    peers: row.get::<_, i64>(5)? as u32,
                    files_count: row.get::<_, i64>(6)? as u32,
                })
            })
            .optional()?;
        Ok(row)
    }

    /// Get torrent files for a download ID.
    pub fn torrent_files(&self, download_id: &str) -> Result<Vec<TorrentFileRecord>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT download_id, file_index, path, length, selected
             FROM torrent_files WHERE download_id = ?1 ORDER BY file_index ASC",
        )?;
        let rows = stmt.query_map(params![download_id], |row| {
            Ok(TorrentFileRecord {
                download_id: row.get(0)?,
                file_index: row.get::<_, i64>(1)? as u32,
                path: row.get(2)?,
                length: row.get::<_, i64>(3)? as u64,
                selected: row.get::<_, i64>(4)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Of `paths` (relative paths as `torrent_files.path` stores them), the ones
    /// owned by a task whose destination folder is `destination_dir` (Fase 5,
    /// items 8+9).
    ///
    /// Ownership is exact: a row in `torrent_files` with the same relative path
    /// whose task's destination folder — the parent of its `final_path` — is
    /// the folder asked about. The parent comparison happens in Rust because
    /// `final_path` is a filesystem path, not a SQL string to slice.
    pub fn owned_torrent_file_paths(
        &self,
        destination_dir: &Path,
        paths: &[String],
    ) -> Result<HashSet<String>> {
        let mut owned = HashSet::new();
        if paths.is_empty() {
            return Ok(owned);
        }
        let conn = self.lock();
        let placeholders = vec!["?"; paths.len()].join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT tf.path, d.final_path FROM torrent_files tf
             JOIN downloads d ON d.id = tf.download_id
             WHERE tf.path IN ({placeholders})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(paths.iter()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (path, final_path) = row?;
            if Path::new(&final_path).parent() == Some(destination_dir) {
                owned.insert(path);
            }
        }
        Ok(owned)
    }

    /// Update lifecycle state and error fields.
    pub fn set_status(
        &self,
        id: &str,
        status: DownloadStatus,
        error: Option<(i64, String)>,
    ) -> Result<()> {
        let conn = self.lock();
        let (code, message) = match &error {
            Some((code, message)) => (Some(*code), Some(message.clone())),
            None => (None, None),
        };
        let completed = if status == DownloadStatus::Completed {
            "CURRENT_TIMESTAMP"
        } else {
            "completed_at"
        };
        conn.execute(
            &format!(
                "UPDATE downloads SET status = ?2, error_code = ?3, error_message = ?4,
                 completed_at = {completed} WHERE id = ?1"
            ),
            params![id, status.as_str(), code, message],
        )?;
        Ok(())
    }

    /// Persist what the probe learned: size, range support and validators.
    pub fn set_probe_result(
        &self,
        id: &str,
        total_bytes: Option<u64>,
        supports_ranges: bool,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE downloads SET total_bytes = COALESCE(?2, total_bytes),
             supports_ranges = ?3, etag = COALESCE(?4, etag),
             last_modified = COALESCE(?5, last_modified) WHERE id = ?1",
            params![
                id,
                total_bytes.map(|value| value as i64),
                supports_ranges as i64,
                etag,
                last_modified
            ],
        )?;
        Ok(())
    }

    /// Persist the offsets and validators of one task after a checkpoint.
    ///
    /// `total_bytes`, `etag` and `last_modified` are optional: a checkpoint only keeps
    /// the value already stored for them.
    pub fn save_checkpoint(&self, id: &str, state: &Checkpoint<'_>) -> Result<()> {
        let Checkpoint {
            segments,
            downloaded_bytes,
            total_bytes,
            etag,
            last_modified,
            supports_ranges,
        } = state;
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM segments WHERE download_id = ?1", params![id])?;
        for segment in segments.iter() {
            // The primary key is the table-wide rowid: the engine's per-download
            // segment ids cannot be reused across tasks (two downloads would collide).
            // The row identity that matters to the contract is
            // `UNIQUE(download_id, start_offset)`.
            tx.execute(
                "INSERT INTO segments
                    (download_id, start_offset, end_offset, next_offset, status)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    segment.start as i64,
                    segment.end as i64,
                    segment.next as i64,
                    if segment.next > segment.end {
                        "completed"
                    } else {
                        "active"
                    },
                ],
            )?;
        }
        tx.execute(
            "UPDATE downloads SET downloaded_bytes = ?2, total_bytes = COALESCE(?3, total_bytes),
             etag = COALESCE(?4, etag), last_modified = COALESCE(?5, last_modified),
             supports_ranges = ?6 WHERE id = ?1",
            params![
                id,
                *downloaded_bytes as i64,
                total_bytes.map(|v| v as i64),
                etag,
                last_modified,
                *supports_ranges as i64
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Update only the counters, used by progress events that do not checkpoint.
    pub fn update_progress(&self, id: &str, downloaded: u64, total: Option<u64>) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE downloads SET downloaded_bytes = ?2, total_bytes = COALESCE(?3, total_bytes)
             WHERE id = ?1",
            params![id, downloaded as i64, total.map(|v| v as i64)],
        )?;
        Ok(())
    }

    /// Mark a partial stream as finished with the bytes that actually reached disk.
    ///
    /// Used by `download.keep`: a single stream with no declared size cannot be resumed,
    /// and discarding it wastes what the user already paid for. The caller must have
    /// verified that the file exists and that the task is not running.
    pub fn keep_partial(&self, id: &str, bytes: u64) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE downloads SET downloaded_bytes = ?2, total_bytes = ?2,
                 status = 'completed', completed_at = CURRENT_TIMESTAMP,
                 error_code = NULL, error_message = NULL
             WHERE id = ?1",
            params![id, bytes as i64],
        )?;
        Ok(())
    }

    /// Fetch one task by id.
    pub fn get(&self, id: &str) -> Result<Option<DownloadRecord>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes,
                    status, supports_ranges, etag, last_modified, content_type, expected_checksum,
                    error_code, error_message, retry_count, priority, queue_name, download_type,
                    created_at, completed_at,
                    media_kind, media_format, playlist_title, playlist_count, batch_id,
                    quarantine_path, postprocess_exit, postprocess_message, scheduled_at, password_required, category, source_url, refresh_count
             FROM downloads WHERE id = ?1",
        )?;
        let row = statement.query_row(params![id], row_to_record).optional()?;
        Ok(row)
    }

    /// List tasks, newest first, filtered and paginated.
    pub fn list(
        &self,
        filter: Option<DownloadStatus>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<DownloadRecord>> {
        let conn = self.lock();
        let limit = limit.clamp(1, 1000) as i64;
        let offset = offset as i64;
        let mut rows = Vec::new();
        match filter {
            Some(status) => {
                let mut statement = conn.prepare(
                    "SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes,
                            status, supports_ranges, etag, last_modified, content_type, expected_checksum,
                            error_code, error_message, retry_count, priority, queue_name, download_type,
                            created_at, completed_at,
                            media_kind, media_format, playlist_title, playlist_count, batch_id,
                    quarantine_path, postprocess_exit, postprocess_message, scheduled_at, password_required, category, source_url, refresh_count
                     FROM downloads WHERE status = ?3 ORDER BY created_at DESC, rowid DESC LIMIT ?1 OFFSET ?2",
                )?;
                let mapped =
                    statement.query_map(params![limit, offset, status.as_str()], row_to_record)?;
                for row in mapped {
                    rows.push(row?);
                }
            }
            None => {
                let mut statement = conn.prepare(
                    "SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes,
                            status, supports_ranges, etag, last_modified, content_type, expected_checksum,
                            error_code, error_message, retry_count, priority, queue_name, download_type,
                            created_at, completed_at,
                            media_kind, media_format, playlist_title, playlist_count, batch_id,
                    quarantine_path, postprocess_exit, postprocess_message, scheduled_at, password_required, category, source_url, refresh_count
                     FROM downloads ORDER BY created_at DESC, rowid DESC LIMIT ?1 OFFSET ?2",
                )?;
                let mapped = statement.query_map(params![limit, offset], row_to_record)?;
                for row in mapped {
                    rows.push(row?);
                }
            }
        }
        Ok(rows)
    }

    /// Tasks of one queue that are waiting for a slot, highest priority first.
    ///
    /// `limit` is the number of free slots the caller has, so the scheduler never reads
    /// more candidates than it can start.
    pub fn pending_for_queue(&self, queue: &str, limit: usize) -> Result<Vec<DownloadRecord>> {
        let conn = self.lock();
        let limit = limit.clamp(1, 1000) as i64;
        let mut statement = conn.prepare(
            "SELECT id, url, final_url, final_path, temp_path, total_bytes, downloaded_bytes,
                    status, supports_ranges, etag, last_modified, content_type, expected_checksum,
                    error_code, error_message, retry_count, priority, queue_name, download_type,
                    created_at, completed_at,
                    media_kind, media_format, playlist_title, playlist_count, batch_id,
                    quarantine_path, postprocess_exit, postprocess_message, scheduled_at, password_required, category, source_url, refresh_count
             FROM downloads WHERE queue_name = ?1 AND status = 'pending'
             ORDER BY priority DESC, created_at ASC, rowid ASC LIMIT ?2",
        )?;
        let mapped = statement.query_map(params![queue, limit], row_to_record)?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// Tasks of one queue that occupy a `max_active` slot right now.
    ///
    /// A paused task does not hold a slot and neither does a terminal one, exactly the
    /// state list OpenSpec 12 §3 names.
    /// Tasks in flight across every queue, which is what sleep inhibition watches.
    pub fn active_transfer_count(&self) -> Result<u32> {
        let conn = self.lock();
        let count = conn.query_row(
            "SELECT COUNT(*) FROM downloads WHERE status IN
             ('downloading', 'probing', 'retrying', 'verifying', 'finalizing')",
            [],
            |row| row.get::<_, u32>(0),
        )?;
        Ok(count)
    }

    pub fn active_count(&self, queue: &str) -> Result<u32> {
        Ok(self.active_ids(queue)?.len() as u32)
    }

    /// Ids of the tasks of one queue that occupy a `max_active` slot right now.
    ///
    /// The manager merges this set with the tasks it has already spawned but not yet
    /// marked, so two concurrent starts can never see the same free slot twice.
    pub fn active_ids(&self, queue: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id FROM downloads WHERE queue_name = ?1 AND status IN
             ('downloading', 'probing', 'retrying', 'verifying', 'finalizing')",
        )?;
        let mapped = statement.query_map(params![queue], |row| row.get::<_, String>(0))?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// Segments of one task, ordered by start offset.
    pub fn segments(&self, id: &str) -> Result<Vec<SegmentRow>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id, start_offset, end_offset, next_offset FROM segments
             WHERE download_id = ?1 ORDER BY start_offset ASC",
        )?;
        let mapped = statement.query_map(params![id], |row| {
            Ok(SegmentRow {
                id: row.get::<_, i64>(0)? as u32,
                start: row.get::<_, i64>(1)? as u64,
                end: row.get::<_, i64>(2)? as u64,
                next: row.get::<_, i64>(3)? as u64,
            })
        })?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// Ids of every task in exactly one lifecycle state, oldest first.
    ///
    /// Used by `download.clean_completed`, which must reach every finished row and not
    /// just a page of them.
    pub fn ids_in_status(&self, status: DownloadStatus) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id FROM downloads WHERE status = ?1 ORDER BY created_at ASC, rowid ASC",
        )?;
        let mapped =
            statement.query_map(params![status.as_str()], |row| row.get::<_, String>(0))?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// Delete a task and everything that cascades from it.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let affected = {
            let conn = self.lock();
            conn.execute("DELETE FROM downloads WHERE id = ?1", params![id])?
        };
        self.postprocess
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(id);
        Ok(affected > 0)
    }

    /// Record the finalizing outcome of a task, in memory and in the database.
    ///
    /// The row is updated with the same struct; a task id that does not exist (a caller
    /// that records before inserting) keeps the in-memory entry only. A write that fails
    /// is logged and never aborts a task that already finished downloading.
    /// Set or clear the extraction-password wait of a task (Fase 5, ítem 7).
    pub fn set_password_required(&self, id: &str, required: bool) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE downloads SET password_required = ?2 WHERE id = ?1",
            params![id, required as i64],
        )?;
        Ok(())
    }

    /// Substitute the URL of a task with a refreshed link (Fase 5, item 2):
    /// `final_url` is cleared (the old redirect chain is gone) and
    /// `refresh_count` grows by one. Everything else — segments,
    /// `downloaded_bytes`, `etag`/`last_modified`, status and error — is
    /// deliberately untouched: the engine re-probes on the next start and
    /// its validator logic decides whether the downloaded bytes still
    /// belong to the file the new link serves. Returns whether the task
    /// exists.
    pub fn apply_refresh(&self, id: &str, new_url: &str) -> Result<bool> {
        let conn = self.lock();
        let affected = conn.execute(
            "UPDATE downloads SET url = ?2, final_url = NULL,
                 refresh_count = refresh_count + 1
             WHERE id = ?1",
            params![id, new_url],
        )?;
        Ok(affected > 0)
    }

    pub fn record_postprocess(&self, id: &str, record: PostprocessRecord) {
        self.postprocess
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(id, record.clone());
        let written = self.lock().execute(
            "UPDATE downloads SET postprocess_exit = ?2, postprocess_message = ?3 WHERE id = ?1",
            params![id, record.exit_code, record.message],
        );
        if let Err(err) = written {
            tracing::warn!(task_id = %id, error = %err, "cannot persist the post-processing record");
        }
    }

    /// Finalizing outcome of a task: the live memory entry when this process recorded it,
    /// otherwise the persisted row, so a restart does not lose the reason of a failure.
    pub fn postprocess(&self, id: &str) -> Option<PostprocessRecord> {
        let live = self
            .postprocess
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(id)
            .cloned();
        if live.is_some() {
            return live;
        }
        let conn = self.lock();
        conn.query_row(
            "SELECT postprocess_exit, postprocess_message FROM downloads WHERE id = ?1",
            params![id],
            |row| {
                Ok(PostprocessRecord {
                    exit_code: row.get::<_, Option<i64>>(0)?.map(|value| value as i32),
                    message: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Point a task at the file the antivirus moved into the quarantine directory.
    pub fn set_quarantine_path(&self, id: &str, path: Option<&str>) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE downloads SET quarantine_path = ?2 WHERE id = ?1",
            params![id, path],
        )?;
        Ok(())
    }

    /// Non-sensitive headers of a task.
    pub fn headers(&self, id: &str) -> Result<BTreeMap<String, String>> {
        let conn = self.lock();
        let json: Option<String> = conn
            .query_row(
                "SELECT headers_json FROM download_headers WHERE download_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(json
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default())
    }

    /// Replace the non-sensitive headers of a task.
    pub fn set_headers(&self, id: &str, headers: &BTreeMap<String, String>) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO download_headers (download_id, headers_json) VALUES (?1, ?2)
             ON CONFLICT(download_id) DO UPDATE SET headers_json = excluded.headers_json",
            params![
                id,
                serde_json::to_string(headers).unwrap_or_else(|_| "{}".into())
            ],
        )?;
        Ok(())
    }

    /// Secret alias of a task, if any.
    /// Every stored site login, with its origin (empty for a legacy row).
    pub fn site_logins(&self) -> Result<Vec<SiteLoginRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT domain, username, keyring_secret_id, origin FROM site_logins ORDER BY origin, domain",
        )?;
        let rows = stmt
            .query_map([], |row| {
                Ok(SiteLoginRow {
                    domain: row.get(0)?,
                    username: row.get(1)?,
                    alias: row.get(2)?,
                    origin: row.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The login stored for one exact origin, if any.
    ///
    /// A legacy row (empty origin) is never returned: it is listed, but injecting it would
    /// mean guessing the origin.
    pub fn site_login_for_origin(&self, origin: &str) -> Result<Option<SiteLoginRow>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT domain, username, keyring_secret_id, origin FROM site_logins
             WHERE origin = ?1 AND origin <> ''",
        )?;
        let mut rows = stmt.query_map([origin], |row| {
            Ok(SiteLoginRow {
                domain: row.get(0)?,
                username: row.get(1)?,
                alias: row.get(2)?,
                origin: row.get(3)?,
            })
        })?;
        match rows.next() {
            Some(row) => Ok(Some(row?)),
            None => Ok(None),
        }
    }

    /// Insert or replace the login for one exact origin.
    pub fn upsert_site_login(&self, login: &SiteLoginRow) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO site_logins (domain, username, keyring_secret_id, origin)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(domain) DO UPDATE SET
                username = excluded.username,
                keyring_secret_id = excluded.keyring_secret_id,
                origin = excluded.origin",
            rusqlite::params![login.domain, login.username, login.alias, login.origin],
        )?;
        Ok(())
    }

    /// Remove the login of one exact origin. Returns whether a row was deleted.
    pub fn remove_site_login(&self, origin: &str) -> Result<bool> {
        let conn = self.lock();
        let deleted = conn.execute("DELETE FROM site_logins WHERE origin = ?1", [origin])?;
        Ok(deleted > 0)
    }

    pub fn secret_alias(&self, id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        Ok(conn
            .query_row(
                "SELECT keyring_secret_id FROM download_secrets WHERE download_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Point a task at a secret alias.
    pub fn set_secret_alias(&self, id: &str, alias: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO download_secrets (download_id, keyring_secret_id) VALUES (?1, ?2)
             ON CONFLICT(download_id) DO UPDATE SET keyring_secret_id = excluded.keyring_secret_id",
            params![id, alias],
        )?;
        Ok(())
    }

    /// Mark every in-flight task as paused after a restart.
    pub fn recover_crashed(&self) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id FROM downloads WHERE status IN
             ('downloading', 'probing', 'verifying', 'finalizing', 'retrying')",
        )?;
        let ids: Vec<String> = statement
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?;
        drop(statement);
        conn.execute(
            "UPDATE downloads SET status = 'paused' WHERE status IN
             ('downloading', 'probing', 'verifying', 'finalizing', 'retrying')",
            [],
        )?;
        Ok(ids)
    }

    /// Effective settings, with defaults for missing keys.
    pub fn settings(&self) -> Result<Settings> {
        let conn = self.lock();
        let mut statement = conn.prepare("SELECT key, value_json FROM settings")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut settings = Settings::default();
        let mut object =
            serde_json::to_value(&settings).unwrap_or(Value::Object(Default::default()));
        for row in rows {
            let (key, raw) = row?;
            if let Value::Object(map) = &mut object {
                if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                    map.insert(key, value);
                }
            }
        }
        settings = serde_json::from_value(object)
            .map_err(|err| StoreError::Invalid(format!("stored settings are invalid: {err}")))?;
        // Older releases stored their own default list as a row. Upgrade that exact
        // default in memory for existing profiles by union, so formats only the old
        // default had are kept; a list the user customized is left untouched. Keys
        // written before they existed already took their default above.
        for legacy in [
            LEGACY_CAPTURE_EXTENSIONS_0_1_1,
            LEGACY_CAPTURE_EXTENSIONS_0_1_0,
        ] {
            if is_legacy_capture_list(&settings.capture_extensions, legacy) {
                settings.capture_extensions = upgraded_capture_list(legacy);
                break;
            }
        }
        Ok(settings)
    }

    /// Replace a stored `download_dir` that is still the historical default.
    ///
    /// Only the exact 0.0.1 default (`$HOME/Downloads`) is migrated, and only once:
    /// a directory the user chose is never rewritten. Returns whether it migrated.
    pub fn migrate_download_dir(&self, legacy: &str, resolved: &str) -> Result<bool> {
        let current = self.settings()?;
        if current.download_dir != legacy || legacy == resolved {
            return Ok(false);
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('download_dir', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![Value::String(resolved.to_string()).to_string()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Apply a partial update and persist only the keys the caller sent.
    pub fn update_settings(&self, patch: &serde_json::Map<String, Value>) -> Result<Settings> {
        let mut settings = self.settings()?;
        settings.apply_patch(patch)?;
        let object =
            serde_json::to_value(&settings).map_err(|err| StoreError::Invalid(err.to_string()))?;
        let Value::Object(map) = object else {
            return Err(StoreError::Invalid(
                "settings are not an object".to_string(),
            ));
        };
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        for key in patch.keys() {
            let Some(value) = map.get(key) else { continue };
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![key, value.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(settings)
    }

    /// Queues with their live counters.
    pub fn queues(&self) -> Result<Vec<QueueRow>> {
        let conn = self.lock();
        let mut statement =
            conn.prepare("SELECT name, max_active FROM queues ORDER BY name ASC")?;
        let mapped = statement.query_map([], |row| {
            Ok(QueueRow {
                name: row.get(0)?,
                max_active: row.get::<_, i64>(1)? as u32,
            })
        })?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row?);
        }
        Ok(rows)
    }

    /// Create a queue with validated name and concurrency.
    pub fn create_queue(&self, name: &str, max_active: u32) -> Result<()> {
        if name.is_empty() || name.len() > 64 {
            return Err(StoreError::Queue(
                "queue name must be 1-64 characters".into(),
            ));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        {
            return Err(StoreError::Queue("queue name must match [a-z0-9_-]".into()));
        }
        validate_max_active(max_active)?;
        let conn = self.lock();
        conn.execute(
            "INSERT INTO queues (name, max_active) VALUES (?1, ?2)",
            params![name, max_active as i64],
        )
        .map_err(|err| match err {
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                StoreError::Queue(format!("queue `{name}` already exists"))
            }
            other => StoreError::Sqlite(other),
        })?;
        Ok(())
    }

    /// Change the concurrency of an existing queue.
    ///
    /// `max_active` is read from the `queues` row by every start, so the new value
    /// applies to the next start and never to a task already running (OpenSpec 12 §3):
    /// lowering the limit below the active count leaves the queue in debt until those
    /// tasks end.
    pub fn set_queue_max_active(&self, name: &str, max_active: u32) -> Result<()> {
        validate_max_active(max_active)?;
        let conn = self.lock();
        let affected = conn.execute(
            "UPDATE queues SET max_active = ?2 WHERE name = ?1",
            params![name, max_active as i64],
        )?;
        if affected == 0 {
            return Err(StoreError::Queue(format!("queue `{name}` does not exist")));
        }
        Ok(())
    }

    /// Remove a queue; its pending tasks move to `main`.
    pub fn remove_queue(&self, name: &str) -> Result<()> {
        if name == "main" {
            return Err(StoreError::Queue("the main queue cannot be removed".into()));
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let active: i64 = tx.query_row(
            "SELECT COUNT(*) FROM downloads WHERE queue_name = ?1 AND status IN
             ('downloading', 'probing', 'retrying', 'verifying', 'finalizing')",
            params![name],
            |row| row.get(0),
        )?;
        if active > 0 {
            return Err(StoreError::Queue(format!(
                "queue `{name}` still has {active} active task(s)"
            )));
        }
        tx.execute(
            "UPDATE downloads SET queue_name = 'main' WHERE queue_name = ?1",
            params![name],
        )?;
        tx.execute("DELETE FROM queues WHERE name = ?1", params![name])?;
        tx.commit()?;
        Ok(())
    }

    /// Persisted schedule of one queue (`queue_schedule:<name>`), if any.
    ///
    /// It lives in `settings`, so `settings.get` never returns it (OpenSpec 07 §3.10).
    pub fn queue_schedule(&self, name: &str) -> Result<Option<Value>> {
        let conn = self.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = ?1",
                params![format!("queue_schedule:{name}")],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok()))
    }

    /// Store the scheduler of a queue.
    ///
    /// The window is validated here so a schedule the scheduler could not evaluate is
    /// never persisted (OpenSpec 12 §2); `action_on_complete` keeps accepting free text
    /// and is reduced to `none` when it is read, as OpenSpec 07 §3.11 specifies.
    pub fn schedule_queue(&self, name: &str, schedule: &Value) -> Result<()> {
        for key in ["start_time", "stop_time"] {
            match schedule.get(key) {
                None | Some(Value::Null) => {}
                Some(Value::String(value)) if parse_hh_mm(value).is_some() => {}
                Some(_) => {
                    return Err(StoreError::Invalid(format!(
                        "schedule.{key} must be HH:MM between 00:00 and 23:59"
                    )))
                }
            }
        }
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM queues WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::Queue(format!("queue `{name}` does not exist")));
        }
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![format!("queue_schedule:{name}"), schedule.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let status: String = row.get(7)?;
    let final_path: String = row.get(3)?;
    let filename = Path::new(&final_path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(DownloadRecord {
        id: row.get(0)?,
        url: row.get(1)?,
        final_url: row.get(2)?,
        final_path,
        temp_path: row.get(4)?,
        total_bytes: row.get::<_, Option<i64>>(5)?.map(|value| value as u64),
        downloaded_bytes: row.get::<_, i64>(6)? as u64,
        status: DownloadStatus::parse(&status).unwrap_or(DownloadStatus::Failed),
        supports_ranges: row.get::<_, i64>(8)? != 0,
        etag: row.get(9)?,
        last_modified: row.get(10)?,
        content_type: row.get(11)?,
        expected_checksum: row.get(12)?,
        error_code: row.get(13)?,
        error_message: row.get(14)?,
        retry_count: row.get::<_, i64>(15)? as u32,
        priority: row.get(16)?,
        queue_name: row.get(17)?,
        download_type: row.get(18)?,
        created_at: row.get(19)?,
        completed_at: row.get(20)?,
        filename,
        media_kind: row.get(21)?,
        media_format: row.get(22)?,
        playlist_title: row.get(23)?,
        playlist_count: row.get::<_, Option<i64>>(24)?.map(|value| value as u32),
        batch_id: row.get(25)?,
        quarantine_path: row.get(26)?,
        postprocess_exit: row.get::<_, Option<i64>>(27)?.map(|value| value as i32),
        postprocess_message: row.get(28)?,
        scheduled_at: row.get(29)?,
        password_required: row.get::<_, i64>(30)? != 0,
        category: row.get(31)?,
        source_url: row.get(32)?,
        refresh_count: row.get::<_, i64>(33)? as u32,
    })
}

/// Whether `table` already has `column`, so a migration step that also exists in
/// `schema.sql` can run without a duplicate-column error.
/// One RSS/Atom feed the daemon polls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RssFeed {
    /// Feed identifier.
    pub id: String,
    /// Feed URL.
    pub url: String,
    /// Display name.
    pub name: String,
    /// Only items whose title matches this expression are imported.
    pub filter_regex: Option<String>,
    /// Directory the resulting tasks use.
    pub destination: String,
    /// Minutes between polls.
    pub check_interval_mins: u32,
    /// Last poll, in seconds since the epoch.
    pub last_checked_at: Option<i64>,
    /// Stable code of the last failed poll (`ERR_RSS_*`), if it failed.
    pub last_error: Option<String>,
    /// When that failure happened, in seconds since the epoch.
    pub last_error_at: Option<i64>,
}

/// One package of downloads, as `package.list` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRow {
    /// Package identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Where it came from: `manual`, `cnl2` or `gallery`.
    pub source: String,
    /// Optional origin recorded by the importer.
    pub source_ref: Option<String>,
    /// Creation timestamp, as SQLite stores it.
    pub created_at: Option<String>,
    /// Downloads currently grouped in it.
    pub downloads: u32,
}

/// Longest accepted package name, in characters.
pub const PACKAGE_NAME_LIMIT: usize = 120;

/// Trim and validate a package name.
pub fn normalize_package_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(StoreError::Invalid("package name is empty".to_string()));
    }
    if name.chars().count() > PACKAGE_NAME_LIMIT {
        return Err(StoreError::Invalid(format!(
            "package name must not exceed {PACKAGE_NAME_LIMIT} characters"
        )));
    }
    Ok(name.to_string())
}

impl Store {
    /// Create one feed.
    pub fn create_rss_feed(&self, feed: &RssFeed) -> Result<()> {
        self.lock().execute(
            "INSERT INTO rss_feeds (id, url, name, filter_regex, destination, check_interval_mins)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                feed.id,
                feed.url,
                feed.name,
                feed.filter_regex,
                feed.destination,
                feed.check_interval_mins
            ],
        )?;
        Ok(())
    }

    /// Rewrite the editable fields of one feed; `false` when it did not exist.
    ///
    /// Only the columns the caller supplies are written: `last_checked_at`,
    /// `last_error*` and the `rss_seen_items` of the feed survive an edit, so
    /// editing never reimports what was already seen.
    pub fn update_rss_feed(&self, feed: &RssFeed) -> Result<bool> {
        let changed = self.lock().execute(
            "UPDATE rss_feeds SET url = ?2, name = ?3, filter_regex = ?4, destination = ?5,
                    check_interval_mins = ?6
             WHERE id = ?1",
            params![
                feed.id,
                feed.url,
                feed.name,
                feed.filter_regex,
                feed.destination,
                feed.check_interval_mins
            ],
        )?;
        Ok(changed > 0)
    }

    /// Aggregate the whole `downloads` table for `stats.summary`
    /// (Fase 5, item 4). Pure SQL over the local database: no network,
    /// no file access. Bytes only ever come from completed tasks, as
    /// `total_bytes` when the size is known and `downloaded_bytes`
    /// otherwise; failed and cancelled tasks count as tasks, not bytes.
    pub fn stats_summary(&self) -> Result<StatsSummary> {
        let conn = self.lock();
        let totals = conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(status = 'completed'), 0),
                    COALESCE(SUM(status = 'failed'), 0),
                    COALESCE(SUM(status = 'cancelled'), 0),
                    COALESCE(SUM(CASE WHEN status = 'completed'
                                  THEN COALESCE(total_bytes, downloaded_bytes)
                                  ELSE 0 END), 0)
             FROM downloads",
            [],
            |row| {
                Ok(StatsTotals {
                    downloads: row.get(0)?,
                    completed: row.get(1)?,
                    failed: row.get(2)?,
                    cancelled: row.get(3)?,
                    bytes_downloaded: row.get(4)?,
                })
            },
        )?;
        let by_status = Self::count_by(&conn, "status")?;
        let by_type = Self::count_by(&conn, "download_type")?;
        let by_category = Self::count_by(&conn, "COALESCE(category, 'none')")?;
        let mut statement = conn.prepare(
            "SELECT date(completed_at), COUNT(*),
                    COALESCE(SUM(COALESCE(total_bytes, downloaded_bytes)), 0)
             FROM downloads
             WHERE status = 'completed' AND completed_at IS NOT NULL
               AND date(completed_at) >= date('now', '-29 days')
               AND date(completed_at) <= date('now')
             GROUP BY date(completed_at)
             ORDER BY date(completed_at) ASC",
        )?;
        let days = statement
            .query_map([], |row| {
                Ok(StatsDay {
                    date: row.get(0)?,
                    completed: row.get(1)?,
                    bytes: row.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(StatsSummary {
            totals,
            by_status,
            by_type,
            by_category,
            last_30_days: days,
        })
    }

    /// `SELECT <expr>, COUNT(*) ... GROUP BY <expr>`, keyed in order.
    /// `expr` is always one of the fixed expressions above, never input.
    fn count_by(conn: &Connection, expr: &str) -> Result<BTreeMap<String, i64>> {
        let sql =
            format!("SELECT {expr}, COUNT(*) FROM downloads GROUP BY {expr} ORDER BY {expr} ASC");
        let mut statement = conn.prepare(&sql)?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        Ok(rows.collect::<std::result::Result<BTreeMap<_, _>, _>>()?)
    }

    /// Every feed, oldest first.
    pub fn rss_feeds(&self) -> Result<Vec<RssFeed>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id, url, name, filter_regex, destination, check_interval_mins, last_checked_at,
                    last_error, last_error_at
             FROM rss_feeds ORDER BY rowid ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(RssFeed {
                id: row.get(0)?,
                url: row.get(1)?,
                name: row.get(2)?,
                filter_regex: row.get(3)?,
                destination: row.get(4)?,
                check_interval_mins: row.get(5)?,
                last_checked_at: row.get(6)?,
                last_error: row.get(7)?,
                last_error_at: row.get(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Remove one feed and the GUIDs it had seen; `false` when it did not exist.
    pub fn remove_rss_feed(&self, id: &str) -> Result<bool> {
        let conn = self.lock();
        conn.execute("DELETE FROM rss_seen_items WHERE feed_id = ?1", params![id])?;
        let changed = conn.execute("DELETE FROM rss_feeds WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Record one GUID; `true` only the first time, which is what prevents duplicates.
    pub fn mark_rss_seen(&self, feed_id: &str, guid: &str) -> Result<bool> {
        let changed = self.lock().execute(
            "INSERT OR IGNORE INTO rss_seen_items (feed_id, guid) VALUES (?1, ?2)",
            params![feed_id, guid],
        )?;
        Ok(changed > 0)
    }

    /// Whether the feed already imported `guid`.
    pub fn rss_seen(&self, feed_id: &str, guid: &str) -> Result<bool> {
        let count: i64 = self.lock().query_row(
            "SELECT COUNT(*) FROM rss_seen_items WHERE feed_id = ?1 AND guid = ?2",
            params![feed_id, guid],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Stamp the last poll of one feed.
    pub fn set_rss_last_checked(&self, id: &str, timestamp: i64) -> Result<()> {
        self.lock().execute(
            "UPDATE rss_feeds SET last_checked_at = ?2 WHERE id = ?1",
            params![id, timestamp],
        )?;
        Ok(())
    }

    /// Record (or clear, with `None`) the last poll error of one feed, so the failure
    /// survives restarts and the GUI can show it on the feed itself instead of only in
    /// the aggregate answer of one manual check (Fase 3).
    pub fn set_rss_feed_error(&self, id: &str, error: Option<&str>, timestamp: i64) -> Result<()> {
        self.lock().execute(
            "UPDATE rss_feeds SET last_error = ?2, last_error_at = ?3 WHERE id = ?1",
            params![id, error, error.map(|_| timestamp)],
        )?;
        Ok(())
    }

    /// Package one task belongs to, if any: the `downloads.package_id` column that
    /// `assign_package` writes, read back without widening `DownloadRecord`.
    pub fn package_id_of(&self, task_id: &str) -> Result<Option<String>> {
        let conn = self.lock();
        let found = conn.query_row(
            "SELECT package_id FROM downloads WHERE id = ?1",
            params![task_id],
            |row| row.get::<_, Option<String>>(0),
        );
        match found {
            Ok(id) => Ok(id),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Create one package with a caller-chosen id.
    pub fn create_package(
        &self,
        id: &str,
        name: &str,
        source: &str,
        source_ref: Option<&str>,
    ) -> Result<()> {
        let name = normalize_package_name(name)?;
        self.lock().execute(
            "INSERT INTO packages (id, name, source, source_ref) VALUES (?1, ?2, ?3, ?4)",
            params![id, name, source, source_ref],
        )?;
        Ok(())
    }

    /// Every package with its download count, newest first.
    pub fn packages(&self) -> Result<Vec<PackageRow>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT p.id, p.name, p.source, p.source_ref, p.created_at,
                    (SELECT COUNT(*) FROM downloads d WHERE d.package_id = p.id)
             FROM packages p
             ORDER BY p.created_at DESC, p.rowid DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(PackageRow {
                id: row.get(0)?,
                name: row.get(1)?,
                source: row.get(2)?,
                source_ref: row.get(3)?,
                created_at: row.get(4)?,
                downloads: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Rename one package; `false` when the id does not exist.
    pub fn rename_package(&self, id: &str, name: &str) -> Result<bool> {
        let name = normalize_package_name(name)?;
        let changed = self.lock().execute(
            "UPDATE packages SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(changed > 0)
    }

    /// Drop one package; its downloads stay and become loose.
    pub fn delete_package(&self, id: &str) -> Result<bool> {
        let changed = self
            .lock()
            .execute("DELETE FROM packages WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    /// Group one download under a package; `false` when either side does not exist.
    pub fn assign_package(&self, package_id: &str, task_id: &str) -> Result<bool> {
        let changed = self.lock().execute(
            "UPDATE downloads SET package_id = ?1 WHERE id = ?2",
            params![package_id, task_id],
        )?;
        Ok(changed > 0)
    }

    /// Ids of the downloads grouped in one package, in creation order.
    pub fn package_task_ids(&self, package_id: &str) -> Result<Vec<String>> {
        let conn = self.lock();
        let mut statement = conn.prepare(
            "SELECT id FROM downloads WHERE package_id = ?1 ORDER BY created_at ASC, rowid ASC",
        )?;
        let rows = statement.query_map(params![package_id], |row| row.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = conn.prepare(&format!(
        "SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"
    ))?;
    let count: i64 = statement.query_row(params![column], |row| row.get(0))?;
    Ok(count > 0)
}

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(mode);
    std::fs::set_permissions(path, permissions)
}
