//! Extraction behaviour: containment, original preservation and graceful degradation.
//!
//! Every test drives a stub extractor, so nothing depends on a real `7z` or `unzip`
//! being installed on the machine that runs the suite.

// These tests mutate process-wide state (PATH and environment) and serialize themselves on
// `SERIAL`. The guard is deliberately held across awaits so no other test in this binary runs
// while a stub answers as an extractor; the lint that flags it is about blocking a shared
// runtime, and a test binary owns its own.
#![allow(clippy::await_holding_lock)]

use segmenta_core::testserver::{RangeServer, ServerConfig};
use segmenta_daemon::events::EventBus;
use segmenta_daemon::extract::{check_archive, extract, is_archive, Extraction, Integrity};
use segmenta_daemon::ipc::RpcHandler;
use segmenta_daemon::manager::Manager;
use segmenta_daemon::secrets::{open_with, SecretStore};
use segmenta_daemon::store::{DownloadRecord, DownloadStatus, Settings, Store};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// Tests that exec a freshly written script must not overlap: a concurrent `fork` in another
/// thread inherits the open write descriptor and the exec fails with ETXTBSY.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|err| err.into_inner())
}

/// Write an executable stub that appends its argv to `log` and then runs `body`.
fn stub(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    let staging = dir.join(format!("{name}.tmp"));
    let log = dir.join(format!("{name}.argv"));
    // Written aside and renamed into place: executing a file that the same process just
    // opened for writing fails with ETXTBSY, which made this suite flaky.
    std::fs::write(
        &staging,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{log}'\n{body}\n",
            log = log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&staging, &path).unwrap();
    path
}

fn argv_of(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(dir.join(format!("{name}.argv"))).unwrap_or_default()
}

/// Stub that answers the listing and extracts `payload` into the `-o` directory.
fn extracting_stub(dir: &Path, listing: &str, payload: &[&str]) -> PathBuf {
    let mut body = String::from("if [ \"$1\" = l ]; then\n");
    // Real `7z l -slt` output: the archive's own path first, then the member separator.
    body.push_str("  printf '%s\\n' 'Path = /absolute/archive.zip'\n");
    body.push_str("  printf '%s\\n' '----------'\n");
    for name in listing.lines() {
        body.push_str(&format!("  printf '%s\\n' 'Path = {name}'\n"));
    }
    body.push_str("  exit 0\nfi\n");
    body.push_str(
        "out='.'\nfor arg in \"$@\"; do case \"$arg\" in -o*) out=\"${arg#-o}\";; esac; done\n",
    );
    for name in payload {
        body.push_str(&format!("printf '%s' payload > \"$out/{name}\"\n"));
    }
    stub(dir, "7z", &body)
}

#[test]
fn recognises_archive_names_only() {
    let _guard = serial();
    assert!(is_archive(Path::new("/tmp/a.zip")));
    assert!(is_archive(Path::new("/tmp/a.7z")));
    assert!(is_archive(Path::new("/tmp/a.part1.rar")));
    assert!(!is_archive(Path::new("/tmp/a.mkv")));
    assert!(!is_archive(Path::new("/tmp/a.zip.txt")));
}

#[test]
fn extracts_into_the_destination_and_preserves_the_source() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let staging = dir.path().join("downloads");
    std::fs::create_dir(&staging).unwrap();
    let archive = staging.join("bundle.zip");
    std::fs::write(&archive, b"archive").unwrap();
    extracting_stub(dir.path(), "safe.txt", &["safe.txt"]);

    let outcome = extract(&archive, None, &[dir.path().to_path_buf()]);

    assert!(
        matches!(outcome, Extraction::Succeeded { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        std::fs::read_to_string(staging.join("safe.txt")).unwrap(),
        "payload"
    );
    assert!(archive.exists(), "the original archive must survive");
    let argv = argv_of(dir.path(), "7z");
    assert!(argv.starts_with("l\n"), "{argv}");
    assert!(argv.contains("\nx\n"), "{argv}");
}

#[test]
fn rejects_parent_traversal_before_extracting_anything() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("evil.zip");
    std::fs::write(&archive, b"archive").unwrap();
    extracting_stub(dir.path(), "../escaped.txt", &["escaped.txt"]);

    let outcome = extract(&archive, None, &[dir.path().to_path_buf()]);

    assert!(
        matches!(outcome, Extraction::Rejected { .. }),
        "{outcome:?}"
    );
    assert!(!dir.path().join("escaped.txt").exists());
    assert!(!dir.path().parent().unwrap().join("escaped.txt").exists());
    let argv = argv_of(dir.path(), "7z");
    assert!(!argv.contains("\nx\n"), "extraction must not run: {argv}");
}

