//! Fase 5, items 6+7: the manager flow of the trash policy and the
//! extraction-password wait: postprocess marking, the dialog RPC and the
//! fate of the original, all hermetic (fake trash binary, file secret store,
//! fixtures built at test time with the system `zip`).

#![allow(clippy::await_holding_lock)]

use segmenta_core::testserver::{RangeServer, ServerConfig};
use segmenta_daemon::events::EventBus;
use segmenta_daemon::extract::{load_extract_passwords, record_extract_password};
use segmenta_daemon::ipc::RpcHandler;
use segmenta_daemon::manager::Manager;
use segmenta_daemon::secrets::{FileSecretStore, SecretStore};
use segmenta_daemon::store::{DownloadRecord, DownloadStatus, Settings, Store};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|err| err.into_inner())
}

/// Write an executable script, via a staging rename so exec never sees a
/// half-written file (ETXTBSY).
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let staging = dir.join(format!("{name}.tmp"));
    std::fs::write(&staging, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&staging, &path).unwrap();
    path
}

/// A fake `gio`: logs its argv and moves the last argument into `trash_dir`.
fn fake_trash(dir: &Path, trash_dir: &Path) -> (PathBuf, PathBuf) {
    let log = dir.join("trash.argv");
    let bin = script(
        dir,
        "fake-gio",
        &format!(
            "printf '%s\\n' \"$@\" >> '{}'\nfor last; do :; done\n/bin/mv -- \"$last\" '{}'",
            log.display(),
            trash_dir.display()
        ),
    );
    (bin, log)
}

fn trash_argv(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// Build an encrypted ZIP with the system `zip` and return its bytes.
fn encrypted_zip_bytes(dir: &Path, password: &str) -> Vec<u8> {
    let work = dir.join("fixture");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("hello.txt"), b"contenido secreto").unwrap();
    let status = std::process::Command::new("zip")
        .args(["-q", "-P", password, "pack.zip", "hello.txt"])
        .current_dir(&work)
        .status()
        .expect("the system zip builds the fixture");
    assert!(status.success(), "zip fixture failed");
    std::fs::read(work.join("pack.zip")).unwrap()
}

/// Build a plain ZIP with the zip crate and return its bytes.
fn plain_zip_bytes() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"contenido plano").unwrap();
        zip.finish().unwrap();
    }
    bytes
}

struct Harness {
    manager: Manager,
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    _bus: Arc<EventBus>,
    _shutdown: watch::Receiver<bool>,
}

fn harness(dir: &Path) -> Harness {
    let store = Arc::new(Store::open(&dir.join("segmenta.db")).unwrap());
    let secrets: Arc<dyn SecretStore> =
        Arc::new(FileSecretStore::open(&dir.join("secrets.json")).unwrap());
    let bus = Arc::new(EventBus::new());
    let (shutdown_tx, shutdown) = watch::channel(false);
    let manager = Manager::new(
        Arc::clone(&store),
        Arc::clone(&secrets),
        Arc::clone(&bus),
        shutdown_tx,
    );
    Harness {
        manager,
        store,
        secrets,
        _bus: bus,
        _shutdown: shutdown,
    }
}

