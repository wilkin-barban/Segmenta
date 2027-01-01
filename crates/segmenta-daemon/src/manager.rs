//! Task orchestration: turns JSON-RPC calls into engine runs, bridges engine events to
//! the event bus and persists checkpoints in the order OpenSpec 08 mandates.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch, Notify};

use segmenta_core::debrid::{DebridError, Provider};
use segmenta_core::engine::{
    run_with_bucket as run_engine, Canceller, DownloadSpec, EngineConfig, EngineEvent, ResumeState,
    SegmentStateRecord, TaskOutcome,
};
use segmenta_core::filename::{resolve_unique_path, sanitize_filename, suggest_filename};
use segmenta_core::hostlimits::{HostLimitPolicy, HostLimits, MonotonicClock};
use segmenta_core::probe::HttpConfig;
use segmenta_core::ratelimit::TokenBucket;
use segmenta_core::{planner, CoreError};

use crate::events::EventBus;
use crate::ipc::{hello_result, RpcHandler};
use crate::postprocess::{HookOptions, HookRun, HookTarget};
use crate::rpc::{
    AddDownloadParams, ArchiveCheckParams, ArchiveRepairParams, CancelParams, ChecksumParam,
    DebridResolveParams, DebridTokenParams, DeleteManyParams, DeleteParams, DownloadView,
    ExtractPasswordParams, GalleryAddParams, ListParams, MediaAddParams, MediaProbeParams,
    MediaStatusParams, PackageAssignParams, PackageCreateParams, PackageIdParams,
    PackageRenameParams, QueueCreateParams, QueueRemoveParams, QueueScheduleParams,
    RemoteEnableParams, RpcError, RssCheckParams, RssFeedAddParams, RssFeedIdParams,
    RssFeedUpdateParams, SegmentView, SiteLoginOriginParams, SiteLoginSetParams, SiteRuleIdParams,
    SiteRuleParams, TaskIdParams,
};
use crate::scheduler::{resolve_schedule, Clock, LocalClock, QueueSchedule};
use crate::secrets::SecretStore;
use crate::store::{
    Checkpoint, DownloadRecord, DownloadStatus, PostprocessRecord, SegmentRow, Settings,
    SiteLoginRow, SiteRuleRecord, Store, StoreError, TorrentFileInsert,
};

/// Error stored on a task whose file a batch delete could not remove.
///
/// New in 0.2.1: the row stays with `status = failed` and this code, so a half deletion
/// is visible in the list instead of looking like a successful one.
const ERR_FILE_DELETE_FAILED: i64 = 1048;

/// `download.extract_password` with a password that does not open the archive
/// (Fase 5, item 7). Next free code of the RPC error series: 1083 was retired
/// with `ERR_VPN_TORRENT_UNSUPPORTED` and 1084-1086 belong to `download.keep`.
const ERR_EXTRACT_PASSWORD: i64 = 1087;

/// `torrent.add` over a file that exists in the destination and does not
/// belong to any Segmenta task, without `overwrite_foreign` (Fase 5,
/// items 8+9). Next free code of the RPC error series after 1087.
const ERR_FILE_COLLISION: i64 = 1088;

/// `download.refresh` (and the automatic path) obtained no new link for a
/// task (Fase 5, item 2): the re-resolution returned the current link and
/// the redirect chain ends where it started. The task is left exactly as
/// it was. Next free code of the RPC error series after 1088.
const ERR_REFRESH_UNCHANGED: i64 = 1089;

/// Automatic refreshes a single task may get (Fase 5, item 2): after the
/// third one a 410/404 is a firm failure, not another re-resolution.
const AUTO_REFRESH_LIMIT: u32 = 3;

/// Hard ceiling the engine accepts, used to clamp a stored per-site value.
const CONNECTION_CEILING: usize = 128;

/// Live numbers of a running task, kept out of the database until a checkpoint.
#[derive(Debug, Clone, Default)]
pub struct ProgressSnapshot {
    /// Bytes written so far.
    pub downloaded_bytes: u64,
    /// Total when known.
    pub total_bytes: Option<u64>,
    /// Current speed.
    pub speed_bps: u64,
    /// Seconds remaining.
    pub eta_seconds: Option<u64>,
    /// Segment table as last reported.
    pub segments: Vec<SegmentRow>,
}

/// Tracks transfer progress for a running stream or torrent task, computing transfer speed and ETA.
pub struct ProgressPipeline {
    store: Arc<Store>,
    bus: Arc<EventBus>,
    progress: Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
    task_id: String,
    last_tick: Option<std::time::Instant>,
    last_bytes: u64,
    min_interval: std::time::Duration,
}

impl ProgressPipeline {
    pub fn new(
        store: Arc<Store>,
        bus: Arc<EventBus>,
        progress: Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
        task_id: String,
    ) -> Self {
        Self {
            store,
            bus,
            progress,
            task_id,
            last_tick: None,
            last_bytes: 0,
            min_interval: std::time::Duration::ZERO,
        }
    }

    pub fn with_min_interval(mut self, min_interval: std::time::Duration) -> Self {
        self.min_interval = min_interval;
        self
    }

    pub fn last_bytes(&self) -> u64 {
        self.last_bytes
    }

    pub fn report(&mut self, downloaded_bytes: u64, total_bytes: Option<u64>) {
        let now = std::time::Instant::now();
        if let Some(last_tick) = self.last_tick {
            if self.min_interval > std::time::Duration::ZERO
                && now.saturating_duration_since(last_tick) < self.min_interval
            {
                return;
            }
        }
        let speed_bps = if let Some(last_tick) = self.last_tick {
            let elapsed = now.saturating_duration_since(last_tick).as_secs_f64();
            if elapsed > 0.0 {
                (downloaded_bytes.saturating_sub(self.last_bytes) as f64 / elapsed) as u64
            } else {
                0
            }
        } else {
            0
        };
        self.last_tick = Some(now);
        self.last_bytes = downloaded_bytes;

        let eta_seconds = match total_bytes {
            Some(total) if speed_bps > 0 && total > downloaded_bytes => {
                Some((total - downloaded_bytes).div_ceil(speed_bps))
            }
            _ => None,
        };

        let _ = self
            .store
            .update_progress(&self.task_id, downloaded_bytes, total_bytes);
        self.progress
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                self.task_id.clone(),
                ProgressSnapshot {
                    downloaded_bytes,
                    total_bytes,
                    speed_bps,
                    eta_seconds,
                    segments: Vec::new(),
                },
            );
        self.bus.publish(
            "task_progress",
            Some(&self.task_id),
            json!({
                "downloaded_bytes": downloaded_bytes,
                "total_bytes": total_bytes,
                "speed_bps": speed_bps,
                "eta_seconds": eta_seconds,
                "segments": [],
            }),
        );
    }

    pub fn finish(&mut self) {
        self.progress
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&self.task_id);
    }
}

struct RunningTask {
    cancel: Canceller,
    handle: tokio::task::JoinHandle<()>,
    /// Queue the task belongs to, so its slot can be counted without a second lookup.
    queue: String,
}

/// Marks a task as being removed for as long as this guard lives.
///
/// The mark is set under the manager's in-flight lock (the one [`Manager::start_task`]
/// takes before it spawns a worker) and lifted on drop, so every exit path — including the
/// one that keeps the row because the file could not be removed — leaves the task
/// announcing again. Being a guard, no error branch can forget it.
struct RemovalMark<'a> {
    bus: &'a EventBus,
    task_id: &'a str,
}

impl<'a> RemovalMark<'a> {
    fn new(bus: &'a EventBus, task_id: &'a str) -> RemovalMark<'a> {
        bus.tombstone(task_id);
        RemovalMark { bus, task_id }
    }
}

impl Drop for RemovalMark<'_> {
    fn drop(&mut self) {
        self.bus.untombstone(self.task_id);
    }
}

/// Coordinates the store, the engine and the IPC layer.
pub struct Manager {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    bus: Arc<EventBus>,
    settings: Arc<Mutex<Settings>>,
    http_bucket: Arc<TokenBucket>,
    host_limits: Arc<HostLimits>,
    pairing: std::sync::Mutex<crate::pairing::PairingCodes>,
    /// HTTP layer used for debrid calls. Production uses reqwest; a test injects canned
    /// answers, which is the only way to exercise the seam hermetically.
    debrid_http: std::sync::Arc<dyn segmenta_core::debrid::DebridHttp>,
    /// Download sink used for debrid torrent jobs. Injected in tests; production creates tasks.
    download_sink: Option<std::sync::Arc<dyn crate::debrid_torrent_job::DownloadSink>>,
    /// Clock used for debrid torrent jobs. Injected in tests; production uses real clock.
    torrent_clock: Option<std::sync::Arc<dyn crate::debrid_torrent_job::JobClock>>,
    #[cfg(test)]
    after_settings_persist: Option<Arc<dyn Fn() + Send + Sync>>,
    progress: Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
    running: Arc<Mutex<HashMap<String, RunningTask>>>,
    /// Serialises the slot decision of [`Manager::start_pending_for_queue`]: two callers
    /// (an RPC handler and the scheduler tick) must never both see the same free slot.
    start_lock: Mutex<()>,
    shutdown: watch::Sender<bool>,
    /// Wall clock the scheduler gate reads; injectable so tests never depend on the host.
    clock: Mutex<Arc<dyn Clock>>,
    /// Wake-up of the queue scheduler, signalled whenever a task stops running.
    scheduler_wake: Arc<Notify>,
    started: std::time::Instant,
    /// Self-update live state (phase, download progress, last error). Everything
    /// durable about updates lives in the settings store; this is only the now.
    update_rt: Arc<Mutex<crate::update::UpdateRuntime>>,
    /// Releases feed the checker reads (GitHub in production; a local fake feed
    /// in debug-build tests, see `update::feed_url_from_env`).
    update_feed_url: String,
}

/// The editable fields of an RSS feed after the validation shared by
/// `rss.feed.add` and `rss.feed.update` (Fase 5, ítem 5).
struct RssFeedFields {
    /// Normalized feed URL.
    url: String,
    /// Title filter, when one was supplied.
    filter: Option<String>,
    /// Destination directory, when one was supplied.
    destination: Option<String>,
    /// Minutes between polls, when one was supplied.
    interval: Option<u32>,
}

/// Shared state of the background update tasks (see `Manager::update_ctx`):
/// everything they need, behind the same `Arc`s the manager itself holds.
#[derive(Clone)]
struct UpdateCtx {
    store: Arc<Store>,
    settings: Arc<Mutex<Settings>>,
    rt: Arc<Mutex<crate::update::UpdateRuntime>>,
    bus: Arc<EventBus>,
    feed_url: String,
}

fn update_patch_ctx(
    ctx: &UpdateCtx,
    patch: serde_json::Map<String, Value>,
) -> Result<Settings, RpcError> {
    let mut current = ctx.settings.lock().unwrap_or_else(|err| err.into_inner());
    let updated = ctx.store.update_settings(&patch).map_err(store_error)?;
    *current = updated.clone();
    Ok(updated)
}

fn update_record_ctx(ctx: &UpdateCtx, event: &str, version: &str, detail: &str) {
    // One lock hold for the whole read-append-write: the history is a single
    // persisted value, and two recorders at once (a check recording its find
    // while the download it just started records its failure) would
    // otherwise each write back their own copy and lose the other's entry.
    let mut current = ctx.settings.lock().unwrap_or_else(|err| err.into_inner());
    let mut history = current.update_history.clone();
    history.push(crate::store::UpdateHistoryEntry {
        at_ms: crate::update::now_ms(),
        event: event.to_string(),
        version: version.to_string(),
        detail: detail.to_string(),
    });
    if history.len() > crate::update::HISTORY_CAP {
        history.drain(0..history.len() - crate::update::HISTORY_CAP);
    }
    let mut patch = serde_json::Map::new();
    patch.insert("update_history".to_string(), json!(history));
    match ctx.store.update_settings(&patch) {
        Ok(updated) => *current = updated,
        Err(err) => {
            let err = store_error(err);
            tracing::warn!(error = %err.message, "update history could not be persisted");
        }
    }
}

fn update_set_phase_rt(rt: &Mutex<crate::update::UpdateRuntime>, phase: &str) {
    let mut rt = rt.lock().unwrap_or_else(|err| err.into_inner());
    rt.phase = phase.to_string();
    if phase != "downloading" {
        rt.downloaded = 0;
        rt.total = 0;
    }
}

fn update_set_error_rt(rt: &Mutex<crate::update::UpdateRuntime>, message: Option<String>) {
    let mut rt = rt.lock().unwrap_or_else(|err| err.into_inner());
    rt.last_error = message;
}

/// HTTP client for the update feed and the packages, mirroring `rss_fetch`:
/// through the VPN relay when one is active, plain otherwise.
fn update_build_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    let mut builder =
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(timeout_secs));
    if let Some(url) = crate::vpn_relay::active_url() {
        builder =
            builder.proxy(reqwest::Proxy::all(&url).map_err(|_| "invalid vpn relay".to_string())?);
    }
    builder
        .build()
        .map_err(|err| format!("cannot build the update http client: {err}"))
}

/// A failed download or verification: noted in the state and the history,
/// announced, and back to `available` so the banner can offer a retry. Never
/// a user-facing error (design §5).
fn update_download_fail(ctx: &UpdateCtx, version: &str, message: String) {
    update_set_error_rt(&ctx.rt, Some(message.clone()));
    update_set_phase_rt(&ctx.rt, "available");
    update_record_ctx(ctx, "download_failed", version, &message);
    ctx.bus.publish(
        "update.event",
        None,
        json!({ "kind": "download_failed", "version": version }),
    );
}

/// Stream one URL into `part_path`, counting bytes into the live progress
/// when `track_progress` is set. Aborts past the package cap.
async fn update_download_file(
    ctx: &UpdateCtx,
    url: &str,
    part_path: &std::path::Path,
    track_progress: bool,
) -> Result<u64, String> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let client = update_build_client(600)?;
    let response = client
        .get(url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("segmenta/", env!("CARGO_PKG_VERSION")),
        )
        .send()
        .await
        .map_err(|err| format!("the package download failed: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "the package download answered {}",
            response.status()
        ));
    }
    let mut file = tokio::fs::File::create(part_path)
        .await
        .map_err(|err| format!("cannot write {}: {err}", part_path.display()))?;
    let mut stream = response.bytes_stream();
    let mut written: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|err| format!("the package download failed: {err}"))?;
        written += chunk.len() as u64;
        if written > crate::update::MAX_DEB_BYTES {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err("the package is larger than the update cap".to_string());
        }
        file.write_all(&chunk)
            .await
            .map_err(|err| format!("cannot write {}: {err}", part_path.display()))?;
        if track_progress {
            let mut rt = ctx.rt.lock().unwrap_or_else(|err| err.into_inner());
            rt.downloaded = written;
        }
    }
    file.flush()
        .await
        .map_err(|err| format!("cannot write {}: {err}", part_path.display()))?;
    Ok(written)
}

/// The background download of the latest known package: fetch, verify the
/// size and the SHA-256 the API publishes, stage it, prepare the rollback kit
/// and land on `ready`. Verification is fail-closed: a release that publishes
/// no digest stages nothing.
async fn update_download_task(ctx: UpdateCtx) {
    let (version, url, size, sha) = {
        let settings = ctx.settings.lock().unwrap_or_else(|err| err.into_inner());
        (
            settings.update_latest_version.clone(),
            settings.update_deb_url.clone(),
            settings.update_deb_size,
            settings.update_deb_sha256.clone(),
        )
    };
    let Some(dir) = crate::update::updates_dir() else {
        update_download_fail(
            &ctx,
            &version,
            "the state directory is not available".to_string(),
        );
        return;
    };
    if let Err(err) = std::fs::create_dir_all(&dir) {
        update_download_fail(
            &ctx,
            &version,
            format!("cannot create {}: {err}", dir.display()),
        );
        return;
    }
    let part = dir.join(format!("{}.part", crate::update::deb_file_name(&version)));
    let target = dir.join(crate::update::deb_file_name(&version));
    match update_download_file(&ctx, &url, &part, true).await {
        Ok(written) => {
            if size > 0 && written != size {
                let _ = std::fs::remove_file(&part);
                update_download_fail(
                    &ctx,
                    &version,
                    format!(
                        "the downloaded package has {written} bytes, the release declares {size}"
                    ),
                );
                return;
            }
        }
        Err(message) => {
            update_download_fail(&ctx, &version, message);
            return;
        }
    }
    if sha.is_empty() {
        let _ = std::fs::remove_file(&part);
        update_download_fail(
            &ctx,
            &version,
            "the release publishes no SHA-256 for its package; refusing to stage it".to_string(),
        );
        return;
    }
    let digest_path = part.clone();
    let digest =
        tokio::task::spawn_blocking(move || crate::update::sha256_file(&digest_path)).await;
    let digest = match digest {
        Ok(Ok(digest)) => digest,
        Ok(Err(message)) => {
            update_download_fail(&ctx, &version, message);
            return;
        }
        Err(_) => {
            update_download_fail(&ctx, &version, "the verification task failed".to_string());
            return;
        }
    };
    if digest != sha {
        let _ = std::fs::remove_file(&part);
        update_record_ctx(&ctx, "verify_failed", &version, "");
        update_download_fail(
            &ctx,
            &version,
            "the downloaded package does not match the published SHA-256".to_string(),
        );
        return;
    }
    if let Err(err) = std::fs::rename(&part, &target) {
        update_download_fail(&ctx, &version, format!("cannot stage the package: {err}"));
        return;
    }
    update_record_ctx(&ctx, "downloaded", &version, "");
    update_record_ctx(&ctx, "verified", &version, "");
    let mut patch = serde_json::Map::new();
    patch.insert("update_ready_version".to_string(), json!(version));
    if let Err(err) = update_patch_ctx(&ctx, patch) {
        update_download_fail(&ctx, &version, err.message.clone());
        return;
    }
    update_ensure_rollback(&ctx).await;
    update_set_error_rt(&ctx.rt, None);
    update_set_phase_rt(&ctx.rt, "ready");
    ctx.bus.publish(
        "update.event",
        None,
        json!({ "kind": "ready", "version": version }),
    );
}

/// Best-effort rollback kit: the package of the version running right now,
/// fetched from its own release, so an update can be undone offline later.
/// Any failure is recorded and forgotten — the update itself never waits on it.
async fn update_ensure_rollback(ctx: &UpdateCtx) {
    let current = crate::DAEMON_VERSION;
    let Some(dir) = crate::update::updates_dir() else {
        return;
    };
    let kit_dir = dir.join("rollback");
    let kit = kit_dir.join(crate::update::deb_file_name(current));
    if kit.is_file() {
        return;
    }
    let Some(base) = ctx.feed_url.strip_suffix("/releases/latest") else {
        return;
    };
    let tag_url = format!("{base}/releases/tags/v{current}");
    let client = match update_build_client(30) {
        Ok(client) => client,
        Err(_) => return,
    };
    let body = match client
        .get(&tag_url)
        .header(
            reqwest::header::USER_AGENT,
            concat!("segmenta/", env!("CARGO_PKG_VERSION")),
        )
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => match response.text().await {
            Ok(body) => body,
            Err(_) => {
                update_record_ctx(ctx, "rollback_unavailable", current, "");
                return;
            }
        },
        _ => {
            update_record_ctx(ctx, "rollback_unavailable", current, "");
            return;
        }
    };
    let Some(release) = crate::update::parse_release(&body) else {
        update_record_ctx(ctx, "rollback_unavailable", current, "");
        return;
    };
    let Some(deb) = release.deb else {
        update_record_ctx(ctx, "rollback_unavailable", current, "");
        return;
    };
    if std::fs::create_dir_all(&kit_dir).is_err() {
        return;
    }
    let part = kit_dir.join(format!("{}.part", crate::update::deb_file_name(current)));
    let staged = update_download_file(ctx, &deb.url, &part, false).await;
    let verified = match staged {
        Ok(written) => {
            let size_ok = deb.size == 0 || written == deb.size;
            let digest_ok = match &deb.sha256 {
                None => true,
                Some(expected) => crate::update::sha256_file(&part)
                    .map(|digest| &digest == expected)
                    .unwrap_or(false),
            };
            size_ok && digest_ok
        }
        Err(_) => false,
    };
    if verified && std::fs::rename(&part, &kit).is_ok() {
        update_record_ctx(ctx, "rollback_ready", current, "");
    } else {
        let _ = std::fs::remove_file(&part);
        update_record_ctx(ctx, "rollback_unavailable", current, "");
    }
}

/// The outcome the root helper leaves in `install-result.json`.
struct InstallResult {
    ok: bool,
    version: String,
    restart_requested: bool,
    message: String,
}