#[test]
fn rejects_absolute_entries() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("absolute.zip");
    std::fs::write(&archive, b"archive").unwrap();
    extracting_stub(dir.path(), "/etc/passwd", &["passwd"]);

    let outcome = extract(&archive, None, &[dir.path().to_path_buf()]);

    assert!(
        matches!(outcome, Extraction::Rejected { .. }),
        "{outcome:?}"
    );
    assert!(!argv_of(dir.path(), "7z").contains("\nx\n"));
}

#[test]
fn degrades_without_an_available_tool() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("bundle.zip");
    std::fs::write(&archive, b"archive").unwrap();
    let empty = tempfile::tempdir().unwrap();

    let outcome = extract(&archive, None, &[empty.path().to_path_buf()]);

    assert!(
        matches!(outcome, Extraction::Unavailable { .. }),
        "{outcome:?}"
    );
    assert!(
        archive.exists(),
        "a missing tool must never delete the source"
    );
}

#[test]
fn extract_never_removes_the_source() {
    // Fase 5, item 6: extract() publishes and returns; the daemon decides the
    // original's fate (trash, never a definitive delete from here).
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("bundle.zip");
    std::fs::write(&archive, b"archive").unwrap();
    extracting_stub(dir.path(), "safe.txt", &["safe.txt"]);

    let outcome = extract(&archive, None, &[dir.path().to_path_buf()]);
    assert!(
        matches!(outcome, Extraction::Succeeded { .. }),
        "{outcome:?}"
    );
    assert!(
        archive.exists(),
        "a successful extraction leaves the source in place"
    );

    let dir_without_7z = tempfile::tempdir().unwrap();
    let archive_failure = dir_without_7z.path().join("bundle.zip");
    std::fs::write(&archive_failure, b"archive").unwrap();
    stub(
        dir_without_7z.path(),
        "7z",
        "if [ \"$1\" = l ]; then printf '%s\\n' '----------' 'Path = safe.txt'; exit 0; fi\nexit 2",
    );
    let failed = extract(
        &archive_failure,
        None,
        &[dir_without_7z.path().to_path_buf()],
    );
    assert!(matches!(failed, Extraction::Failed { .. }), "{failed:?}");
    assert!(
        archive_failure.exists(),
        "a failed extraction must never delete the source"
    );
}

#[test]
fn rejects_a_staged_symlink() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("link.zip");
    std::fs::write(&archive, b"archive").unwrap();
    stub(
        dir.path(),
        "7z",
        "if [ \"$1\" = l ]; then printf '%s\\n' '----------' 'Path = link'; exit 0; fi\nout='.'\nfor arg in \"$@\"; do case \"$arg\" in -o*) out=\"${arg#-o}\";; esac; done\nln -s /etc \"$out/link\"",
    );

    let outcome = extract(&archive, None, &[dir.path().to_path_buf()]);

    assert!(
        matches!(outcome, Extraction::Rejected { .. }),
        "{outcome:?}"
    );
    assert!(!dir.path().join("link").exists());
}

struct Harness {
    manager: Manager,
    store: Arc<Store>,
    _bus: Arc<EventBus>,
    _shutdown: watch::Receiver<bool>,
}