fn record(id: &str, url: &str, final_path: &Path) -> DownloadRecord {
    DownloadRecord {
        id: id.to_string(),
        url: url.to_string(),
        final_url: None,
        final_path: final_path.display().to_string(),
        temp_path: None,
        total_bytes: None,
        downloaded_bytes: 0,
        status: DownloadStatus::Pending,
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
        filename: final_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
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

async fn wait_terminal(h: &Harness, id: &str) -> DownloadStatus {
    let mut status = h.store.get(id).unwrap().unwrap().status;
    for _ in 0..300 {
        if matches!(
            status,
            DownloadStatus::Completed | DownloadStatus::Failed | DownloadStatus::Cancelled
        ) {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        status = h.store.get(id).unwrap().unwrap().status;
    }
    status
}

async fn serve_and_finish(h: &Harness, id: &str, body: Vec<u8>, final_path: &Path) {
    let server = RangeServer::start(ServerConfig {
        body,
        ..ServerConfig::default()
    })
    .await;
    let task = record(id, server.url().as_str(), final_path);
    h.store.insert_download(&task).unwrap();
    assert_eq!(h.manager.start_pending_for_queue("main").unwrap(), 1);
    assert_eq!(wait_terminal(h, id).await, DownloadStatus::Completed);
    server.shutdown().await;
}

async fn configure(h: &Harness, dir: &Path, remove_source: bool) {
    let settings = Settings {
        allow_local_downloads: true,
        download_dir: dir.display().to_string(),
        max_connections: 2,
        extract_archives: true,
        extract_remove_source: remove_source,
        ..Settings::default()
    };
    h.manager
        .call(
            "settings.update",
            Some(serde_json::to_value(&settings).unwrap()),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn waiting_task_rpc_wrong_then_right_password_extracts_and_trashes() {
    let _guard = serial();
    std::env::remove_var("SEGMENTA_EXTRACT_PASSWORD");
    let dir = tempfile::tempdir().unwrap();
    let trash_dir = dir.path().join("trashbin");
    std::fs::create_dir(&trash_dir).unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let (fake_gio, log) = fake_trash(&bin_dir, &trash_dir);
    std::env::set_var("SEGMENTA_TRASH_BIN", &fake_gio);

    let h = harness(dir.path());
    // A remembered password that does not open this archive.
    record_extract_password(&*h.secrets, "wrong-mru").unwrap();
    configure(&h, dir.path(), true).await;

    let archive = dir.path().join("pack.zip");
    let bytes = encrypted_zip_bytes(dir.path(), "secreto1");
    serve_and_finish(&h, "enc-task", bytes.clone(), &archive).await;

    // No candidate opened it: the task completed, the wait is marked, the
    // archive is intact, nothing was extracted and the trash was not touched.
    let stored = h.store.get("enc-task").unwrap().unwrap();
    assert!(stored.password_required, "the wait must be marked");
    assert!(archive.exists(), "the original stays in place");
    assert!(!dir.path().join("hello.txt").exists());
    assert!(trash_argv(&log).is_empty(), "no trash attempt yet");

    // The wait is visible in download.list.
    let list = h
        .manager
        .call("download.list", Some(serde_json::json!({})))
        .await
        .unwrap();
    let row = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["task_id"] == "enc-task")
        .expect("the task is listed");
    assert_eq!(row["password_required"], true);

    // A wrong password from the dialog: typed error 1087, the wait stays.
    let refused = h
        .manager
        .call(
            "download.extract_password",
            Some(serde_json::json!({ "task_id": "enc-task", "password": "nope" })),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, 1087, "{refused:?}");
    assert_eq!(
        refused.data.as_ref().unwrap()["code"],
        "ERR_EXTRACT_PASSWORD"
    );
    assert!(h.store.get("enc-task").unwrap().unwrap().password_required);
    assert!(archive.exists());
    assert!(!dir.path().join("hello.txt").exists());

    // The right password: extraction runs, the password leads the MRU, the
    // wait clears and the original goes to the simulated trash.
    let accepted = h
        .manager
        .call(
            "download.extract_password",
            Some(serde_json::json!({ "task_id": "enc-task", "password": "secreto1" })),
        )
        .await
        .expect("the right password extracts");
    assert_eq!(accepted["extracted"], true);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "contenido secreto"
    );
    assert_eq!(
        load_extract_passwords(&*h.secrets),
        vec!["secreto1".to_string(), "wrong-mru".to_string()],
        "the dialog password leads the MRU"
    );
    assert!(!h.store.get("enc-task").unwrap().unwrap().password_required);
    assert!(!archive.exists(), "the original left its place");
    assert_eq!(
        std::fs::read(trash_dir.join("pack.zip")).unwrap(),
        bytes,
        "the trashed file is the original, byte for byte"
    );
    assert_eq!(
        trash_argv(&log),
        format!("trash\n--\n{}\n", archive.display()),
        "gio trash argv"
    );
    std::env::remove_var("SEGMENTA_TRASH_BIN");
}

#[tokio::test]
async fn postprocess_trashes_the_original_only_when_the_setting_is_on() {
    let _guard = serial();
    std::env::remove_var("SEGMENTA_EXTRACT_PASSWORD");
    let dir = tempfile::tempdir().unwrap();
    let trash_dir = dir.path().join("trashbin");
    std::fs::create_dir(&trash_dir).unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let (fake_gio, log) = fake_trash(&bin_dir, &trash_dir);
    std::env::set_var("SEGMENTA_TRASH_BIN", &fake_gio);

    let h = harness(dir.path());
    configure(&h, dir.path(), true).await;
    let archive = dir.path().join("plain.zip");
    serve_and_finish(&h, "plain-task", plain_zip_bytes(), &archive).await;

    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "contenido plano"
    );
    assert!(!archive.exists(), "the original was trashed");
    assert!(trash_dir.join("plain.zip").exists());
    assert_eq!(
        trash_argv(&log),
        format!("trash\n--\n{}\n", archive.display())
    );
    assert!(
        !h.store
            .get("plain-task")
            .unwrap()
            .unwrap()
            .password_required
    );
    std::env::remove_var("SEGMENTA_TRASH_BIN");
}

#[tokio::test]
async fn postprocess_without_the_setting_never_touches_the_trash() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let trash_dir = dir.path().join("trashbin");
    std::fs::create_dir(&trash_dir).unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let (fake_gio, log) = fake_trash(&bin_dir, &trash_dir);
    std::env::set_var("SEGMENTA_TRASH_BIN", &fake_gio);

    let h = harness(dir.path());
    configure(&h, dir.path(), false).await;
    let archive = dir.path().join("plain.zip");
    serve_and_finish(&h, "kept-task", plain_zip_bytes(), &archive).await;

    assert!(archive.exists(), "without the setting the original stays");
    assert!(trash_argv(&log).is_empty(), "the trash is never attempted");
    std::env::remove_var("SEGMENTA_TRASH_BIN");
}

#[tokio::test]
async fn a_failing_trash_binary_keeps_the_original_and_says_so() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir(&bin_dir).unwrap();
    let failing = script(&bin_dir, "fake-gio", "echo 'trash unavailable' >&2\nexit 3");
    std::env::set_var("SEGMENTA_TRASH_BIN", &failing);

    let h = harness(dir.path());
    configure(&h, dir.path(), true).await;
    let archive = dir.path().join("plain.zip");
    serve_and_finish(&h, "stuck-task", plain_zip_bytes(), &archive).await;

    assert!(archive.exists(), "a failed trash keeps the original");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "contenido plano",
        "the extraction itself succeeded"
    );
    let message = h
        .store
        .get("stuck-task")
        .unwrap()
        .unwrap()
        .postprocess_message
        .unwrap_or_default();
    assert!(
        message.contains("trash") && message.contains("stays in place"),
        "the message must say the original stayed: {message}"
    );
    std::env::remove_var("SEGMENTA_TRASH_BIN");
}