/// Read the helper's result file, when one is waiting.
fn update_read_install_result() -> Option<InstallResult> {
    let dir = crate::update::updates_dir()?;
    let body = std::fs::read_to_string(dir.join("install-result.json")).ok()?;
    let value: Value = serde_json::from_str(&body).ok()?;
    Some(InstallResult {
        ok: value.get("ok").and_then(Value::as_bool).unwrap_or(false),
        version: value
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        restart_requested: value
            .get("restart_requested")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        message: value
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// How the helper is invoked: pkexec with the daemon binary's helper mode,
/// exactly what the polkit action allows. Debug builds may substitute a
/// stand-in through `SEGMENTA_UPDATE_INSTALL_CMD` (integration tests);
/// release builds always use the real path.
fn update_install_command() -> Vec<String> {
    #[cfg(debug_assertions)]
    if let Ok(command) = std::env::var("SEGMENTA_UPDATE_INSTALL_CMD") {
        if !command.trim().is_empty() {
            return command.split_whitespace().map(str::to_string).collect();
        }
    }
    vec![
        "pkexec".to_string(),
        "/usr/bin/segmenta-daemon".to_string(),
        "update-helper".to_string(),
    ]
}

/// Run the helper and settle the outcome the restart does not settle itself:
/// a failure (back to `ready`, recorded) or a success whose restart was not
/// requested (recorded here; the version change at the next start closes the
/// loop again in the reconciliation, guarded by the history).
async fn update_install_task(ctx: UpdateCtx, version: String) {
    let command = update_install_command();
    let Some((program, args)) = command.split_first() else {
        return;
    };
    let output = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await;
    let fail = |ctx: &UpdateCtx, message: String| {
        update_set_error_rt(&ctx.rt, Some(message.clone()));
        update_set_phase_rt(&ctx.rt, "ready");
        update_record_ctx(ctx, "install_failed", &version, &message);
        ctx.bus.publish(
            "update.event",
            None,
            json!({ "kind": "install_failed", "version": version }),
        );
    };
    match output {
        Ok(output) if output.status.success() => {
            if let Some(result) = update_read_install_result() {
                if let Some(dir) = crate::update::updates_dir() {
                    let _ = std::fs::remove_file(dir.join("install-result.json"));
                }
                if result.ok && !result.restart_requested {
                    update_record_ctx(&ctx, "installed", &version, "service restart pending");
                    update_set_phase_rt(&ctx.rt, "installed");
                    ctx.bus.publish(
                        "update.event",
                        None,
                        json!({ "kind": "installed", "version": version }),
                    );
                } else if !result.ok {
                    fail(&ctx, result.message.clone());
                }
                // ok + restart requested: this process is about to be
                // replaced; the new daemon reconciles the install.
            }
        }
        Ok(output) => {
            fail(
                &ctx,
                format!("the install helper exited with {}", output.status),
            );
        }
        Err(err) => {
            fail(&ctx, format!("cannot run the install helper: {err}"));
        }
    }
}

impl Manager {
    /// Build a manager over an open store.
    pub fn new(
        store: Arc<Store>,
        secrets: Arc<dyn SecretStore>,
        bus: Arc<EventBus>,
        shutdown: watch::Sender<bool>,
    ) -> Manager {
        let settings = store.settings().unwrap_or_default();
        let http_bucket = Arc::new(TokenBucket::new(settings.global_speed_limit_bps));
        let host_limits = Arc::new(HostLimits::new(
            HostLimitPolicy::default(),
            Arc::new(MonotonicClock::default()),
        ));
        Manager {
            store,
            secrets,
            bus,
            settings: Arc::new(Mutex::new(settings)),
            http_bucket,
            host_limits,
            pairing: std::sync::Mutex::new(crate::pairing::PairingCodes::new()),
            debrid_http: std::sync::Arc::new(crate::debrid_http::ReqwestDebrid),
            download_sink: None,
            torrent_clock: None,
            #[cfg(test)]
            after_settings_persist: None,
            progress: Arc::new(Mutex::new(HashMap::new())),
            running: Arc::new(Mutex::new(HashMap::new())),
            start_lock: Mutex::new(()),
            shutdown,
            clock: Mutex::new(Arc::new(LocalClock)),
            scheduler_wake: Arc::new(Notify::new()),
            started: std::time::Instant::now(),
            update_rt: Arc::new(Mutex::new(crate::update::UpdateRuntime::default())),
            update_feed_url: crate::update::feed_url_from_env(),
        }
    }

    /// Replace the debrid HTTP layer. Only tests use it: production keeps the reqwest one.
    pub fn with_debrid_http(
        mut self,
        http: std::sync::Arc<dyn segmenta_core::debrid::DebridHttp>,
    ) -> Manager {
        self.debrid_http = http;
        self
    }

    /// Replace the download sink used for debrid torrent jobs. Injected in tests.
    pub fn with_download_sink(
        mut self,
        sink: std::sync::Arc<dyn crate::debrid_torrent_job::DownloadSink>,
    ) -> Manager {
        self.download_sink = Some(sink);
        self
    }

    /// Replace the clock used for debrid torrent jobs. Injected in tests.
    pub fn with_torrent_clock(
        mut self,
        clock: std::sync::Arc<dyn crate::debrid_torrent_job::JobClock>,
    ) -> Manager {
        self.torrent_clock = Some(clock);
        self
    }

    /// Adaptive per-host connection limits shared across tasks.
    pub fn host_limits(&self) -> Arc<HostLimits> {
        Arc::clone(&self.host_limits)
    }

    /// Reconcile tasks that were in flight when the daemon died.
    pub fn recover(&self) {
        match self.store.recover_crashed() {
            Ok(ids) => {
                for id in ids {
                    self.bus.publish(
                        "state_changed",
                        Some(&id),
                        json!({ "old_state": "downloading", "new_state": "paused", "reason": "daemon_restart" }),
                    );
                }
            }
            Err(err) => eprintln!("segmenta-daemon: recovery failed: {err}"),
        }
    }

    /// Tasks in flight, read from the database so torrents and media count too.
    pub fn active_transfers(&self) -> usize {
        self.store.active_transfer_count().unwrap_or(0) as usize
    }

    /// Whether the user asked the daemon to block sleep during transfers.
    pub fn sleep_inhibition_requested(&self) -> bool {
        self.settings().inhibit_sleep
    }

    fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    /// Replace the wall clock the scheduler gate reads.
    ///
    /// The daemon keeps [`LocalClock`]; a test injects a fixed minute so a window can be
    /// evaluated without sleeping and without depending on the host time.
    pub fn set_clock(&self, clock: Arc<dyn Clock>) {
        *self.clock.lock().unwrap_or_else(|err| err.into_inner()) = clock;
    }

    fn minute_of_day(&self) -> u32 {
        self.clock
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .minute_of_day()
    }

    /// Current UNIX timestamp in seconds from the configured clock.
    pub fn now_unix(&self) -> i64 {
        self.clock
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .now_unix()
    }

    /// Whether an RFC-3339 target timestamp is in the future.
    pub fn is_future(&self, target_rfc3339: &str) -> bool {
        let now = unix_to_rfc3339(self.now_unix());
        now.as_str() < target_rfc3339
    }

    /// Parse and normalize `scheduled_at` to UTC RFC-3339 text.
    pub fn normalize_scheduled_at(&self, raw: &str) -> Result<String, RpcError> {
        let clock = self.clock.lock().unwrap_or_else(|err| err.into_inner());
        normalize_scheduled_at(raw, &**clock)
    }

    /// Handle the queue scheduler waits on to be woken before the next tick.
    pub fn scheduler_wake(&self) -> Arc<Notify> {
        Arc::clone(&self.scheduler_wake)
    }

    /// Tell the scheduler a task stopped running, so the next pending one can start now.
    fn notify_scheduler(&self) {
        self.scheduler_wake.notify_one();
    }

    /// Ask the daemon to shut down through the existing watch channel.
    ///
    /// It is the ordered shutdown `system.shutdown` already uses, so
    /// `action_on_complete: exit` needs no second mechanism.
    pub fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    /// Names of every queue the daemon knows, in `queue.list` order.
    pub fn queue_names(&self) -> Result<Vec<String>, StoreError> {
        Ok(self
            .store
            .queues()?
            .into_iter()
            .map(|row| row.name)
            .collect())
    }

    /// Effective schedule of one queue: its window plus the action run when it drains.
    pub fn queue_schedule(&self, queue: &str) -> QueueSchedule {
        let stored = self.store.queue_schedule(queue).unwrap_or_else(|err| {
            tracing::warn!(queue = %queue, error = %err, "cannot read the persisted schedule");
            None
        });
        resolve_schedule(queue, stored.as_ref(), &self.settings())
    }

    /// Whether the queue still holds work: pending tasks or tasks in flight.
    pub fn queue_has_work(&self, queue: &str) -> Result<bool, StoreError> {
        Ok(!self.store.pending_for_queue(queue, 1)?.is_empty()
            || self.store.active_count(queue)? > 0)
    }

    /// Whether the window of `queue` is open at the current local time.
    fn queue_is_open(&self, queue: &str) -> bool {
        self.queue_schedule(queue).is_open_at(self.minute_of_day())
    }

    /// Tasks of `queue` that already occupy a slot, running here or persisted as active.
    ///
    /// The persisted states cover a task the engine restarts (`retrying`, `verifying`,
    /// `finalizing`); the in-memory map covers a task this process has just spawned but
    /// whose row is not the scheduler's business yet. Task ids make the union exact, so a
    /// task present in both places is only counted once.
    fn occupied_slots(&self, queue: &str) -> Result<usize, StoreError> {
        let mut occupied: std::collections::HashSet<String> =
            self.store.active_ids(queue)?.into_iter().collect();
        let running = self.running.lock().unwrap_or_else(|err| err.into_inner());
        for (id, task) in running.iter() {
            if task.queue == queue {
                occupied.insert(id.clone());
            }
        }
        Ok(occupied.len())
    }

    /// Free `max_active` slots of `queue` right now.
    ///
    /// `None` means the queue does not exist (SQLite rejects a task that references it,
    /// so the caller simply has nothing to start). The limit is read from the `queues`
    /// row on every call, never cached: `queue.create` and the queue update stay the only
    /// source of truth, and a raised limit applies to the next start.
    fn free_slots(&self, queue: &str) -> Result<Option<usize>, RpcError> {
        let queues = self.store.queues().map_err(store_error)?;
        let Some(max_active) = queues
            .iter()
            .find(|row| row.name == queue)
            .map(|row| row.max_active)
        else {
            return Ok(None);
        };
        let active = self.occupied_slots(queue).map_err(store_error)?;
        Ok(Some((max_active as usize).saturating_sub(active)))
    }

    /// Start every pending task of `queue` that fits right now.
    ///
    /// This is the single entry point of OpenSpec 12 §2: the scheduler and the resume
    /// path both come through here, so a closed window or a full queue starts nothing.
    /// Every step is synchronous, so the `running` mutex is never held across an `await`.
    pub fn start_pending_for_queue(&self, queue: &str) -> Result<usize, RpcError> {
        // One start decision at a time: the window, the limit and the pending list must
        // be read and acted on without another caller slipping a task into the same slot.
        let _gate = self
            .start_lock
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if !self.queue_is_open(queue) {
            tracing::debug!(queue = %queue, "queue window is closed");
            return Ok(0);
        }
        let Some(free) = self.free_slots(queue)? else {
            return Ok(0);
        };
        if free == 0 {
            return Ok(0);
        }
        let pending = self
            .store
            .pending_for_queue(queue, 1000)
            .map_err(store_error)?;
        let connections = self.settings().max_connections;
        let mut started = 0;
        for record in pending {
            // A completion that lands between two iterations frees a slot this loop has
            // already spent; stopping at `free` keeps the limit true either way.
            if started >= free {
                break;
            }
            if let Some(target) = &record.scheduled_at {
                if self.is_future(target) {
                    continue;
                }
            }
            match self.start_task(&record.id, connections) {
                Ok(()) => {
                    started += 1;
                    tracing::info!(task_id = %record.id, queue = %queue, "queue start");
                }
                Err(err) => tracing::warn!(
                    task_id = %record.id,
                    queue = %queue,
                    error = %err.message,
                    "the queue cannot start this task"
                ),
            }
        }
        Ok(started)
    }

    /// Tasks the daemon is currently running.
    pub fn running_count(&self) -> usize {
        self.running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
    }

    /// Progress pipeline for a stream download task.
    pub fn stream_progress_pipeline(&self, task_id: &str) -> ProgressPipeline {
        ProgressPipeline::new(
            Arc::clone(&self.store),
            Arc::clone(&self.bus),
            Arc::clone(&self.progress),
            task_id.to_string(),
        )
        .with_min_interval(std::time::Duration::from_millis(250))
    }

    /// Progress pipeline for a torrent download task.
    pub fn torrent_progress_pipeline(&self, task_id: &str) -> ProgressPipeline {
        ProgressPipeline::new(
            Arc::clone(&self.store),
            Arc::clone(&self.bus),
            Arc::clone(&self.progress),
            task_id.to_string(),
        )
    }

    /// Build the public view of a record, enriched with live progress.
    fn view(&self, record: &DownloadRecord, with_segments: bool) -> DownloadView {
        let progress = self
            .progress
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(&record.id)
            .cloned();
        let snapshot = progress.unwrap_or_default();
        let segments = if with_segments {
            if snapshot.segments.is_empty() {
                self.store
                    .segments(&record.id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|segment| SegmentView {
                        id: segment.id,
                        start_offset: segment.start,
                        end_offset: segment.end,
                        next_offset: segment.next,
                        status: if segment.next > segment.end {
                            "completed".to_string()
                        } else if record.status == DownloadStatus::Downloading {
                            "active".to_string()
                        } else {
                            "idle".to_string()
                        },
                        speed_bps: 0,
                    })
                    .collect()
            } else {
                snapshot
                    .segments
                    .iter()
                    .map(|segment| SegmentView {
                        id: segment.id,
                        start_offset: segment.start,
                        end_offset: segment.end,
                        next_offset: segment.next,
                        status: if segment.next > segment.end {
                            "completed".to_string()
                        } else if record.status == DownloadStatus::Downloading {
                            "active".to_string()
                        } else {
                            "idle".to_string()
                        },
                        speed_bps: 0,
                    })
                    .collect()
            }
        } else {
            Vec::new()
        };
        DownloadView {
            task_id: record.id.clone(),
            url: record.url.clone(),
            final_path: record.final_path.clone(),
            filename: record.filename.clone(),
            status: record.status.as_str().to_string(),
            total_bytes: snapshot.total_bytes.or(record.total_bytes),
            downloaded_bytes: if snapshot.downloaded_bytes > 0 {
                snapshot.downloaded_bytes
            } else {
                record.downloaded_bytes
            },
            speed_bps: snapshot.speed_bps,
            eta_seconds: snapshot.eta_seconds,
            retry_count: record.retry_count,
            supports_ranges: record.supports_ranges,
            queue_name: record.queue_name.clone(),
            package_id: self.store.package_id_of(&record.id).ok().flatten(),
            created_at: record.created_at.clone(),
            completed_at: record.completed_at.clone(),
            error_code: record.error_code,
            error_message: record.error_message.clone(),
            quarantine_path: record.quarantine_path.clone(),
            segments,
            media_kind: record.media_kind.clone(),
            playlist_title: record.playlist_title.clone(),
            scheduled_at: record.scheduled_at.clone(),
            password_required: record.password_required,
            category: record.category.clone(),
            source_url: record.source_url.clone(),
            refresh_count: record.refresh_count,
        }
    }

    fn publish_state(&self, id: &str, old: &str, new: &str, extra: Option<Value>) {
        let mut data = json!({ "old_state": old, "new_state": new });
        if let Some(Value::Object(extra)) = extra {
            if let Value::Object(map) = &mut data {
                for (key, value) in extra {
                    map.insert(key, value);
                }
            }
        }
        self.bus.publish("state_changed", Some(id), data);
    }

    /// `download.add`
    async fn add_download(&self, params: AddDownloadParams) -> Result<Value, RpcError> {
        let forced_category = forced_category(params.category.as_deref())?;
        // Kill switch first: without a usable interface nothing is dialed at all.
        vpn_guard(&self.settings())?;
        let parsed_url = url::Url::parse(&params.url)
            .map_err(|err| RpcError::invalid_params(format!("invalid url: {err}")))?;
        if !matches!(parsed_url.scheme(), "http" | "https") {
            return Err(RpcError::new(
                1004,
                "ERR_INVALID_URL",
                "only http and https URLs are accepted",
            ));
        }
        // Automatic Debrid resolution, in the daemon, from this single point: every
        // client (GUI, CLI, extension, MCP, RSS, Click'n'Load) adds through here, so
        // every client unlocks hoster links the same way. It is transparent like the
        // GUI seam it replaces: no account, an unresolvable hoster or a provider
        // failure all keep the original link. `direct: true` skips the step entirely.
        let effective = if params.direct {
            params.url.clone()
        } else {
            self.debrid_auto_resolve(&params.url).await
        };
        // Provenance for the link refresh (Fase 5, item 2): when the
        // resolution changed the link, the original is kept as
        // `source_url` so a signed link that expires can be re-resolved.
        // A direct add (or `direct: true`) has nothing to re-resolve.
        let source_url = if effective != params.url {
            Some(params.url.clone())
        } else {
            None
        };
        let url = url::Url::parse(&effective)
            .map_err(|err| RpcError::invalid_params(format!("invalid url: {err}")))?;
        let settings = self.settings();
        let connections = params
            .connections
            .unwrap_or(settings.max_connections)
            .clamp(1, 32);
        let explicit_dir = params.destination_dir.map(PathBuf::from);
        let suggested = params
            .filename
            .as_deref()
            .and_then(sanitize_filename)
            .or_else(|| suggest_filename(&url))
            .unwrap_or_else(|| "download.bin".to_string());
        // Category routing (Fase 5, item 1): only when the switch is on and
        // the destination comes from the settings. An explicit
        // `destination_dir` always wins for the folder; the resolved category
        // is still the task's data.
        let category = if settings.categories_enabled {
            Some(
                forced_category
                    .unwrap_or_else(|| {
                        segmenta_core::category::classify(None, Some(&suggested), None)
                    })
                    .as_str()
                    .to_string(),
            )
        } else {
            None
        };
        let destination_dir = match &explicit_dir {
            Some(dir) => dir.clone(),
            None => match &category {
                Some(category) => category_destination(&settings, category),
                None => PathBuf::from(&settings.download_dir),
            },
        };
        if !destination_dir.is_absolute() {
            return Err(RpcError::invalid_params(
                "destination_dir must be an absolute path",
            ));
        }
        let task_id = uuid::Uuid::new_v4().to_string();
        tracing::info!(
            task_id = %task_id,
            url = %crate::logging::sanitize_url(url.as_str()),
            connections,
            queue = %params.queue_name,
            "download.add"
        );
        if !destination_dir.exists() {
            std::fs::create_dir_all(&destination_dir).map_err(|err| {
                RpcError::new(
                    1005,
                    "ERR_DESTINATION_UNWRITABLE",
                    format!("cannot create {}: {err}", destination_dir.display()),
                )
            })?;
        }
        let final_path = resolve_unique_path(&destination_dir, &suggested).map_err(|err| {
            RpcError::new(
                1005,
                "ERR_DESTINATION_UNWRITABLE",
                format!(
                    "cannot pick a file name in {}: {err}",
                    destination_dir.display()
                ),
            )
        })?;

        let (headers, secret) = split_headers(&params.headers, &params.cookies);
        let expected_checksum = match params.expected_checksum {
            Some(ChecksumParam { algorithm, hash }) => {
                if !algorithm.eq_ignore_ascii_case("sha256") {
                    return Err(RpcError::invalid_params(
                        "expected_checksum.algorithm must be sha256",
                    ));
                }
                Some(hash)
            }
            None => None,
        };
        let scheduled_at = match params.scheduled_at.as_deref() {
            Some(raw) => Some(self.normalize_scheduled_at(raw)?),
            None => None,
        };
        let is_due = match &scheduled_at {
            Some(target) => !self.is_future(target),
            None => true,
        };
        // A task is pending until the engine starts it: "start immediately" only
        // decides whether the daemon launches it now.
        let status = DownloadStatus::Pending;
        let record = DownloadRecord {
            id: task_id.clone(),
            url: url.to_string(),
            final_url: None,
            final_path: final_path.to_string_lossy().into_owned(),
            temp_path: None,
            total_bytes: None,
            downloaded_bytes: 0,
            status,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            content_type: None,
            expected_checksum,
            error_code: None,
            error_message: None,
            retry_count: 0,
            priority: params.priority,
            queue_name: params.queue_name.clone(),
            download_type: "direct".to_string(),
            created_at: None,
            completed_at: None,
            filename: suggested,
            media_kind: None,
            media_format: None,
            playlist_title: None,
            playlist_count: None,
            batch_id: None,
            quarantine_path: None,
            postprocess_exit: None,
            postprocess_message: None,
            scheduled_at: scheduled_at.clone(),
            password_required: false,
            category,
            source_url,
            refresh_count: 0,
        };
        // Write the secret first: if there is no keyring the caller gets 1031 and no
        // task is created, so the sensitive header is never silently dropped.
        let secret_alias = match secret {
            Some(secret) => {
                let alias = format!("download/{task_id}");
                self.secrets.store(&alias, &secret).map_err(|err| {
                    RpcError::new(1031, "ERR_KEYRING_UNAVAILABLE", err.to_string())
                })?;
                Some(alias)
            }
            None => None,
        };
        self.store.insert_download(&record).map_err(store_error)?;
        if !headers.is_empty() {
            self.store
                .set_headers(&task_id, &headers)
                .map_err(store_error)?;
        }
        if let Some(alias) = secret_alias {
            self.store
                .set_secret_alias(&task_id, &alias)
                .map_err(store_error)?;
        }
        self.bus.publish(
            "task_added",
            Some(&task_id),
            json!({
                "task_id": task_id,
                "status": "pending",
                "url": record.url,
                "destination_dir": destination_dir.to_string_lossy(),
                "final_path": record.final_path,
            }),
        );
        if params.start_immediately && is_due {
            // `download.add` uses the same gate and the same limit as the scheduler path.
            // When no slot fits, the task stays `pending` and the completion of a running
            // one (which wakes the scheduler) starts it, in queue priority order.
            let _gate = self
                .start_lock
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            if self.queue_is_open(&params.queue_name) {
                if let Some(free) = self.free_slots(&params.queue_name)? {
                    if free > 0 {
                        self.start_task(&task_id, connections)?;
                    }
                }
            }
        }
        // A closed window leaves the task `pending`: the scheduler starts it when the
        // window opens instead of the daemon ignoring the schedule on `download.add`.
        Ok(json!({
            "task_id": task_id,
            "status": self
                .store
                .get(&task_id)
                .ok()
                .flatten()
                .map(|record| record.status.as_str().to_string())
                .unwrap_or_else(|| "pending".to_string()),
            "filename": record.filename,
            // S11: the confirmation window shows where the file will actually land, so the
            // reply names the effective directory and the resolved, de-duplicated path.
            "destination_dir": destination_dir.to_string_lossy(),
            "final_path": record.final_path,
        }))
    }

    /// Spawn the engine for one task.
    fn start_task(&self, task_id: &str, connections: u32) -> Result<(), RpcError> {
        {
            let running = self.running.lock().unwrap_or_else(|err| err.into_inner());
            if self.bus.is_tombstoned(task_id) {
                // A housekeeping call is removing the row: spawning a writer now would
                // create the very late publisher the removal mark exists to prevent.
                return Err(RpcError::task_not_found(task_id));
            }
            if running.contains_key(task_id) {
                return Err(RpcError::task_already_active(task_id));
            }
        }
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        if let Some(target) = &record.scheduled_at {
            if self.is_future(target) {
                return Ok(());
            }
        }
        let media_kind = crate::media::MediaTaskKind::parse(&record.download_type).filter(|kind| {
            matches!(
                kind,
                crate::media::MediaTaskKind::YoutubeVideo
                    | crate::media::MediaTaskKind::YoutubeAudio
                    | crate::media::MediaTaskKind::YoutubePlaylist
            )
        });
        if let Some(kind) = media_kind {
            let plan = self.media_plan_from_record(&record, kind)?;
            let tool = crate::media::locate_tool("yt-dlp").map_err(Self::media_error)?;
            let final_path = PathBuf::from(&record.final_path);
            self.store
                .set_status(task_id, DownloadStatus::Downloading, None)
                .map_err(store_error)?;
            self.start_media_task(task_id.to_string(), plan, tool, final_path)?;
            self.bus.publish(
                "task_updated",
                Some(task_id),
                json!({ "status": "downloading" }),
            );
            return Ok(());
        }
        let settings = self.settings();
        // A resumed task may outlive its destination folder (removed by the user, or a
        // pending task that was never started); recreate it instead of failing ENOENT.
        if let Some(parent) = PathBuf::from(&record.final_path).parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                RpcError::new(
                    1005,
                    "ERR_DESTINATION_UNWRITABLE",
                    format!("cannot create {}: {err}", parent.display()),
                )
            })?;
        }
        let resume = self.build_resume(&record)?;
        if resume.is_none() {
            // Nothing was checkpointed, so the bytes on disk are unverified: discard them
            // and let the engine publish a fresh file (the path is already task-private).
            let path = PathBuf::from(&record.final_path);
            if path.exists() {
                std::fs::remove_file(&path).map_err(|err| {
                    RpcError::internal(format!("cannot reset {}: {err}", path.display()))
                })?;
            }
        }
        let mut http = self.http_config(&record.url)?;
        let (headers, sensitive) = self.request_headers(task_id)?;
        http.headers = headers;
        http.sensitive_headers = sensitive;
        // Snapshot for the automatic link refresh (Fase 5, item 2): if
        // this run fails with ERR_RESOURCE_GONE, the completion path below
        // re-resolves with these accounts and this HTTP configuration.
        let refresh_ctx = RefreshContext {
            debrid_http: std::sync::Arc::clone(&self.debrid_http),
            candidates: self.debrid_candidates().unwrap_or_default(),
            http: http.clone(),
        };
        let cfg = EngineConfig {
            connections: http
                .rule
                .as_ref()
                .map(|rule| rule.connection_limit(connections as usize, CONNECTION_CEILING) as u32)
                .unwrap_or(connections),
            max_retries: settings.max_retries,
            http,
            speed_limit_bps: settings.global_speed_limit_bps.filter(|limit| *limit > 0),
            chunk_size: 64 * 1024,
            host_limits: Some(Arc::clone(&self.host_limits)),
        };
        let spec = DownloadSpec {
            url: url::Url::parse(&record.url)
                .map_err(|err| RpcError::new(1004, "ERR_INVALID_URL", err.to_string()))?,
            path: PathBuf::from(&record.final_path),
            expected_sha256: record.expected_checksum.clone(),
            resume,
            plan_override: None,
        };
        let attempt_id = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        tracing::info!(
            task_id = %task_id,
            attempt_id = %attempt_id,
            connections,
            "engine start"
        );
        let cancel = Canceller::new();
        let (event_tx, mut event_rx) = mpsc::channel(512);
        let store = Arc::clone(&self.store);
        let bus = Arc::clone(&self.bus);
        let secrets = Arc::clone(&self.secrets);
        let progress = Arc::clone(&self.progress);
        let running = Arc::clone(&self.running);
        let id = task_id.to_string();
        let cancel_for_task = cancel.clone();
        let wake = Arc::clone(&self.scheduler_wake);
        let queue = record.queue_name.clone();
        let bucket = Arc::clone(&self.http_bucket);

        // Claim the slot while holding the same lock that owns the in-flight set: the
        // spawned task removes itself before releasing the lock, so a task that ends
        // immediately can neither leave a stale entry behind nor let a second caller
        // start an extra task in a slot that is already gone.
        let mut inflight = self.running.lock().unwrap_or_else(|err| err.into_inner());
        // Read under the same lock the removal mark is set with: a delete that finds the
        // task here stops the worker it spawns below, and a delete that already marked the
        // task makes this start fail instead of resurrecting it.
        if self.bus.is_tombstoned(task_id) {
            return Err(RpcError::task_not_found(task_id));
        }
        if inflight.contains_key(task_id) {
            return Err(RpcError::task_already_active(task_id));
        }
        // `downloading` is persisted before the engine exists, so the slot is visible to
        // [`Manager::occupied_slots`] even if the very first event is a terminal one.
        self.store
            .set_status(task_id, DownloadStatus::Downloading, None)
            .map_err(store_error)?;
        let join = tokio::spawn(async move {
            let engine = tokio::spawn(run_engine(cfg, spec, event_tx, cancel_for_task, bucket));
            while let Some(event) = event_rx.recv().await {
                handle_event(&store, &bus, &progress, &id, event);
            }
            let outcome = engine.await.unwrap_or_else(|err| TaskOutcome::Failed {
                error: CoreError::Network(format!("engine task panicked: {err}")),
            });
            // The automatic refresh hook (Fase 5, item 2) lives here, in
            // the task's own completion path — not in `finish_task`, which
            // is a free function without access to the manager's Debrid
            // accounts, and not in the event loop, which must never block
            // on a provider call. A refreshed task is already `pending`
            // when this returns, and the scheduler wake below retakes it
            // through the normal queue gate.
            let refreshed = matches!(
                &outcome,
                TaskOutcome::Failed { error } if error.code() == 1022
            ) && auto_refresh_on_gone(&store, &bus, &progress, &id, &refresh_ctx)
                .await;
            if !refreshed {
                finish_task(&store, &bus, &secrets, &progress, &id, outcome).await;
            }
            // The slot is free now: drop the in-flight entry before waking the queue
            // path, which reads it to decide how many tasks still fit, and wake the
            // scheduler instead of waiting for the next tick.
            running
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove(&id);
            wake.notify_one();
        });
        inflight.insert(
            task_id.to_string(),
            RunningTask {
                cancel,
                handle: join,
                queue,
            },
        );
        drop(inflight);
        self.publish_state(task_id, "pending", "downloading", None);
        Ok(())
    }

    fn build_resume(&self, record: &DownloadRecord) -> Result<Option<ResumeState>, RpcError> {
        if record.downloaded_bytes == 0 && !record.supports_ranges {
            return Ok(None);
        }
        let segments = self.store.segments(&record.id).map_err(store_error)?;
        if segments.is_empty() {
            return Ok(None);
        }
        let Some(total) = record.total_bytes else {
            // A chunked transfer has no total and no segment plan: not resumable.
            return Err(RpcError::task_not_resumable(&record.id));
        };
        if !record.supports_ranges {
            return Err(RpcError::task_not_resumable(&record.id));
        }
        Ok(Some(ResumeState {
            total_bytes: total,
            supports_ranges: record.supports_ranges,
            etag: record.etag.clone(),
            last_modified: record.last_modified.clone(),
            segments: segments
                .into_iter()
                .map(|segment| SegmentStateRecord {
                    id: segment.id,
                    start: segment.start,
                    end: segment.end,
                    next: segment.next,
                })
                .collect(),
            single_stream_written: record.downloaded_bytes,
            last_error: None,
        }))
    }

    /// Stored rules, without a single header value: the UI lists what it can act on.
    fn site_rule_list(&self) -> Result<Value, RpcError> {
        let rules = self.store.site_rules().map_err(store_error)?;
        let rows: Vec<Value> = rules
            .into_iter()
            .map(|rule| {
                json!({
                    "id": rule.id,
                    "domain_pattern": rule.domain_pattern,
                    "user_agent": rule.user_agent,
                    "max_connections": rule.max_connections,
                    "browser_like": rule.browser_like,
                    // The alias never leaves the daemon either: knowing it is a step
                    // towards reading the secret from another process.
                    "has_headers": rule.headers_secret_id.is_some(),
                })
            })
            .collect();
        Ok(Value::Array(rows))
    }

    /// Insert or replace a rule; the headers go to the secret store, never to SQLite.
    fn site_rule_upsert(&self, params: SiteRuleParams) -> Result<Value, RpcError> {
        let pattern = params.domain_pattern.trim().to_ascii_lowercase();
        if pattern.is_empty() || pattern.contains(char::is_whitespace) || pattern.contains('/') {
            return Err(RpcError::invalid_params(
                "domain_pattern must be a host or a parent domain".to_string(),
            ));
        }
        if let Some(limit) = params.max_connections {
            if !(1..=128).contains(&limit) {
                return Err(RpcError::invalid_params(
                    "max_connections must be between 1 and 128".to_string(),
                ));
            }
        }
        let id = params
            .id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("rule-{}", uuid::Uuid::new_v4()));
        let alias = format!("site-rule:{id}");
        let mut secret_id = None;
        if let Some(headers) = params.headers {
            if headers.is_empty() {
                let _ = self.secrets.delete(&alias);
            } else {
                let pairs: Vec<(String, String)> = headers.into_iter().collect();
                let encoded = serde_json::to_string(&pairs)
                    .map_err(|err| RpcError::internal(err.to_string()))?;
                self.secrets
                    .store(&alias, &encoded)
                    .map_err(|err| RpcError::internal(err.to_string()))?;
                secret_id = Some(alias);
            }
        }
        self.store
            .upsert_site_rule(&SiteRuleRecord {
                id: id.clone(),
                domain_pattern: pattern,
                user_agent: params.user_agent.filter(|value| !value.trim().is_empty()),
                max_connections: params.max_connections,
                browser_like: params.browser_like,
                headers_secret_id: secret_id,
            })
            .map_err(store_error)?;
        tracing::info!(rule = %id, "site_rule.upsert");
        Ok(json!({ "id": id }))
    }

    /// Remove a rule and its secret together.
    fn site_rule_remove(&self, id: &str) -> Result<Value, RpcError> {
        let _ = self.secrets.delete(&format!("site-rule:{id}"));
        let removed = self.store.delete_site_rule(id).map_err(store_error)?;
        Ok(json!({ "id": id, "removed": removed }))
    }

    /// Rule that applies to `host`, with its headers resolved from the secret store.
    ///
    /// A rule whose secret cannot be read is dropped with a warning instead of failing the
    /// download: losing an optional header must not stop a user's transfer.
    pub fn site_rule(
        &self,
        host: &str,
    ) -> Result<Option<segmenta_core::siterules::SiteRule>, RpcError> {
        let Some(record) = self.store.site_rule_for(host).map_err(store_error)? else {
            return Ok(None);
        };
        let mut headers = Vec::new();
        if let Some(alias) = record.headers_secret_id.as_deref() {
            match self.secrets.lookup(alias) {
                Ok(Some(raw)) => match serde_json::from_str::<Vec<(String, String)>>(&raw) {
                    Ok(pairs) => headers = pairs,
                    Err(_) => {
                        tracing::warn!(rule = %record.id, "site rule headers are not a list of pairs")
                    }
                },
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(rule = %record.id, "cannot read site rule headers: {err}")
                }
            }
        }
        Ok(Some(segmenta_core::siterules::SiteRule {
            domain_pattern: record.domain_pattern,
            user_agent: record.user_agent,
            max_connections: record
                .max_connections
                .and_then(|value| usize::try_from(value).ok()),
            browser_like: record.browser_like,
            headers,
        }))
    }

    /// HTTP configuration for `url`: the global settings plus the rule of its host.
    ///
    /// Kept separate from [`Manager::request_headers`] so a rule can be inspected without
    /// a task, and so the probe configuration has exactly one construction site.
    pub fn http_config(&self, url: &str) -> Result<HttpConfig, RpcError> {
        let settings = self.settings();
        let host = url::Url::parse(url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_string));
        let rule = match host {
            Some(host) => self.site_rule(&host)?,
            None => None,
        };
        Ok(HttpConfig {
            user_agent: format!("Segmenta/{}", crate::DAEMON_VERSION),
            allow_local: settings.allow_local_downloads,
            interface: vpn_interface(&settings),
            profile: segmenta_core::probe::TlsProfile::parse(&settings.tls_profile)
                .unwrap_or_default(),
            proxy: if settings.proxy_mode == "manual" {
                settings.proxy_url.clone()
            } else if settings.proxy_mode == "none" {
                None
            } else {
                std::env::var("https_proxy")
                    .ok()
                    .or_else(|| std::env::var("HTTPS_PROXY").ok())
                    .or_else(|| std::env::var("http_proxy").ok())
            },
            rule,
            ..HttpConfig::default()
        })
    }

    fn request_headers(&self, task_id: &str) -> Result<(HeaderMap, HeaderMap), RpcError> {
        let stored = self.store.headers(task_id).map_err(store_error)?;
        let mut headers = HeaderMap::new();
        let mut sensitive = HeaderMap::new();
        for (name, value) in stored {
            let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
                continue;
            };
            let Ok(value) = HeaderValue::from_str(&value) else {
                continue;
            };
            if is_sensitive(&name) {
                sensitive.insert(name, value);
            } else {
                headers.insert(name, value);
            }
        }
        if let Some(alias) = self.store.secret_alias(task_id).map_err(store_error)? {
            if let Ok(Some(secret)) = self.secrets.lookup(&alias) {
                apply_secret(&secret, &mut sensitive);
            }
        }
        // A site login fills the gap only when the task carries no explicit credentials.
        // It is resolved by the exact origin of the URL that will be requested, never by a
        // host alone: another port or scheme is a different origin and gets nothing.
        if !headers.contains_key(reqwest::header::AUTHORIZATION)
            && !sensitive.contains_key(reqwest::header::AUTHORIZATION)
        {
            if let Ok(Some(record)) = self.store.get(task_id) {
                let request_url = record
                    .final_url
                    .as_deref()
                    .filter(|final_url| origin_key(final_url) == origin_key(&record.url))
                    .unwrap_or(&record.url);
                if let Some(value) = self.site_login_header(request_url) {
                    sensitive.insert(reqwest::header::AUTHORIZATION, value);
                }
            }
        }
        Ok((headers, sensitive))
    }

    /// `Authorization: Basic` for the login stored for this URL's exact origin.
    ///
    /// `None` for a different port or scheme, for a legacy row without an origin and for
    /// anything that is not `http`/`https`: the password belongs to one origin only.
    pub fn site_login_header(&self, url: &str) -> Option<HeaderValue> {
        let origin = origin_key(url)?;
        let login = self.store.site_login_for_origin(&origin).ok().flatten()?;
        let password = self.secrets.lookup(&login.alias).ok().flatten()?;
        basic_header(&login.username, &password)
    }

    /// `site_login.list`: origin and user name, never the password.
    fn site_login_list(&self) -> Result<Value, RpcError> {
        let rows = self.store.site_logins().map_err(store_error)?;
        let list: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                json!({
                    "origin": row.origin,
                    "domain": row.domain,
                    "username": row.username,
                    "has_password": !row.alias.is_empty(),
                })
            })
            .collect();
        Ok(Value::Array(list))
    }

    /// `site_login.set`: password to the keyring first, row to SQLite only after it lands.
    fn site_login_set(&self, params: SiteLoginSetParams) -> Result<Value, RpcError> {
        let origin = normalize_origin(&params.origin)?;
        let username = params.username.trim().to_string();
        if username.is_empty() {
            return Err(RpcError::invalid_params("username must not be empty"));
        }
        if params.password.is_empty() {
            return Err(RpcError::invalid_params("password must not be empty"));
        }
        let alias = format!("site/{origin}");
        if self.secrets.store(&alias, &params.password).is_err() {
            return Err(RpcError::new(
                1031,
                "ERR_KEYRING_UNAVAILABLE",
                "the password cannot be stored without a keyring",
            ));
        }
        let host = origin
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&origin)
            .split(':')
            .next()
            .unwrap_or_default()
            .to_string();
        self.store
            .upsert_site_login(&SiteLoginRow {
                domain: host,
                username: username.clone(),
                alias,
                origin: origin.clone(),
            })
            .map_err(store_error)?;
        Ok(json!({ "origin": origin, "username": username }))
    }

    /// `site_login.remove`: the keyring entry and the row go together.
    fn site_login_remove(&self, params: SiteLoginOriginParams) -> Result<Value, RpcError> {
        let origin = normalize_origin(&params.origin)?;
        let _ = self.secrets.delete(&format!("site/{origin}"));
        let removed = self.store.remove_site_login(&origin).map_err(store_error)?;
        Ok(json!({ "origin": origin, "removed": removed }))
    }

    /// Keep what a stream already wrote and publish it as the finished file.
    ///
    /// Only a task that is not running can be kept, and only when its file is on disk:
    /// the point is to stop throwing away a partial transfer that cannot be resumed
    /// because the server never declared a length.
    fn keep_task(&self, task_id: &str) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::invalid_params(format!("unknown task {task_id}")))?;
        if !matches!(
            record.status,
            DownloadStatus::Paused | DownloadStatus::Failed | DownloadStatus::Pending
        ) {
            return Err(RpcError::new(
                1084,
                "ERR_KEEP_ACTIVE",
                "pause or fail the task before keeping what it wrote".to_string(),
            ));
        }
        // Torrent payloads are assembled by librqbit and have their own completion rules;
        // everything streamed over HTTP can be kept with what reached the disk.
        if matches!(record.download_type.as_str(), "torrent" | "magnet") {
            return Err(RpcError::new(
                1085,
                "ERR_KEEP_UNSUPPORTED",
                format!("`{}` tasks are not kept this way", record.download_type),
            ));
        }
        let bytes = std::fs::metadata(&record.final_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        if bytes == 0 {
            return Err(RpcError::new(
                1086,
                "ERR_KEEP_EMPTY",
                "there is nothing on disk to keep".to_string(),
            ));
        }
        self.store
            .keep_partial(task_id, bytes)
            .map_err(store_error)?;
        self.bus.publish(
            "task_updated",
            Some(task_id),
            json!({ "status": "completed", "downloaded_bytes": bytes, "kept": true }),
        );
        tracing::info!(task_id = %task_id, bytes, "download.keep");
        self.status_download(task_id)
    }

    /// `download.refresh`: get a new link for a failed or paused task
    /// (Fase 5, item 2), with the same routine the automatic path uses.
    ///
    /// On success the task is `pending` again and retaken through the
    /// normal queue gate, exactly like `download.resume`; its downloaded
    /// bytes, segments and validators are untouched, so the engine
    /// resumes where it stopped when the new link serves the same file.
    /// When no path produces a new link the answer is the typed
    /// `ERR_REFRESH_UNCHANGED` (1089) and the task is left as it was.
    async fn refresh_task(&self, task_id: &str) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        match record.status {
            DownloadStatus::Failed | DownloadStatus::Paused => {}
            other => {
                return Err(RpcError::new(
                    1003,
                    "TASK_NOT_REFRESHABLE",
                    format!(
                        "task `{task_id}` is {} and cannot be refreshed",
                        other.as_str()
                    ),
                ));
            }
        }
        let candidates = self.debrid_candidates()?;
        let mut http = self.http_config(&record.url)?;
        let (headers, sensitive) = self.request_headers(task_id)?;
        http.headers = headers;
        http.sensitive_headers = sensitive;
        let Some(new_url) =
            find_refreshed_url(&*self.debrid_http, &candidates, &http, &record).await
        else {
            return Err(RpcError::new(
                ERR_REFRESH_UNCHANGED,
                "ERR_REFRESH_UNCHANGED",
                "no new link could be obtained for this task",
            ));
        };
        self.store
            .apply_refresh(task_id, &new_url)
            .map_err(store_error)?;
        self.store
            .set_status(task_id, DownloadStatus::Pending, None)
            .map_err(store_error)?;
        self.publish_state(
            task_id,
            record.status.as_str(),
            "pending",
            Some(json!({ "reason": "link_refreshed", "refresh_count": record.refresh_count + 1 })),
        );
        tracing::info!(task_id = %task_id, refresh_count = record.refresh_count + 1, "download.refresh");
        // Retaken like a resume: the queue gate (window and free slots)
        // decides whether it starts now or waits as pending.
        self.start_pending_for_queue(&record.queue_name)?;
        let status = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .map(|record| record.status.as_str().to_string())
            .unwrap_or_else(|| "pending".to_string());
        Ok(json!({
            "task_id": task_id,
            "status": status,
            "url": new_url,
            "refresh_count": record.refresh_count + 1,
        }))
    }

    async fn pause_task(&self, task_id: &str) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        // Only a task with work in flight (or one that never started) can be paused.
        // A terminal task must keep its state and must not emit a fake transition.
        if !matches!(
            record.status,
            DownloadStatus::Downloading
                | DownloadStatus::Pending
                | DownloadStatus::Probing
                | DownloadStatus::Retrying
                | DownloadStatus::Verifying
                | DownloadStatus::Finalizing
        ) {
            return Err(RpcError::task_not_pausable(task_id));
        }
        tracing::info!(task_id = %task_id, status = "paused", "download.pause");
        let running = self
            .running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(task_id);
        if let Some(task) = running {
            task.cancel.cancel();
            // The engine checkpoints on its way out; waiting keeps the status honest.
            let _ = task.handle.await;
        } else {
            self.store
                .set_status(task_id, DownloadStatus::Paused, None)
                .map_err(store_error)?;
            self.publish_state(task_id, record.status.as_str(), "paused", None);
        }
        // The paused task no longer holds a queue slot.
        self.notify_scheduler();
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        Ok(json!({ "task_id": record.id, "status": record.status.as_str() }))
    }

    fn resume_task(&self, task_id: &str) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        match record.status {
            DownloadStatus::Downloading => {
                return Err(RpcError::task_already_active(task_id));
            }
            DownloadStatus::Paused | DownloadStatus::Retrying | DownloadStatus::Pending => {}
            // The GUI's retry/play button is `download.resume`, so a failed task must
            // be resumable: refusing it with 1003 left the user stuck with a download
            // that could never be retried from the interface.
            DownloadStatus::Failed => {
                return self.retry_failed_task(&record);
            }
            other => {
                return Err(RpcError::task_not_resumable_state(task_id, other.as_str()));
            }
        }
        tracing::info!(task_id = %task_id, "download.resume");
        if record.status != DownloadStatus::Pending {
            self.store
                .set_status(task_id, DownloadStatus::Pending, None)
                .map_err(store_error)?;
        }
        if let Some(target) = &record.scheduled_at {
            if self.is_future(target) {
                return Ok(json!({ "task_id": task_id, "status": "pending" }));
            }
        }
        self.start_pending_for_queue(&record.queue_name)?;
        let status = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .map(|record| record.status.as_str().to_string())
            .unwrap_or_else(|| DownloadStatus::Pending.as_str().to_string());
        Ok(json!({ "task_id": task_id, "status": status }))
    }

    /// Retry one failed task from the interface: clear the failure, then relaunch it.
    ///
    /// Media tasks keep their plan in the record (`url`, `media_kind`, `media_format`,
    /// `final_path`), so they are relaunched directly instead of going through the
    /// queue gate, which only knows direct downloads. Everything else rejoins the
    /// queue like a paused task, so a full queue or a closed window still defers it.
    fn retry_failed_task(&self, record: &DownloadRecord) -> Result<Value, RpcError> {
        let task_id = record.id.as_str();
        tracing::info!(task_id = %task_id, "download.resume after failure");
        // The previous error must not survive the retry: the row has to look alive
        // again, and a second failure has to report its own code.
        self.store
            .set_status(task_id, DownloadStatus::Pending, None)
            .map_err(store_error)?;
        self.bus.publish(
            "task_updated",
            Some(task_id),
            json!({ "status": "pending" }),
        );

        let media_kind = crate::media::MediaTaskKind::parse(&record.download_type).filter(|kind| {
            // HLS/DASH manifests use the stream pipeline, which needs its own probe.
            matches!(
                kind,
                crate::media::MediaTaskKind::YoutubeVideo
                    | crate::media::MediaTaskKind::YoutubeAudio
                    | crate::media::MediaTaskKind::YoutubePlaylist
            )
        });
        if let Some(kind) = media_kind {
            let plan = self.media_plan_from_record(record, kind)?;
            let tool = crate::media::locate_tool("yt-dlp").map_err(Self::media_error)?;
            let final_path = PathBuf::from(&record.final_path);
            self.store
                .set_status(task_id, DownloadStatus::Downloading, None)
                .map_err(store_error)?;
            self.start_media_task(task_id.to_string(), plan, tool, final_path)?;
            self.bus.publish(
                "task_updated",
                Some(task_id),
                json!({ "status": "downloading" }),
            );
            return Ok(json!({ "task_id": task_id, "status": "downloading" }));
        }

        self.start_pending_for_queue(&record.queue_name)?;
        let status = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .map(|record| record.status.as_str().to_string())
            .unwrap_or_else(|| DownloadStatus::Pending.as_str().to_string());
        Ok(json!({ "task_id": task_id, "status": status }))
    }

    /// Rebuild the `yt-dlp` plan of a stored media task.
    ///
    /// `media_format` carries the requested height as `{height}p` for video (the real
    /// height, which `media.add` resolves with `height<=N`) and the audio format id
    /// for audio, so the retry asks for exactly what the user chose.
    fn media_plan_from_record(
        &self,
        record: &DownloadRecord,
        kind: crate::media::MediaTaskKind,
    ) -> Result<crate::media::DownloadPlan, RpcError> {
        let final_path = PathBuf::from(&record.final_path);
        let output = if kind.is_playlist() {
            final_path.join("%(title)s.%(ext)s")
        } else {
            final_path.clone()
        };
        let height = record
            .media_format
            .as_deref()
            .and_then(|value| value.strip_suffix('p'))
            .and_then(|value| value.parse::<u32>().ok());
        let format = match kind {
            crate::media::MediaTaskKind::YoutubeAudio => record.media_format.clone(),
            _ => None,
        };
        Ok(crate::media::DownloadPlan {
            kind,
            url: record.url.clone(),
            output,
            format,
            playlist_limit: record
                .playlist_count
                .map(|count| count.max(1) as usize)
                .unwrap_or(100),
            height,
            options: self.media_options().unwrap_or_default(),
        })
    }

    /// The validation `rss.feed.add` and `rss.feed.update` share, so an edit
    /// is held to exactly the rules of the subscription it rewrites: an
    /// http(s) URL that parses, a filter that compiles (a pattern with no
    /// alternative is unusable, see `rss::matches_filter`), an absolute
    /// destination and an interval inside 5..=1440 minutes. Returns the
    /// normalized URL and the fields as supplied (`None` stays `None`: each
    /// caller decides its own default).
    fn rss_feed_fields(
        url: &str,
        filter: Option<String>,
        destination: Option<String>,
        interval_minutes: Option<u32>,
    ) -> Result<RssFeedFields, RpcError> {
        let url = url::Url::parse(url.trim())
            .map_err(|err| RpcError::invalid_params(format!("invalid url: {err}")))?;
        segmenta_core::urlssrf::validate_scheme(&url).map_err(|_| {
            RpcError::new(1085, "ERR_RSS_UNSAFE_URL", "the feed url must be http(s)")
        })?;
        let filter = filter.filter(|f| !f.trim().is_empty());
        if let Some(filter) = &filter {
            if !crate::rss::filter_is_valid(filter) {
                return Err(RpcError::invalid_params("invalid filter"));
            }
        }
        let destination = destination.filter(|dir| !dir.trim().is_empty());
        if let Some(destination) = &destination {
            if !std::path::Path::new(destination).is_absolute() {
                return Err(RpcError::invalid_params("destination must be absolute"));
            }
        }
        if let Some(interval) = interval_minutes {
            if !(5..=24 * 60).contains(&interval) {
                return Err(RpcError::invalid_params("interval_minutes out of range"));
            }
        }
        Ok(RssFeedFields {
            url: url.to_string(),
            filter,
            destination,
            interval: interval_minutes,
        })
    }

    /// `rss.feed.add`: register a feed after checking its URL is safe to fetch.
    fn rss_feed_add(&self, params: RssFeedAddParams) -> Result<Value, RpcError> {
        let fields = Self::rss_feed_fields(
            &params.url,
            params.filter,
            params.destination,
            params.interval_minutes,
        )?;
        let url = fields.url;
        let settings = self.settings();
        let destination = fields
            .destination
            .unwrap_or_else(|| settings.download_dir.clone());
        if !std::path::Path::new(&destination).is_absolute() {
            return Err(RpcError::invalid_params("destination must be absolute"));
        }
        let feed_id = uuid::Uuid::new_v4().to_string();
        let name = params
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                url::Url::parse(&url)
                    .ok()
                    .and_then(|parsed| parsed.host_str().map(str::to_string))
                    .unwrap_or_else(|| "feed".to_string())
            });
        self.store
            .create_rss_feed(&crate::store::RssFeed {
                id: feed_id.clone(),
                url,
                name,
                filter_regex: fields.filter,
                destination,
                check_interval_mins: fields.interval.unwrap_or(60),
                last_checked_at: None,
                last_error: None,
                last_error_at: None,
            })
            .map_err(store_error)?;
        Ok(json!({ "feed_id": feed_id }))
    }

    /// `rss.feed.update`: rewrite the editable fields of an existing feed
    /// (Fase 5, ítem 5; cierra T13). The row keeps its id, its last poll and
    /// error stamps and its seen items: editing is not deleting and
    /// recreating. An unknown feed gets the same error as `rss.feed.remove`.
    fn rss_feed_update(&self, params: RssFeedUpdateParams) -> Result<Value, RpcError> {
        let existing = self
            .store
            .rss_feeds()
            .map_err(store_error)?
            .into_iter()
            .find(|feed| feed.id == params.feed_id)
            .ok_or_else(|| RpcError::invalid_params("unknown feed"))?;
        let fields = Self::rss_feed_fields(
            &params.url,
            params.filter,
            params.destination,
            params.interval_minutes,
        )?;
        let name = params
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| existing.name.clone());
        let updated = crate::store::RssFeed {
            id: existing.id.clone(),
            url: fields.url,
            name,
            filter_regex: fields.filter,
            destination: fields
                .destination
                .unwrap_or_else(|| existing.destination.clone()),
            check_interval_mins: fields.interval.unwrap_or(existing.check_interval_mins),
            last_checked_at: existing.last_checked_at,
            last_error: existing.last_error.clone(),
            last_error_at: existing.last_error_at,
        };
        if !self.store.update_rss_feed(&updated).map_err(store_error)? {
            return Err(RpcError::invalid_params("unknown feed"));
        }
        Ok(json!({ "feed_id": existing.id, "updated": true }))
    }

    /// Pause every torrent in flight when the VPN interface stopped being usable.
    ///
    /// `bind_device_name` covers the sockets librqbit creates, but a connection opened
    /// before the tunnel fell can still be alive. Pausing the tasks closes that window
    /// instead of trusting the bind alone.
    pub async fn pause_torrents_if_vpn_down(&self) -> usize {
        let Some(interface) = vpn_interface(&self.settings()) else {
            return 0;
        };
        if segmenta_core::netguard::ensure_up(&interface).is_ok() {
            return 0;
        }
        let rows = self.store.list(None, 200, 0).unwrap_or_default();
        let mut paused = 0;
        for row in rows {
            if !matches!(row.download_type.as_str(), "torrent" | "magnet") {
                continue;
            }
            if self.pause_task(&row.id).await.is_ok() {
                paused += 1;
            }
        }
        if paused > 0 {
            tracing::warn!(
                interface = %interface,
                paused,
                "the vpn interface is down; torrents were paused instead of leaking"
            );
        }
        paused
    }

    /// Poll the feeds whose interval has elapsed.
    pub async fn rss_check_due(&self) -> Value {
        let now = chrono_like_now();
        let feeds = self.store.rss_feeds().unwrap_or_default();
        let mut added = 0;
        for feed in feeds {
            let due = feed
                .last_checked_at
                .map(|last| now - last >= i64::from(feed.check_interval_mins) * 60)
                .unwrap_or(true);
            if !due {
                continue;
            }
            match self.rss_import(&feed).await {
                Ok(count) => added += count,
                Err(code) => tracing::info!(feed = %feed.id, code, "rss poll failed"),
            }
            let _ = self.store.set_rss_last_checked(&feed.id, chrono_like_now());
        }
        json!({ "added": added })
    }

    /// `rss.check_now` and the periodic poll: fetch, filter, dedup and enqueue.
    async fn rss_check_now(&self, only: Option<&str>) -> Result<Value, RpcError> {
        let feeds = self.store.rss_feeds().map_err(store_error)?;
        let mut added = 0;
        let mut checked = 0;
        let mut failed = 0;
        let mut last_error = None;
        for feed in feeds {
            if only.is_some_and(|id| id != feed.id) {
                continue;
            }
            checked += 1;
            let now = chrono_like_now();
            match self.rss_import(&feed).await {
                Ok(count) => {
                    added += count;
                    if feed.last_error.is_some() {
                        let _ = self.store.set_rss_feed_error(&feed.id, None, now);
                    }
                }
                Err(code) => {
                    tracing::info!(feed = %feed.id, code, "rss check failed");
                    failed += 1;
                    last_error = Some(code);
                    let _ = self.store.set_rss_feed_error(&feed.id, Some(code), now);
                }
            }
            let _ = self.store.set_rss_last_checked(&feed.id, now);
        }
        Ok(json!({
            "checked": checked,
            "added": added,
            "failed": failed,
            "error": last_error,
        }))
    }

    /// Import one feed, returning how many tasks were created.
    async fn rss_import(&self, feed: &crate::store::RssFeed) -> Result<usize, &'static str> {
        let settings = self.settings();
        let body = self
            .rss_fetch(&feed.url, settings.allow_local_downloads)
            .await?;
        let items = crate::rss::parse_feed(&body).map_err(|err| err.code())?;
        let mut added = 0;
        for item in items {
            if !crate::rss::matches_filter(feed.filter_regex.as_deref(), &item) {
                continue;
            }
            if self
                .store
                .rss_seen(&feed.id, item.dedup_key())
                .map_err(|_| "ERR_RSS_STORE")?
            {
                continue;
            }
            if crate::rss::is_torrent_link(&item.link) {
                // A torrent item becomes a torrent task, filtered and deduped
                // exactly like a direct link: the feed does not care which
                // engine ends up downloading it.
                let created = self
                    .torrent_add(json!({
                        "url": item.link,
                        "destination_dir": feed.destination,
                    }))
                    .await;
                match created {
                    Ok(_) => {
                        let _ = self.store.mark_rss_seen(&feed.id, item.dedup_key());
                        added += 1;
                    }
                    Err(_) => continue,
                }
                continue;
            }
            let params = AddDownloadParams {
                url: item.link.clone(),
                destination_dir: Some(feed.destination.clone()),
                filename: None,
                headers: BTreeMap::new(),
                cookies: Vec::new(),
                connections: None,
                expected_checksum: None,
                start_immediately: true,
                queue_name: "main".to_string(),
                priority: 0,
                scheduled_at: None,
                direct: false,
                category: None,
            };
            match self.add_download(params).await {
                Ok(_) => {
                    let _ = self.store.mark_rss_seen(&feed.id, item.dedup_key());
                    added += 1;
                }
                Err(_) => continue,
            }
        }
        Ok(added)
    }

    /// Fetch one feed body, refusing a URL that points inside the machine unless allowed.
    async fn rss_fetch(&self, url: &str, allow_local: bool) -> Result<String, &'static str> {
        let parsed = url::Url::parse(url).map_err(|_| "ERR_RSS_UNSAFE_URL")?;
        segmenta_core::urlssrf::validate_scheme(&parsed).map_err(|_| "ERR_RSS_UNSAFE_URL")?;
        let host = parsed.host_str().ok_or("ERR_RSS_UNSAFE_URL")?;
        let port = parsed.port_or_known_default().unwrap_or(80);
        if !allow_local {
            use std::net::ToSocketAddrs;
            let addresses: Vec<_> = (host, port)
                .to_socket_addrs()
                .map_err(|_| "ERR_RSS_UNSAFE_URL")?
                .collect();
            if addresses
                .iter()
                .any(|address| segmenta_core::urlssrf::is_blocked_ip(address.ip()))
            {
                return Err("ERR_RSS_UNSAFE_URL");
            }
        }
        let mut builder = reqwest::Client::builder().timeout(std::time::Duration::from_secs(30));
        // With a VPN relay running, the poller goes through it like every other tool.
        if let Some(url) = crate::vpn_relay::active_url() {
            builder = builder.proxy(reqwest::Proxy::all(&url).map_err(|_| "ERR_RSS_UNREACHABLE")?);
        }
        let client = builder.build().map_err(|_| "ERR_RSS_UNREACHABLE")?;
        let response = client
            .get(parsed)
            .send()
            .await
            .map_err(|_| "ERR_RSS_UNREACHABLE")?;
        if !response.status().is_success() {
            return Err("ERR_RSS_UNREACHABLE");
        }
        response.text().await.map_err(|_| "ERR_RSS_MALFORMED")
    }

    /// `remote.enable`: mint a session token and turn the API on.
    ///
    /// The token is returned exactly once, inside the pairing payload; only its digest is
    /// stored, so nobody — including a later `remote.status` — can read it back.
    fn remote_enable(&self, params: RemoteEnableParams) -> Result<Value, RpcError> {
        let mut patch = serde_json::Map::new();
        patch.insert("remote_enabled".to_string(), json!(true));
        if let Some(port) = params.port {
            patch.insert("remote_port".to_string(), json!(port));
        }
        if let Some(bind) = params.bind.clone() {
            patch.insert("remote_bind".to_string(), json!(bind));
        }
        let updated = self
            .store
            .update_settings(&patch)
            .map_err(|err| match err {
                StoreError::Invalid(message) => RpcError::invalid_params(message),
                other => store_error(other),
            })?;
        let token = crate::remote::new_token();
        self.secrets
            .store(
                crate::remote::TOKEN_ALIAS,
                &crate::remote::token_digest(&token),
            )
            .map_err(|err| RpcError::internal(format!("cannot store the token: {err}")))?;
        *self.settings.lock().unwrap_or_else(|err| err.into_inner()) = updated.clone();
        let host = if updated.remote_bind == "0.0.0.0" {
            local_address().unwrap_or_else(|| "127.0.0.1".to_string())
        } else {
            updated.remote_bind.clone()
        };
        tracing::info!(port = updated.remote_port, "remote control enabled");
        Ok(json!({
            "pairing": crate::remote::pairing_payload(&host, updated.remote_port, &token),
            "port": updated.remote_port,
            "bind": updated.remote_bind,
        }))
    }

    /// `remote.revoke`: forget the token and stop serving.
    fn remote_revoke(&self) -> Result<Value, RpcError> {
        self.secrets
            .delete(crate::remote::TOKEN_ALIAS)
            .map_err(|err| RpcError::internal(format!("cannot revoke the token: {err}")))?;
        let patch = json!({ "remote_enabled": false });
        let updated = self
            .store
            .update_settings(patch.as_object().unwrap())
            .map_err(store_error)?;
        *self.settings.lock().unwrap_or_else(|err| err.into_inner()) = updated;
        tracing::info!("remote control revoked");
        Ok(json!({ "revoked": true }))
    }

    /// `gallery.add`: run the extractor and group what it wrote under one package.
    ///
    /// The extractor runs off the async runtime: `gallery-dl` is an external process and a
    /// slow page must not stall the IPC loop. Every failure keeps the daemon alive and is
    /// reported with its own code, and nothing is registered when nothing was written.
    async fn gallery_add(&self, params: GalleryAddParams) -> Result<Value, RpcError> {
        let forced = forced_category(params.category.as_deref())?;
        let settings = self.settings();
        // Galleries are images by class (Fase 5, item 1): with the switch on
        // they route through the `images` mapping like any other add whose
        // destination comes from the settings.
        let task_category = if settings.categories_enabled {
            Some(
                forced
                    .unwrap_or(segmenta_core::category::Category::Images)
                    .as_str()
                    .to_string(),
            )
        } else {
            None
        };
        let destination = match &task_category {
            Some(category) => category_destination(&settings, category),
            None => std::path::PathBuf::from(&settings.download_dir),
        };
        if !destination.is_absolute() {
            return Err(RpcError::invalid_params("download_dir is not absolute"));
        }
        let url = params.url.trim().to_string();
        let search = crate::gallery::search_path();
        let target = destination.clone();
        let run_url = url.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            crate::gallery::run(
                &run_url,
                &target,
                &search,
                std::time::Duration::from_secs(crate::gallery::DEFAULT_TIMEOUT_SECS),
            )
        })
        .await
        .unwrap_or(crate::gallery::GalleryRun::Failed {
            exit: None,
            message: "the gallery thread failed".to_string(),
        });
        let files = match outcome {
            crate::gallery::GalleryRun::Extracted(files) => files,
            other => {
                let code = other.code().unwrap_or("ERR_GALLERY_FAILED");
                let message = match &other {
                    crate::gallery::GalleryRun::Unavailable => {
                        format!("{} is not installed", crate::gallery::BINARY_NAME)
                    }
                    crate::gallery::GalleryRun::Empty => "the gallery produced no file".to_string(),
                    crate::gallery::GalleryRun::Failed { message, .. } => message.clone(),
                    crate::gallery::GalleryRun::Extracted(_) => unreachable!(),
                };
                tracing::info!(error = code, "gallery import refused");
                return Err(RpcError::new(gallery_code(code), code, message));
            }
        };
        let package_id = uuid::Uuid::new_v4().to_string();
        let name = gallery_package_name(&url);
        self.store
            .create_package(&package_id, &name, "gallery", Some(&url))
            .map_err(store_error)?;
        let mut added = 0;
        for file in &files {
            let mut record = blank_record(file, &url, &params.queue_name);
            record.category = task_category.clone();
            record.completed_at = None;
            record.status = DownloadStatus::Completed;
            record.downloaded_bytes = std::fs::metadata(file)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            record.total_bytes = Some(record.downloaded_bytes);
            if self.store.insert_download(&record).is_err() {
                continue;
            }
            let _ = self
                .store
                .set_status(&record.id, DownloadStatus::Completed, None);
            let _ = self.store.assign_package(&package_id, &record.id);
            added += 1;
        }
        if added == 0 {
            let _ = self.store.delete_package(&package_id);
            return Err(RpcError::new(
                gallery_code("ERR_GALLERY_EMPTY"),
                "ERR_GALLERY_EMPTY",
                "the gallery produced no usable file",
            ));
        }
        tracing::info!(package_id = %package_id, files = added, "gallery import");
        Ok(json!({
            "package_id": package_id,
            "name": name,
            "files": added,
        }))
    }

    /// Remote settings the supervisor polls: enabled, address and port.
    pub fn remote_config(&self) -> (bool, String, u16) {
        let settings = self.settings();
        (
            settings.remote_enabled,
            settings.remote_bind.clone(),
            settings.remote_port,
        )
    }

    /// Who is presenting `token`, when remote control is on and the token is valid.
    ///
    /// Returns the device id for a paired phone, or the legacy marker for the single token
    /// the previous version installed. Revoking one device removes only its row, so the
    /// others keep working.
    pub fn remote_authorize(&self, token: &str) -> Option<String> {
        let settings = self.settings();
        if !settings.remote_enabled {
            return None;
        }
        if let Some(digest) = self
            .secrets
            .lookup(crate::remote::TOKEN_ALIAS)
            .ok()
            .flatten()
        {
            if crate::remote::authorize(&digest, token).is_ok() {
                return Some("legacy".to_string());
            }
        }
        let digest = crate::remote::token_digest(token);
        match self.store.remote_device_by_digest(&digest) {
            Ok(Some(device)) => {
                let _ = self.store.touch_remote_device(&device.id);
                Some(device.id)
            }
            _ => None,
        }
    }

    /// Issue a pairing code for a device name.
    pub fn pair_issue(&self, name: &str) -> String {
        let mut codes = self.pairing.lock().unwrap_or_else(|err| err.into_inner());
        codes.issue(name)
    }

    /// Exchange a pairing code for a device token. The token is returned once.
    pub fn pair_redeem(
        &self,
        code: &str,
        name: &str,
    ) -> Result<(String, String), crate::pairing::PairError> {
        let issued_for = {
            let mut codes = self.pairing.lock().unwrap_or_else(|err| err.into_inner());
            codes.redeem(code)?
        };
        let device_name = if name.trim().is_empty() {
            issued_for
        } else {
            name.trim().to_string()
        };
        let token = crate::remote::new_token();
        let digest = crate::remote::token_digest(&token);
        let id = uuid::Uuid::new_v4().to_string();
        self.store
            .add_remote_device(&id, &device_name, &digest)
            .map_err(|_| crate::pairing::PairError::Unknown)?;
        Ok((id, token))
    }

    /// Digest of the active remote session token, if remote control is enabled.
    pub fn remote_digest(&self) -> Option<String> {
        let settings = self.settings();
        if !settings.remote_enabled {
            return None;
        }
        self.secrets
            .lookup(crate::remote::TOKEN_ALIAS)
            .ok()
            .flatten()
    }

    /// Packages and downloads for the remote API, in the shape the popup already uses.
    pub fn remote_downloads(&self) -> Result<Value, String> {
        let records = self
            .store
            .list(None, 50, 0)
            .map_err(|err| err.to_string())?;
        let rows: Vec<Value> = records
            .into_iter()
            .map(|record| {
                json!({
                    "task_id": record.id,
                    "filename": record.filename,
                    "status": record.status.as_str(),
                    "downloaded_bytes": record.downloaded_bytes,
                    "total_bytes": record.total_bytes,
                })
            })
            .collect();
        Ok(Value::Array(rows))
    }

    /// One remote action: `pause`, `resume` or `cancel`.
    pub async fn remote_action(&self, task_id: &str, action: &str) -> Result<Value, &'static str> {
        if task_id.is_empty() {
            return Err("ERR_INVALID_TASK");
        }
        match action {
            "pause" => self
                .pause_task(task_id)
                .await
                .map_err(|_| "ERR_REMOTE_ACTION_FAILED"),
            "resume" => self
                .resume_task(task_id)
                .map_err(|_| "ERR_REMOTE_ACTION_FAILED"),
            "cancel" => self
                .cancel_task(CancelParams {
                    task_id: task_id.to_string(),
                    delete_file: false,
                })
                .await
                .map_err(|_| "ERR_REMOTE_ACTION_FAILED"),
            _ => Err("ERR_UNKNOWN_ACTION"),
        }
    }

    /// Secret alias that holds the token of one provider.
    fn debrid_alias(provider: &str) -> String {
        format!("debrid:{provider}")
    }

    /// Provider configured by the user, if any.
    fn debrid_provider(&self) -> Option<segmenta_core::debrid::Provider> {
        let name = self.settings().debrid_provider;
        if name == "none" {
            return None;
        }
        segmenta_core::debrid::Provider::parse(&name)
    }

    /// `debrid.status`: the provider and whether a token exists. Never the token.
    fn debrid_status(&self) -> Value {
        let provider = self.settings().debrid_provider;
        let configured = self.debrid_provider().is_some();
        let has_token = self
            .secrets
            .lookup(&Self::debrid_alias(&provider))
            .ok()
            .flatten()
            .map(|token| !token.trim().is_empty())
            .unwrap_or(false);
        json!({
            "provider": provider,
            "configured": configured,
            "has_token": has_token,
        })
    }

    /// `debrid.token.set`: store the token in the secret store, never in SQLite.
    fn debrid_store_token(&self, params: DebridTokenParams) -> Result<Value, RpcError> {
        let provider = segmenta_core::debrid::Provider::parse(&params.provider)
            .ok_or_else(|| RpcError::invalid_params("unknown debrid provider"))?;
        let token = params.token.unwrap_or_default().trim().to_string();
        if token.is_empty() {
            return Err(RpcError::invalid_params("the token is empty"));
        }
        self.secrets
            .store(&Self::debrid_alias(provider.as_str()), &token)
            .map_err(|err| RpcError::internal(format!("cannot store the token: {err}")))?;
        tracing::info!(provider = provider.as_str(), "debrid token stored");
        Ok(json!({ "provider": provider.as_str(), "stored": true }))
    }

    /// `debrid.token.clear`: forget the token of one provider.
    fn debrid_clear_token(&self, provider: &str) -> Result<Value, RpcError> {
        let provider = segmenta_core::debrid::Provider::parse(provider)
            .ok_or_else(|| RpcError::invalid_params("unknown debrid provider"))?;
        self.secrets
            .delete(&Self::debrid_alias(provider.as_str()))
            .map_err(|err| RpcError::internal(format!("cannot delete the token: {err}")))?;
        Ok(json!({ "provider": provider.as_str(), "cleared": true }))
    }

    /// `debrid.resolve`: exchange one hoster link for the provider's direct one.
    ///
    /// The provider is asked only when it is configured and has a token; every failure is
    /// translated to a stable code and a fixed sentence, so neither the token nor the
    /// provider payload can reach the caller or the task record.
    /// The link `download.add` should use: the provider's direct link when an
    /// enabled account resolves the original, and the original link otherwise.
    ///
    /// Transparent by design, mirroring the GUI seam that used to be the only
    /// automatic path: nothing configured, a hoster the providers cannot unlock
    /// or a provider error all return the link untouched, so an add never fails
    /// because Debrid could not help. A resolved link that is not `https` is
    /// refused for the same reason the GUI refused it.
    async fn debrid_auto_resolve(&self, link: &str) -> String {
        let has_candidates = self
            .debrid_candidates()
            .map(|candidates| !candidates.is_empty())
            .unwrap_or(false);
        if !has_candidates {
            return link.to_string();
        }
        match self.debrid_resolve(link, false).await {
            Ok(value) => value
                .get("link")
                .and_then(Value::as_str)
                .filter(|resolved| resolved.starts_with("https://"))
                .map(str::to_string)
                .unwrap_or_else(|| link.to_string()),
            Err(err) => {
                tracing::warn!(
                    code = err.code,
                    "automatic debrid resolution failed; adding the original link"
                );
                link.to_string()
            }
        }
    }

    /// Resolve `link` with the best account that can do it.
    ///
    /// The accounts are tried in priority order and the next one covers a provider that is
    /// unavailable, out of quota or unreachable: a single dead hoster on one account must
    /// not fail a download that another account can serve.
    async fn debrid_resolve(&self, link: &str, direct: bool) -> Result<Value, RpcError> {
        if direct {
            // The caller asked for the link untouched: useful when the user knows the hoster
            // serves them directly and wants no third party in the middle.
            return Ok(json!({ "link": link, "resolved": false }));
        }
        let candidates = self.debrid_candidates()?;
        if candidates.is_empty() {
            // Two very different situations: nothing is configured at all, or something is
            // configured without a usable token. The codes must not merge.
            let configured = !self
                .store
                .debrid_accounts()
                .map_err(store_error)?
                .is_empty()
                || self.debrid_provider().is_some();
            return Err(debrid_error(if configured {
                DebridError::Unauthorized
            } else {
                DebridError::Unsupported("no provider configured")
            }));
        }
        match debrid_resolve_link(&*self.debrid_http, &candidates, link).await {
            Ok((resolved, provider)) => {
                Ok(json!({ "link": resolved, "provider": provider.as_str() }))
            }
            Err(error) => Err(debrid_error(error)),
        }
    }

    /// Enabled accounts in priority order, each with its token.
    ///
    /// When no account row exists the per-provider alias from the previous version is used,
    /// so an installation that never created an account keeps working.
    pub fn debrid_candidates(&self) -> Result<Vec<(Provider, String)>, RpcError> {
        let rows = self.store.debrid_accounts().map_err(store_error)?;
        let mut out = Vec::new();
        for row in rows.into_iter().filter(|row| row.enabled) {
            let Some(provider) = Provider::parse(&row.provider) else {
                continue;
            };
            let alias = format!("debrid:{}", row.id);
            match self.secrets.lookup(&alias) {
                Ok(Some(token)) if !token.trim().is_empty() => out.push((provider, token)),
                // An enabled account without a usable token is skipped, not fatal.
                _ => tracing::warn!(account = %row.id, "debrid account has no token"),
            }
        }
        if out.is_empty() {
            if let Some(provider) = self.debrid_provider() {
                if let Ok(Some(token)) = self.secrets.lookup(&Self::debrid_alias(provider.as_str()))
                {
                    if !token.trim().is_empty() {
                        out.push((provider, token));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Select the highest priority enabled account that supports remote torrents.
    pub fn best_debrid_account_for_torrent(&self) -> Result<Option<(Provider, String)>, RpcError> {
        let candidates = self.debrid_candidates()?;
        Ok(crate::debrid_torrent_job::pick_best_account(&candidates))
    }

    /// Import one Click'n'Load 2 package.
    ///
    /// The links are enqueued exactly like `download.add` would enqueue them and then
    /// grouped under a fresh package. Nothing here decides to download: the queue does,
    /// and a link the daemon refuses (wrong scheme, bad destination) is counted as
    /// skipped instead of aborting the import.
    pub async fn import_cnl2(&self, import: crate::cnl2::Import) -> Result<usize, String> {
        let name = import
            .source
            .clone()
            .filter(|source| !source.trim().is_empty())
            .unwrap_or_else(|| "Click'n'Load package".to_string());
        let package_id = uuid::Uuid::new_v4().to_string();
        self.store
            .create_package(&package_id, &name, "cnl2", import.source.as_deref())
            .map_err(|err| err.to_string())?;
        let mut added = 0;
        for link in &import.links {
            let params = AddDownloadParams {
                url: link.clone(),
                destination_dir: None,
                filename: None,
                headers: BTreeMap::new(),
                cookies: Vec::new(),
                connections: None,
                expected_checksum: None,
                start_immediately: true,
                queue_name: "main".to_string(),
                priority: 0,
                scheduled_at: None,
                direct: false,
                category: None,
            };
            match self.add_download(params).await {
                Ok(value) => {
                    if let Some(task_id) = value.get("task_id").and_then(Value::as_str) {
                        let _ = self.store.assign_package(&package_id, task_id);
                        added += 1;
                    }
                }
                Err(err) => {
                    tracing::info!(link = %link, error = ?err, "cnl2 skipped a link");
                }
            }
        }
        tracing::info!(package_id = %package_id, links = added, "cnl2 import");
        Ok(added)
    }

    /// One `package.pause`: every task that can be paused, the rest reported as skipped.
    async fn package_pause(&self, package_id: &str) -> Result<Value, RpcError> {
        let ids = self.package_ids(package_id)?;
        let mut paused = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            match self.pause_task(&id).await {
                Ok(_) => paused.push(id),
                Err(_) => skipped.push(id),
            }
        }
        Ok(json!({
            "package_id": package_id,
            "paused": paused,
            "skipped": skipped,
        }))
    }

    /// One `package.resume`: a terminal task keeps its state and is reported as skipped.
    fn package_resume(&self, package_id: &str) -> Result<Value, RpcError> {
        let ids = self.package_ids(package_id)?;
        let mut resumed = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            match self.resume_task(&id) {
                Ok(_) => resumed.push(id),
                Err(_) => skipped.push(id),
            }
        }
        Ok(json!({
            "package_id": package_id,
            "resumed": resumed,
            "skipped": skipped,
        }))
    }

    /// One `package.cancel`: completed tasks are not cancelled and are reported as skipped.
    async fn package_cancel(&self, package_id: &str) -> Result<Value, RpcError> {
        let ids = self.package_ids(package_id)?;
        let mut cancelled = Vec::new();
        let mut skipped = Vec::new();
        for id in ids {
            let terminal = self
                .store
                .get(&id)
                .ok()
                .flatten()
                .map(|record| {
                    matches!(
                        record.status,
                        DownloadStatus::Completed
                            | DownloadStatus::Failed
                            | DownloadStatus::Cancelled
                    )
                })
                .unwrap_or(true);
            if terminal {
                skipped.push(id);
                continue;
            }
            let params = CancelParams {
                task_id: id.clone(),
                delete_file: false,
            };
            match self.cancel_task(params).await {
                Ok(_) => cancelled.push(id),
                Err(_) => skipped.push(id),
            }
        }
        Ok(json!({
            "package_id": package_id,
            "cancelled": cancelled,
            "skipped": skipped,
        }))
    }

    /// Task ids of one package, or a typed error when it does not exist.
    fn package_ids(&self, package_id: &str) -> Result<Vec<String>, RpcError> {
        let exists = self
            .store
            .packages()
            .map_err(store_error)?
            .iter()
            .any(|package| package.id == package_id);
        if !exists {
            return Err(package_not_found(package_id));
        }
        self.store.package_task_ids(package_id).map_err(store_error)
    }

    async fn cancel_task(&self, params: CancelParams) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(&params.task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(&params.task_id))?;
        // Bind first: a temporary guard in an `if let` scrutinee would live across await.
        let running_task = self
            .running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&params.task_id);
        if let Some(task) = running_task {
            task.cancel.cancel();
            let _ = task.handle.await;
        }
        self.store
            .set_status(&params.task_id, DownloadStatus::Cancelled, None)
            .map_err(store_error)?;
        let mut deleted = false;
        if params.delete_file {
            if let Err(err) = std::fs::remove_file(&record.final_path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(RpcError::internal(format!(
                        "cancelled, but could not delete {}: {err}",
                        record.final_path
                    )));
                }
            } else {
                deleted = true;
            }
        }
        self.cleanup_secret(&params.task_id);
        self.publish_state(&params.task_id, record.status.as_str(), "cancelled", None);
        // A cancelled task frees its slot like a completed one.
        self.notify_scheduler();
        Ok(json!({
            "task_id": params.task_id,
            "status": "cancelled",
            "file_deleted": deleted,
        }))
    }

    /// `download.delete`: stop the task, then forget it and its file.
    ///
    /// The worker is stopped through [`RemovalMark`]: the mark is set before the
    /// cancellation so nothing it still publishes can announce a task that is about to be
    /// erased, and it is lifted when the removal ends so a failure leaves the task alive.
    async fn delete_task(&self, params: DeleteParams) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(&params.task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(&params.task_id))?;
        // Bind first: a temporary guard in an `if let` scrutinee would live across await.
        let (running_task, _removal) = {
            let mut running = self.running.lock().unwrap_or_else(|err| err.into_inner());
            // Mark before stopping: the bus drops whatever the worker still publishes and
            // `start_task` refuses to spawn it again while the mark lives.
            let removal = RemovalMark::new(&self.bus, &params.task_id);
            (running.remove(&params.task_id), removal)
        };
        if let Some(task) = running_task {
            task.cancel.cancel();
            let _ = task.handle.await;
        }
        if params.delete_file {
            let _ = std::fs::remove_file(&record.final_path);
        }
        let deleted = self.store.delete(&params.task_id).map_err(store_error)?;
        self.cleanup_secret(&params.task_id);
        self.progress
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .remove(&params.task_id);
        self.notify_scheduler();
        Ok(json!({ "task_id": params.task_id, "deleted": deleted }))
    }

    /// `download.clean_completed`: drop the rows of finished tasks, never their files.
    ///
    /// The housekeeping path is deliberately filesystem-free: OpenSpec 12 forbids deleting
    /// a downloaded file from "limpiar terminadas", so this function must never call
    /// `remove_file` on the stored path. A row that cannot be removed is reported and the
    /// loop continues with the rest of the batch.
    fn clean_completed(&self) -> Result<Value, RpcError> {
        let ids = self
            .store
            .ids_in_status(DownloadStatus::Completed)
            .map_err(store_error)?;
        let mut removed = 0u64;
        let mut failed: Vec<Value> = Vec::new();
        for id in ids {
            match self.store.delete(&id) {
                Ok(true) => {
                    removed += 1;
                    self.cleanup_secret(&id);
                    self.progress
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .remove(&id);
                }
                Ok(false) => failed.push(json!({
                    "task_id": id,
                    "error": "the row was already gone when it was removed",
                })),
                Err(err) => failed.push(json!({ "task_id": id, "error": err.to_string() })),
            }
        }
        Ok(json!({ "removed": removed, "failed": failed }))
    }

    /// `download.delete_many`: one result per requested id, never aborting the batch.
    ///
    /// The order of a single entry is the one the contract fixes: stop the task with the
    /// same cancellation `download.cancel` performs and wait for it, then touch the paths
    /// it owns, and only then remove the row. A file that cannot be removed keeps the row
    /// with a visible failure instead of leaving a silent half-deletion behind.
    ///
    /// Waiting for the join is what proves the writer is gone, but a join is only as
    /// deterministic as the set it reads: an entry removed from the in-flight map while
    /// another caller is about to spawn a worker for the same row would let a writer
    /// outlive the deletion. [`RemovalMark`] closes that window — it is set under the same
    /// lock `start_task` uses to decide whether to spawn, so from that instant the task is
    /// both unstoppable-to-start and silent on the bus.
    async fn delete_many(&self, params: DeleteManyParams) -> Result<Value, RpcError> {
        if params.task_ids.is_empty() {
            return Err(RpcError::invalid_params("task_ids must not be empty"));
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut results: Vec<Value> = Vec::with_capacity(params.task_ids.len());
        let mut removed = 0u64;
        let mut files_deleted = 0u64;
        let mut files_failed: Vec<Value> = Vec::new();
        for task_id in params.task_ids {
            if !seen.insert(task_id.clone()) {
                results.push(json!({
                    "task_id": task_id,
                    "ok": false,
                    "error": format!("duplicate task id `{task_id}` in the batch"),
                }));
                continue;
            }
            let record = match self.store.get(&task_id) {
                Ok(Some(record)) => record,
                Ok(None) => {
                    results.push(json!({
                        "task_id": task_id,
                        "ok": false,
                        "error": format!("no task `{task_id}`"),
                    }));
                    continue;
                }
                Err(err) => {
                    results.push(json!({
                        "task_id": task_id,
                        "ok": false,
                        "error": store_error(err).message,
                    }));
                    continue;
                }
            };
            // Bind first: a temporary guard in an `if let` scrutinee would live across await.
            let (running_task, _removal) = {
                let mut running = self.running.lock().unwrap_or_else(|err| err.into_inner());
                // Mark before stopping, under the lock that also owns the in-flight set:
                // from here on the bus drops anything the worker still publishes and
                // `start_task` refuses to spawn it again, so the row cannot gain a writer
                // between the stop below and the deletion. No grace period, no sleep.
                let removal = RemovalMark::new(&self.bus, &task_id);
                (running.remove(&task_id), removal)
            };
            if let Some(task) = running_task {
                // Same stop as `download.cancel`: the engine checkpoints and exits, and the
                // join is awaited so no writer is left holding the file below.
                task.cancel.cancel();
                let _ = task.handle.await;
            }
            if params.delete_files {
                let mut targets = vec![PathBuf::from(&record.final_path)];
                if let Some(temp) = record.temp_path.as_deref().filter(|path| !path.is_empty()) {
                    let temp = PathBuf::from(temp);
                    if temp != targets[0] {
                        targets.push(temp);
                    }
                }
                let mut deleted_here = 0u64;
                let mut errors: Vec<(PathBuf, String)> = Vec::new();
                for path in targets {
                    match remove_task_file(&path) {
                        Ok(true) => deleted_here += 1,
                        // Already gone: nothing to delete, and not a failure either.
                        Ok(false) => {}
                        Err(error) => errors.push((path, error)),
                    }
                }
                files_deleted += deleted_here;
                if let Some((path, error)) = errors.first().cloned() {
                    let message = format!("cannot delete {}: {error}", path.display());
                    // The row stays, with a visible failure: a half deletion must never
                    // look like a successful one.
                    if let Err(err) = self.store.set_status(
                        &task_id,
                        DownloadStatus::Failed,
                        Some((ERR_FILE_DELETE_FAILED, message.clone())),
                    ) {
                        tracing::warn!(
                            task_id = %task_id,
                            error = %err,
                            "cannot persist the failed file deletion"
                        );
                    }
                    for (path, error) in errors {
                        files_failed.push(json!({
                            "task_id": task_id,
                            "path": path.display().to_string(),
                            "error": error,
                        }));
                    }
                    results.push(json!({ "task_id": task_id, "ok": false, "error": message }));
                    continue;
                }
            }
            match self.store.delete(&task_id) {
                Ok(true) => {
                    removed += 1;
                    self.cleanup_secret(&task_id);
                    self.progress
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .remove(&task_id);
                    results.push(json!({ "task_id": task_id, "ok": true }));
                }
                Ok(false) => results.push(json!({
                    "task_id": task_id,
                    "ok": false,
                    "error": "the row was already gone when it was removed",
                })),
                Err(err) => results.push(json!({
                    "task_id": task_id,
                    "ok": false,
                    "error": err.to_string(),
                })),
            }
        }
        // Every stopped task freed its queue slot, exactly like a single cancel.
        self.notify_scheduler();
        Ok(json!({
            "results": results,
            "removed": removed,
            "files_deleted": files_deleted,
            "files_failed": files_failed,
        }))
    }

    fn cleanup_secret(&self, task_id: &str) {
        if let Ok(Some(alias)) = self.store.secret_alias(task_id) {
            if let Err(err) = self.secrets.delete(&alias) {
                eprintln!("segmenta-daemon: could not delete secret {alias}: {err}");
            }
        }
    }

    fn list_downloads(&self, params: ListParams) -> Result<Value, RpcError> {
        let filter = match params.filter.as_deref() {
            None | Some("all") => None,
            Some("active") => Some(DownloadStatus::Downloading),
            Some("paused") => Some(DownloadStatus::Paused),
            Some("completed") => Some(DownloadStatus::Completed),
            Some("failed") => Some(DownloadStatus::Failed),
            Some("cancelled") => Some(DownloadStatus::Cancelled),
            Some("pending") => Some(DownloadStatus::Pending),
            Some(other) => {
                return Err(RpcError::invalid_params(format!(
                    "unknown filter `{other}`"
                )));
            }
        };
        let limit = params.limit.unwrap_or(100).clamp(1, 1000);
        let offset = params.offset.unwrap_or(0);
        let rows = self
            .store
            .list(filter, limit, offset)
            .map_err(store_error)?;
        let views: Vec<DownloadView> = rows.iter().map(|row| self.view(row, false)).collect();
        Ok(serde_json::to_value(views).unwrap_or(Value::Array(Vec::new())))
    }

    fn status_download(&self, task_id: &str) -> Result<Value, RpcError> {
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        Ok(serde_json::to_value(self.view(&record, true)).unwrap_or(Value::Null))
    }

    /// `download.extract_password`: the user supplies the password an encrypted
    /// archive is waiting for (Fase 5, item 7). Only the extraction step runs.
    /// On success the password enters the MRU list, the wait is cleared and
    /// the original follows the trash policy; on failure the typed error
    /// `ERR_EXTRACT_PASSWORD` answers and the wait stays.
    async fn extract_password(&self, params: ExtractPasswordParams) -> Result<Value, RpcError> {
        if params.password.is_empty() {
            return Err(RpcError::invalid_params("password must not be empty"));
        }
        let record = self
            .store
            .get(&params.task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(&params.task_id))?;
        if !record.password_required {
            return Err(RpcError::invalid_params(
                "the task is not waiting for an extraction password",
            ));
        }
        let settings = self.settings();
        let candidates = vec![ExtractCandidate {
            value: params.password.clone(),
            from_mru: false,
        }];
        let extraction = attempt_extraction(
            &self.secrets,
            &record,
            &candidates,
            settings.extract_remove_source,
        )
        .await;
        match extraction {
            crate::extract::Extraction::Succeeded { message } => {
                // Only a password typed by the user that worked enters the MRU.
                if let Err(err) =
                    crate::extract::record_extract_password(&*self.secrets, &params.password)
                {
                    tracing::warn!(
                        task_id = %params.task_id,
                        error = %err,
                        "the extraction password could not be remembered"
                    );
                }
                let _ = self.store.set_password_required(&params.task_id, false);
                self.store.record_postprocess(
                    &params.task_id,
                    PostprocessRecord {
                        exit_code: None,
                        message: message.clone(),
                    },
                );
                self.bus.publish(
                    "extract_password_accepted",
                    Some(&params.task_id),
                    json!({ "task_id": params.task_id }),
                );
                Ok(json!({
                    "task_id": params.task_id,
                    "extracted": true,
                    "message": message,
                }))
            }
            other => {
                let message = other
                    .message()
                    .unwrap_or("the password does not open this archive")
                    .to_string();
                Err(RpcError::new(
                    ERR_EXTRACT_PASSWORD,
                    "ERR_EXTRACT_PASSWORD",
                    message,
                ))
            }
        }
    }

    fn settings_get(&self) -> Result<Value, RpcError> {
        let settings = self.settings();
        serde_json::to_value(settings).map_err(|err| RpcError::internal(err.to_string()))
    }

    async fn archive_check(&self, params: ArchiveCheckParams) -> Result<Value, RpcError> {
        let path = PathBuf::from(&params.path);
        if !path.is_absolute() {
            return Err(RpcError::invalid_params("path must be absolute"));
        }
        if !path.exists() {
            return Err(RpcError::invalid_params(format!(
                "path `{}` does not exist",
                path.display()
            )));
        }

        let search = crate::postprocess::engine_search_path();
        let password = params.password;
        let integrity = tokio::task::spawn_blocking(move || {
            crate::extract::check_archive(&path, password.as_deref(), &search)
        })
        .await
        .unwrap_or_else(|err| crate::extract::Integrity::Corrupted {
            message: format!("the archive check thread failed: {err}"),
        });

        let (status, message) = match integrity {
            crate::extract::Integrity::Ok => ("ok", String::new()),
            crate::extract::Integrity::Corrupted { message } => ("corrupted", message),
            crate::extract::Integrity::Unsupported => (
                "unsupported",
                "unsupported archive format or missing tool".to_string(),
            ),
            crate::extract::Integrity::Skipped { reason } => ("skipped", reason),
        };

        Ok(json!({
            "status": status,
            "message": message,
        }))
    }

    async fn archive_repair(&self, params: ArchiveRepairParams) -> Result<Value, RpcError> {
        let (task_id, path_buf, url, etag, last_modified) = if let Some(tid) = params.task_id {
            let record = self
                .store
                .get(&tid)
                .map_err(|err| RpcError::internal(format!("store error: {err}")))?
                .ok_or_else(|| RpcError::task_not_found(&tid))?;
            let path = PathBuf::from(&record.final_path);
            let url = record.final_url.unwrap_or(record.url);
            (Some(tid), path, url, record.etag, record.last_modified)
        } else {
            let path_str = params.path.ok_or_else(|| {
                RpcError::invalid_params("either task_id or path must be provided")
            })?;
            let path = PathBuf::from(path_str);
            let url = params.url.ok_or_else(|| {
                RpcError::invalid_params("url must be provided for on-demand repair")
            })?;
            (None, path, url, params.etag, params.last_modified)
        };

        if !path_buf.is_absolute() {
            return Err(RpcError::invalid_params("path must be absolute"));
        }
        if !path_buf.exists() {
            return Err(RpcError::invalid_params(format!(
                "path `{}` does not exist",
                path_buf.display()
            )));
        }

        let repaired_count = crate::ziprepair::repair_archive(
            &path_buf,
            &url,
            etag.as_deref(),
            last_modified.as_deref(),
            params.password.as_deref(),
        )
        .await
        .map_err(|err| RpcError::new(1014, "ARCHIVE_REPAIR_FAILED", err.to_string()))?;

        self.bus.publish(
            "archive_repaired",
            task_id.as_deref(),
            json!({
                "task_id": task_id,
                "path": path_buf.to_string_lossy(),
                "repaired_ranges": repaired_count,
            }),
        );

        Ok(json!({
            "status": "ok",
            "path": path_buf.to_string_lossy(),
            "repaired_ranges": repaired_count,
        }))
    }

    fn settings_update(&self, params: Option<Value>) -> Result<Value, RpcError> {
        let Some(Value::Object(patch)) = params else {
            return Err(RpcError::invalid_params("params must be an object"));
        };
        // Serialize persistence with both runtime views so concurrent patches cannot
        // publish snapshots in a different order from their commits.
        let mut current = self.settings.lock().unwrap_or_else(|err| err.into_inner());
        let updated = match self.store.update_settings(&patch) {
            Ok(settings) => settings,
            Err(StoreError::Invalid(message)) => {
                return Err(RpcError::invalid_params(message));
            }
            Err(err) => return Err(store_error(err)),
        };
        #[cfg(test)]
        if let Some(hook) = &self.after_settings_persist {
            hook();
        }
        self.http_bucket.set_rate(updated.global_speed_limit_bps);
        // The resolver reads its configuration from a process-wide slot; republish it here
        // so a DNS change applies without restarting the daemon.
        segmenta_core::dns::set_config(Some(segmenta_core::dns::DnsConfig {
            mode: segmenta_core::dns::DnsMode::parse(&updated.dns_mode).unwrap_or_default(),
            endpoint: if updated.dns_custom_url.trim().is_empty() {
                segmenta_core::dns::DohProvider::parse(&updated.dns_provider)
                    .unwrap_or_default()
                    .url()
                    .to_string()
            } else {
                updated.dns_custom_url.trim().to_string()
            },
            interface: Some(updated.vpn_interface.clone()).filter(|name| !name.trim().is_empty()),
            allow_local: updated.allow_local_downloads,
        }));
        *current = updated.clone();
        serde_json::to_value(updated).map_err(|err| RpcError::internal(err.to_string()))
    }

    // ------------------------------------------------------------ self-update

    /// The pieces of the manager the background update tasks share: the store,
    /// the settings cache, the live state and the bus, all behind `Arc`s so a
    /// spawned download keeps working while the RPC that triggered it returns.
    fn update_ctx(&self) -> UpdateCtx {
        UpdateCtx {
            store: Arc::clone(&self.store),
            settings: Arc::clone(&self.settings),
            rt: Arc::clone(&self.update_rt),
            bus: Arc::clone(&self.bus),
            feed_url: self.update_feed_url.clone(),
        }
    }

    /// Persist an update-state patch through the same door as `settings.update`
    /// (store first, cache second, under the settings lock), without the side
    /// effects that belong to user-facing settings (rate bucket, DNS).
    fn update_patch(&self, patch: serde_json::Map<String, Value>) -> Result<Settings, RpcError> {
        update_patch_ctx(&self.update_ctx(), patch)
    }

    /// Append one entry to the persisted update history (capped, newest last).
    fn update_record(&self, event: &str, version: &str, detail: &str) {
        update_record_ctx(&self.update_ctx(), event, version, detail);
    }

    fn update_set_phase(&self, phase: &str) {
        update_set_phase_rt(&self.update_rt, phase);
    }

    fn update_set_error(&self, message: Option<String>) {
        update_set_error_rt(&self.update_rt, message);
    }

    /// Start the background download of the latest known package, unless one
    /// is already running or the verified package is already staged.
    fn update_maybe_start_download(&self) {
        let settings = self.settings();
        let version = settings.update_latest_version.clone();
        if version.is_empty() || settings.update_deb_url.is_empty() {
            return;
        }
        if settings.update_ready_version == version {
            self.update_set_phase("ready");
            return;
        }
        {
            let mut rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            if rt.phase == "downloading" || rt.phase == "installing" {
                return;
            }
            rt.phase = "downloading".to_string();
            rt.downloaded = 0;
            rt.total = settings.update_deb_size;
        }
        let ctx = self.update_ctx();
        tokio::spawn(async move {
            update_download_task(ctx).await;
        });
    }

    /// `update.apply`: the user said "install". Writes the pending marker —
    /// the only thing the root helper takes from us is *which* version; it
    /// re-derives the digest from GitHub itself — and runs the helper through
    /// pkexec in the background. The install restarts this very service, so
    /// the outcome is reconciled by the next daemon at startup; when no
    /// restart happens (the helper could not schedule it), the background
    /// task reads the helper's result file and records the outcome itself.
    fn update_apply(&self) -> Result<Value, RpcError> {
        let settings = self.settings();
        let ready = !settings.update_ready_version.is_empty()
            && settings.update_ready_version == settings.update_latest_version
            && crate::update::version_is_newer(
                &settings.update_latest_version,
                crate::DAEMON_VERSION,
            );
        if !ready {
            return Err(RpcError::invalid_params("no verified update is staged"));
        }
        let version = settings.update_latest_version.clone();
        let Some(dir) = crate::update::updates_dir() else {
            return Err(RpcError::internal("the state directory is not available"));
        };
        std::fs::create_dir_all(&dir)
            .map_err(|err| RpcError::internal(format!("cannot create {}: {err}", dir.display())))?;
        std::fs::write(
            dir.join("pending.json"),
            json!({ "version": version }).to_string(),
        )
        .map_err(|err| RpcError::internal(format!("cannot write the pending marker: {err}")))?;
        // A stale result from an earlier attempt must not be read as this
        // attempt's outcome.
        let _ = std::fs::remove_file(dir.join("install-result.json"));
        self.update_set_phase("installing");
        self.update_record("install_requested", &version, "");
        self.bus.publish(
            "update.event",
            None,
            json!({ "kind": "installing", "version": version }),
        );
        let ctx = self.update_ctx();
        tokio::spawn(async move {
            update_install_task(ctx, version).await;
        });
        self.update_status()
    }

    /// Startup reconciliation for the updater, run once by the daemon's
    /// update loop before its first tick: resume a download a restart
    /// interrupted, and prepare the extension folders at the fixed path for
    /// the running version (decision 9), so an update — or the first run of
    /// this release — leaves the browser pointing at fresh files in a path
    /// that never changes again.
    pub async fn update_reconcile_startup(&self) {
        let settings = self.settings();
        // A staged update that IS the version now running has landed: the
        // previous daemon was restarted by its own install. Close the loop
        // (unless the install task already recorded it before dying).
        if !settings.update_ready_version.is_empty()
            && settings.update_ready_version == crate::DAEMON_VERSION
        {
            let already = settings
                .update_history
                .iter()
                .rev()
                .find(|entry| entry.event == "installed")
                .map(|entry| entry.version == settings.update_ready_version)
                .unwrap_or(false);
            if !already {
                self.update_record("installed", &settings.update_ready_version, "");
            }
            let mut patch = serde_json::Map::new();
            patch.insert("update_ready_version".to_string(), json!(""));
            let _ = self.update_patch(patch);
            self.update_set_phase("installed");
            self.bus.publish(
                "update.event",
                None,
                json!({ "kind": "installed", "version": crate::DAEMON_VERSION }),
            );
            if let Some(dir) = crate::update::updates_dir() {
                let _ = std::fs::remove_file(dir.join("install-result.json"));
                let _ = std::fs::remove_file(dir.join("pending.json"));
            }
        } else if let Some(result) = update_read_install_result() {
            // A helper outcome the install task never saw (it was killed with
            // the old daemon, or the helper ran while no daemon was up).
            let version = if result.version.is_empty() {
                settings.update_ready_version.clone()
            } else {
                result.version.clone()
            };
            if !version.is_empty() {
                if result.ok {
                    self.update_record(
                        "installed",
                        &version,
                        if result.restart_requested {
                            ""
                        } else {
                            "service restart pending"
                        },
                    );
                } else {
                    self.update_set_error(Some(result.message.clone()));
                    self.update_record("install_failed", &version, &result.message);
                }
            }
            if let Some(dir) = crate::update::updates_dir() {
                let _ = std::fs::remove_file(dir.join("install-result.json"));
            }
        }
        let settings = self.settings();
        if !settings.update_latest_version.is_empty()
            && crate::update::version_is_newer(
                &settings.update_latest_version,
                crate::DAEMON_VERSION,
            )
        {
            if settings.update_ready_version == settings.update_latest_version {
                self.update_set_phase("ready");
            } else if !settings.update_deb_url.is_empty() {
                self.update_maybe_start_download();
            }
        }
        if settings.update_extension_prepared_for != crate::DAEMON_VERSION {
            let prepared =
                tokio::task::spawn_blocking(|| crate::browsers::prepare_extension("all")).await;
            match prepared {
                Ok(Ok(_)) => {
                    let mut patch = serde_json::Map::new();
                    patch.insert(
                        "update_extension_prepared_for".to_string(),
                        json!(crate::DAEMON_VERSION),
                    );
                    if self.update_patch(patch).is_ok() {
                        self.update_record("extension_prepared", crate::DAEMON_VERSION, "");
                    }
                }
                Ok(Err(message)) => {
                    self.update_record("extension_prepare_failed", crate::DAEMON_VERSION, &message);
                }
                Err(_) => {}
            }
        }
    }

    /// HTTP client for the update feed and the assets, mirroring `rss_fetch`:
    /// through the VPN relay when one is active, plain otherwise.
    fn update_http_client(&self, timeout_secs: u64) -> Result<reqwest::Client, String> {
        update_build_client(timeout_secs)
    }

    /// One conditional GET of the releases feed. `Ok(None)` is a 304: the stored
    /// latest still stands. Errors are plain strings: a failed check is a noted
    /// condition, never a user-facing error (design §5).
    async fn update_fetch_release(
        &self,
    ) -> Result<(Option<crate::update::ReleaseInfo>, Option<String>), String> {
        let settings = self.settings();
        let client = self.update_http_client(30)?;
        let mut request = client
            .get(&self.update_feed_url)
            .header(
                reqwest::header::USER_AGENT,
                concat!("segmenta/", env!("CARGO_PKG_VERSION")),
            )
            .header(reqwest::header::ACCEPT, "application/vnd.github+json");
        if let Ok(token) = std::env::var("SEGMENTA_GITHUB_TOKEN") {
            if !token.trim().is_empty() {
                request = request.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
            }
        }
        if !settings.update_feed_etag.is_empty() {
            request = request.header(
                reqwest::header::IF_NONE_MATCH,
                settings.update_feed_etag.as_str(),
            );
        }
        let response = request
            .send()
            .await
            .map_err(|err| format!("the releases feed could not be read: {err}"))?;
        if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            return Ok((None, None));
        }
        if !response.status().is_success() {
            return Err(format!("the releases feed answered {}", response.status()));
        }
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response
            .text()
            .await
            .map_err(|err| format!("the releases feed could not be read: {err}"))?;
        let release = crate::update::parse_release(&body)
            .ok_or_else(|| "the releases feed answer could not be parsed".to_string())?;
        Ok((Some(release), etag))
    }

    /// The check itself, serialized: while one check runs, another caller
    /// (the periodic loop and an explicit `update.check_now` can coincide)
    /// gets the current state instead of a second run — two concurrent
    /// checks would compare against the same stale previous latest and
    /// record the find, and start the download, twice.
    async fn update_check_inner(&self) -> Result<Value, String> {
        {
            let mut rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            if rt.check_in_flight {
                return Ok(json!({ "checked": false, "reason": "in_flight" }));
            }
            rt.check_in_flight = true;
        }
        let result = self.update_check_run().await;
        {
            let mut rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            rt.check_in_flight = false;
        }
        result
    }

    /// One check: fetch, persist what was learned, announce a find.
    /// Returns the status JSON on success; on failure the error is recorded in
    /// the runtime state and also returned, for the callers that log it.
    async fn update_check_run(&self) -> Result<Value, String> {
        self.update_set_phase("checking");
        let (release, etag) = match self.update_fetch_release().await {
            Ok(pair) => pair,
            Err(message) => {
                self.update_set_error(Some(message.clone()));
                self.update_set_phase("idle");
                return Err(message);
            }
        };
        let previous_latest = self.settings().update_latest_version.clone();
        let mut patch = serde_json::Map::new();
        patch.insert(
            "update_last_check_ms".to_string(),
            json!(crate::update::now_ms()),
        );
        if let Some(etag) = etag {
            patch.insert("update_feed_etag".to_string(), json!(etag));
        }
        let mut latest_version = previous_latest.clone();
        if let Some(release) = &release {
            latest_version = release.version.clone();
            patch.insert("update_latest_version".to_string(), json!(release.version));
            patch.insert("update_latest_notes".to_string(), json!(release.notes));
            patch.insert("update_latest_url".to_string(), json!(release.html_url));
            if let Some(deb) = &release.deb {
                patch.insert("update_deb_name".to_string(), json!(deb.name));
                patch.insert("update_deb_url".to_string(), json!(deb.url));
                patch.insert("update_deb_size".to_string(), json!(deb.size));
                patch.insert(
                    "update_deb_sha256".to_string(),
                    json!(deb.sha256.clone().unwrap_or_default()),
                );
            }
        }
        self.update_patch(patch)
            .map_err(|err| err.message.clone())?;
        let available = crate::update::version_is_newer(&latest_version, crate::DAEMON_VERSION);
        self.update_set_error(None);
        if available {
            self.update_set_phase("available");
            if latest_version != previous_latest {
                self.update_record("found", &latest_version, "");
                self.bus.publish(
                    "update.event",
                    None,
                    json!({ "kind": "available", "version": latest_version }),
                );
            }
            // Decision 7: the package comes down in the background, so the
            // banner can offer "ready to install" instead of a wait.
            self.update_maybe_start_download();
        } else {
            self.update_set_phase("idle");
        }
        Ok(json!({
            "checked": true,
            "latest_version": latest_version,
            "update_available": available,
        }))
    }

    /// `update.check_now`: a check on demand, whatever the cadence says. Feed
    /// failures land in the status (`last_error`), not in the RPC error: the
    /// Updates page is where they belong.
    async fn update_check_now(&self) -> Result<Value, RpcError> {
        {
            let mut rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            rt.startup_check_done = true;
        }
        let _ = self.update_check_inner().await;
        self.update_status()
    }

    /// The periodic door the 60 s loop calls. Due means: the auto setting is on
    /// and either this process has not run its startup check yet (with the 6 h
    /// brake over the persisted last check) or 24 h went by since the last one.
    pub async fn update_check_due(&self) -> Value {
        let settings = self.settings();
        if !settings.update_auto_check {
            return json!({ "checked": false, "reason": "disabled" });
        }
        let now = crate::update::now_ms();
        let since = now.saturating_sub(settings.update_last_check_ms);
        let startup_pending = {
            let rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            !rt.startup_check_done
        };
        let due = if startup_pending {
            settings.update_last_check_ms == 0 || since >= crate::update::STARTUP_THROTTLE_MS
        } else {
            since >= crate::update::PERIODIC_INTERVAL_MS
        };
        if !due {
            return json!({ "checked": false, "reason": "not_due" });
        }
        {
            let mut rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            rt.startup_check_done = true;
        }
        match self.update_check_inner().await {
            Ok(value) => value,
            Err(message) => {
                tracing::info!(error = %message, "update check failed; will retry next cycle");
                json!({ "checked": false, "reason": "error", "error": message })
            }
        }
    }

    /// `update.status`: everything the banner, the Updates page and the CLI
    /// render, in one answer.
    fn update_status(&self) -> Result<Value, RpcError> {
        let settings = self.settings();
        let (phase, downloaded, total, last_error) = {
            let rt = self.update_rt.lock().unwrap_or_else(|err| err.into_inner());
            (
                rt.phase.clone(),
                rt.downloaded,
                rt.total,
                rt.last_error.clone(),
            )
        };
        let latest = if settings.update_latest_version.is_empty() {
            Value::Null
        } else {
            json!({
                "version": settings.update_latest_version,
                "notes": settings.update_latest_notes,
                "html_url": settings.update_latest_url,
            })
        };
        let available =
            crate::update::version_is_newer(&settings.update_latest_version, crate::DAEMON_VERSION);
        let now = crate::update::now_ms();
        let postponed_active = !settings.update_postponed_version.is_empty()
            && settings.update_postponed_version == settings.update_latest_version
            && settings.update_postponed_until_ms > now;
        let offered = available
            && settings.update_skipped_version != settings.update_latest_version
            && !postponed_active;
        let history: Vec<Value> = settings
            .update_history
            .iter()
            .rev()
            .map(|entry| {
                json!({
                    "at_ms": entry.at_ms,
                    "event": entry.event,
                    "version": entry.version,
                    "detail": entry.detail,
                })
            })
            .collect();
        Ok(json!({
            "current_version": crate::DAEMON_VERSION,
            "auto_check": settings.update_auto_check,
            "last_check_ms": settings.update_last_check_ms,
            "latest": latest,
            "update_available": available,
            "offered": offered,
            "postponed_version": settings.update_postponed_version,
            "postponed_until_ms": settings.update_postponed_until_ms,
            "skipped_version": settings.update_skipped_version,
            "phase": phase,
            "downloaded_bytes": downloaded,
            "total_bytes": total,
            "last_error": last_error,
            "ready_version": settings.update_ready_version,
            "history": history,
        }))
    }

    /// `update.postpone`: «Ahora no» — the banner stays away from this version
    /// for 7 days (decision 4).
    fn update_postpone(&self, params: Option<Value>) -> Result<Value, RpcError> {
        let settings = self.settings();
        let version = params
            .as_ref()
            .and_then(|params| params.get("version"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| settings.update_latest_version.clone());
        if version.is_empty() {
            return Err(RpcError::invalid_params("no version to postpone"));
        }
        let mut patch = serde_json::Map::new();
        patch.insert("update_postponed_version".to_string(), json!(version));
        patch.insert(
            "update_postponed_until_ms".to_string(),
            json!(crate::update::now_ms() + crate::update::POSTPONE_MS),
        );
        self.update_patch(patch)?;
        self.update_record("postponed", &version, "");
        self.bus.publish(
            "update.event",
            None,
            json!({ "kind": "postponed", "version": version }),
        );
        self.update_status()
    }

    /// `update.skip`: this version is never offered again (decision 4).
    fn update_skip(&self, params: Option<Value>) -> Result<Value, RpcError> {
        let settings = self.settings();
        let version = params
            .as_ref()
            .and_then(|params| params.get("version"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| settings.update_latest_version.clone());
        if version.is_empty() {
            return Err(RpcError::invalid_params("no version to skip"));
        }
        let mut patch = serde_json::Map::new();
        patch.insert("update_skipped_version".to_string(), json!(version));
        self.update_patch(patch)?;
        self.update_record("skipped", &version, "");
        self.bus.publish(
            "update.event",
            None,
            json!({ "kind": "skipped", "version": version }),
        );
        self.update_status()
    }

    fn queues(&self) -> Result<Value, RpcError> {
        let rows = self.store.queues().map_err(store_error)?;
        let mut out = Vec::new();
        for row in rows {
            let all = self
                .store
                .list(None, 1000, 0)
                .map_err(store_error)?
                .into_iter()
                .filter(|record| record.queue_name == row.name)
                .collect::<Vec<_>>();
            let active = all
                .iter()
                .filter(|record| record.status == DownloadStatus::Downloading)
                .count();
            let pending = all
                .iter()
                .filter(|record| record.status == DownloadStatus::Pending)
                .count();
            let paused = all
                .iter()
                .filter(|record| record.status == DownloadStatus::Paused)
                .count();
            out.push(json!({
                "name": row.name,
                "max_active": row.max_active,
                "active": active,
                "pending": pending,
                "paused": paused,
            }));
        }
        Ok(Value::Array(out))
    }

    fn create_queue(&self, params: QueueCreateParams) -> Result<Value, RpcError> {
        self.store
            .create_queue(&params.name, params.max_active)
            .map_err(|err| match err {
                StoreError::Queue(message) => RpcError::invalid_params(message),
                other => store_error(other),
            })?;
        Ok(json!({ "name": params.name, "max_active": params.max_active }))
    }

    fn remove_queue(&self, params: QueueRemoveParams) -> Result<Value, RpcError> {
        self.store
            .remove_queue(&params.name)
            .map_err(|err| match err {
                StoreError::Queue(message) => RpcError::new(1001, "QUEUE_IN_USE", message),
                other => store_error(other),
            })?;
        Ok(json!({ "name": params.name, "removed": true }))
    }

    fn schedule_queue(&self, params: QueueScheduleParams) -> Result<Value, RpcError> {
        let schedule = json!({
            "start_time": params.start_time,
            "stop_time": params.stop_time,
            "action_on_complete": params.action_on_complete,
        });
        self.store
            .schedule_queue(&params.queue_name, &schedule)
            .map_err(|err| match err {
                StoreError::Queue(message) | StoreError::Invalid(message) => {
                    RpcError::invalid_params(message)
                }
                other => store_error(other),
            })?;
        Ok(json!({ "queue_name": params.queue_name, "schedule": schedule }))
    }

    fn system_status(&self) -> Value {
        json!({
            "daemon_version": crate::DAEMON_VERSION,
            "uptime_seconds": self.started.elapsed().as_secs(),
            "memory_bytes": memory_bytes(),
            "active_connections": self.running_count(),
            "event_subscribers": self.bus.subscriber_count(),
            "secret_backend": self.secrets.backend(),
        })
    }
}

fn memory_bytes() -> u64 {
    // resident set size from /proc, best effort: the field is informational.
    let Ok(contents) = std::fs::read_to_string("/proc/self/statm") else {
        return 0;
    };
    let mut fields = contents.split_whitespace();
    let pages: u64 = fields
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    pages.saturating_mul(4096)
}

/// `scheme://host[:port]` with the default port removed, or `None` when the URL cannot
/// become an origin (no scheme, not http/https, credentials embedded).
fn origin_key(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let default_port = if parsed.scheme() == "https" { 443 } else { 80 };
    match parsed.port() {
        Some(port) if port != default_port => Some(format!("{}://{host}:{port}", parsed.scheme())),
        _ => Some(format!("{}://{host}", parsed.scheme())),
    }
}

/// Normalize a user-supplied origin, rejecting anything that is not a bare origin.
fn normalize_origin(input: &str) -> Result<String, RpcError> {
    let raw = input.trim();
    let candidate = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let parsed = url::Url::parse(&candidate)
        .map_err(|err| RpcError::invalid_params(format!("invalid origin: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(RpcError::invalid_params("origin must use http or https"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(RpcError::invalid_params(
            "an origin must not embed credentials; use site_login.set",
        ));
    }
    if parsed.path() != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(RpcError::invalid_params(
            "an origin has no path, query or fragment",
        ));
    }
    origin_key(&candidate).ok_or_else(|| RpcError::invalid_params("origin has no host"))
}

