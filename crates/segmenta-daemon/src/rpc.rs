//! JSON-RPC 2.0 message types and the NDJSON framing limits of OpenSpec 07.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

/// Protocol version negotiated by `system.hello`.
pub const PROTOCOL_VERSION: u32 = 1;
/// Largest accepted message, including the trailing newline.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// One request line.
#[derive(Debug, Clone, Deserialize)]
pub struct Request {
    /// Must be `"2.0"` when present.
    #[serde(default)]
    pub jsonrpc: Option<String>,
    /// Request identifier echoed back by the response.
    #[serde(default)]
    pub id: Option<Value>,
    /// Method name.
    pub method: String,
    /// Method parameters.
    #[serde(default)]
    pub params: Option<Value>,
}

/// One response line.
#[derive(Debug, Clone, Serialize)]
pub struct Response {
    /// Always `"2.0"`.
    pub jsonrpc: &'static str,
    /// Echoed request identifier; `null` for notifications.
    pub id: Value,
    /// Successful payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// Failure payload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// Build a success response.
    pub fn success(id: Value, result: Value) -> Response {
        Response {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Build an error response.
    pub fn failure(id: Value, error: RpcError) -> Response {
        Response {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// JSON-RPC error object with the numeric codes of OpenSpec 07 §4.
#[derive(Debug, Clone, Serialize)]
pub struct RpcError {
    /// Numeric code.
    pub code: i64,
    /// Human message.
    pub message: String,
    /// Optional structured detail (`{"code": "ERR_*"}` for engine errors).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Build an error with the identifier duplicated into `data.code`.
    pub fn new(code: i64, name: &str, message: impl Into<String>) -> RpcError {
        RpcError {
            code,
            message: message.into(),
            data: Some(json!({ "code": name })),
        }
    }

    /// `-32700`.
    pub fn parse_error(message: impl Into<String>) -> RpcError {
        RpcError::new(-32700, "PARSE_ERROR", message)
    }

    /// `-32600`.
    pub fn invalid_request(message: impl Into<String>) -> RpcError {
        RpcError::new(-32600, "INVALID_REQUEST", message)
    }

    /// `-32601`.
    pub fn method_not_found(method: &str) -> RpcError {
        RpcError::new(
            -32601,
            "METHOD_NOT_FOUND",
            format!("unknown method `{method}`"),
        )
    }

    /// `-32602`.
    pub fn invalid_params(message: impl Into<String>) -> RpcError {
        RpcError::new(-32602, "INVALID_PARAMS", message)
    }

    /// `-32603`.
    pub fn internal(message: impl Into<String>) -> RpcError {
        RpcError::new(-32603, "INTERNAL_ERROR", message)
    }

    /// `1001`.
    pub fn task_not_found(task_id: &str) -> RpcError {
        RpcError::new(1001, "TASK_NOT_FOUND", format!("no task `{task_id}`"))
    }

    /// `1002`.
    pub fn task_already_active(task_id: &str) -> RpcError {
        RpcError::new(
            1002,
            "TASK_ALREADY_ACTIVE",
            format!("task `{task_id}` is already running"),
        )
    }

    /// `1003`.
    pub fn task_not_resumable(task_id: &str) -> RpcError {
        RpcError::new(
            1003,
            "TASK_NOT_RESUMABLE",
            format!("task `{task_id}` cannot be resumed: the server does not support ranges"),
        )
    }

    /// `1011`.
    pub fn task_not_pausable(task_id: &str) -> RpcError {
        RpcError::new(
            1011,
            "TASK_NOT_PAUSABLE",
            format!("task `{task_id}` is not running and cannot be paused"),
        )
    }

    /// `1003` for a terminal state (the same code covers a non-range server).
    pub fn task_not_resumable_state(task_id: &str, status: &str) -> RpcError {
        RpcError::new(
            1003,
            "TASK_NOT_RESUMABLE",
            format!("task `{task_id}` is {status} and cannot be resumed"),
        )
    }

    /// `1009`.
    pub fn payload_too_large() -> RpcError {
        RpcError::new(
            1009,
            "PAYLOAD_TOO_LARGE",
            format!("message exceeds {MAX_MESSAGE_BYTES} bytes"),
        )
    }

    /// `1010`.
    pub fn unauthorized_peer() -> RpcError {
        RpcError::new(
            1010,
            "UNAUTHORIZED_PEER",
            "peer uid does not match the daemon",
        )
    }

    /// Map an engine error to its numeric code and `ERR_*` name.
    pub fn from_core(err: &segmenta_core::CoreError) -> RpcError {
        RpcError::new(err.code(), err.err_name(), err.to_string())
    }
}

/// Notification envelope for `download.event`.
#[derive(Debug, Clone, Serialize)]
pub struct EventEnvelope {
    /// Monotonic per daemon.
    pub seq_id: u64,
    /// Wall clock in milliseconds.
    pub timestamp_ms: u64,
    /// `task_added`, `state_changed`, `segment_split`, `task_progress`...
    pub event_type: String,
    /// Task this event belongs to, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Event payload.
    pub data: Value,
}

impl EventEnvelope {
    /// Wrap the envelope in a JSON-RPC notification.
    pub fn notification(&self) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "download.event",
            "params": self,
        })
    }
}

/// `system.resync_required` notification, sent when a client lagged behind.
pub fn resync_notification() -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "system.resync_required",
        "params": { "reason": "event buffer overflow; reload with download.list" },
    })
}

