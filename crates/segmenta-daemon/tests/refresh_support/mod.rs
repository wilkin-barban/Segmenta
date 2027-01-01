//! Fase 5, item 2: link refresh (`download.refresh` and the automatic path).
//!
//! Hermetic: the Debrid provider is the injected fake, the download servers
//! are local test servers, and the store/secrets live in a temp dir. The
//! real database and daemon are never touched.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use segmenta_core::debrid::{DebridError, DebridHttp, DebridRequest};
use segmenta_daemon::events::EventBus;
use segmenta_daemon::ipc::RpcHandler;
use segmenta_daemon::manager::Manager;
use segmenta_daemon::secrets::{FileSecretStore, SecretStore};
use segmenta_daemon::store::{DownloadRecord, DownloadStatus, Store};
use serde_json::{json, Value};
use tokio::sync::watch;

/// Debrid fake: answers by provider host, answers can be replaced mid-test
/// (a link "expires" and the provider then hands out a different one).
pub struct Mock {
    answers: Mutex<HashMap<String, (u16, String)>>,
    calls: AtomicUsize,
}

impl Mock {
    pub fn new() -> Arc<Mock> {
        Arc::new(Mock {
            answers: Mutex::new(HashMap::new()),
            calls: AtomicUsize::new(0),
        })
    }

    pub fn set(&self, host: &str, status: u16, body: &str) {
        self.answers
            .lock()
            .unwrap()
            .insert(host.to_string(), (status, body.to_string()));
    }

    #[allow(dead_code)]
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl DebridHttp for Mock {
    async fn send(&self, request: &DebridRequest) -> Result<(u16, String), DebridError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let host = request
            .url
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .unwrap_or_default()
            .to_string();
        Ok(self
            .answers
            .lock()
            .unwrap()
            .get(&host)
            .cloned()
            .unwrap_or((404, String::new())))
    }
}

pub struct Harness {
    pub manager: Arc<Manager>,
    pub store: Arc<Store>,
    pub dir: tempfile::TempDir,
}

pub fn harness(mock: Arc<Mock>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("segmenta.db")).unwrap());
    let secrets: Arc<dyn SecretStore> =
        Arc::new(FileSecretStore::open(&dir.path().join("secrets.json")).unwrap());
    let (shutdown, _rx) = watch::channel(false);
    let manager = Manager::new(
        Arc::clone(&store),
        secrets,
        Arc::new(EventBus::new()),
        shutdown,
    )
    .with_debrid_http(mock);
    Harness {
        manager: Arc::new(manager),
        store,
        dir,
    }
}

pub async fn call(
    manager: &Arc<Manager>,
    method: &str,
    params: Value,
) -> Result<Value, (i64, String)> {
    manager
        .call(method, Some(params))
        .await
        .map_err(|err| (err.code, err.message))
}

pub async fn configure(h: &Harness) {
    call(
        &h.manager,
        "settings.update",
        json!({
            "allow_local_downloads": true,
            "download_dir": h.dir.path().join("downloads"),
            "max_connections": 1,
        }),
    )
    .await
    .unwrap();
}

pub async fn add_account(h: &Harness) {
    call(
        &h.manager,
        "debrid.account.add",
        json!({ "provider": "realdebrid", "token": "t1", "id": "a" }),
    )
    .await
    .unwrap();
}

pub fn record(
    id: &str,
    status: DownloadStatus,
    url: &str,
    dir: &std::path::Path,
) -> DownloadRecord {
    DownloadRecord {
        id: id.to_string(),
        url: url.to_string(),
        final_url: None,
        final_path: dir.join(format!("{id}.bin")).to_string_lossy().into_owned(),
        temp_path: None,
        total_bytes: None,
        downloaded_bytes: 0,
        status,
        supports_ranges: true,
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
        filename: format!("{id}.bin"),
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
    }
}

pub async fn wait_for(
    store: &Arc<Store>,
    id: &str,
    timeout: Duration,
    mut pred: impl FnMut(&DownloadRecord) -> bool,
) -> DownloadRecord {
    let start = std::time::Instant::now();
    loop {
        let record = store.get(id).unwrap().unwrap();
        if pred(&record) {
            return record;
        }
        assert!(
            start.elapsed() < timeout,
            "timed out waiting for task {id}; last status {:?} error {:?}",
            record.status,
            record.error_code
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[allow(dead_code)]
pub fn segment_tuples(store: &Arc<Store>, id: &str) -> Vec<(u32, u64, u64, u64)> {
    store
        .segments(id)
        .unwrap()
        .iter()
        .map(|s| (s.id, s.start, s.end, s.next))
        .collect()
}