/// `Basic` credentials header for one user name and password.
fn basic_header(username: &str, password: &str) -> Option<HeaderValue> {
    let token = base64_encode(format!("{username}:{password}").as_bytes());
    HeaderValue::from_str(&format!("Basic {token}")).ok()
}

/// Standard base64 (RFC 4648) with padding.
///
/// The daemon needs exactly one encoding for an `Authorization: Basic` value, and pulling
/// a crate for ten lines would add a dependency to the `.deb`.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Remove one file a task owns.
///
/// `Ok(false)` means the path was already gone, which is not a failure: a row whose file
/// the user removed by hand can still be deleted from the history. Any other error is
/// returned as text so the caller can report it per task.
fn remove_task_file(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

fn store_error(err: StoreError) -> RpcError {
    RpcError::internal(err.to_string())
}

/// Seconds since the epoch, without pulling a date crate for one number.
fn chrono_like_now() -> i64 {
    // SAFETY: `time` only writes the value it returns and cannot fail.
    unsafe { libc::time(std::ptr::null_mut()) as i64 }
}

/// First non-loopback IPv4 of this host, used to build the pairing URL.
fn local_address() -> Option<String> {
    let output = std::process::Command::new("hostname")
        .arg("-I")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace()
        .find(|address| !address.starts_with("127.") && address.contains('.'))
        .map(str::to_string)
}

/// Interface the download sockets must use, if the user configured one.
fn vpn_interface(settings: &Settings) -> Option<String> {
    let name = settings.vpn_interface.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Kill switch: refuse a task when the selected interface is not usable.
///
/// Failing here means no socket is ever created, which is the point: a download that
/// cannot be bound must not silently leave through the default route.
fn vpn_guard(settings: &Settings) -> Result<(), RpcError> {
    let Some(interface) = vpn_interface(settings) else {
        return Ok(());
    };
    segmenta_core::netguard::ensure_up(&interface).map_err(|problem| {
        RpcError::new(
            match problem {
                segmenta_core::netguard::InterfaceProblem::InvalidName => 1080,
                segmenta_core::netguard::InterfaceProblem::Missing => 1081,
                segmenta_core::netguard::InterfaceProblem::Down => 1082,
            },
            problem.code(),
            problem.message(&interface),
        )
    })
}

/// Numeric code each gallery failure carries to the client.
fn gallery_code(code: &str) -> i64 {
    match code {
        "ERR_GALLERY_UNAVAILABLE" => 1070,
        "ERR_GALLERY_EMPTY" => 1071,
        _ => 1072,
    }
}

/// Package name for a gallery import: the site, which is what the user recognizes.
fn gallery_package_name(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|rest| rest.split('/').next())
        .filter(|host| !host.is_empty())
        .map(|host| host.to_string())
        .unwrap_or_else(|| "Gallery".to_string())
}

/// Validate the optional `category` parameter of an add (Fase 5, item 1):
/// it must name one of the fixed categories.
fn forced_category(
    raw: Option<&str>,
) -> Result<Option<segmenta_core::category::Category>, RpcError> {
    match raw {
        None => Ok(None),
        Some(value) => segmenta_core::category::Category::parse(value)
            .map(Some)
            .ok_or_else(|| RpcError::invalid_params(format!("unknown category `{value}`"))),
    }
}

/// Folder a category routes to: its `category_dirs` mapping when one exists,
/// the general download folder otherwise — never an automatic subfolder.
fn category_destination(settings: &Settings, category: &str) -> PathBuf {
    settings
        .category_dirs
        .get(category)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&settings.download_dir))
}

