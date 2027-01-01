//! ZIP partial range repair tests.
//!
//! Contract: T7 (S4) of `odd/tasks/segmenta-hito3-debrid-archivos-torrents.md`.

use segmenta_core::testserver::{RangeServer, ServerConfig};
use segmenta_daemon::events::EventBus;
use segmenta_daemon::extract::{check_archive, zip_corrupted_ranges, Integrity};
use segmenta_daemon::ipc::RpcHandler;
use segmenta_daemon::manager::Manager;
use segmenta_daemon::secrets::{open_with, SecretStore};
use segmenta_daemon::store::{DownloadRecord, DownloadStatus, Store};
use segmenta_daemon::ziprepair::{
    repair_archive, RepairError, INJECT_PANIC_AFTER_WRITE, INJECT_ROLLBACK_FAILURE,
    INJECT_WRITE_FAILURE, MAX_REPAIR_TOTAL_BYTES,
};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::watch;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Build a valid zip with two entries, returning its bytes and each entry's
/// (data_start, compressed_size).
fn build_two_entry_zip(
    entry1_data: &[u8],
    entry2_data: &[u8],
) -> (Vec<u8>, (u64, u64), (u64, u64)) {
    let mut zip_bytes = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(Cursor::new(&mut zip_bytes));
        let options =
            zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        writer.start_file("entry1.txt", options).unwrap();
        writer.write_all(entry1_data).unwrap();

        writer.start_file("entry2.txt", options).unwrap();
        writer.write_all(entry2_data).unwrap();

        writer.finish().unwrap();
    }

    // Inspect archive to read exact data_start and compressed_size
    let mut reader = zip::ZipArchive::new(Cursor::new(&zip_bytes)).unwrap();
    let file1 = reader.by_index(0).unwrap();
    let span1 = (file1.data_start(), file1.compressed_size());
    drop(file1);
    let file2 = reader.by_index(1).unwrap();
    let span2 = (file2.data_start(), file2.compressed_size());
    drop(file2);

    (zip_bytes, span1, span2)
}

fn sha256_of_file(path: &Path) -> String {
    let bytes = std::fs::read(path).expect("read file for hashing");
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hex::encode(hasher.finalize())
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
        status: DownloadStatus::Completed,
        supports_ranges: true,
        etag: Some("\"etag-xyz\"".to_string()),
        last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".to_string()),
        content_type: Some("application/zip".to_string()),
        expected_checksum: None,
        error_code: None,
        error_message: None,
        retry_count: 0,
        priority: 0,
        queue_name: "main".to_string(),
        download_type: "direct".to_string(),
        created_at: None,
        completed_at: None,
        filename: "test.zip".to_string(),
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

struct Harness {
    manager: Manager,
    store: Arc<Store>,
    bus: Arc<EventBus>,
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
        bus,
        _shutdown: shutdown,
    }
}

#[tokio::test]
async fn test_corrupted_range_computed_and_repaired_successfully() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let entry1_data =
        b"Good entry 1 content that will remain completely intact throughout the test";
    let entry2_data =
        b"Corrupted entry 2 content that will have one payload byte flipped and repaired";

    let (valid_bytes, span1, span2) = build_two_entry_zip(entry1_data, entry2_data);
    let (start2, size2) = span2;
    let expected_range = (start2, start2 + size2 - 1);

    // Corrupt one byte inside entry2's compressed payload
    let mut corrupted_bytes = valid_bytes.clone();
    let flip_offset = (start2 + 5) as usize;
    corrupted_bytes[flip_offset] ^= 0xff;

    let archive_path = dir.path().join("test.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    // 1. zip_corrupted_ranges should detect ONLY entry 2's data span
    let ranges = zip_corrupted_ranges(&archive_path, None).expect("scan corrupted ranges");
    assert_eq!(
        ranges,
        vec![expected_range],
        "computed range must cover exactly entry 2's data span"
    );

    // Entry 1's span must not be in ranges
    assert!(!ranges.contains(&span1));

    // 2. Start server serving the valid uncorrupted zip
    let server = RangeServer::start(ServerConfig {
        body: valid_bytes.clone(),
        ..ServerConfig::default()
    })
    .await;

    // 3. Run repair
    let repaired_count = repair_archive(&archive_path, server.url().as_str(), None, None, None)
        .await
        .expect("repair must succeed");
    assert_eq!(repaired_count, 1);

    // 4. check_archive passes Integrity::Ok
    let integrity = check_archive(&archive_path, None, &[]);
    assert_eq!(integrity, Integrity::Ok);

    // 5. Verify good entry's bytes and repaired entry's bytes
    let repaired_file = std::fs::File::open(&archive_path).unwrap();
    let mut zip_reader = zip::ZipArchive::new(repaired_file).unwrap();

    let mut read_entry1 = zip_reader.by_index(0).unwrap();
    let mut entry1_content = Vec::new();
    std::io::copy(&mut read_entry1, &mut entry1_content).unwrap();
    assert_eq!(
        entry1_content, entry1_data,
        "good entry bytes must be untouched"
    );
    drop(read_entry1);

    let mut read_entry2 = zip_reader.by_index(1).unwrap();
    let mut entry2_content = Vec::new();
    std::io::copy(&mut read_entry2, &mut entry2_content).unwrap();
    assert_eq!(
        entry2_content, entry2_data,
        "repaired entry bytes must match original"
    );
    drop(read_entry2);

    // File is now identical to valid_bytes
    let on_disk_bytes = std::fs::read(&archive_path).unwrap();
    assert_eq!(on_disk_bytes, valid_bytes);

    server.shutdown().await;
}