/// Framing failure while reading a line.
#[derive(Debug)]
pub enum FrameError {
    /// The line exceeded [`MAX_MESSAGE_BYTES`].
    TooLarge,
    /// The socket failed.
    Io(std::io::Error),
}

/// Read one newline-delimited frame, enforcing the 1 MiB ceiling without buffering
/// past it.
///
/// Cancellation contract: the partial frame accumulates in a buffer local to
/// this future, so dropping the future mid-frame loses the bytes already
/// consumed from `reader` and the rest of the line is later read as a new
/// frame. A caller polling this future inside a `tokio::select!` against
/// other branches must pin it and keep polling the same future until it
/// completes (see `ipc::handle_connection`); recreating it per `select!`
/// round splices frames.
pub async fn read_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut buffer = Vec::new();
    loop {
        let shape = {
            let available = reader.fill_buf().await.map_err(FrameError::Io)?;
            if available.is_empty() {
                None
            } else {
                match available.iter().position(|byte| *byte == b'\n') {
                    Some(position) => Some((position + 1, position)),
                    None => Some((available.len(), available.len())),
                }
            }
        };
        match shape {
            None => {
                return Ok(if buffer.is_empty() {
                    None
                } else {
                    Some(buffer)
                });
            }
            Some((consume, newline)) => {
                {
                    let available = reader.fill_buf().await.map_err(FrameError::Io)?;
                    buffer.extend_from_slice(&available[..newline]);
                }
                reader.consume(consume);
                let complete = newline < consume;
                if complete {
                    if buffer.last() == Some(&b'\r') {
                        buffer.pop();
                    }
                    if buffer.len() > MAX_MESSAGE_BYTES {
                        return Err(FrameError::TooLarge);
                    }
                    return Ok(Some(buffer));
                }
                if buffer.len() > MAX_MESSAGE_BYTES {
                    return Err(FrameError::TooLarge);
                }
            }
        }
    }
}