/// A task record for a file the gallery extractor already wrote.
fn blank_record(file: &std::path::Path, url: &str, queue: &str) -> DownloadRecord {
    DownloadRecord {
        id: uuid::Uuid::new_v4().to_string(),
        url: url.to_string(),
        final_url: Some(url.to_string()),
        final_path: file.to_string_lossy().into_owned(),
        temp_path: None,
        total_bytes: None,
        downloaded_bytes: 0,
        status: DownloadStatus::Completed,
        supports_ranges: false,
        etag: None,
        last_modified: None,
        content_type: None,
        expected_checksum: None,
        error_code: None,
        error_message: None,
        retry_count: 0,
        priority: 0,
        queue_name: queue.to_string(),
        download_type: "direct".to_string(),
        quarantine_path: None,
        postprocess_exit: None,
        postprocess_message: None,
        created_at: None,
        completed_at: None,
        filename: file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        media_kind: None,
        media_format: None,
        playlist_title: None,
        playlist_count: None,
        batch_id: None,
        scheduled_at: None,
        password_required: false,
        category: None,
        source_url: None,
        refresh_count: 0,
    }
}

/// Turn a debrid failure into a typed RPC error with a stable code.
fn debrid_error(error: segmenta_core::debrid::DebridError) -> RpcError {
    // The code is stable and the message is fixed: no token, no payload.
    RpcError::new(debrid_code(&error), error.code(), error.message())
}