#[tokio::test]
async fn test_server_200_ok_refuses_repair_and_file_is_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("server_200.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    // Server with supports_ranges: false returns 200 OK to Range requests
    let server = RangeServer::start(ServerConfig {
        body: valid_bytes,
        supports_ranges: false,
        ..ServerConfig::default()
    })
    .await;

    let err = repair_archive(&archive_path, server.url().as_str(), None, None, None)
        .await
        .unwrap_err();

    match err {
        RepairError::ServerRefusedRange { status, .. } => {
            assert_eq!(status, 200);
        }
        other => panic!("expected ServerRefusedRange, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when server answers 200 OK"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn test_network_failure_after_buffering_leaves_file_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    // Build an archive with two entries, corrupt BOTH entries so two ranges are needed
    let (valid_bytes, span1, span2) = build_two_entry_zip(
        b"Corrupted entry 1 data span to be repaired",
        b"Corrupted entry 2 data span to be repaired",
    );
    let (start1, _size1) = span1;
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start1 + 2) as usize] ^= 0xff;
    corrupted_bytes[(start2 + 2) as usize] ^= 0xff;

    let archive_path = dir.path().join("net_failure.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    let ranges = zip_corrupted_ranges(&archive_path, None).expect("ranges");
    assert_eq!(
        ranges.len(),
        2,
        "both entries must be reported as corrupted"
    );

    // Start a test server on 127.0.0.1:0:
    // First connection: successfully serves 206 with range 1's exact bytes.
    // Second connection: terminates abruptly (network failure after buffering range 1).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/test.zip");

    let range1 = ranges[0];
    let range1_slice = valid_bytes[range1.0 as usize..=range1.1 as usize].to_vec();

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Connection 1: serve range 1
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                range1_slice.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.write_all(&range1_slice).await;
            let _ = socket.shutdown().await;
        }

        // Connection 2: abrupt failure during / before range 2 body
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            // Send truncated header and abort
            let _ = socket.write_all(b"HTTP/1.1 206 Partial Content\r\n").await;
            let _ = socket.shutdown().await;
        }
    });

    let result = repair_archive(&archive_path, &url, None, None, None).await;

    assert!(
        result.is_err(),
        "repair must fail due to network truncation"
    );

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when network fails after buffering range 1"
    );
}

#[tokio::test]
async fn test_rpc_archive_repair_both_parameter_variants() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(
        b"RPC test entry 1 content",
        b"RPC test entry 2 corrupted content",
    );
    let (start2, _size2) = span2;

    let server = RangeServer::start(ServerConfig {
        body: valid_bytes.clone(),
        etag: Some("\"etag-xyz\"".to_string()),
        last_modified: Some("Mon, 01 Jan 2024 00:00:00 GMT".to_string()),
        ..ServerConfig::default()
    })
    .await;

    let h = harness(dir.path());
    let mut rx = h.bus.subscribe();

    // --- Variant 1: by task_id ---
    let archive_path1 = dir.path().join("task_variant.zip");
    let mut corrupted_bytes1 = valid_bytes.clone();
    corrupted_bytes1[(start2 + 4) as usize] ^= 0xff;
    std::fs::write(&archive_path1, &corrupted_bytes1).unwrap();

    let task_id = "task-repair-1";
    let task_record = record(task_id, server.url().as_str(), &archive_path1);
    h.store.insert_download(&task_record).unwrap();

    let res1 = h
        .manager
        .call(
            "archive.repair",
            Some(serde_json::json!({
                "task_id": task_id,
            })),
        )
        .await
        .expect("RPC repair by task_id must succeed");

    assert_eq!(res1["status"], "ok");
    assert_eq!(res1["repaired_ranges"], 1);
    assert_eq!(check_archive(&archive_path1, None, &[]), Integrity::Ok);

    // Verify event bus received archive_repaired event
    let event = rx.try_recv().expect("archive_repaired event published");
    assert_eq!(event.event_type, "archive_repaired");
    assert_eq!(event.data["task_id"], task_id);

    // --- Variant 2: on-demand { path, url, etag: null, last_modified: null } ---
    let archive_path2 = dir.path().join("ondemand_variant.zip");
    let mut corrupted_bytes2 = valid_bytes.clone();
    corrupted_bytes2[(start2 + 4) as usize] ^= 0xff;
    std::fs::write(&archive_path2, &corrupted_bytes2).unwrap();

    let res2 = h
        .manager
        .call(
            "archive.repair",
            Some(serde_json::json!({
                "path": archive_path2.display().to_string(),
                "url": server.url().to_string(),
                "etag": null,
                "last_modified": null,
            })),
        )
        .await
        .expect("RPC on-demand repair must succeed");

    assert_eq!(res2["status"], "ok");
    assert_eq!(res2["repaired_ranges"], 1);
    assert_eq!(check_archive(&archive_path2, None, &[]), Integrity::Ok);

    let event2 = rx.try_recv().expect("archive_repaired event published");
    assert_eq!(event2.event_type, "archive_repaired");
    assert_eq!(event2.data["path"], archive_path2.display().to_string());

    server.shutdown().await;
}