/// Parameters of `download.add`.
#[derive(Debug, Clone, Deserialize)]
pub struct AddDownloadParams {
    /// HTTP(S) URL to download.
    pub url: String,
    /// Absolute destination directory.
    #[serde(default)]
    pub destination_dir: Option<String>,
    /// Suggested file name.
    #[serde(default)]
    pub filename: Option<String>,
    /// Non-sensitive headers; `Authorization` and `Cookie` are routed to the secret store.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Cookies sent by a browser extension.
    #[serde(default)]
    pub cookies: Vec<CookieParam>,
    /// Connections requested for this task.
    #[serde(default)]
    pub connections: Option<u32>,
    /// Expected digest.
    #[serde(default)]
    pub expected_checksum: Option<ChecksumParam>,
    /// Start as soon as the task exists.
    #[serde(default = "default_true")]
    pub start_immediately: bool,
    /// Queue name.
    #[serde(default = "default_queue")]
    pub queue_name: String,
    /// Higher runs first.
    #[serde(default)]
    pub priority: i64,
    /// Skip the automatic Debrid resolution the daemon applies to hoster links.
    #[serde(default)]
    pub direct: bool,
    /// Moment when the task is scheduled to start (ISO-8601 with tz or HH:MM).
    #[serde(default)]
    pub scheduled_at: Option<String>,
    /// Force the category of the task (Fase 5, item 1); validated against
    /// the fixed category set and only applied when category routing is on.
    #[serde(default)]
    pub category: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_queue() -> String {
    "main".to_string()
}

/// One cookie forwarded by a browser client.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CookieParam {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Domain the cookie belongs to.
    #[serde(default)]
    pub domain: String,
    /// Path scope.
    #[serde(default = "slash")]
    pub path: String,
}

fn slash() -> String {
    "/".to_string()
}

/// Expected digest of the finished file.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChecksumParam {
    /// Only `sha256` is supported.
    pub algorithm: String,
    /// Hex digest.
    pub hash: String,
}

/// Public view of a task, shared with the CLI and the GUI clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadView {
    /// Task identifier.
    pub task_id: String,
    /// Original URL.
    pub url: String,
    /// Final path on disk.
    pub final_path: String,
    /// Suggested name.
    pub filename: String,
    /// Lifecycle state.
    pub status: String,
    /// Total size when known.
    pub total_bytes: Option<u64>,
    /// Bytes confirmed.
    pub downloaded_bytes: u64,
    /// Current speed.
    pub speed_bps: u64,
    /// Seconds remaining.
    pub eta_seconds: Option<u64>,
    /// Consecutive retries.
    pub retry_count: u32,
    /// Whether the server honoured ranges.
    pub supports_ranges: bool,
    /// Queue name.
    pub queue_name: String,
    /// Package the task belongs to, when it is in one (Fase 3: the GUI filters by it).
    #[serde(default)]
    pub package_id: Option<String>,
    /// Creation timestamp.
    pub created_at: Option<String>,
    /// Completion timestamp.
    pub completed_at: Option<String>,
    /// Numeric error code of the last failure.
    pub error_code: Option<i64>,
    /// Message of the last failure.
    pub error_message: Option<String>,
    /// Where an infected file was moved, when the antivirus quarantined it.
    #[serde(default)]
    pub quarantine_path: Option<String>,
    /// Segments when the caller asked for them.
    #[serde(default)]
    pub segments: Vec<SegmentView>,
    /// Media kind for 0.1.0 tasks.
    #[serde(default)]
    pub media_kind: Option<String>,
    /// Playlist title for playlist tasks.
    #[serde(default)]
    pub playlist_title: Option<String>,
    /// Moment when the task is scheduled to start (UTC RFC-3339).
    #[serde(default)]
    pub scheduled_at: Option<String>,
    /// The archive waits for an extraction password (Fase 5, item 7).
    #[serde(default)]
    pub password_required: bool,
    /// Category resolved at add time (Fase 5, item 1).
    #[serde(default)]
    pub category: Option<String>,
    /// Link before the Debrid resolution, when it changed the link
    /// (Fase 5, item 2): the GUI offers the refresh action from it. It is
    /// the hoster link the user pasted, not a secret.
    #[serde(default)]
    pub source_url: Option<String>,
    /// Successful link refreshes so far (Fase 5, item 2).
    #[serde(default)]
    pub refresh_count: u32,
}