/// Numeric error code the clients receive for each debrid failure.
fn debrid_code(error: &segmenta_core::debrid::DebridError) -> i64 {
    match error {
        segmenta_core::debrid::DebridError::Unsupported(_) => 1060,
        segmenta_core::debrid::DebridError::Unauthorized => 1061,
        segmenta_core::debrid::DebridError::LinkUnavailable => 1062,
        segmenta_core::debrid::DebridError::QuotaExceeded => 1063,
        // A free plan on a premium-only API is its own failure: the credentials are fine.
        segmenta_core::debrid::DebridError::AccountNotPremium => 1066,
        // A status this build does not know: the client shows it, the user can report it.
        segmenta_core::debrid::DebridError::UnknownState(_) => 1067,
        segmenta_core::debrid::DebridError::Malformed => 1064,
        segmenta_core::debrid::DebridError::Unreachable => 1065,
    }
}

/// Default download sink that persists direct HTTP downloads into the store.
struct ProductionDownloadSink {
    store: Arc<Store>,
    bus: Arc<EventBus>,
    destination_dir: PathBuf,
}

#[async_trait::async_trait]
impl crate::debrid_torrent_job::DownloadSink for ProductionDownloadSink {
    async fn enqueue(&self, url: &str) -> Result<(), String> {
        let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
        let filename = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
            .filter(|s| !s.is_empty())
            .unwrap_or("download.bin")
            .to_string();
        let final_path =
            resolve_unique_path(&self.destination_dir, &filename).map_err(|e| e.to_string())?;
        let task_id = uuid::Uuid::new_v4().to_string();
        let record = DownloadRecord {
            id: task_id.clone(),
            url: url.to_string(),
            final_url: None,
            final_path: final_path.to_string_lossy().into_owned(),
            temp_path: None,
            total_bytes: None,
            downloaded_bytes: 0,
            status: DownloadStatus::Pending,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            content_type: None,
            expected_checksum: None,
            error_code: None,
            error_message: None,
            retry_count: 0,
            priority: 0,
            queue_name: "main".to_string(),
            download_type: "direct".to_string(),
            created_at: None,
            completed_at: None,
            filename,
            media_kind: None,
            media_format: None,
            playlist_title: None,
            playlist_count: None,
            batch_id: None,
            quarantine_path: None,
            postprocess_exit: None,
            postprocess_message: None,
            scheduled_at: None,
            password_required: false,
            category: None,
            source_url: None,
            refresh_count: 0,
        };
        self.store
            .insert_download(&record)
            .map_err(|e| e.to_string())?;
        self.bus.publish(
            "task_added",
            Some(&task_id),
            json!({
                "task_id": task_id,
                "status": "pending",
                "url": url,
                "destination_dir": self.destination_dir.to_string_lossy(),
                "final_path": record.final_path,
            }),
        );
        Ok(())
    }
}

/// Error of a package id nobody created.
fn package_not_found(package_id: &str) -> RpcError {
    RpcError::invalid_params(format!("package `{package_id}` does not exist"))
}

/// One file of a torrent, as `torrent.add` derives it from the probe.
struct TorrentFileSpec {
    file_index: u32,
    path: String,
    length: u64,
    selected: bool,
}

/// Read the `files[]` array `torrent.probe` reported, or the one an add already carries.
///
/// Every entry must have a non-empty `path` and a `length`; `index` falls back to the
/// array position so an add that forwards metadata without indexes still yields
/// contiguous rows, and `selected` defaults to `true` because nothing tracks a per-file
/// selection yet.
fn torrent_file_specs(files: Option<&Value>) -> Result<Vec<TorrentFileSpec>, RpcError> {
    let Some(value) = files else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| RpcError::invalid_params("files must be an array"))?;
    let mut specs = Vec::with_capacity(entries.len());
    for (position, entry) in entries.iter().enumerate() {
        let path = entry
            .get("path")
            .and_then(|v| v.as_str())
            .filter(|path| !path.is_empty())
            .ok_or_else(|| {
                RpcError::invalid_params(format!("torrent file {position} has no path"))
            })?;
        let length = entry
            .get("length")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| {
                RpcError::invalid_params(format!("torrent file {position} has no length"))
            })?;
        let index = entry
            .get("index")
            .and_then(|v| v.as_u64())
            .unwrap_or(position as u64);
        let file_index = u32::try_from(index).map_err(|_| {
            RpcError::invalid_params(format!("torrent file {position} has an invalid index"))
        })?;
        let selected = entry
            .get("selected")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        specs.push(TorrentFileSpec {
            file_index,
            path: path.to_string(),
            length,
            selected,
        });
    }
    Ok(specs)
}

/// Validate one reported file path and turn it into the row to persist.
///
/// `sanitize_torrent_path` rejects absolute paths, `..`, `.` and unusable components
/// against `destination_dir`; what is stored is that sanitized path relative to the
/// destination directory, which is exactly what the probe reported.
fn torrent_file_row(
    destination_dir: &Path,
    spec: &TorrentFileSpec,
) -> Result<TorrentFileInsert, RpcError> {
    let resolved = crate::torrent::sanitize_torrent_path(destination_dir, &spec.path)
        .map_err(|err| RpcError::invalid_params(format!("invalid torrent file path: {err}")))?;
    let relative = resolved.strip_prefix(destination_dir).map_err(|_| {
        RpcError::invalid_params(format!(
            "invalid torrent file path: {} escapes the destination directory",
            spec.path
        ))
    })?;
    Ok(TorrentFileInsert {
        file_index: spec.file_index,
        path: relative.to_string_lossy().into_owned(),
        length: spec.length,
        selected: spec.selected,
    })
}

/// Paths of the selected files that already exist in `destination_dir` and
/// are not owned by any registered task with that destination (Fase 5,
/// item 9), in the order the add listed them.
///
/// `files` are the sanitized rows of the add and `specs` their selection:
/// only a selected file can collide, because an unselected one is never
/// written. Ownership comes from the store's exact definition.
fn foreign_collisions(
    store: &Store,
    destination_dir: &Path,
    specs: &[TorrentFileSpec],
    files: &[TorrentFileInsert],
) -> Result<Vec<String>, RpcError> {
    let selected_paths: Vec<String> = specs
        .iter()
        .zip(files.iter())
        .filter(|(spec, _)| spec.selected)
        .map(|(_, file)| file.path.clone())
        .collect();
    if selected_paths.is_empty() {
        return Ok(Vec::new());
    }
    let owned = store
        .owned_torrent_file_paths(destination_dir, &selected_paths)
        .map_err(store_error)?;
    Ok(selected_paths
        .into_iter()
        .filter(|path| destination_dir.join(path).exists() && !owned.contains(path))
        .collect())
}

/// The typed rejection of an add that would overwrite foreign files.
///
/// The message names at most five conflicting paths and counts the rest, so
/// a caller (GUI, CLI, MCP, RSS — every client adds through `torrent.add`)
/// can show exactly what would be overwritten.
fn file_collision_error(collisions: &[String]) -> RpcError {
    let shown = collisions.len().min(5);
    let mut message = format!(
        "files already exist in the destination and do not belong to Segmenta: {}",
        collisions[..shown].join(", ")
    );
    if collisions.len() > shown {
        message.push_str(&format!(" (and {} more)", collisions.len() - shown));
    }
    RpcError::new(ERR_FILE_COLLISION, "ERR_FILE_COLLISION", message)
}

/// Directory a task writes into, derived from its resolved `final_path`.
///
/// `torrent.add` resolves the payload path inside the destination directory and only the
/// path is persisted, so a later `torrent.status` recovers the directory from it.
fn task_directory(final_path: &str) -> String {
    Path::new(final_path)
        .parent()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|| final_path.to_string())
}

fn is_sensitive(name: &HeaderName) -> bool {
    let name = name.as_str().to_ascii_lowercase();
    name == "authorization" || name == "cookie" || name == "proxy-authorization"
}

fn split_headers(
    headers: &BTreeMap<String, String>,
    cookies: &[crate::rpc::CookieParam],
) -> (BTreeMap<String, String>, Option<String>) {
    let mut plain = BTreeMap::new();
    let mut secret: BTreeMap<String, String> = BTreeMap::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if lower == "authorization" || lower == "proxy-authorization" {
            secret.insert(lower, value.clone());
        } else if lower == "cookie" {
            secret.insert("cookie".to_string(), value.clone());
        } else {
            plain.insert(name.clone(), value.clone());
        }
    }
    if !cookies.is_empty() {
        let jar: BTreeMap<String, String> = cookies
            .iter()
            .map(|cookie| (cookie.name.clone(), cookie.value.clone()))
            .collect();
        secret.insert(
            "cookies".to_string(),
            serde_json::to_string(&jar).unwrap_or_default(),
        );
        let header = cookies
            .iter()
            .map(|cookie| format!("{}={}", cookie.name, cookie.value))
            .collect::<Vec<_>>()
            .join("; ");
        secret.insert("cookie".to_string(), header);
    }
    let secret = if secret.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&secret).unwrap_or_default())
    };
    (plain, secret)
}

fn apply_secret(secret: &str, sensitive: &mut HeaderMap) {
    let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(secret) else {
        return;
    };
    for (name, value) in map {
        if name == "cookies" {
            continue;
        }
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            sensitive.insert(name, value);
        }
    }
}