#[tokio::test]
async fn test_post_write_recheck_failure_leaves_file_byte_identical_and_reports_restored() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("post_write_fail.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    // Server returns dummy garbage of the exact expected range length with status 206
    let dummy_garbage = vec![0xaa; size2 as usize];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/test.zip");

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                dummy_garbage.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.write_all(&dummy_garbage).await;
            let _ = socket.shutdown().await;
        }
    });

    let err = repair_archive(&archive_path, &url, None, None, None)
        .await
        .unwrap_err();

    match err {
        RepairError::PostWriteVerificationFailed { message } => {
            assert!(
                message.contains("the original bytes were restored"),
                "error message must state the original bytes were restored, got: {message}"
            );
        }
        other => panic!("expected PostWriteVerificationFailed, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when post-write recheck fails"
    );
}

#[tokio::test]
async fn test_simulated_write_failure_mid_loop_leaves_file_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, span1, span2) = build_two_entry_zip(
        b"Good entry 1 content to repair",
        b"Good entry 2 content to repair",
    );
    let (start1, _size1) = span1;
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start1 + 3) as usize] ^= 0xff;
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("simulated_write_fail.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    let server = RangeServer::start(ServerConfig {
        body: valid_bytes,
        ..ServerConfig::default()
    })
    .await;

    // Enable simulated write failure: range 0 will be written to disk, but range 1 will fail!
    INJECT_WRITE_FAILURE.store(true, Ordering::SeqCst);
    let result = repair_archive(&archive_path, server.url().as_str(), None, None, None).await;
    INJECT_WRITE_FAILURE.store(false, Ordering::SeqCst);

    let err = result.expect_err("repair must fail due to simulated write failure");
    match err {
        RepairError::WriteFailed { message } => {
            assert!(
                message.contains("the original bytes were restored"),
                "error message must state the original bytes were restored, got: {message}"
            );
        }
        other => panic!("expected WriteFailed, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical after simulated write failure rollback"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn test_unwritable_target_leaves_file_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("unwritable.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    // Make archive read-only
    std::fs::set_permissions(&archive_path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let server = RangeServer::start(ServerConfig {
        body: valid_bytes,
        ..ServerConfig::default()
    })
    .await;

    let err = repair_archive(&archive_path, server.url().as_str(), None, None, None)
        .await
        .unwrap_err();

    // Restore permissions so tempdir can clean up
    std::fs::set_permissions(&archive_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    match err {
        RepairError::WriteFailed { message } => {
            assert!(
                message.contains("the original bytes were restored"),
                "error message must state original bytes were restored, got: {message}"
            );
        }
        other => panic!("expected WriteFailed, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when target is unwritable"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn test_rollback_failure_reports_mixed_state() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("rollback_fail.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let dummy_garbage = vec![0xbb; size2 as usize];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/test.zip");

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                dummy_garbage.len()
            );
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.write_all(&dummy_garbage).await;
            let _ = socket.shutdown().await;
        }
    });

    INJECT_ROLLBACK_FAILURE.store(true, Ordering::SeqCst);
    let err = repair_archive(&archive_path, &url, None, None, None)
        .await
        .unwrap_err();
    INJECT_ROLLBACK_FAILURE.store(false, Ordering::SeqCst);

    match err {
        RepairError::PostWriteVerificationFailed { message } => {
            assert!(
                message.contains("the file may be in a mixed state"),
                "error message must state the file may be in a mixed state, got: {message}"
            );
        }
        other => panic!("expected PostWriteVerificationFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn test_short_body_aborts_before_write_and_leaves_file_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("short_body.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    // Server returns only 2 bytes instead of expected range size
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}/test.zip");

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp =
                "HTTP/1.1 206 Partial Content\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi";
            let _ = socket.write_all(resp.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let err = repair_archive(&archive_path, &url, None, None, None)
        .await
        .unwrap_err();

    assert!(matches!(err, RepairError::ShortBody { .. }));

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when server sends short body"
    );
}

#[tokio::test]
async fn test_rpc_archive_repair_error_validation() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());

    // 1. Missing both task_id and path
    let err1 = h
        .manager
        .call("archive.repair", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert_eq!(err1.code, -32602);

    // 2. Non-existent task_id -> 1001 TASK_NOT_FOUND
    let err2 = h
        .manager
        .call(
            "archive.repair",
            Some(serde_json::json!({
                "task_id": "nonexistent-task-id-123",
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(err2.code, 1001);

    // 3. Relative path -> -32602 INVALID_PARAMS
    let err3 = h
        .manager
        .call(
            "archive.repair",
            Some(serde_json::json!({
                "path": "relative/file.zip",
                "url": "http://127.0.0.1:1234/test.zip",
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(err3.code, -32602);

    // 4. Non-existent path -> -32602 INVALID_PARAMS
    let missing_path = dir.path().join("does_not_exist.zip");
    let err4 = h
        .manager
        .call(
            "archive.repair",
            Some(serde_json::json!({
                "path": missing_path.display().to_string(),
                "url": "http://127.0.0.1:1234/test.zip",
            })),
        )
        .await
        .unwrap_err();
    assert_eq!(err4.code, -32602);
}

#[tokio::test]
async fn test_injected_panic_after_write_leaves_file_byte_identical_and_reports_restored() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (valid_bytes, _span1, span2) = build_two_entry_zip(b"Good entry 1", b"Corrupted entry 2");
    let (start2, _size2) = span2;

    let mut corrupted_bytes = valid_bytes.clone();
    corrupted_bytes[(start2 + 3) as usize] ^= 0xff;

    let archive_path = dir.path().join("injected_panic.zip");
    std::fs::write(&archive_path, &corrupted_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    let server = RangeServer::start(ServerConfig {
        body: valid_bytes,
        ..ServerConfig::default()
    })
    .await;

    INJECT_PANIC_AFTER_WRITE.store(true, Ordering::SeqCst);
    let result = repair_archive(&archive_path, server.url().as_str(), None, None, None).await;
    INJECT_PANIC_AFTER_WRITE.store(false, Ordering::SeqCst);

    let err = result.expect_err("repair must fail due to panic inside blocking body");
    match err {
        RepairError::WriteFailed { message } => {
            assert!(
                message.contains("the original bytes were restored"),
                "error message must state the original bytes were restored, got: {message}"
            );
        }
        other => panic!("expected WriteFailed, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical after panic rollback"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn test_damaged_span_above_cap_refused_and_leaves_file_byte_identical() {
    let _guard = SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (mut zip_bytes, span1, _span2) = build_two_entry_zip(
        b"Entry 1 payload",
        b"Entry 2 to corrupt with oversized span",
    );

    // Corrupt entry 1's payload byte so that CRC fails
    let (start1, _size1) = span1;
    zip_bytes[(start1 + 2) as usize] ^= 0xff;

    // Locate central directory header signature: 0x50, 0x4b, 0x01, 0x02
    let cd_sig = [0x50, 0x4b, 0x01, 0x02];
    let cd_pos = zip_bytes
        .windows(4)
        .position(|window| window == cd_sig)
        .expect("central directory header found");

    // Offset 20 in central directory header is compressed_size (u32 LE)
    // Set it to MAX_REPAIR_TOTAL_BYTES + 1024 = 268436480
    let oversized: u32 = (MAX_REPAIR_TOTAL_BYTES + 1024) as u32;
    zip_bytes[cd_pos + 20..cd_pos + 24].copy_from_slice(&oversized.to_le_bytes());

    let archive_path = dir.path().join("oversized_span.zip");
    std::fs::write(&archive_path, &zip_bytes).unwrap();

    let hash_before = sha256_of_file(&archive_path);

    let err = repair_archive(
        &archive_path,
        "http://127.0.0.1:9999/dummy.zip",
        None,
        None,
        None,
    )
    .await
    .expect_err("repair must be refused for oversized span");

    match err {
        RepairError::SpanTooLarge { requested, limit } => {
            assert!(requested > limit);
            assert_eq!(limit, MAX_REPAIR_TOTAL_BYTES);
            let msg = err.to_string();
            assert!(
                msg.contains("download the file again"),
                "error message must tell user to download the file again, got: {msg}"
            );
        }
        other => panic!("expected SpanTooLarge, got {other:?}"),
    }

    let hash_after = sha256_of_file(&archive_path);
    assert_eq!(
        hash_before, hash_after,
        "archive bytes must remain byte-identical when oversized span is refused"
    );
}