/// Parameters of `download.extract_password` (Fase 5, item 7).
#[derive(Debug, Clone, Deserialize)]
pub struct ExtractPasswordParams {
    /// Task identifier.
    pub task_id: String,
    /// Password the user typed for this archive. It is never echoed back:
    /// on success it only enters the daemon's MRU list in the secret store.
    pub password: String,
}

/// Public view of one segment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentView {
    /// Segment identifier.
    pub id: u32,
    /// First byte.
    pub start_offset: u64,
    /// Last byte, inclusive.
    pub end_offset: u64,
    /// Next byte to write.
    pub next_offset: u64,
    /// `idle`, `active`, `completed` or `failed`.
    pub status: String,
    /// Per-segment speed.
    pub speed_bps: u64,
}

/// Parameters accepted by `download.pause`/`resume`/`status`.
#[derive(Debug, Clone, Deserialize)]
pub struct TaskIdParams {
    /// Target task.
    pub task_id: String,
}

/// Parameters of `site_rule.remove`: the rule's id, the same field the UI holds.
#[derive(Debug, Clone, Deserialize)]
pub struct SiteRuleIdParams {
    /// Rule identifier.
    pub id: String,
}

/// Parameters of `site_rule.upsert`: one override for the hosts a pattern covers.
#[derive(Debug, Clone, Deserialize)]
pub struct SiteRuleParams {
    /// Existing rule to replace; a new one is created when absent.
    pub id: Option<String>,
    /// Host or parent domain.
    pub domain_pattern: String,
    /// User agent that replaces the global one.
    pub user_agent: Option<String>,
    /// Per-host connection ceiling, 1-128.
    pub max_connections: Option<i64>,
    /// Send the headers a current browser sends.
    #[serde(default)]
    pub browser_like: bool,
    /// Headers to keep in the secret store; values never reach SQLite.
    pub headers: Option<std::collections::BTreeMap<String, String>>,
}

/// Parameters of `site_login.set` (0.2): the login belongs to one exact origin.
#[derive(Debug, Clone, Deserialize)]
pub struct SiteLoginSetParams {
    /// `scheme://host[:port]`, or a URL whose origin is taken.
    pub origin: String,
    /// User name stored next to the origin.
    pub username: String,
    /// Password; it only ever travels to the keyring.
    pub password: String,
}

/// Parameters of `site_login.remove`.
#[derive(Debug, Clone, Deserialize)]
pub struct SiteLoginOriginParams {
    /// `scheme://host[:port]`, or a URL whose origin is taken.
    pub origin: String,
}

/// Parameters of `download.cancel`.
#[derive(Debug, Clone, Deserialize)]
pub struct CancelParams {
    /// Target task.
    pub task_id: String,
    /// Delete the partial file too.
    #[serde(default)]
    pub delete_file: bool,
}

/// Parameters of `download.delete`.
#[derive(Debug, Clone, Deserialize)]
pub struct DeleteParams {
    /// Target task.
    pub task_id: String,
    /// Delete the file from disk.
    pub delete_file: bool,
}

/// Parameters of `download.delete_many`.
///
/// One result per requested id, never a silent partial deletion: an empty batch is
/// rejected as invalid params instead of being reported as a successful no-op.
#[derive(Debug, Clone, Deserialize)]
pub struct DeleteManyParams {
    /// Tasks to delete, in the order the caller sent them.
    #[serde(default)]
    pub task_ids: Vec<String>,
    /// Delete the files on disk too; `false` keeps them (the default).
    #[serde(default)]
    pub delete_files: bool,
}

/// Parameters of `package.create`.
#[derive(Debug, Clone, Deserialize)]
pub struct PackageCreateParams {
    /// Display name.
    pub name: String,
    /// Where it came from: `manual` (default), `cnl2` or `gallery`.
    #[serde(default)]
    pub source: Option<String>,
    /// Optional origin recorded by the importer.
    #[serde(default)]
    pub source_ref: Option<String>,
}