fn handle_event(
    store: &Arc<Store>,
    bus: &Arc<EventBus>,
    progress: &Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
    task_id: &str,
    event: EngineEvent,
) {
    match event {
        EngineEvent::Probing => {
            bus.publish(
                "state_changed",
                Some(task_id),
                json!({ "old_state": "pending", "new_state": "probing" }),
            );
        }
        EngineEvent::ProbingFinished {
            total_bytes,
            supports_ranges,
            etag,
            last_modified,
        } => {
            let _ = store.set_probe_result(
                task_id,
                total_bytes,
                supports_ranges,
                etag.as_deref(),
                last_modified.as_deref(),
            );
            bus.publish(
                "state_changed",
                Some(task_id),
                json!({
                    "old_state": "probing",
                    "new_state": "downloading",
                    "total_bytes": total_bytes,
                    "supports_ranges": supports_ranges,
                    "etag": etag,
                    "last_modified": last_modified,
                }),
            );
        }
        EngineEvent::SegmentStarted { id, start, end } => {
            bus.publish(
                "segment_started",
                Some(task_id),
                json!({ "segment_id": id, "start_offset": start, "end_offset": end }),
            );
        }
        EngineEvent::SegmentSplit {
            donor_id,
            new_id,
            midpoint,
            original_end,
        } => {
            bus.publish(
                "segment_split",
                Some(task_id),
                json!({
                    "donor_segment_id": donor_id,
                    "new_segment_id": new_id,
                    "midpoint": midpoint,
                    "original_end": original_end,
                }),
            );
        }
        EngineEvent::SegmentCompleted { id, start, end } => {
            bus.publish(
                "segment_completed",
                Some(task_id),
                json!({ "segment_id": id, "start_offset": start, "end_offset": end }),
            );
        }
        EngineEvent::Checkpoint {
            segments,
            downloaded_bytes,
        } => {
            // The engine already fdatasync-ed the bytes; only now may the database
            // record them (OpenSpec 08 §8).
            let rows: Vec<SegmentRow> = segments
                .iter()
                .map(|segment| SegmentRow {
                    id: segment.id,
                    start: segment.start,
                    end: segment.end,
                    next: segment.next,
                })
                .collect();
            // Range support comes from the probe, not from an assumption: a chunked
            // task must never be marked resumable (S7).
            let supports_ranges = store
                .get(task_id)
                .ok()
                .flatten()
                .map(|record| record.supports_ranges)
                .unwrap_or(false);
            if let Err(err) = store.save_checkpoint(
                task_id,
                &Checkpoint {
                    segments: &rows,
                    downloaded_bytes,
                    total_bytes: None,
                    etag: None,
                    last_modified: None,
                    supports_ranges,
                },
            ) {
                eprintln!("segmenta-daemon: checkpoint failed for {task_id}: {err}");
            }
        }
        EngineEvent::Progress {
            downloaded_bytes,
            total_bytes,
            speed_bps,
            eta_seconds,
            segments,
        } => {
            let rows: Vec<SegmentRow> = segments
                .iter()
                .map(|segment| SegmentRow {
                    id: segment.id,
                    start: segment.start,
                    end: segment.end,
                    next: segment.next,
                })
                .collect();
            progress
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .insert(
                    task_id.to_string(),
                    ProgressSnapshot {
                        downloaded_bytes,
                        total_bytes,
                        speed_bps,
                        eta_seconds,
                        segments: rows.clone(),
                    },
                );
            let _ = store.update_progress(task_id, downloaded_bytes, total_bytes);
            let segments_json: Vec<Value> = rows
                .iter()
                .map(|segment| {
                    json!({
                        "segment_id": segment.id,
                        "start_offset": segment.start,
                        "end_offset": segment.end,
                        "next_offset": segment.next,
                        "status": if segment.next > segment.end { "completed" } else { "active" },
                        "speed_bps": 0,
                    })
                })
                .collect();
            bus.publish(
                "task_progress",
                Some(task_id),
                json!({
                    "downloaded_bytes": downloaded_bytes,
                    "total_bytes": total_bytes,
                    "speed_bps": speed_bps,
                    "eta_seconds": eta_seconds,
                    "segments": segments_json,
                }),
            );
        }
        EngineEvent::Restarted { reason } => {
            bus.publish(
                "download_restarted_due_to_stale_cache",
                Some(task_id),
                json!({ "reason": reason }),
            );
        }
        EngineEvent::Verifying => {
            let _ = store.set_status(task_id, DownloadStatus::Verifying, None);
            bus.publish(
                "state_changed",
                Some(task_id),
                json!({ "old_state": "downloading", "new_state": "verifying" }),
            );
        }
        EngineEvent::Completed {
            path,
            total_bytes,
            checksum_ok,
            ..
        } => {
            bus.publish(
                "task_completed",
                Some(task_id),
                json!({
                    "final_path": path.to_string_lossy(),
                    "total_bytes": total_bytes,
                    "checksum_ok": checksum_ok,
                }),
            );
        }
    }
}

/// What the automatic refresh needs, snapshotted when a task starts: the
/// Debrid accounts and the HTTP configuration the engine itself uses for
/// this task's URL (per-site rule and stored headers included), so the
/// refresh probes exactly the way the download would.
struct RefreshContext {
    /// Debrid HTTP layer (the fake one in tests).
    debrid_http: std::sync::Arc<dyn segmenta_core::debrid::DebridHttp>,
    /// Enabled Debrid accounts in priority order, with their tokens.
    candidates: Vec<(Provider, String)>,
    /// HTTP configuration of the task's URL, headers included.
    http: HttpConfig,
}

/// Resolve `link` with the first account that can, in priority order.
///
/// Shared by `debrid.resolve`/`download.add` (through
/// [`Manager::debrid_resolve`]) and by the link refresh, so every path
/// tries the accounts the same way and a dead account never blocks one
/// that could serve.
async fn debrid_resolve_link(
    http: &dyn segmenta_core::debrid::DebridHttp,
    candidates: &[(Provider, String)],
    link: &str,
) -> Result<(String, Provider), DebridError> {
    let mut last: Option<DebridError> = None;
    for (provider, token) in candidates {
        match segmenta_core::debrid::resolve_with(http, *provider, token, link).await {
            Ok(resolved) => return Ok((resolved, *provider)),
            Err(error) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    error = error.code(),
                    "debrid account skipped"
                );
                last = Some(error);
            }
        }
    }
    Err(last.unwrap_or(DebridError::LinkUnavailable))
}

/// The single refresh routine of Fase 5, item 2: a new link for `record`,
/// or `None` when no path produces one.
///
/// First path: when the task kept its `source_url`, re-resolve it through
/// Debrid; only an `https` link different from the current one counts.
/// Second path (no `source_url`, or the first one produced nothing):
/// follow the redirect chain of the current link with the probe — which
/// revalidates every hop against the SSRF guard — and take its final URL
/// only when it differs. The caller substitutes with
/// [`Store::apply_refresh`], which leaves segments and validators intact.
async fn find_refreshed_url(
    debrid_http: &dyn segmenta_core::debrid::DebridHttp,
    candidates: &[(Provider, String)],
    http: &HttpConfig,
    record: &DownloadRecord,
) -> Option<String> {
    if let Some(source) = &record.source_url {
        if let Ok((link, _provider)) = debrid_resolve_link(debrid_http, candidates, source).await {
            if link.starts_with("https://") && link != record.url {
                return Some(link);
            }
        }
    }
    let parsed = url::Url::parse(&record.url).ok()?;
    if let Ok(segmenta_core::probe::ProbeOutcome::Ready(info)) =
        segmenta_core::probe::probe(http, &parsed).await
    {
        let final_url = info.final_url.to_string();
        if final_url != record.url {
            return Some(final_url);
        }
    }
    None
}

/// The automatic refresh of Fase 5, item 2, run from the completion path
/// of a direct download that failed with `ERR_RESOURCE_GONE` (1022).
///
/// Returns `true` when the task got a new link and is `pending` again —
/// the caller then skips the failure bookkeeping and the scheduler wake
/// that follows retakes the task through the normal queue gate. Any other
/// outcome (no `source_url`, the cap of [`AUTO_REFRESH_LIMIT`] reached, or
/// no new link) returns `false` and the task fails with its original
/// 1022. The 403/`ERR_AUTH_REQUIRED` pause never reaches this function:
/// its contract is "check your credentials", not "resolve again".
async fn auto_refresh_on_gone(
    store: &Arc<Store>,
    bus: &Arc<EventBus>,
    progress: &Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
    task_id: &str,
    ctx: &RefreshContext,
) -> bool {
    let Ok(Some(record)) = store.get(task_id) else {
        return false;
    };
    if record.download_type != "direct"
        || record.source_url.is_none()
        || record.refresh_count >= AUTO_REFRESH_LIMIT
    {
        return false;
    }
    let Some(new_url) =
        find_refreshed_url(&*ctx.debrid_http, &ctx.candidates, &ctx.http, &record).await
    else {
        return false;
    };
    if store.apply_refresh(task_id, &new_url).is_err()
        || store
            .set_status(task_id, DownloadStatus::Pending, None)
            .is_err()
    {
        return false;
    }
    tracing::info!(
        task_id = %task_id,
        refresh_count = record.refresh_count + 1,
        "link refreshed automatically after ERR_RESOURCE_GONE; task is pending again"
    );
    progress
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .remove(task_id);
    bus.publish(
        "state_changed",
        Some(task_id),
        json!({
            "old_state": "downloading",
            "new_state": "pending",
            "reason": "link_refreshed",
            "refresh_count": record.refresh_count + 1,
        }),
    );
    true
}

async fn finish_task(
    store: &Arc<Store>,
    bus: &Arc<EventBus>,
    secrets: &Arc<dyn SecretStore>,
    progress: &Arc<Mutex<HashMap<String, ProgressSnapshot>>>,
    task_id: &str,
    outcome: TaskOutcome,
) {
    match outcome {
        TaskOutcome::Completed {
            total_bytes,
            checksum_ok,
            segments,
        } => {
            // Persist the final table: without it `status` would keep showing the last
            // checkpoint (a few hundred KiB short) for a task that already finished.
            let rows: Vec<SegmentRow> = segments
                .iter()
                .map(|segment| SegmentRow {
                    id: segment.id,
                    start: segment.start,
                    end: segment.end,
                    next: segment.end.saturating_add(1),
                })
                .collect();
            if let Err(err) = store.save_checkpoint(
                task_id,
                &Checkpoint {
                    segments: &rows,
                    downloaded_bytes: total_bytes,
                    total_bytes: Some(total_bytes),
                    etag: None,
                    last_modified: None,
                    supports_ranges: true,
                },
            ) {
                eprintln!("segmenta-daemon: final checkpoint failed for {task_id}: {err}");
            }
            // Finalizing step: OpenSpec 12 §4 runs the hook once the bytes are in place and
            // before the task is published as `completed`. No lock of the manager is held
            // across the await: `running` belongs to the spawned task, which only touches it
            // after this function returns.
            // The hook and the antivirus scan decide whether this really completes: a
            // quarantined or unverifiable file must never be published as `completed`.
            match run_postprocess(store, bus, secrets, task_id).await {
                FinalizeOutcome::Clean => {
                    let _ = store.set_status(task_id, DownloadStatus::Completed, None);
                    tracing::info!(
                        task_id = %task_id,
                        total_bytes,
                        checksum_ok = ?checksum_ok,
                        "task completed"
                    );
                    bus.publish(
                        "state_changed",
                        Some(task_id),
                        json!({ "old_state": "downloading", "new_state": "completed", "checksum_ok": checksum_ok }),
                    );
                }
                FinalizeOutcome::Infected {
                    quarantine_path,
                    message,
                } => {
                    let _ = store.set_quarantine_path(task_id, Some(&quarantine_path));
                    let _ = store.set_status(
                        task_id,
                        DownloadStatus::Failed,
                        Some((1046, antivirus_message("ERR_ANTIVIRUS_FOUND", &message))),
                    );
                    tracing::warn!(task_id = %task_id, quarantine = %quarantine_path, "task failed: infected file quarantined");
                    bus.publish(
                        "state_changed",
                        Some(task_id),
                        json!({
                            "old_state": "finalizing",
                            "new_state": "failed",
                            "error_code": 1046,
                            "quarantine_path": quarantine_path,
                        }),
                    );
                }
                FinalizeOutcome::ScanUnavailable { message } => {
                    let _ = store.set_status(
                        task_id,
                        DownloadStatus::Failed,
                        Some((
                            1047,
                            antivirus_message("ERR_ANTIVIRUS_UNAVAILABLE", &message),
                        )),
                    );
                    tracing::warn!(task_id = %task_id, "task failed: no antivirus engine");
                    bus.publish(
                        "state_changed",
                        Some(task_id),
                        json!({
                            "old_state": "finalizing",
                            "new_state": "failed",
                            "error_code": 1047,
                        }),
                    );
                }
                FinalizeOutcome::ScanFailed { message } => {
                    let _ = store.set_status(
                        task_id,
                        DownloadStatus::Failed,
                        Some((
                            1047,
                            antivirus_message("ERR_ANTIVIRUS_UNAVAILABLE", &message),
                        )),
                    );
                    tracing::warn!(task_id = %task_id, message = %message, "task failed: the scan produced no verdict");
                    bus.publish(
                        "state_changed",
                        Some(task_id),
                        json!({
                            "old_state": "finalizing",
                            "new_state": "failed",
                            "error_code": 1047,
                        }),
                    );
                }
            }
            progress
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove(task_id);
        }
        TaskOutcome::Paused { state } => {
            let rows: Vec<SegmentRow> = state
                .segments
                .iter()
                .map(|segment| SegmentRow {
                    id: segment.id,
                    start: segment.start,
                    end: segment.end,
                    next: segment.next,
                })
                .collect();
            let downloaded: u64 = rows
                .iter()
                .map(|segment| segment.next.saturating_sub(segment.start))
                .sum();
            let error = state
                .last_error
                .as_ref()
                .map(|err| (err.code(), err.to_string()));
            let status = DownloadStatus::Paused;
            tracing::info!(
                task_id = %task_id,
                downloaded_bytes = downloaded,
                error_code = error.as_ref().map(|(code, _)| *code),
                "task paused"
            );
            let _ = store.save_checkpoint(
                task_id,
                &Checkpoint {
                    segments: &rows,
                    downloaded_bytes: downloaded,
                    total_bytes: Some(state.total_bytes),
                    etag: state.etag.as_deref(),
                    last_modified: state.last_modified.as_deref(),
                    supports_ranges: state.supports_ranges,
                },
            );
            let _ = store.set_status(task_id, status, error.clone());
            // Drop the live snapshot: a stopped task reports speed 0 and no ETA, and
            // the persisted checkpoint is the source of truth from here on.
            progress
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove(task_id);
            bus.publish(
                "state_changed",
                Some(task_id),
                json!({
                    "old_state": "downloading",
                    "new_state": "paused",
                    "error_code": error.as_ref().map(|(code, _)| code),
                    "message": error.as_ref().map(|(_, message)| message),
                }),
            );
        }
        TaskOutcome::Failed { error } => {
            let _ = store.set_status(
                task_id,
                DownloadStatus::Failed,
                Some((error.code(), error.to_string())),
            );
            tracing::warn!(
                task_id = %task_id,
                error_code = error.code(),
                error = %error,
                retryable = error.is_retryable(),
                "task failed"
            );
            bus.publish(
                "task_failed",
                Some(task_id),
                json!({
                    "error_code": error.code(),
                    "message": error.to_string(),
                    "retryable": error.is_retryable(),
                }),
            );
            progress
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .remove(task_id);
        }
    }
}

/// One extraction password candidate and where it came from.
struct ExtractCandidate {
    /// The password itself. Never logged, never sent in an RPC answer.
    value: String,
    /// True when it comes from the MRU list: a success reorders it to the
    /// front. The environment candidate is never persisted.
    from_mru: bool,
}

/// The single point that builds the extraction candidate list (Fase 5,
/// item 7): the `SEGMENTA_EXTRACT_PASSWORD` environment variable first
/// (compatibility, never stored), then the MRU list of the secret store,
/// most recent first.
fn extract_candidates(secrets: &Arc<dyn SecretStore>) -> Vec<ExtractCandidate> {
    let mut candidates = Vec::new();
    if let Ok(value) = std::env::var("SEGMENTA_EXTRACT_PASSWORD") {
        if !value.is_empty() {
            candidates.push(ExtractCandidate {
                value,
                from_mru: false,
            });
        }
    }
    for value in crate::extract::load_extract_passwords(&**secrets) {
        candidates.push(ExtractCandidate {
            value,
            from_mru: true,
        });
    }
    candidates
}

/// Run the extraction step for a finished task's archive with `candidates`,
/// applying the side effects the ficha mandates:
///
/// * an MRU candidate that opens the archive moves to the front of the list;
/// * on success, with `remove_source` active, the original goes to the
///   desktop trash (item 6) — never to a definitive delete — and a trash
///   failure keeps the original in place and says so in the message;
/// * when no candidate opens an encrypted archive the outcome is
///   `Extraction::PasswordRequired` and nothing is touched.
async fn attempt_extraction(
    secrets: &Arc<dyn SecretStore>,
    record: &DownloadRecord,
    candidates: &[ExtractCandidate],
    remove_source: bool,
) -> crate::extract::Extraction {
    let path = std::path::PathBuf::from(&record.final_path);
    let values: Vec<String> = candidates.iter().map(|c| c.value.clone()).collect();
    let search = crate::postprocess::engine_search_path();
    let (extraction, used) = tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = values.iter().map(String::as_str).collect();
        crate::extract::extract_with_candidates(&path, &refs, &search)
    })
    .await
    .unwrap_or_else(|err| {
        (
            crate::extract::Extraction::Failed {
                message: format!("the extraction thread failed: {err}"),
            },
            None,
        )
    });
    if let Some(index) = used {
        if let Some(candidate) = candidates.get(index) {
            if candidate.from_mru {
                let _ = crate::extract::touch_extract_password(&**secrets, &candidate.value);
            }
        }
    }
    if matches!(extraction, crate::extract::Extraction::Succeeded { .. }) && remove_source {
        let message = extraction.message().unwrap_or_default().to_string();
        let note = match crate::trash::move_to_trash(Path::new(&record.final_path)) {
            Ok(_) => "the original was moved to the trash".to_string(),
            Err(err) => {
                format!("the original could not be moved to the trash and stays in place: {err}")
            }
        };
        return crate::extract::Extraction::Succeeded {
            message: format!("{message}; {note}"),
        };
    }
    extraction
}

/// Run the configured post-processing hook of a task that just finished downloading.
///
/// Contract: OpenSpec 12 §4, implemented in [`crate::postprocess`]. This function only
/// wires it into the lifecycle:
///
/// * no hook configured (`postprocess_command` empty) skips the phase and leaves the task
///   exactly as it was before A1;
/// * the task moves to `finalizing` while the hook runs, so a task is never published as
///   `completed` before its post-processing ended;
/// * the hook runs on the blocking pool — it waits on a child process, which must not
///   occupy a runtime worker — and no manager lock is held across that await;
/// * the outcome is recorded instead of swallowed, and the downloaded file is never
///   touched: a failing hook leaves the bytes in place.
///
/// A non-zero exit is a recorded warning, not a failure. The branch that would fail the
/// task (`HookRun::fails_task(true)`) cannot run in 0.2: no setting enables it and the 07
/// catalog assigns no `ERR_POSTPROCESS_*` code, so no code is invented here (OpenSpec 12
/// §8).
async fn run_postprocess(
    store: &Arc<Store>,
    bus: &Arc<EventBus>,
    secrets: &Arc<dyn SecretStore>,
    task_id: &str,
) -> FinalizeOutcome {
    let settings = match store.settings() {
        Ok(settings) => settings,
        Err(err) => {
            tracing::warn!(task_id = %task_id, error = %err, "post-processing skipped: settings unreadable");
            return FinalizeOutcome::Clean;
        }
    };
    let record = match store.get(task_id) {
        Ok(Some(record)) => record,
        Ok(None) => return FinalizeOutcome::Clean,
        Err(err) => {
            tracing::warn!(task_id = %task_id, error = %err, "post-processing skipped: task unreadable");
            return FinalizeOutcome::Clean;
        }
    };

    let run_hook = !settings.postprocess_command.is_empty();
    let is_archive = crate::extract::is_archive(Path::new(&record.final_path));
    let file_size = std::fs::metadata(&record.final_path)
        .map(|m| m.len())
        .unwrap_or_else(|_| record.total_bytes.unwrap_or(0));
    let verify_archive = is_archive
        && settings.archive_verify_on_finish
        && file_size <= settings.archive_verify_threshold_bytes;
    let extract_archive = is_archive && settings.extract_archives;

    if !run_hook && !settings.antivirus_enabled && !verify_archive && !extract_archive {
        return FinalizeOutcome::Clean;
    }

    let _ = store.set_status(task_id, DownloadStatus::Finalizing, None);
    bus.publish(
        "state_changed",
        Some(task_id),
        json!({ "old_state": "downloading", "new_state": "finalizing" }),
    );

    let run = if run_hook {
        let command = settings.postprocess_command.clone();
        let binary = command.first().cloned().unwrap_or_default();
        let target = HookTarget::from_file(Path::new(&record.final_path));
        let options = HookOptions::default();
        let run = {
            let command = command.clone();
            let target = target.clone();
            let options = options.clone();
            tokio::task::spawn_blocking(move || {
                crate::postprocess::run(&command, &target, &options)
            })
            .await
            .unwrap_or_else(|err| {
                HookRun::Ran(crate::postprocess::HookOutcome::not_run(
                    &binary,
                    &format!("the post-processing thread failed: {err}"),
                ))
            })
        };

        if let HookRun::Ran(outcome) = &run {
            store.record_postprocess(
                task_id,
                PostprocessRecord {
                    exit_code: outcome.exit.code(),
                    message: outcome.message.clone(),
                },
            );
            tracing::info!(
                task_id = %task_id,
                exit_code = ?outcome.exit.code(),
                succeeded = outcome.exit.succeeded(),
                message = %outcome.message,
                "post-processing finished"
            );
        }
        if run.fails_task(options.fail_on_error) {
            // Unreachable in 0.2 (no setting enables it), kept so the decision of OpenSpec 12
            // §4 cannot be lost when the setting and an `ERR_POSTPROCESS_*` code land.
            tracing::warn!(
                task_id = %task_id,
                "post-processing is configured to fail the task, but no error code is assigned yet"
            );
        }
        run
    } else {
        HookRun::Skipped
    };

    // One candidate list for both postprocess steps (Fase 5, item 7): the
    // environment first, then the MRU list of the secret store.
    let candidates = extract_candidates(secrets);
    let mut is_corrupted = false;
    if verify_archive {
        let path = std::path::PathBuf::from(&record.final_path);
        let values: Vec<String> = candidates.iter().map(|c| c.value.clone()).collect();
        let search = crate::postprocess::engine_search_path();
        let (integrity, used) = tokio::task::spawn_blocking(move || {
            let refs: Vec<&str> = values.iter().map(String::as_str).collect();
            crate::extract::check_archive_candidates(&path, &refs, &search)
        })
        .await
        .unwrap_or_else(|err| {
            (
                crate::extract::Integrity::Corrupted {
                    message: format!("the archive check thread failed: {err}"),
                },
                None,
            )
        });
        if let Some(index) = used {
            if let Some(candidate) = candidates.get(index) {
                if candidate.from_mru {
                    let _ = crate::extract::touch_extract_password(&**secrets, &candidate.value);
                }
            }
        }

        match integrity {
            crate::extract::Integrity::Corrupted { message } => {
                is_corrupted = true;
                tracing::warn!(
                    task_id = %task_id,
                    message = %message,
                    "archive verification failed: archive is corrupted"
                );
                bus.publish(
                    "archive_corrupted",
                    Some(task_id),
                    json!({
                        "task_id": task_id,
                        "path": record.final_path,
                        "message": message,
                    }),
                );
            }
            crate::extract::Integrity::Ok => {
                tracing::info!(task_id = %task_id, "archive verification passed");
            }
            crate::extract::Integrity::Unsupported => {
                tracing::info!(task_id = %task_id, "archive verification unsupported");
            }
            crate::extract::Integrity::Skipped { reason } => {
                tracing::info!(task_id = %task_id, reason = %reason, "archive verification skipped");
            }
        }
    }

    // A corrupted archive must not be extracted, moved or deleted.
    if !is_corrupted && extract_archive {
        let extraction = attempt_extraction(
            secrets,
            &record,
            &candidates,
            settings.extract_remove_source,
        )
        .await;
        if matches!(
            extraction,
            crate::extract::Extraction::PasswordRequired { .. }
        ) {
            // The download is complete; only the extraction waits for the user.
            let _ = store.set_password_required(task_id, true);
            bus.publish(
                "extract_password_required",
                Some(task_id),
                json!({ "task_id": task_id, "path": record.final_path }),
            );
        }
        if let Some(message) = extraction.message() {
            let previous = run.outcome().map(|outcome| outcome.message.clone());
            let combined = match previous {
                Some(previous) => format!("{previous}; {message}"),
                None => message.to_string(),
            };
            store.record_postprocess(
                task_id,
                PostprocessRecord {
                    exit_code: match &run {
                        HookRun::Ran(outcome) => outcome.exit.code(),
                        HookRun::Skipped => None,
                    },
                    message: combined.clone(),
                },
            );
            tracing::info!(task_id = %task_id, message = %combined, "archive extraction finished");
        }
    }
    let after_hook = store.get(task_id).ok().flatten().unwrap_or(record);
    let hook_exit = match &run {
        HookRun::Ran(outcome) => outcome.exit.code(),
        _ => None,
    };
    scan_final_file(store, &settings, &after_hook, hook_exit).await
}

/// Result of the finalizing step: what the task must end as.
enum FinalizeOutcome {
    /// The file is clean (or nothing was configured): the task completes.
    Clean,
    /// The scanner found an infection and the file is already in quarantine.
    Infected {
        quarantine_path: String,
        message: String,
    },
    /// Antivirus is on and there is no usable engine.
    ScanUnavailable { message: String },
    /// The engine ran but produced no verdict.
    ScanFailed { message: String },
}

/// Scan the finished file with the configured engine and quarantine it when infected.
async fn scan_final_file(
    _store: &Arc<Store>,
    settings: &Settings,
    record: &DownloadRecord,
    hook_exit: Option<i32>,
) -> FinalizeOutcome {
    if !settings.antivirus_enabled {
        return FinalizeOutcome::Clean;
    }
    let options = crate::postprocess::ScanOptions {
        timeout: std::time::Duration::from_secs(settings.antivirus_timeout_secs),
        ..Default::default()
    };
    let path = std::path::PathBuf::from(&record.final_path);
    let dirs = crate::postprocess::engine_search_path();
    let scan = tokio::task::spawn_blocking(move || {
        let engine = crate::postprocess::detect_engine_in(&dirs);
        crate::postprocess::scan_with(engine, &path, &options)
    })
    .await;
    let report = match scan {
        Ok(report) => report,
        Err(err) => {
            return FinalizeOutcome::ScanFailed {
                message: format!("the scan thread failed: {err}"),
            }
        }
    };
    use crate::postprocess::ScanVerdict;
    match report.verdict() {
        ScanVerdict::Clean => FinalizeOutcome::Clean,
        ScanVerdict::Infected => {
            let quarantine_dir = if settings.antivirus_quarantine_dir.trim().is_empty() {
                crate::data_dir().join("quarantine")
            } else {
                std::path::PathBuf::from(&settings.antivirus_quarantine_dir)
            };
            match crate::postprocess::quarantine(
                std::path::Path::new(&record.final_path),
                &quarantine_dir,
            ) {
                Ok(target) => FinalizeOutcome::Infected {
                    quarantine_path: target.to_string_lossy().into_owned(),
                    message: report.message.clone(),
                },
                // The file could not be moved away: never publish it as completed, and say
                // what happened instead of pretending the quarantine worked.
                Err(err) => FinalizeOutcome::ScanFailed {
                    message: format!(
                        "the infected file could not be quarantined: {err}{}",
                        hook_note(hook_exit)
                    ),
                },
            }
        }
        ScanVerdict::Unavailable => FinalizeOutcome::ScanUnavailable {
            message: report.message.clone(),
        },
        ScanVerdict::Failed => FinalizeOutcome::ScanFailed {
            message: report.message.clone(),
        },
    }
}

/// The message without the code it already carries.
///
/// `error_message` is read next to `error_code`, and the CLI/GUI print the name from the
/// code, so a scanner message that repeats `ERR_ANTIVIRUS_FOUND: ` would show it twice.
fn antivirus_message(name: &str, message: &str) -> String {
    let mut text = message.trim();
    for prefix in ["ERR_ANTIVIRUS_FOUND:", "ERR_ANTIVIRUS_UNAVAILABLE:"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim_start();
            break;
        }
    }
    format!("{name}: {text}")
}

/// Suffix used in messages when the hook also ran, so the log explains both steps.
fn hook_note(hook_exit: Option<i32>) -> String {
    match hook_exit {
        Some(code) => format!(" (post-process hook exit {code})"),
        None => String::new(),
    }
}

impl Manager {
    fn media_error(err: crate::media::MediaError) -> RpcError {
        RpcError::new(err.code, err.name, err.message)
    }

    /// Resolve the Fase 1 media options from the settings.
    ///
    /// The cookie values never pass through here: the browser source only
    /// names the browser `yt-dlp` reads at run time, and the file source only
    /// checks that the file the user pointed at still exists, so an add with a
    /// stale path fails with the way out instead of a raw backend error.
    fn media_options(&self) -> Result<crate::media::MediaOptions, RpcError> {
        let settings = self.settings();
        let cookies = match settings.video_cookies_source.as_str() {
            "browser" => {
                let name = if settings.video_cookies_browser.is_empty() {
                    "chromium"
                } else {
                    settings.video_cookies_browser.as_str()
                };
                Some(crate::media::CookieSource::Browser(name.to_string()))
            }
            "file" => {
                let path = PathBuf::from(&settings.video_cookies_file);
                if settings.video_cookies_file.is_empty() || !path.is_file() {
                    return Err(Self::media_error(crate::media::MediaError::invalid(
                        "the cookies file does not exist; choose one in Preferences \u{2192} Video or turn cookies off",
                    )));
                }
                Some(crate::media::CookieSource::File(path))
            }
            _ => None,
        };
        let subtitles = match settings.video_subtitles_mode.as_str() {
            "download" => crate::media::SubtitleMode::Download,
            "embed" => crate::media::SubtitleMode::Embed,
            _ => crate::media::SubtitleMode::Off,
        };
        let subtitle_langs = if settings.video_subtitles_lang.is_empty() {
            "es.*,en.*".to_string()
        } else {
            settings.video_subtitles_lang.clone()
        };
        let audio_lang = {
            let lang = settings.video_audio_lang.trim();
            (!lang.is_empty()).then(|| lang.to_string())
        };
        Ok(crate::media::MediaOptions {
            cookies,
            subtitles,
            subtitle_langs,
            audio_lang,
        })
    }