fn harness(dir: &Path) -> Harness {
    let store = Arc::new(Store::open(&dir.join("segmenta.db")).unwrap());
    let secrets: Arc<dyn SecretStore> = Arc::from(open_with(dir, None).unwrap());
    let bus = Arc::new(EventBus::new());
    let (shutdown_tx, shutdown) = watch::channel(false);
    let manager = Manager::new(Arc::clone(&store), secrets, Arc::clone(&bus), shutdown_tx);
    Harness {
        manager,
        store,
        _bus: bus,
        _shutdown: shutdown,
    }
}

fn record(id: &str, url: &str, dir: &Path) -> DownloadRecord {
    DownloadRecord {
        id: id.to_string(),
        url: url.to_string(),
        final_url: None,
        final_path: dir.join(format!("{id}.bin")).display().to_string(),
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

#[test]
fn real_zip_valid_is_ok_and_byte_flipped_is_corrupted_leaving_nothing() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive_path = dir.path().join("test.zip");

    {
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("hello.txt", options).unwrap();
        zip.write_all(b"The quick brown fox jumps over the lazy dog 1234567890")
            .unwrap();
        zip.finish().unwrap();
    }

    let integrity = check_archive(&archive_path, None, &[]);
    assert_eq!(integrity, Integrity::Ok);

    // Assert nothing was extracted into dir
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["test.zip".to_string()]);

    let corrupted_path = dir.path().join("corrupted.zip");
    let mut bytes = std::fs::read(&archive_path).unwrap();
    assert!(bytes.len() > 40);
    bytes[40] ^= 0xff;
    std::fs::write(&corrupted_path, &bytes).unwrap();

    let integrity_corrupted = check_archive(&corrupted_path, None, &[]);
    assert!(
        matches!(integrity_corrupted, Integrity::Corrupted { .. }),
        "expected Corrupted, got {integrity_corrupted:?}"
    );

    // Assert nothing was left behind in temp dir by the check
    assert!(
        !dir.path().join("hello.txt").exists(),
        "no extracted files should be left behind"
    );
    let mut entries_after: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries_after.sort();
    assert_eq!(
        entries_after,
        vec!["corrupted.zip".to_string(), "test.zip".to_string()]
    );
}

#[test]
fn password_protected_zip_is_unsupported_not_corrupted() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let archive_path = dir.path().join("encrypted.zip");

    {
        let file = std::fs::File::create(&archive_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Stored);
        zip.start_file("secret.txt", options).unwrap();
        zip.write_all(b"secret content").unwrap();
        zip.finish().unwrap();
    }

    let mut bytes = std::fs::read(&archive_path).unwrap();
    // Bit 0 of general purpose flag marks encryption
    bytes[6] |= 0x01;
    for w in 0..bytes.len().saturating_sub(4) {
        if bytes[w..w + 4] == [0x50, 0x4b, 0x01, 0x02] {
            bytes[w + 8] |= 0x01;
        }
    }
    std::fs::write(&archive_path, &bytes).unwrap();

    let outcome = check_archive(&archive_path, None, &[]);
    assert_eq!(outcome, Integrity::Unsupported);
}

#[test]
fn seven_zip_stub_ok_corrupted_and_unsupported() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let rar_archive = dir.path().join("bundle.rar");
    std::fs::write(&rar_archive, b"dummy rar content").unwrap();

    // 1. Stub returning 0 gives Ok
    let stub_dir = tempfile::tempdir().unwrap();
    stub(stub_dir.path(), "7z", "exit 0");
    let outcome_ok = check_archive(&rar_archive, None, &[stub_dir.path().to_path_buf()]);
    assert_eq!(outcome_ok, Integrity::Ok);
    let argv = argv_of(stub_dir.path(), "7z");
    assert!(
        argv.contains("\nt\n-y\n") || argv.starts_with("t\n-y\n"),
        "argv was: {argv}"
    );

    // Also verify when stub is on PATH
    let old_path = std::env::var_os("PATH");
    std::env::set_var("PATH", stub_dir.path());
    let path_dirs = std::env::split_paths(&std::env::var_os("PATH").unwrap()).collect::<Vec<_>>();
    let outcome_path = check_archive(&rar_archive, None, &path_dirs);
    assert_eq!(outcome_path, Integrity::Ok);
    if let Some(old) = old_path {
        std::env::set_var("PATH", old);
    }

    // 2. Stub returning non-zero gives Corrupted
    let stub_dir_fail = tempfile::tempdir().unwrap();
    stub(
        stub_dir_fail.path(),
        "7z",
        "echo 'archive corrupted error' >&2; exit 2",
    );
    let outcome_corrupted =
        check_archive(&rar_archive, None, &[stub_dir_fail.path().to_path_buf()]);
    assert!(
        matches!(outcome_corrupted, Integrity::Corrupted { .. }),
        "expected Corrupted, got {outcome_corrupted:?}"
    );

    // 3. Missing tool gives Unsupported
    let empty_dir = tempfile::tempdir().unwrap();
    let outcome_unsupported = check_archive(&rar_archive, None, &[empty_dir.path().to_path_buf()]);
    assert_eq!(outcome_unsupported, Integrity::Unsupported);
}