/// Parameters of `package.rename`, `package.delete` and the collective actions.
#[derive(Debug, Clone, Deserialize)]
pub struct PackageIdParams {
    /// Target package.
    pub package_id: String,
}

/// Parameters of `package.rename`.
#[derive(Debug, Clone, Deserialize)]
pub struct PackageRenameParams {
    /// Target package.
    pub package_id: String,
    /// New display name.
    pub name: String,
}

/// Parameters of `package.assign`.
#[derive(Debug, Clone, Deserialize)]
pub struct PackageAssignParams {
    /// Target package.
    pub package_id: String,
    /// Download to group under it.
    pub task_id: String,
}

/// Parameters of `debrid.token.set`.
#[derive(Debug, Clone, Deserialize)]
pub struct DebridTokenParams {
    /// Provider name: `realdebrid`, `alldebrid` or `torbox`.
    pub provider: String,
    /// API token. Stored in the secret store and never returned.
    #[serde(default)]
    pub token: Option<String>,
}

/// Parameters of `rss.feed.add`.
#[derive(Debug, Clone, Deserialize)]
pub struct RssFeedAddParams {
    /// Feed URL.
    pub url: String,
    /// Display name; the host when absent.
    #[serde(default)]
    pub name: Option<String>,
    /// Only items whose title matches are imported.
    #[serde(default)]
    pub filter: Option<String>,
    /// Destination directory; the settings one when absent.
    #[serde(default)]
    pub destination: Option<String>,
    /// Minutes between polls.
    #[serde(default)]
    pub interval_minutes: Option<u32>,
}

/// Parameters of `rss.feed.update`: the editable fields of one feed, with
/// the same shape and defaults as `rss.feed.add`.
#[derive(Debug, Clone, Deserialize)]
pub struct RssFeedUpdateParams {
    /// Feed to rewrite.
    pub feed_id: String,
    /// Feed URL.
    pub url: String,
    /// Display name; keeps the current one when absent or empty.
    #[serde(default)]
    pub name: Option<String>,
    /// Only items whose title matches are imported.
    #[serde(default)]
    pub filter: Option<String>,
    /// Destination directory; keeps the current one when absent or empty.
    #[serde(default)]
    pub destination: Option<String>,
    /// Minutes between polls; keeps the current one when absent.
    #[serde(default)]
    pub interval_minutes: Option<u32>,
}

/// Parameters of `rss.check_now`.
#[derive(Debug, Clone, Deserialize)]
pub struct RssCheckParams {
    /// One feed, or every feed when absent.
    #[serde(default)]
    pub feed_id: Option<String>,
}

/// Parameters of `rss.feed.remove`.
#[derive(Debug, Clone, Deserialize)]
pub struct RssFeedIdParams {
    /// Target feed.
    pub feed_id: String,
}

/// Parameters of `remote.enable`.
#[derive(Debug, Clone, Deserialize)]
pub struct RemoteEnableParams {
    /// Port to listen on; keeps the stored one when absent.
    #[serde(default)]
    pub port: Option<u16>,
    /// `127.0.0.1` or `0.0.0.0`; keeps the stored one when absent.
    #[serde(default)]
    pub bind: Option<String>,
}

/// Parameters of `gallery.add`.
#[derive(Debug, Clone, Deserialize)]
pub struct GalleryAddParams {
    /// Gallery page to extract.
    pub url: String,
    /// Force the category of the resulting tasks (Fase 5, item 1).
    #[serde(default)]
    pub category: Option<String>,
    /// Queue the resulting tasks belong to.
    #[serde(default = "default_queue")]
    pub queue_name: String,
}

/// Parameters of `debrid.resolve`.
#[derive(Debug, Clone, Deserialize)]
pub struct DebridResolveParams {
    /// Hoster link to unrestrict.
    pub link: String,
    /// Skip debrid entirely and hand the link back untouched.
    #[serde(default)]
    pub direct: bool,
}