    /// `media.probe`: ask the backend for formats without creating a task.
    async fn media_probe(&self, params: MediaProbeParams) -> Result<Value, RpcError> {
        let url = crate::media::validate_media_url_with(
            &params.url,
            self.settings().allow_local_downloads,
        )
        .map_err(Self::media_error)?;
        let kind = params.kind.unwrap_or_else(|| "video".to_string());
        let limit = crate::media::clamp_limit(params.limit).map_err(Self::media_error)?;
        let host = url.host_str().unwrap_or_default().to_string();
        if crate::media::is_youtube(&host) {
            let options = self.media_options()?;
            let tool = crate::media::locate_tool("yt-dlp").map_err(Self::media_error)?;
            let version = crate::media::check_version(&tool).map_err(Self::media_error)?;
            tracing::info!(host = %host, version = %version, "media backend");
            // Probing a playlist stops at the bound: later private entries abort `-J`.
            let probe_limit = if kind == "playlist" {
                Some(limit)
            } else {
                None
            };
            let outcome =
                crate::media::probe_with(&tool, url.as_str(), &kind, probe_limit, &options)
                    .await
                    .map_err(Self::media_error)?;
            tracing::info!(host = %host, kind = %outcome.kind, formats = outcome.formats.len(), "media.probe");
            return serde_json::to_value(outcome)
                .map_err(|err| RpcError::internal(err.to_string()));
        }
        // Public HLS/DASH: parse the manifest and report its variants.
        let client = media_http_client()?;
        let mut probe = crate::stream_media::probe(&client, &url)
            .await
            .map_err(Self::media_error)?;
        // Same grouped ladder as YouTube: dedupe by height and cap the options (S9).
        crate::media::annotate_stream_probe(&mut probe);
        Ok(probe)
    }

    /// `media.add`: probe, persist the task and start the backend runner.
    async fn media_add(&self, params: MediaAddParams) -> Result<Value, RpcError> {
        let url = crate::media::validate_media_url_with(
            &params.url,
            self.settings().allow_local_downloads,
        )
        .map_err(Self::media_error)?;
        let mode = params.mode.as_str();
        if !matches!(mode, "video" | "audio" | "playlist") {
            return Err(RpcError::invalid_params(
                "mode must be video, audio or playlist",
            ));
        }
        let forced = forced_category(params.category.as_deref())?;
        let limit = crate::media::clamp_limit(params.playlist_limit).map_err(Self::media_error)?;
        // Validate the schedule before touching the backend: a bad parameter is the caller's
        // error and must not depend on whether yt-dlp happens to be installed.
        let scheduled_at = match params.scheduled_at.as_deref() {
            Some(raw) => Some(self.normalize_scheduled_at(raw)?),
            None => None,
        };
        let host = url.host_str().unwrap_or_default().to_string();
        if !crate::media::is_youtube(&host) {
            // The manifest pipeline resolves the requested height instead of a format id.
            return self.add_stream_task(url, params.height, forced).await;
        }
        let options = self.media_options()?;
        let tool = crate::media::locate_tool("yt-dlp").map_err(Self::media_error)?;
        // Same outdated-backend gate as the probe: an add must not discover an
        // old yt-dlp through an obscure extractor failure.
        crate::media::check_version(&tool).map_err(Self::media_error)?;
        let kind_hint = if mode == "playlist" {
            "playlist"
        } else {
            "video"
        };
        let probe_limit = if kind_hint == "playlist" {
            Some(crate::media::clamp_limit(params.playlist_limit).map_err(Self::media_error)?)
        } else {
            None
        };
        let probe = crate::media::probe_with(&tool, url.as_str(), kind_hint, probe_limit, &options)
            .await
            .map_err(Self::media_error)?;

        let task_kind = match mode {
            "audio" => crate::media::MediaTaskKind::YoutubeAudio,
            "playlist" => crate::media::MediaTaskKind::YoutubePlaylist,
            _ => crate::media::MediaTaskKind::YoutubeVideo,
        };
        let settings = self.settings();
        // The mode fixes the known class (Fase 5, item 1): video/playlist are
        // `video`, audio is `audio`, unless the caller forced a category.
        let category = if settings.categories_enabled {
            Some(
                forced
                    .or_else(|| segmenta_core::category::known_from_media_kind(mode))
                    .unwrap_or(segmenta_core::category::Category::Video)
                    .as_str()
                    .to_string(),
            )
        } else {
            None
        };
        let dir = match &category {
            Some(category) => category_destination(&settings, category),
            None => PathBuf::from(&settings.download_dir),
        };
        std::fs::create_dir_all(&dir).map_err(|err| {
            RpcError::new(
                1005,
                "ERR_DESTINATION_UNWRITABLE",
                format!("cannot create {}: {err}", dir.display()),
            )
        })?;
        let title = crate::media::sanitize_title(&probe.title);
        let is_playlist = task_kind.is_playlist();
        let extension = match mode {
            "audio" => "m4a",
            _ => "mp4",
        };
        // A pre-existing file made yt-dlp resume into foreign bytes (HTTP 416). Every
        // media task therefore owns a fresh path: "Title (2).m4a" instead of "Title.m4a".
        let suggested = if is_playlist {
            title.clone()
        } else {
            format!("{title}.{extension}")
        };
        let final_path = resolve_unique_path(&dir, &suggested).map_err(|err| {
            RpcError::new(
                1005,
                "ERR_DESTINATION_UNWRITABLE",
                format!("cannot reserve {}: {err}", dir.display()),
            )
        })?;
        let task_id = uuid::Uuid::new_v4().to_string();
        let batch_id = if is_playlist {
            Some(uuid::Uuid::new_v4().to_string())
        } else {
            None
        };
        let is_due = match &scheduled_at {
            Some(target) => !self.is_future(target),
            None => true,
        };
        let status = if is_due {
            DownloadStatus::Downloading
        } else {
            DownloadStatus::Pending
        };
        let record = DownloadRecord {
            id: task_id.clone(),
            url: url.to_string(),
            final_url: None,
            final_path: final_path.to_string_lossy().into_owned(),
            temp_path: None,
            total_bytes: None,
            downloaded_bytes: 0,
            status,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            content_type: None,
            expected_checksum: None,
            error_code: None,
            error_message: None,
            retry_count: 0,
            priority: 0,
            queue_name: "main".to_string(),
            download_type: task_kind.as_str().to_string(),
            created_at: None,
            completed_at: None,
            filename: title.clone(),
            media_kind: Some(mode.to_string()),
            // Video quality is recorded by height: a raw `format_id` is never used to
            // pick a video stream (S9). Only the audio mode keeps the audio id.
            media_format: if mode == "audio" {
                params.format_id.clone()
            } else {
                params.height.map(|height| format!("{height}p"))
            },
            playlist_title: is_playlist.then(|| probe.title.clone()),
            playlist_count: is_playlist.then_some(limit.min(probe.playlist.count.max(1)) as u32),
            batch_id: batch_id.clone(),
            quarantine_path: None,
            postprocess_exit: None,
            postprocess_message: None,
            scheduled_at: scheduled_at.clone(),
            password_required: false,
            category,
            source_url: None,
            refresh_count: 0,
        };
        self.store.insert_download(&record).map_err(store_error)?;
        self.bus.publish(
            "task_added",
            Some(&task_id),
            json!({
                "task_id": task_id,
                "status": status.as_str(),
                "url": record.url,
                "destination_dir": dir.to_string_lossy(),
                "final_path": record.final_path,
                "media_kind": mode,
            }),
        );
        let output = if is_playlist {
            final_path.join("%(title)s.%(ext)s")
        } else {
            final_path.clone()
        };
        let plan = crate::media::DownloadPlan {
            kind: task_kind,
            url: url.to_string(),
            output,
            format: if mode == "audio" {
                params.format_id.clone()
            } else {
                None
            },
            playlist_limit: limit,
            height: params.height,
            options,
        };
        if is_due {
            self.start_media_task(task_id.clone(), plan, tool, final_path)?;
        }
        Ok(json!({
            "task_id": task_id,
            "status": status.as_str(),
            "kind": task_kind.as_str(),
            "batch_id": batch_id,
        }))
    }

    /// `media.add` for a public HLS/DASH manifest.
    async fn add_stream_task(
        &self,
        url: url::Url,
        height: Option<u32>,
        forced: Option<segmenta_core::category::Category>,
    ) -> Result<Value, RpcError> {
        let client = media_http_client()?;
        // The requested height is honoured end to end: the manifest pipeline resolves
        // it to one variant/representation instead of falling back to the best one.
        let selection = crate::stream_media::resolve(&client, &url, height)
            .await
            .map_err(Self::media_error)?;
        let ffmpeg = crate::media::locate_tool("ffmpeg").map_err(Self::media_error)?;
        let settings = self.settings();
        // A stream is video by class (Fase 5, item 1).
        let category = if settings.categories_enabled {
            Some(
                forced
                    .unwrap_or(segmenta_core::category::Category::Video)
                    .as_str()
                    .to_string(),
            )
        } else {
            None
        };
        let dir = match &category {
            Some(category) => category_destination(&settings, category),
            None => PathBuf::from(&settings.download_dir),
        };
        std::fs::create_dir_all(&dir).map_err(|err| {
            RpcError::new(
                1005,
                "ERR_DESTINATION_UNWRITABLE",
                format!("cannot create {}: {err}", dir.display()),
            )
        })?;
        let stem = crate::stream_media::stream_stem(&url);
        let final_path = dir.join(format!("{stem}.mp4"));
        let task_id = uuid::Uuid::new_v4().to_string();
        let record = DownloadRecord {
            id: task_id.clone(),
            url: url.to_string(),
            final_url: None,
            final_path: final_path.to_string_lossy().into_owned(),
            temp_path: None,
            total_bytes: None,
            downloaded_bytes: 0,
            status: DownloadStatus::Downloading,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            content_type: None,
            expected_checksum: None,
            error_code: None,
            error_message: None,
            retry_count: 0,
            priority: 0,
            queue_name: "main".to_string(),
            download_type: selection.kind.to_string(),
            created_at: None,
            completed_at: None,
            filename: stem.clone(),
            media_kind: Some("stream".to_string()),
            media_format: selection.height.map(|height| format!("{height}p")),
            playlist_title: None,
            playlist_count: None,
            batch_id: None,
            quarantine_path: None,
            postprocess_exit: None,
            postprocess_message: None,
            scheduled_at: None,
            password_required: false,
            category,
            source_url: None,
            refresh_count: 0,
        };
        self.store.insert_download(&record).map_err(store_error)?;
        self.bus.publish(
            "task_added",
            Some(&task_id),
            json!({
                "task_id": task_id,
                "status": "downloading",
                "url": record.url,
                "destination_dir": dir.to_string_lossy(),
                "final_path": record.final_path,
                "media_kind": "stream",
            }),
        );
        let cancel = Canceller::new();
        let store = Arc::clone(&self.store);
        let bus = Arc::clone(&self.bus);
        let progress = Arc::clone(&self.progress);
        let id = task_id.clone();
        let task_cancel = cancel.clone();
        let path = final_path.clone();
        let job = selection.clone();
        let kind = selection.kind;
        let wake = Arc::clone(&self.scheduler_wake);
        let handle = tokio::spawn(async move {
            let mut pipeline = ProgressPipeline::new(
                Arc::clone(&store),
                Arc::clone(&bus),
                Arc::clone(&progress),
                id.clone(),
            )
            .with_min_interval(std::time::Duration::from_millis(250));
            let result = crate::stream_media::download(
                &client,
                &ffmpeg,
                &job,
                &path,
                task_cancel,
                |downloaded| {
                    pipeline.report(downloaded, None);
                },
            )
            .await;
            pipeline.finish();
            match result {
                Ok(()) => {
                    let size = std::fs::metadata(&path)
                        .map(|meta| meta.len())
                        .unwrap_or(pipeline.last_bytes());
                    let _ = store.update_progress(&id, size, Some(size));
                    let _ = store.set_status(&id, DownloadStatus::Completed, None);
                    bus.publish(
                        "task_completed",
                        Some(&id),
                        json!({
                            "final_path": path.to_string_lossy(),
                            "total_bytes": size,
                            "checksum_ok": null,
                            "media": true,
                        }),
                    );
                }
                Err(error) => {
                    let _ = store.set_status(
                        &id,
                        DownloadStatus::Failed,
                        Some((error.code, error.message.clone())),
                    );
                    bus.publish(
                        "task_failed",
                        Some(&id),
                        json!({
                            "error_code": error.code,
                            "message": error.message,
                            "retryable": false,
                        }),
                    );
                }
            }
            // The stream task released its queue slot.
            wake.notify_one();
        });
        self.running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                task_id.clone(),
                RunningTask {
                    cancel,
                    handle,
                    // Media and torrent tasks are added to the default queue.
                    queue: "main".to_string(),
                },
            );
        Ok(json!({
            "task_id": task_id,
            "status": "downloading",
            "kind": kind,
        }))
    }

    /// `media.status`: task view plus playlist counters.
    fn media_status(&self, params: MediaStatusParams) -> Result<Value, RpcError> {
        let task_id = match (params.task_id, params.batch_id) {
            (Some(task_id), _) => task_id,
            (None, Some(batch_id)) => {
                let record = self
                    .store
                    .list(None, 1000, 0)
                    .map_err(store_error)?
                    .into_iter()
                    .find(|record| record.batch_id.as_deref() == Some(batch_id.as_str()))
                    .ok_or_else(|| RpcError::task_not_found(&batch_id))?;
                record.id
            }
            (None, None) => {
                return Err(RpcError::invalid_params("task_id or batch_id is required"));
            }
        };
        let record = self
            .store
            .get(&task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(&task_id))?;
        let mut view = serde_json::to_value(self.view(&record, true))
            .map_err(|err| RpcError::internal(err.to_string()))?;
        if let Value::Object(map) = &mut view {
            map.insert("media_kind".into(), json!(record.media_kind));
            map.insert("media_format".into(), json!(record.media_format));
            map.insert("playlist_title".into(), json!(record.playlist_title));
            map.insert("playlist_count".into(), json!(record.playlist_count));
            map.insert("batch_id".into(), json!(record.batch_id));
        }
        Ok(view)
    }

    async fn torrent_probe(&self, params: Value) -> Result<Value, RpcError> {
        let url = params
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RpcError::invalid_params("url parameter is required"))?;
        // `destination_dir` is optional: the settings folder is the default,
        // exactly like `torrent.add` resolves it (Fase 5, item 9).
        let destination_dir = params
            .get("destination_dir")
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(&self.settings().download_dir));
        if !destination_dir.is_absolute() {
            return Err(RpcError::invalid_params(
                "destination_dir must be an absolute path",
            ));
        }
        let client = media_http_client()?;
        let mut result = crate::torrent::probe_torrent(&client, url).await?;
        // Fill `exists`/`owned` per file and the top-level `collisions`:
        // the paths that exist in the destination and are not owned.
        let paths: Vec<String> = result["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| file["path"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !paths.is_empty() {
            let owned = self
                .store
                .owned_torrent_file_paths(&destination_dir, &paths)
                .map_err(store_error)?;
            let mut collisions = Vec::new();
            if let Some(files) = result["files"].as_array_mut() {
                for file in files.iter_mut() {
                    let Some(path) = file["path"].as_str().map(str::to_string) else {
                        continue;
                    };
                    let exists = destination_dir.join(&path).exists();
                    let is_owned = owned.contains(&path);
                    file["exists"] = json!(exists);
                    file["owned"] = json!(is_owned);
                    if exists && !is_owned {
                        collisions.push(path);
                    }
                }
            }
            result["collisions"] = json!(collisions);
        }
        Ok(result)
    }

    async fn torrent_add(&self, params: Value) -> Result<Value, RpcError> {
        // Torrents are bound to the interface like every other socket (see
        // `torrent::session_options`), so the kill switch only has to refuse when the
        // interface is not usable: a bound socket on a dead device must never fall back.
        vpn_guard(&self.settings())?;
        let url = params
            .get("url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RpcError::invalid_params("url parameter is required"))?;
        let settings = self.settings();
        let forced = forced_category(params.get("category").and_then(|v| v.as_str()))?;
        let explicit_dir = params
            .get("destination_dir")
            .and_then(|v| v.as_str())
            .map(PathBuf::from);
        let mut destination_dir = explicit_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(&settings.download_dir));
        if !destination_dir.is_absolute() {
            return Err(RpcError::invalid_params(
                "destination_dir must be an absolute path",
            ));
        }
        let seed_after_complete = params
            .get("seed_after_complete")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Strict ownership (Fase 5, item 9): overwriting a file that is not
        // Segmenta's needs this explicit confirmation, from any client.
        let overwrite_foreign = params
            .get("overwrite_foreign")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // The probe is what tells the add which files to persist. An add that already
        // carries `files[]` — the caller just called `torrent.probe` — is taken at its
        // word: re-fetching a `.torrent` the caller already decoded would only repeat
        // the network cost and could disagree with what it was shown.
        let metadata = if params.get("files").is_some() {
            params.clone()
        } else {
            let client = media_http_client()?;
            crate::torrent::probe_torrent(&client, url).await?
        };
        let name = metadata
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("download.bin");
        // Category routing (Fase 5, item 1): with the switch on and no
        // explicit folder, the torrent's name classifies the task and a
        // mapped category folder becomes the destination — before any file
        // path or collision is resolved against it.
        let category = if settings.categories_enabled {
            Some(
                forced
                    .unwrap_or_else(|| segmenta_core::category::classify(None, Some(name), None))
                    .as_str()
                    .to_string(),
            )
        } else {
            None
        };
        if explicit_dir.is_none() {
            if let Some(category) = &category {
                destination_dir = category_destination(&settings, category);
            }
        }
        let info_hash = metadata
            .get("info_hash")
            .and_then(|v| v.as_str())
            .unwrap_or("0000000000000000000000000000000000000000");
        let total_bytes = metadata.get("total_bytes").and_then(|v| v.as_u64());
        let source_type = metadata
            .get("source_type")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| {
                if url.starts_with("magnet:") {
                    "magnet"
                } else {
                    "torrent"
                }
            });

        let mut specs = torrent_file_specs(metadata.get("files"))?;
        if specs.is_empty() {
            // A magnet has no file list until its session resolves the metadata, so the
            // 0.1.x name-derived row is the only thing there is to persist. A decodable
            // `.torrent` always reports at least one file, so an empty list there is a
            // failed probe: fail the add instead of inventing an index-0 row.
            if source_type != "magnet" {
                return Err(RpcError::invalid_params(
                    "invalid .torrent: the probe reported no files",
                ));
            }
            specs.push(TorrentFileSpec {
                file_index: 0,
                path: name.to_string(),
                length: total_bytes.unwrap_or(0),
                selected: true,
            });
        }
        // Validate every path before the first write, so a hostile metainfo never leaves
        // a half-persisted task behind.
        let files: Vec<TorrentFileInsert> = specs
            .iter()
            .map(|spec| torrent_file_row(&destination_dir, spec))
            .collect::<Result<_, _>>()?;

        // Strict ownership, before inserting anything (Fase 5, item 9): a
        // selected file that exists in the destination and is not ours
        // rejects the whole add unless the caller confirmed the overwrite.
        // Magnets have no file list at add time and stay out of this guard.
        if source_type != "magnet" && !overwrite_foreign {
            let collisions = foreign_collisions(&self.store, &destination_dir, &specs, &files)?;
            if !collisions.is_empty() {
                return Err(file_collision_error(&collisions));
            }
        }
        // The persisted total is the sum of the selected files only (item 8);
        // a magnet keeps the probed total, which is all it has.
        let total_bytes = if source_type == "magnet" {
            total_bytes
        } else {
            Some(
                specs
                    .iter()
                    .filter(|spec| spec.selected)
                    .map(|spec| spec.length)
                    .sum(),
            )
        };
        // The indexes the runner will ask librqbit for, as `only_files` when
        // the selection is a strict subset (item 8). Magnets stay unrestricted.
        let selected_indexes: Vec<usize> = specs
            .iter()
            .filter(|spec| spec.selected)
            .map(|spec| spec.file_index as usize)
            .collect();
        let only_files = if source_type == "magnet" {
            None
        } else {
            crate::torrent::only_files_for(&selected_indexes, specs.len())
        };

        let task_id = uuid::Uuid::new_v4().to_string();
        if !destination_dir.exists() {
            std::fs::create_dir_all(&destination_dir).map_err(|err| {
                RpcError::new(
                    1005,
                    "ERR_DESTINATION_UNWRITABLE",
                    format!("cannot create {}: {err}", destination_dir.display()),
                )
            })?;
        }
        let final_path = resolve_unique_path(&destination_dir, name).map_err(|err| {
            RpcError::new(
                1005,
                "ERR_DESTINATION_UNWRITABLE",
                format!("cannot pick file name: {err}"),
            )
        })?;

        let record = DownloadRecord {
            id: task_id.clone(),
            url: url.to_string(),
            final_url: None,
            final_path: final_path.to_string_lossy().into_owned(),
            temp_path: None,
            total_bytes,
            downloaded_bytes: 0,
            status: DownloadStatus::Pending,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            content_type: Some(
                if source_type == "magnet" {
                    "application/x-magnet"
                } else {
                    "application/x-bittorrent"
                }
                .to_string(),
            ),
            expected_checksum: None,
            error_code: None,
            error_message: None,
            retry_count: 0,
            priority: 0,
            queue_name: "main".to_string(),
            download_type: source_type.to_string(),
            created_at: None,
            completed_at: None,
            filename: name.to_string(),
            media_kind: Some(source_type.to_string()),
            media_format: None,
            playlist_title: None,
            playlist_count: None,
            batch_id: None,
            quarantine_path: None,
            postprocess_exit: None,
            postprocess_message: None,
            scheduled_at: None,
            password_required: false,
            category,
            source_url: None,
            refresh_count: 0,
        };

        self.store.insert_download(&record).map_err(store_error)?;
        self.store
            .insert_torrent(
                &task_id,
                if info_hash.is_empty() {
                    "0000000000000000000000000000000000000000"
                } else {
                    info_hash
                },
                url,
                seed_after_complete,
                files.len() as u32,
            )
            .map_err(store_error)?;
        self.store
            .insert_torrent_files(&task_id, &files)
            .map_err(store_error)?;

        self.bus.publish(
            "task_added",
            Some(&task_id),
            json!({
                "task_id": task_id,
                "status": "pending",
                "url": url,
                "destination_dir": destination_dir.to_string_lossy(),
                "final_path": record.final_path,
            }),
        );

        let is_magnet = url.starts_with("magnet:") || segmenta_core::debrid_torrent::is_magnet(url);
        let debrid_account = if settings.torrent_via_debrid && is_magnet {
            Some(self.best_debrid_account_for_torrent()?.ok_or_else(|| {
                RpcError::new(
                    1060,
                    "ERR_DEBRID_UNSUPPORTED",
                    "torrent_via_debrid is active but no supported debrid account is enabled",
                )
            })?)
        } else {
            None
        };

        // One shared librqbit session drives every torrent (or remote debrid runner when active):
        // seeding stays off, so the task ends as soon as the payload is complete or the user cancels it.
        let cancel = Canceller::new();
        let store = Arc::clone(&self.store);
        let bus = Arc::clone(&self.bus);
        let progress = Arc::clone(&self.progress);
        let session_dir = destination_dir.clone();
        let source = url.to_string();
        let id = task_id.clone();
        let path = record.final_path.clone();
        let task_cancel = cancel.clone();
        let sequential = settings.torrent_sequential;
        let file_count = files.len();
        let vpn = vpn_interface(&settings);
        let wake = Arc::clone(&self.scheduler_wake);
        let debrid_http = Arc::clone(&self.debrid_http);
        let download_sink = self.download_sink.clone();
        let torrent_clock = self.torrent_clock.clone();
        let handle = tokio::spawn(async move {
            let mut pipeline = ProgressPipeline::new(
                Arc::clone(&store),
                Arc::clone(&bus),
                Arc::clone(&progress),
                id.clone(),
            );
            let result = async {
                let _ = store.set_status(&id, DownloadStatus::Downloading, None);
                bus.publish(
                    "task_started",
                    Some(&id),
                    json!({ "status": "downloading" }),
                );
                if let Some((provider, token)) = debrid_account {
                    let sink: Arc<dyn crate::debrid_torrent_job::DownloadSink> = match download_sink
                    {
                        Some(sink) => sink,
                        None => Arc::new(ProductionDownloadSink {
                            store: Arc::clone(&store),
                            bus: Arc::clone(&bus),
                            destination_dir: session_dir.clone(),
                        }),
                    };
                    let clock: Arc<dyn crate::debrid_torrent_job::JobClock> = match torrent_clock {
                        Some(clock) => clock,
                        None => Arc::new(crate::debrid_torrent_job::RealClock),
                    };
                    crate::debrid_torrent_job::run_debrid_torrent_job(
                        &*debrid_http,
                        provider,
                        &token,
                        &source,
                        &*sink,
                        &*clock,
                        &task_cancel,
                        // Cleanup is destructive: deleting the remote job before the local
                        // downloads finished leaves the user with neither the files nor the
                        // source. Until completion tracking for these enqueued tasks exists,
                        // the honest answer is "not confirmed", which keeps the remote job.
                        || {
                            Err("local completion is not tracked for remote torrents yet"
                                .to_string())
                        },
                        |job| {
                            pipeline.report(job.progress_pct as u64, Some(100));
                        },
                    )
                    .await
                    .map_err(|err| match err {
                        crate::debrid_torrent_job::DebridTorrentError::Core(debrid_err) => {
                            (debrid_code(&debrid_err), debrid_err.message())
                        }
                        crate::debrid_torrent_job::DebridTorrentError::Cancelled => {
                            (1006, "cancelled".to_string())
                        }
                        crate::debrid_torrent_job::DebridTorrentError::DeadlineExceeded => {
                            (1044, "deadline exceeded".to_string())
                        }
                        crate::debrid_torrent_job::DebridTorrentError::Expired => {
                            (1062, "remote torrent expired".to_string())
                        }
                        other => (1044, other.to_string()),
                    })
                } else {
                    let session = crate::torrent::shared_session(&session_dir, vpn.as_deref())
                        .await
                        .map_err(|err| (1044, err))?;
                    crate::torrent::run_torrent(
                        session,
                        source,
                        task_cancel,
                        sequential,
                        file_count,
                        only_files,
                        |line| {
                            pipeline.report(line.downloaded, Some(line.total));
                        },
                    )
                    .await
                    .map_err(|err| (1044, err))
                }
            }
            .await;
            pipeline.finish();
            match result {
                Ok(()) => {
                    let _ = store.set_status(&id, DownloadStatus::Completed, None);
                    bus.publish(
                        "task_completed",
                        Some(&id),
                        json!({
                            "final_path": path,
                            "total_bytes": null,
                            "checksum_ok": null,
                            "media": false,
                        }),
                    );
                }
                Err((code, message)) => {
                    let cancelled = message == "cancelled";
                    let _ = store.set_status(
                        &id,
                        if cancelled {
                            DownloadStatus::Cancelled
                        } else {
                            DownloadStatus::Failed
                        },
                        if cancelled {
                            None
                        } else {
                            Some((code, message.clone()))
                        },
                    );
                    bus.publish(
                        if cancelled {
                            "task_cancelled"
                        } else {
                            "task_failed"
                        },
                        Some(&id),
                        json!({
                            "error_code": code,
                            "message": message,
                            "retryable": false,
                        }),
                    );
                }
            }
            // The torrent released its queue slot.
            wake.notify_one();
        });
        self.running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                task_id.clone(),
                RunningTask {
                    cancel,
                    handle,
                    // Media and torrent tasks are added to the default queue.
                    queue: "main".to_string(),
                },
            );

        Ok(json!({
            "task_id": task_id,
            "status": "downloading",
            "filename": name,
            "info_hash": info_hash,
            // S11: the effective location of the payload, not just its name.
            "destination_dir": destination_dir.to_string_lossy(),
            "final_path": record.final_path,
        }))
    }

    fn torrent_status(&self, params: Value) -> Result<Value, RpcError> {
        let task_id = params
            .get("task_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| RpcError::invalid_params("task_id parameter is required"))?;
        let record = self
            .store
            .get(task_id)
            .map_err(store_error)?
            .ok_or_else(|| RpcError::task_not_found(task_id))?;
        let torrent = self.store.get_torrent(task_id).map_err(store_error)?;
        let files = self.store.torrent_files(task_id).unwrap_or_default();

        let mut view = serde_json::to_value(self.view(&record, true))
            .map_err(|err| RpcError::internal(err.to_string()))?;
        if let Value::Object(map) = &mut view {
            if let Some(t) = torrent {
                map.insert("info_hash".to_string(), json!(t.info_hash));
                map.insert(
                    "seed_after_complete".to_string(),
                    json!(t.seed_after_complete),
                );
                map.insert("uploaded_bytes".to_string(), json!(t.uploaded_bytes));
                map.insert("peers".to_string(), json!(t.peers));
                map.insert("files_count".to_string(), json!(t.files_count));
            }
            map.insert("files".to_string(), json!(files));
            map.insert(
                "destination_dir".to_string(),
                json!(task_directory(&record.final_path)),
            );
        }
        Ok(view)
    }

    /// Run `yt-dlp` for one media task and report progress on the bus.
    fn start_media_task(
        &self,
        task_id: String,
        plan: crate::media::DownloadPlan,
        tool: PathBuf,
        final_path: PathBuf,
    ) -> Result<(), RpcError> {
        let cancel = Canceller::new();
        let store = Arc::clone(&self.store);
        let bus = Arc::clone(&self.bus);
        let progress = Arc::clone(&self.progress);
        let id = task_id.clone();
        let task_cancel = cancel.clone();
        let wake = Arc::clone(&self.scheduler_wake);
        let handle = tokio::spawn(async move {
            let mut last_downloaded = 0u64;
            let result = crate::media::run_download(&tool, &plan, task_cancel, |line| {
                last_downloaded = last_downloaded.max(line.downloaded);
                let _ = store.update_progress(&id, line.downloaded, line.total);
                progress
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .insert(
                        id.clone(),
                        ProgressSnapshot {
                            downloaded_bytes: line.downloaded,
                            total_bytes: line.total,
                            speed_bps: line.speed,
                            eta_seconds: line.eta,
                            segments: Vec::new(),
                        },
                    );
                bus.publish(
                    "task_progress",
                    Some(&id),
                    json!({
                        "downloaded_bytes": line.downloaded,
                        "total_bytes": line.total,
                        "speed_bps": line.speed,
                        "eta_seconds": line.eta,
                        "segments": [],
                    }),
                );
            })
            .await;
            match result {
                Ok(()) => {
                    // The finished file is the authority: a completed task never reports
                    // 0 bytes just because yt-dlp did not print a parseable progress line.
                    let produced = crate::media::output_size(&final_path);
                    let total = produced
                        .or(Some(last_downloaded))
                        .filter(|bytes| *bytes > 0);
                    if let Some(bytes) = total {
                        let _ = store.update_progress(&id, bytes, Some(bytes));
                    }
                    let _ = store.set_status(&id, DownloadStatus::Completed, None);
                    progress
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .remove(&id);
                    progress
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .remove(&id);
                    bus.publish(
                        "task_completed",
                        Some(&id),
                        json!({
                            "final_path": final_path.to_string_lossy(),
                            "total_bytes": total,
                            "checksum_ok": null,
                            "media": true,
                        }),
                    );
                }
                Err(error) => {
                    let _ = store.set_status(
                        &id,
                        DownloadStatus::Failed,
                        Some((error.code, error.message.clone())),
                    );
                    progress
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .remove(&id);
                    bus.publish(
                        "task_failed",
                        Some(&id),
                        json!({
                            "error_code": error.code,
                            "message": error.message,
                            "retryable": false,
                        }),
                    );
                }
            }
            // The media task released its queue slot.
            wake.notify_one();
        });
        self.running
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .insert(
                task_id,
                RunningTask {
                    cancel,
                    handle,
                    // Media tasks are added to the default queue.
                    queue: "main".to_string(),
                },
            );
        Ok(())
    }
}