#[tokio::test]
async fn archive_check_over_rpc_returns_documented_shape_and_rejects_relative() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());

    let valid_path = dir.path().join("valid.zip");
    {
        let file = std::fs::File::create(&valid_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("data.txt", options).unwrap();
        zip.write_all(b"valid content").unwrap();
        zip.finish().unwrap();
    }

    let corrupted_path = dir.path().join("broken.zip");
    let mut bytes = std::fs::read(&valid_path).unwrap();
    assert!(bytes.len() > 42);
    bytes[42] ^= 0xff;
    std::fs::write(&corrupted_path, &bytes).unwrap();

    // 1. Valid archive returns status "ok"
    let valid_res = h
        .manager
        .call(
            "archive.check",
            Some(serde_json::json!({
                "path": valid_path.to_string_lossy(),
                "password": null,
            })),
        )
        .await
        .expect("valid archive check");
    assert_eq!(valid_res["status"], "ok");
    assert!(valid_res["message"].is_string());

    // 2. Corrupted archive returns status "corrupted"
    let broken_res = h
        .manager
        .call(
            "archive.check",
            Some(serde_json::json!({
                "path": corrupted_path.to_string_lossy(),
                "password": null,
            })),
        )
        .await
        .expect("broken archive check");
    assert_eq!(broken_res["status"], "corrupted");
    assert!(!broken_res["message"].as_str().unwrap().is_empty());

    // 3. Relative path returns invalid_params (-32602)
    let rel_err = h
        .manager
        .call(
            "archive.check",
            Some(serde_json::json!({
                "path": "relative/test.zip",
                "password": null,
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(rel_err.code, -32602);

    // 4. Non-existent path returns invalid_params (-32602)
    let missing_path = dir.path().join("does_not_exist.zip");
    let miss_err = h
        .manager
        .call(
            "archive.check",
            Some(serde_json::json!({
                "path": missing_path.to_string_lossy(),
                "password": null,
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(miss_err.code, -32602);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn threshold_controls_archive_verification_on_finish() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let stub_dir = dir.path().join("bin");
    std::fs::create_dir(&stub_dir).unwrap();
    stub(&stub_dir, "7z", "exit 0");

    let old_path = std::env::var_os("PATH");
    let mut paths = vec![stub_dir.clone()];
    if let Some(old) = &old_path {
        paths.extend(std::env::split_paths(old));
    }
    let new_path = std::env::join_paths(paths).unwrap();
    std::env::set_var("PATH", &new_path);

    let h = harness(dir.path());
    let settings = Settings {
        allow_local_downloads: true,
        download_dir: dir.path().display().to_string(),
        max_connections: 2,
        archive_verify_on_finish: true,
        archive_verify_threshold_bytes: 100,
        ..Settings::default()
    };
    h.manager
        .call(
            "settings.update",
            Some(serde_json::to_value(&settings).unwrap()),
        )
        .await
        .unwrap();

    // 1. File above threshold (150 bytes > 100): stub must NOT be invoked
    let server_large = RangeServer::start(ServerConfig {
        body: vec![b'x'; 150],
        ..ServerConfig::default()
    })
    .await;
    let mut task_large = record("large-arch", server_large.url().as_str(), dir.path());
    task_large.filename = "large-arch.7z".to_string();
    task_large.final_path = dir.path().join("large-arch.7z").display().to_string();
    h.store.insert_download(&task_large).unwrap();

    assert_eq!(h.manager.start_pending_for_queue("main").unwrap(), 1);
    assert_eq!(
        wait_terminal(&h, "large-arch").await,
        DownloadStatus::Completed
    );
    server_large.shutdown().await;

    let argv_large = argv_of(&stub_dir, "7z");
    assert!(
        argv_large.is_empty(),
        "7z stub should NOT be invoked for file above threshold, but got: {argv_large}"
    );

    // 2. File at or below threshold (50 bytes <= 100): stub MUST be invoked
    let server_small = RangeServer::start(ServerConfig {
        body: vec![b'y'; 50],
        ..ServerConfig::default()
    })
    .await;
    let mut task_small = record("small-arch", server_small.url().as_str(), dir.path());
    task_small.filename = "small-arch.7z".to_string();
    task_small.final_path = dir.path().join("small-arch.7z").display().to_string();
    h.store.insert_download(&task_small).unwrap();

    assert_eq!(h.manager.start_pending_for_queue("main").unwrap(), 1);
    assert_eq!(
        wait_terminal(&h, "small-arch").await,
        DownloadStatus::Completed
    );
    server_small.shutdown().await;

    let argv_small = argv_of(&stub_dir, "7z");
    assert!(
        !argv_small.is_empty(),
        "7z stub SHOULD be invoked for file at or below threshold"
    );

    if let Some(old) = old_path {
        std::env::set_var("PATH", old);
    }
}

#[tokio::test]
async fn corrupted_archive_on_finish_is_not_extracted_moved_or_deleted() {
    // This test reads what the *other* verification tests put on PATH: without the shared
    // guard it can pick up a stub that answers "valid" and then delete the archive.
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());

    // Configure extraction on and remove source on (which would delete on success)
    let settings = Settings {
        allow_local_downloads: true,
        download_dir: dir.path().display().to_string(),
        max_connections: 2,
        archive_verify_on_finish: true,
        archive_verify_threshold_bytes: 1024 * 1024,
        extract_archives: true,
        extract_remove_source: true,
        ..Settings::default()
    };
    h.manager
        .call(
            "settings.update",
            Some(serde_json::to_value(&settings).unwrap()),
        )
        .await
        .unwrap();

    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("corrupt_test.txt", options).unwrap();
        zip.write_all(b"Important data here").unwrap();
        zip.finish().unwrap();
    }
    // Flip a byte in the compressed payload itself: the 30-byte local header plus the
    // 16-byte file name put the payload at offset 46. A byte flipped in the header or in
    // the file name leaves the payload CRC intact, and tools that read the central
    // directory, like 7z, rightly report such an archive as valid.
    assert!(zip_bytes.len() > 48);
    zip_bytes[48] ^= 0xff;

    let server = RangeServer::start(ServerConfig {
        body: zip_bytes,
        ..ServerConfig::default()
    })
    .await;
    let mut task = record("broken-arch", server.url().as_str(), dir.path());
    task.filename = "broken-arch.zip".to_string();
    let final_path = dir.path().join("broken-arch.zip");
    task.final_path = final_path.display().to_string();
    h.store.insert_download(&task).unwrap();

    assert_eq!(h.manager.start_pending_for_queue("main").unwrap(), 1);
    assert_eq!(
        wait_terminal(&h, "broken-arch").await,
        DownloadStatus::Completed
    );
    server.shutdown().await;

    // File MUST NOT be deleted or moved: original remains in place
    assert!(
        final_path.exists(),
        "original corrupted archive must be preserved"
    );
    // File MUST NOT be extracted
    assert!(
        !dir.path().join("corrupt_test.txt").exists(),
        "corrupted archive must not be extracted"
    );
}