/// Parameters of `download.list`.
#[derive(Debug, Clone, Deserialize)]
pub struct ListParams {
    /// `all`, `active`, `paused`, `completed` or `failed`.
    #[serde(default)]
    pub filter: Option<String>,
    /// Page size, max 1000.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Page offset.
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Parameters of `queue.schedule`.
#[derive(Debug, Clone, Deserialize)]
pub struct QueueScheduleParams {
    /// Queue to schedule.
    pub queue_name: String,
    /// `HH:MM` or null.
    #[serde(default)]
    pub start_time: Option<String>,
    /// `HH:MM` or null.
    #[serde(default)]
    pub stop_time: Option<String>,
    /// `none`, `suspend`, `power_off` or `exit`.
    #[serde(default = "none_action")]
    pub action_on_complete: String,
}

fn none_action() -> String {
    "none".to_string()
}

/// Parameters of `queue.create`.
#[derive(Debug, Clone, Deserialize)]
pub struct QueueCreateParams {
    /// Queue name.
    pub name: String,
    /// Concurrency.
    #[serde(default = "default_queue_slots")]
    pub max_active: u32,
}

fn default_queue_slots() -> u32 {
    3
}

/// Parameters of `queue.remove`.
#[derive(Debug, Clone, Deserialize)]
pub struct QueueRemoveParams {
    /// Queue name.
    pub name: String,
}

/// Parameters of `system.shutdown`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct EmptyParams {
    /// Ignored; present so clients can send `{}`.
    #[serde(flatten)]
    pub rest: Map<String, Value>,
}

/// Parameters of `media.probe`.
#[derive(Debug, Clone, Deserialize)]
pub struct MediaProbeParams {
    /// Media URL (`https` only).
    pub url: String,
    /// `video`, `playlist` or `stream`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Playlist limit for the preview.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Parameters of `media.add`.
#[derive(Debug, Clone, Deserialize)]
pub struct MediaAddParams {
    /// Media URL (`https` only).
    pub url: String,
    /// `video`, `audio` or `playlist`.
    pub mode: String,
    /// Backend format id.
    #[serde(default)]
    pub format_id: Option<String>,
    /// Requested vertical resolution.
    #[serde(default)]
    pub height: Option<u32>,
    /// Playlist limit, 1-500 (default 100).
    #[serde(default)]
    pub playlist_limit: Option<u32>,
    /// Moment when the task is scheduled to start (ISO-8601 with tz or HH:MM).
    #[serde(default)]
    pub scheduled_at: Option<String>,
    /// Force the category of the task (Fase 5, item 1).
    #[serde(default)]
    pub category: Option<String>,
}

/// Parameters of `media.status`.
#[derive(Debug, Clone, Deserialize)]
pub struct MediaStatusParams {
    /// Task identifier.
    #[serde(default)]
    pub task_id: Option<String>,
    /// Playlist batch identifier.
    #[serde(default)]
    pub batch_id: Option<String>,
}

/// Parameters of `archive.check`.
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveCheckParams {
    /// Absolute path to the archive file on disk.
    pub path: String,
    /// Optional password to open an encrypted archive.
    #[serde(default)]
    pub password: Option<String>,
}

/// Parameters of `archive.repair`.
#[derive(Debug, Clone, Deserialize)]
pub struct ArchiveRepairParams {
    /// Task identifier to look up metadata in the store.
    #[serde(default)]
    pub task_id: Option<String>,
    /// Archive path on disk (on-demand repair).
    #[serde(default)]
    pub path: Option<String>,
    /// Source URL (on-demand repair).
    #[serde(default)]
    pub url: Option<String>,
    /// Optional validator ETag.
    #[serde(default)]
    pub etag: Option<String>,
    /// Optional validator Last-Modified.
    #[serde(default)]
    pub last_modified: Option<String>,
    /// Optional password to open an encrypted archive.
    #[serde(default)]
    pub password: Option<String>,
}