impl RpcHandler for Manager {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> BoxFuture<'a, Result<Value, RpcError>> {
        Box::pin(async move {
            let parse = |params: Option<Value>| -> Result<Value, RpcError> {
                Ok(params.unwrap_or_else(|| json!({})))
            };
            match method {
                "system.hello" => Ok(hello_result(crate::DAEMON_VERSION)),
                "system.status" => Ok(self.system_status()),
                "system.shutdown" => {
                    // Collect first: the guard must not live across an await.
                    let tasks: Vec<RunningTask> = {
                        let mut running =
                            self.running.lock().unwrap_or_else(|err| err.into_inner());
                        running.drain().map(|(_, task)| task).collect()
                    };
                    for task in tasks {
                        task.cancel.cancel();
                        let _ = task.handle.await;
                    }
                    let _ = self.shutdown.send(true);
                    Ok(json!({ "shutting_down": true }))
                }
                "download.add" => {
                    let parsed: AddDownloadParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.add_download(parsed).await
                }
                "download.list" => {
                    let parsed: ListParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.list_downloads(parsed)
                }
                "download.status" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.status_download(&parsed.task_id)
                }
                "download.extract_password" => {
                    let parsed: ExtractPasswordParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.extract_password(parsed).await
                }
                "download.pause" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.pause_task(&parsed.task_id).await
                }
                // The GUI pastes a block of text and renders what the daemon would queue;
                // the rules live in core, so there is one answer, not two.
                "grabber.preview" => {
                    let text = params
                        .and_then(|value| {
                            value
                                .get("text")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    let plan = segmenta_core::links::plan(&text);
                    serde_json::to_value(plan).map_err(|err| RpcError::internal(err.to_string()))
                }
                "site_rule.list" => self.site_rule_list(),
                "site_rule.upsert" => {
                    let parsed: SiteRuleParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.site_rule_upsert(parsed)
                }
                "site_rule.remove" => {
                    let parsed: SiteRuleIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.site_rule_remove(&parsed.id)
                }
                "download.keep" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.keep_task(&parsed.task_id)
                }
                "download.resume" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.resume_task(&parsed.task_id)
                }
                "download.refresh" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.refresh_task(&parsed.task_id).await
                }
                "download.cancel" => {
                    let parsed: CancelParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.cancel_task(parsed).await
                }
                "download.delete" => {
                    let parsed: DeleteParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.delete_task(parsed).await
                }
                "package.list" => {
                    let _ = parse(params)?;
                    let packages: Vec<Value> = self
                        .store
                        .packages()
                        .map_err(store_error)?
                        .into_iter()
                        .map(|package| {
                            json!({
                                "package_id": package.id,
                                "name": package.name,
                                "source": package.source,
                                "source_ref": package.source_ref,
                                "created_at": package.created_at,
                                "downloads": package.downloads,
                            })
                        })
                        .collect();
                    Ok(Value::Array(packages))
                }
                "package.create" => {
                    let parsed: PackageCreateParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    let package_id = uuid::Uuid::new_v4().to_string();
                    self.store
                        .create_package(
                            &package_id,
                            &parsed.name,
                            parsed.source.as_deref().unwrap_or("manual"),
                            parsed.source_ref.as_deref(),
                        )
                        .map_err(|err| match err {
                            StoreError::Invalid(message) => RpcError::invalid_params(message),
                            other => store_error(other),
                        })?;
                    Ok(json!({ "package_id": package_id }))
                }
                "package.rename" => {
                    let parsed: PackageRenameParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    let renamed = self
                        .store
                        .rename_package(&parsed.package_id, &parsed.name)
                        .map_err(|err| match err {
                            StoreError::Invalid(message) => RpcError::invalid_params(message),
                            other => store_error(other),
                        })?;
                    if !renamed {
                        return Err(package_not_found(&parsed.package_id));
                    }
                    Ok(json!({ "package_id": parsed.package_id }))
                }
                "package.delete" => {
                    // Deleting a package only regroups: its downloads stay alive.
                    let parsed: PackageIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    if !self
                        .store
                        .delete_package(&parsed.package_id)
                        .map_err(store_error)?
                    {
                        return Err(package_not_found(&parsed.package_id));
                    }
                    Ok(json!({ "package_id": parsed.package_id, "deleted": true }))
                }
                "package.assign" => {
                    let parsed: PackageAssignParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    if !self
                        .store
                        .assign_package(&parsed.package_id, &parsed.task_id)
                        .map_err(store_error)?
                    {
                        return Err(RpcError::task_not_found(&parsed.task_id));
                    }
                    Ok(json!({
                        "package_id": parsed.package_id,
                        "task_id": parsed.task_id,
                        "assigned": true,
                    }))
                }
                "package.pause" => {
                    let parsed: PackageIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.package_pause(&parsed.package_id).await
                }
                "package.resume" => {
                    let parsed: PackageIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.package_resume(&parsed.package_id)
                }
                "package.cancel" => {
                    let parsed: PackageIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.package_cancel(&parsed.package_id).await
                }
                "stats.summary" => {
                    let _ = parse(params)?;
                    let summary = self.store.stats_summary().map_err(store_error)?;
                    Ok(serde_json::to_value(summary).expect("stats summary serializes"))
                }
                "rss.feed.list" => {
                    let _ = parse(params)?;
                    let feeds: Vec<Value> = self
                        .store
                        .rss_feeds()
                        .map_err(store_error)?
                        .into_iter()
                        .map(|feed| {
                            json!({
                                "feed_id": feed.id,
                                "url": feed.url,
                                "name": feed.name,
                                "filter": feed.filter_regex,
                                "destination": feed.destination,
                                "interval_minutes": feed.check_interval_mins,
                                "last_checked_at": feed.last_checked_at,
                                "last_error": feed.last_error,
                                "last_error_at": feed.last_error_at,
                            })
                        })
                        .collect();
                    Ok(Value::Array(feeds))
                }
                "rss.feed.add" => {
                    let parsed: RssFeedAddParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.rss_feed_add(parsed)
                }
                "rss.feed.update" => {
                    let parsed: RssFeedUpdateParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.rss_feed_update(parsed)
                }
                "rss.feed.remove" => {
                    let parsed: RssFeedIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    if !self
                        .store
                        .remove_rss_feed(&parsed.feed_id)
                        .map_err(store_error)?
                    {
                        return Err(RpcError::invalid_params("unknown feed"));
                    }
                    Ok(json!({ "feed_id": parsed.feed_id, "removed": true }))
                }
                "rss.check_now" => {
                    let parsed: RssCheckParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.rss_check_now(parsed.feed_id.as_deref()).await
                }
                "vpn.status" => {
                    let _ = parse(params)?;
                    let settings = self.settings();
                    let interface = settings.vpn_interface.trim().to_string();
                    let state = if interface.is_empty() {
                        "none"
                    } else {
                        match segmenta_core::netguard::ensure_up(&interface) {
                            Ok(()) => "active",
                            Err(segmenta_core::netguard::InterfaceProblem::Missing) => "missing",
                            Err(segmenta_core::netguard::InterfaceProblem::Down) => "down",
                            Err(segmenta_core::netguard::InterfaceProblem::InvalidName) => {
                                "invalid"
                            }
                        }
                    };
                    Ok(json!({
                        "configured": !interface.is_empty(),
                        "interface": interface,
                        "state": state,
                    }))
                }
                "remote.status" => {
                    let _ = parse(params)?;
                    let settings = self.settings();
                    // The fingerprint is what the user compares on both screens, so it is
                    // part of the status and not a detail of the dialog.
                    let fingerprint = crate::remote_tls::RemoteTls::ensure(&crate::data_dir())
                        .map(|tls| tls.fingerprint().to_string())
                        .ok();
                    let devices = self
                        .store
                        .remote_devices()
                        .map(|rows| rows.len())
                        .unwrap_or(0);
                    Ok(json!({
                        "enabled": settings.remote_enabled,
                        "port": settings.remote_port,
                        "bind": settings.remote_bind,
                        "scheme": "https",
                        "fingerprint": fingerprint,
                        "devices": devices,
                        "paired": self
                            .secrets
                            .lookup(crate::remote::TOKEN_ALIAS)
                            .ok()
                            .flatten()
                            .is_some(),
                    }))
                }
                "remote.enable" => {
                    let parsed: RemoteEnableParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.remote_enable(parsed)
                }
                "remote.revoke" => {
                    let _ = parse(params)?;
                    self.remote_revoke()
                }
                // Paired devices: list, revoke one, and pair a new one with a short code.
                "remote.devices" => {
                    let _ = parse(params)?;
                    let devices = self.store.remote_devices().map_err(store_error)?;
                    let rows: Vec<Value> = devices
                        .into_iter()
                        .map(|device| {
                            json!({
                                "id": device.id,
                                "name": device.name,
                                "paired_at": device.paired_at,
                                "last_seen_at": device.last_seen_at,
                            })
                        })
                        .collect();
                    Ok(Value::Array(rows))
                }
                "remote.pair.code" => {
                    let name = params
                        .and_then(|value| {
                            value
                                .get("name")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| "phone".to_string());
                    let code = self.pair_issue(&name);
                    Ok(json!({ "code": code, "name": name, "expires_in_secs": 600 }))
                }
                "remote.device.revoke" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    let removed = self
                        .store
                        .remove_remote_device(&parsed.task_id)
                        .map_err(store_error)?;
                    Ok(json!({ "id": parsed.task_id, "removed": removed }))
                }
                "gallery.status" => {
                    let _ = parse(params)?;
                    let tool = crate::gallery::detect(&crate::gallery::search_path());
                    Ok(json!({
                        "tool": crate::gallery::BINARY_NAME,
                        "available": tool.is_some(),
                    }))
                }
                "gallery.add" => {
                    let parsed: GalleryAddParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.gallery_add(parsed).await
                }
                "debrid.accounts" => {
                    let _ = parse(params)?;
                    let rows: Vec<Value> = self
                        .store
                        .debrid_accounts()
                        .map_err(store_error)?
                        .into_iter()
                        .map(|account| {
                            json!({
                                "id": account.id,
                                "provider": account.provider,
                                "label": account.label,
                                "priority": account.priority,
                                "enabled": account.enabled,
                            })
                        })
                        .collect();
                    Ok(Value::Array(rows))
                }
                "debrid.account.add" => {
                    let provider = params
                        .as_ref()
                        .and_then(|value| value.get("provider"))
                        .and_then(|value| value.as_str())
                        .and_then(segmenta_core::debrid::Provider::parse)
                        .ok_or_else(|| RpcError::invalid_params("unknown debrid provider"))?;
                    let token = params
                        .as_ref()
                        .and_then(|value| value.get("token"))
                        .and_then(|value| value.as_str())
                        .unwrap_or_default();
                    if token.trim().is_empty() {
                        return Err(RpcError::invalid_params("the token cannot be empty"));
                    }
                    let label = params
                        .as_ref()
                        .and_then(|value| value.get("label"))
                        .and_then(|value| value.as_str())
                        .filter(|label| !label.trim().is_empty())
                        .unwrap_or_else(|| provider.as_str())
                        .to_string();
                    let priority = params
                        .as_ref()
                        .and_then(|value| value.get("priority"))
                        .and_then(|value| value.as_i64())
                        .unwrap_or(100);
                    let id = params
                        .as_ref()
                        .and_then(|value| value.get("id"))
                        .and_then(|value| value.as_str())
                        .filter(|id| !id.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    // The token lives in the keyring under its own alias, never in the row.
                    let alias = format!("debrid:{id}");
                    self.secrets
                        .store(&alias, token.trim())
                        .map_err(|err| RpcError::internal(err.to_string()))?;
                    self.store
                        .upsert_debrid_account(&crate::store::DebridAccountRecord {
                            id: id.clone(),
                            provider: provider.as_str().to_string(),
                            label,
                            priority,
                            enabled: true,
                        })
                        .map_err(store_error)?;
                    Ok(json!({ "id": id }))
                }
                "debrid.account.remove" => {
                    let id = params
                        .as_ref()
                        .and_then(|value| value.get("id"))
                        .and_then(|value| value.as_str())
                        .ok_or_else(|| RpcError::invalid_params("missing account id"))?
                        .to_string();
                    let _ = self.secrets.delete(&format!("debrid:{id}"));
                    let removed = self.store.remove_debrid_account(&id).map_err(store_error)?;
                    Ok(json!({ "id": id, "removed": removed }))
                }
                "debrid.status" => {
                    let _ = parse(params)?;
                    Ok(self.debrid_status())
                }
                "debrid.token.set" => {
                    let parsed: DebridTokenParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.debrid_store_token(parsed)
                }
                "debrid.token.clear" => {
                    let parsed: DebridTokenParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.debrid_clear_token(&parsed.provider)
                }
                "debrid.resolve" => {
                    let parsed: DebridResolveParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.debrid_resolve(&parsed.link, parsed.direct).await
                }
                "download.clean_completed" => {
                    // `{}` is the whole contract: no filter, no file deletion.
                    let _ = parse(params)?;
                    self.clean_completed()
                }
                "download.delete_many" => {
                    let parsed: DeleteManyParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.delete_many(parsed).await
                }
                "system.open" => {
                    let parsed: TaskIdParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.store
                        .get(&parsed.task_id)
                        .map_err(store_error)?
                        .ok_or_else(|| RpcError::task_not_found(&parsed.task_id))?;
                    let gui = open_in_gui(&parsed.task_id)?;
                    Ok(json!({
                        "opened": true,
                        "task_id": parsed.task_id,
                        "gui_path": gui.to_string_lossy(),
                    }))
                }
                "extension.status" => {
                    let browsers = crate::browsers::detect();
                    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default());
                    let config_home = std::env::var("XDG_CONFIG_HOME")
                        .ok()
                        .filter(|value| !value.is_empty())
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|| home.join(".config"));
                    Ok(json!({
                        "extension_id": crate::browsers::CHROMIUM_EXTENSION_ID,
                        "firefox_extension_id": crate::browsers::FIREFOX_EXTENSION_ID,
                        "host_path": crate::browsers::HOST_PATH,
                        "extension_version": env!("CARGO_PKG_VERSION"),
                        "shipped_archives": {
                            "chromium": crate::browsers::shipped_archive_path("chromium").map(|p| p.to_string_lossy().into_owned()),
                            "firefox": crate::browsers::shipped_archive_path("firefox").map(|p| p.to_string_lossy().into_owned()),
                        },
                        "browsers": browsers
                            .iter()
                            .map(|browser| {
                                crate::browsers::browser_status_json(browser, &home, &config_home)
                            })
                            .collect::<Vec<_>>(),
                    }))
                }
                "extension.prepare" => {
                    let params_obj: Value = parse(params)?;
                    let family = params_obj
                        .get("family")
                        .and_then(Value::as_str)
                        .unwrap_or("all");
                    let prepared = crate::browsers::prepare_extension(family)
                        .map_err(|err| RpcError::new(1051, "ERR_EXTENSION_PREPARE", err))?;
                    Ok(json!({
                        "prepared": prepared.into_iter().map(|(fam, path)| json!({
                            "family": fam,
                            "path": path.to_string_lossy(),
                        })).collect::<Vec<_>>()
                    }))
                }
                "extension.open" => {
                    let params_obj: Value = parse(params)?;
                    let browser_id = params_obj
                        .get("browser_id")
                        .or_else(|| params_obj.get("browser"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| RpcError::invalid_params("missing browser_id"))?;
                    crate::browsers::open_browser(browser_id)
                        .map_err(|err| RpcError::new(1052, "ERR_EXTENSION_OPEN", err))?;
                    Ok(json!({ "opened": true, "browser_id": browser_id }))
                }
                "extension.install-native" => {
                    let home = std::env::var("HOME").unwrap_or_default();
                    if home.is_empty() {
                        return Err(RpcError::new(1050, "ERR_NO_HOME", "HOME is not set"));
                    }
                    let mut installed = Vec::new();
                    let mut errors = Vec::new();
                    for browser in crate::browsers::detect() {
                        if browser.command.is_none() {
                            continue;
                        }
                        match crate::browsers::install_user_manifest(
                            &browser,
                            std::path::Path::new(&home),
                        ) {
                            Ok(path) => installed.push(json!({
                                "id": browser.id,
                                "path": path.to_string_lossy(),
                            })),
                            Err(message) => errors.push(json!({
                                "id": browser.id,
                                "message": message,
                            })),
                        }
                    }
                    Ok(json!({ "installed": installed, "errors": errors }))
                }
                "media.probe" => {
                    let parsed: MediaProbeParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.media_probe(parsed).await
                }
                "media.add" => {
                    let parsed: MediaAddParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.media_add(parsed).await
                }
                "media.status" => {
                    let parsed: MediaStatusParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.media_status(parsed)
                }
                "torrent.probe" => {
                    let parsed = parse(params)?;
                    self.torrent_probe(parsed).await
                }
                "torrent.add" => {
                    let parsed = parse(params)?;
                    self.torrent_add(parsed).await
                }
                "torrent.status" => {
                    let parsed = parse(params)?;
                    self.torrent_status(parsed)
                }
                "site_login.list" => self.site_login_list(),
                "site_login.set" => {
                    let parsed: SiteLoginSetParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.site_login_set(parsed)
                }
                "site_login.remove" => {
                    let parsed: SiteLoginOriginParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.site_login_remove(parsed)
                }
                "settings.get" => self.settings_get(),
                "settings.update" => self.settings_update(params),
                "update.status" => self.update_status(),
                "update.check_now" => self.update_check_now().await,
                "update.apply" => self.update_apply(),
                "update.postpone" => self.update_postpone(params),
                "update.skip" => self.update_skip(params),
                "queue.list" => self.queues(),
                "queue.create" => {
                    let parsed: QueueCreateParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.create_queue(parsed)
                }
                "queue.remove" => {
                    let parsed: QueueRemoveParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.remove_queue(parsed)
                }
                "queue.schedule" => {
                    let parsed: QueueScheduleParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.schedule_queue(parsed)
                }
                "archive.check" => {
                    let parsed: ArchiveCheckParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.archive_check(parsed).await
                }
                "archive.repair" => {
                    let parsed: ArchiveRepairParams = serde_json::from_value(parse(params)?)
                        .map_err(|err| RpcError::invalid_params(err.to_string()))?;
                    self.archive_repair(parsed).await
                }
                other => Err(RpcError::method_not_found(other)),
            }
        })
    }
}

/// Planner helper kept public for the daemon tests.
pub fn planned_segments(total: u64, connections: u32) -> Vec<planner::SegmentRange> {
    planner::initial_segments(total, connections)
}

/// Whether `path` is a regular file this user can execute.
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// GUI binary used by `system.open`.
///
/// `SEGMENTA_GUI` wins so a development build or a test can point at another
/// binary; otherwise the GUI is expected next to the daemon, which is where the
/// package installs both.
fn gui_binary() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("SEGMENTA_GUI") {
        let path = PathBuf::from(value);
        return is_executable(&path).then_some(path);
    }
    let current = std::env::current_exe().ok()?;
    let sibling = current.parent()?.join("segmenta-gui");
    is_executable(&sibling).then_some(sibling)
}

/// Brings the GUI forward with one task focused.
///
/// The argv is fixed and no shell is involved, so a task id can never turn into
/// a command. The child is reaped by a detached thread: the daemon outlives the
/// GUI and must not accumulate zombies.
fn open_in_gui(task_id: &str) -> Result<PathBuf, RpcError> {
    let gui = gui_binary().ok_or_else(|| {
        RpcError::new(
            1053,
            "ERR_GUI_NOT_FOUND",
            "segmenta-gui is not installed next to the daemon",
        )
    })?;
    let mut child = std::process::Command::new(&gui)
        .arg("--show-task")
        .arg(task_id)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| {
            RpcError::new(
                1053,
                "ERR_GUI_NOT_FOUND",
                format!("cannot run {}: {err}", gui.display()),
            )
        })?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(gui)
}

/// HTTPS client for manifest and fragment downloads.
fn media_http_client() -> Result<reqwest::Client, RpcError> {
    reqwest::Client::builder()
        .user_agent(concat!("Segmenta/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|err| RpcError::internal(err.to_string()))
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + (doe as i64) - 719468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn unix_to_rfc3339(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let rem = ts.rem_euclid(86400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

fn parse_iso8601_with_tz(s: &str) -> Result<String, String> {
    if s.len() < 17 {
        return Err("string too short for ISO-8601 with timezone".to_string());
    }
    let chars: Vec<char> = s.chars().collect();
    if chars[4] != '-' || chars[7] != '-' {
        return Err("expected YYYY-MM-DD date prefix".to_string());
    }
    let year: i64 = s[0..4].parse().map_err(|_| "invalid year".to_string())?;
    let month: u32 = s[5..7].parse().map_err(|_| "invalid month".to_string())?;
    let day: u32 = s[8..10].parse().map_err(|_| "invalid day".to_string())?;
    if !(1..=12).contains(&month) {
        return Err(format!("month {month} must be between 1 and 12"));
    }
    let max_days = days_in_month(year, month);
    if !(1..=max_days).contains(&day) {
        return Err(format!(
            "day {day} invalid for month {month} (max {max_days})"
        ));
    }

    let sep = chars[10];
    if sep != 'T' && sep != 't' && sep != ' ' {
        return Err("expected 'T' or space separator between date and time".to_string());
    }

    let rest = &s[11..];
    let tz_idx = rest
        .find(['Z', 'z', '+', '-'])
        .ok_or_else(|| "missing timezone (expected 'Z' or +/- offset)".to_string())?;

    let time_part = &rest[..tz_idx];
    let tz_part = &rest[tz_idx..];

    let time_subparts: Vec<&str> = time_part.split(':').collect();
    if time_subparts.len() < 2 {
        return Err("time must contain at least HH:MM".to_string());
    }
    let hour: u32 = time_subparts[0]
        .parse()
        .map_err(|_| "invalid hour".to_string())?;
    if hour > 23 {
        return Err("hour must be 00-23".to_string());
    }
    let minute: u32 = time_subparts[1]
        .parse()
        .map_err(|_| "invalid minute".to_string())?;
    if minute > 59 {
        return Err("minute must be 00-59".to_string());
    }
    let second: u32 = if time_subparts.len() >= 3 {
        let sec_str = time_subparts[2].split('.').next().unwrap_or("0");
        let sec: u32 = sec_str.parse().map_err(|_| "invalid second".to_string())?;
        if sec > 60 {
            return Err("second must be 00-60".to_string());
        }
        sec
    } else {
        0
    };

    let offset_seconds: i64 = if tz_part.starts_with('Z') || tz_part.starts_with('z') {
        if tz_part.len() != 1 {
            return Err("unexpected characters after 'Z'".to_string());
        }
        0
    } else if tz_part.starts_with('+') || tz_part.starts_with('-') {
        let sign = if tz_part.starts_with('+') { 1 } else { -1 };
        let offset_str = &tz_part[1..];
        let (tz_h, tz_m) = if let Some((h_str, m_str)) = offset_str.split_once(':') {
            let h: u32 = h_str
                .parse()
                .map_err(|_| "invalid timezone hour".to_string())?;
            let m: u32 = m_str
                .parse()
                .map_err(|_| "invalid timezone minute".to_string())?;
            (h, m)
        } else if offset_str.len() == 4 {
            let h: u32 = offset_str[..2]
                .parse()
                .map_err(|_| "invalid timezone hour".to_string())?;
            let m: u32 = offset_str[2..]
                .parse()
                .map_err(|_| "invalid timezone minute".to_string())?;
            (h, m)
        } else if offset_str.len() == 2 {
            let h: u32 = offset_str
                .parse()
                .map_err(|_| "invalid timezone hour".to_string())?;
            (h, 0)
        } else {
            return Err(
                "invalid timezone offset format (expected +/-HH:MM or +/-HHMM)".to_string(),
            );
        };
        if tz_h > 23 || tz_m > 59 {
            return Err("timezone offset out of range".to_string());
        }
        (tz_h as i64 * 3600 + tz_m as i64 * 60) * sign
    } else {
        return Err("invalid timezone indicator".to_string());
    };

    let days = days_from_civil(year, month, day);
    let local_seconds = days * 86400 + hour as i64 * 3600 + minute as i64 * 60 + second as i64;
    let utc_seconds = local_seconds - offset_seconds;
    Ok(unix_to_rfc3339(utc_seconds))
}

pub fn normalize_scheduled_at(raw: &str, clock: &dyn Clock) -> Result<String, RpcError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(RpcError::new(
            1004,
            "ERR_INVALID_PARAMS",
            "scheduled_at cannot be empty; expected ISO-8601 with timezone (e.g. 2026-11-16T21:30:00Z) or HH:MM (e.g. 21:30)",
        ));
    }

    if !s.contains('-')
        && !s.contains('T')
        && !s.contains(' ')
        && !s.to_ascii_lowercase().contains('z')
    {
        if let Some((h_str, m_str)) = s.split_once(':') {
            if let (Ok(h), Ok(m)) = (h_str.parse::<u32>(), m_str.parse::<u32>()) {
                if h < 24 && m < 60 {
                    let now = clock.now_unix();
                    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
                    unsafe {
                        libc::localtime_r(&now, &mut tm);
                    }
                    if h < tm.tm_hour as u32 || (h == tm.tm_hour as u32 && m <= tm.tm_min as u32) {
                        tm.tm_mday += 1;
                    }
                    tm.tm_hour = h as i32;
                    tm.tm_min = m as i32;
                    tm.tm_sec = 0;
                    tm.tm_isdst = -1;
                    let target_unix = unsafe { libc::mktime(&mut tm) };
                    if target_unix == -1 {
                        return Err(RpcError::new(
                            1004,
                            "ERR_INVALID_PARAMS",
                            "cannot convert local time to timestamp",
                        ));
                    }
                    return Ok(unix_to_rfc3339(target_unix as i64));
                }
            }
            return Err(RpcError::new(
                1004,
                "ERR_INVALID_PARAMS",
                "invalid HH:MM; hour must be 00-23 and minute 00-59",
            ));
        }
    }

    parse_iso8601_with_tz(s).map_err(|msg| {
        RpcError::new(
            1004,
            "ERR_INVALID_PARAMS",
            format!("invalid scheduled_at: {msg}; expected ISO-8601 with timezone (e.g. 2026-11-16T21:30:00Z) or HH:MM (e.g. 21:30)"),
        )
    })
}

#[cfg(test)]
mod settings_race_tests {
    use super::*;
    use segmenta_core::testserver::{RangeServer, ServerConfig};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn global_speed_limit_concurrent_settings_follow_persistence_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("test.db")).unwrap());
        store
            .update_settings(
                json!({
                    "allow_local_downloads": true,
                    "download_dir": dir.path().join("downloads")
                })
                .as_object()
                .unwrap(),
            )
            .unwrap();
        let secrets = Arc::from(crate::secrets::open_with(dir.path(), None).unwrap());
        let (shutdown, _) = watch::channel(false);
        let mut manager = Manager::new(store.clone(), secrets, Arc::new(EventBus::new()), shutdown);
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let first = AtomicBool::new(true);
        manager.after_settings_persist = Some(Arc::new(move || {
            if first.swap(false, Ordering::SeqCst) {
                entered_tx.lock().unwrap().take().unwrap().send(()).unwrap();
                release_rx.lock().unwrap().recv().unwrap();
            }
        }));
        let manager = Arc::new(manager);
        let a_manager = manager.clone();
        let a = tokio::spawn(async move {
            a_manager
                .call(
                    "settings.update",
                    Some(json!({"global_speed_limit_bps": 1})),
                )
                .await
                .unwrap()
        });
        tokio::time::timeout(Duration::from_secs(5), entered_rx)
            .await
            .unwrap()
            .unwrap();
        let b_manager = manager.clone();
        let mut b = tokio::spawn(async move {
            b_manager
                .call(
                    "settings.update",
                    Some(json!({"global_speed_limit_bps": null})),
                )
                .await
                .unwrap()
        });
        // If B can finish while A is paused after its commit, the old code applies A's
        // stale snapshot last. A serialized implementation holds B until release.
        let early_b = tokio::time::timeout(Duration::from_secs(1), &mut b).await;
        release_tx.send(()).unwrap();
        a.await.unwrap();
        if early_b.is_err() {
            b.await.unwrap();
        }
        assert_eq!(store.settings().unwrap().global_speed_limit_bps, None);
        let settings = manager.call("settings.get", None).await.unwrap();
        assert_eq!(settings["global_speed_limit_bps"], Value::Null);

        let body = vec![42; 64 * 1024];
        let server = RangeServer::start(ServerConfig {
            body: body.clone(),
            ..ServerConfig::default()
        })
        .await;
        let added = manager
            .call(
                "download.add",
                Some(json!({
                    "url": server.url().to_string(), "filename": "race.bin", "connections": 1
                })),
            )
            .await
            .unwrap();
        let id = added["task_id"].as_str().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = manager
                    .call("download.status", Some(json!({"task_id": id})))
                    .await
                    .unwrap();
                assert_ne!(status["status"], "failed", "{status}");
                if status["status"] == "completed" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("persisted unlimited setting must reach HTTP worker");
        assert_eq!(
            std::fs::read(dir.path().join("downloads/race.bin")).unwrap(),
            body
        );
        server.shutdown().await;
    }
}
