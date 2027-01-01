//! Fase 5, item 2: link refresh — the generic redirect path, the manual
//! RPC contract and the store substitution.

mod refresh_support;

use refresh_support::*;
use segmenta_daemon::store::{Checkpoint, DownloadStatus, SegmentRow, Store};
use serde_json::json;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Minimal path-aware HTTP server for the generic redirect path:
/// `/stable` always redirects to `/signed-new`, which serves the body
/// with ranges and a fixed ETag. Every request is recorded.
/// One request the server saw: path and `Range` header.
type RequestLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct PathServer {
    addr: SocketAddr,
    requests: RequestLog,
}

impl PathServer {
    async fn start(body: Vec<u8>) -> PathServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let seen = Arc::clone(&seen);
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let mut lines = text.lines();
                    let path = lines
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or_default()
                        .to_string();
                    let range = text.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("range")
                            .then(|| value.trim().to_string())
                    });
                    seen.lock().unwrap().push((path.clone(), range.clone()));
                    let total = body.len() as u64;
                    let response: Vec<u8> = if path == "/stable" {
                        b"HTTP/1.1 302 Found\r\nLocation: /signed-new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
                    } else if path == "/signed-new" {
                        match range
                            .as_deref()
                            .and_then(|value| value.strip_prefix("bytes="))
                            .and_then(|value| value.split_once('-'))
                            .and_then(|(a, b)| {
                                Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
                            }) {
                            Some((start, end)) => {
                                let end = end.min(total.saturating_sub(1));
                                let slice = &body[start as usize..=end as usize];
                                let mut head = format!(
                                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                                    slice.len()
                                )
                                .into_bytes();
                                head.extend_from_slice(slice);
                                head
                            }
                            None => {
                                let mut head = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                                )
                                .into_bytes();
                                head.extend_from_slice(&body);
                                head
                            }
                        }
                    } else {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    };
                    let _ = stream.write_all(&response).await;
                });
            }
        });
        PathServer { addr, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

/// (c) Generic path, end to end: a failed task with a partial download
/// whose stable link now redirects to a new signed link is refreshed by
/// the RPC, retaken by the queue, and *completes* resuming from the bytes
/// it already had (the server sees the remaining range, not a restart).
#[tokio::test]
async fn the_generic_redirect_path_refreshes_and_the_task_completes_keeping_its_bytes() {
    let mock = Mock::new();
    let h = harness(Arc::clone(&mock));
    configure(&h).await;

    let body: Vec<u8> = (0..256 * 1024).map(|i| (i % 253) as u8).collect();
    let total = body.len() as u64;
    let downloaded: u64 = 100_000;
    let server = PathServer::start(body.clone()).await;

    let downloads = h.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let mut task = record(
        "generic1",
        DownloadStatus::Failed,
        &server.url("/stable"),
        &downloads,
    );
    task.total_bytes = Some(total);
    task.downloaded_bytes = downloaded;
    task.etag = Some("\"v1\"".to_string());
    task.error_code = Some(1022);
    task.final_path = downloads
        .join("generic1.bin")
        .to_string_lossy()
        .into_owned();
    let final_path = task.final_path.clone();
    h.store.insert_download(&task).unwrap();
    // The partial file and its checkpoint, as a paused download leaves them.
    std::fs::write(&final_path, &body[..downloaded as usize]).unwrap();
    h.store
        .save_checkpoint(
            "generic1",
            &Checkpoint {
                segments: &[SegmentRow {
                    id: 0,
                    start: 0,
                    end: total - 1,
                    next: downloaded,
                }],
                downloaded_bytes: downloaded,
                total_bytes: Some(total),
                etag: Some("\"v1\""),
                last_modified: None,
                supports_ranges: true,
            },
        )
        .unwrap();

    let refreshed = call(
        &h.manager,
        "download.refresh",
        json!({ "task_id": "generic1" }),
    )
    .await
    .unwrap();
    assert_eq!(refreshed["url"], server.url("/signed-new"));
    assert_eq!(refreshed["refresh_count"], 1);

    // The queue retakes the task and it completes from the new link.
    let done = wait_for(&h.store, "generic1", Duration::from_secs(30), |r| {
        r.status == DownloadStatus::Completed || r.status == DownloadStatus::Failed
    })
    .await;
    assert_eq!(done.status, DownloadStatus::Completed, "{done:?}");
    assert_eq!(done.url, server.url("/signed-new"));
    assert_eq!(done.downloaded_bytes, total);
    assert_eq!(std::fs::read(&final_path).unwrap(), body);
    // Resumed, not restarted: the engine asked the new link for the
    // remaining range (the probe's own 0-1 request does not count).
    let requests = server.requests.lock().unwrap().clone();
    let ranged: Vec<&(String, Option<String>)> = requests
        .iter()
        .filter(|(path, _)| path == "/signed-new")
        .collect();
    assert!(
        ranged.iter().any(|(_, range)| {
            range.as_deref() == Some(&format!("bytes={downloaded}-{}", total - 1)[..])
        }),
        "expected a resume range from {downloaded}; requests: {ranged:?}"
    );
}

/// (c) Generic path, no change: the link serves directly and its final
/// URL is itself, so the RPC answers `ERR_REFRESH_UNCHANGED` and the
/// task keeps its failure.
#[tokio::test]
async fn the_generic_path_without_a_redirect_is_err_refresh_unchanged() {
    let mock = Mock::new();
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    let body: Vec<u8> = (0..8192).map(|i| (i % 251) as u8).collect();
    let server = PathServer::start(body).await;
    let downloads = h.dir.path().join("downloads");
    let mut task = record(
        "generic2",
        DownloadStatus::Failed,
        &server.url("/signed-new"),
        &downloads,
    );
    task.error_code = Some(1022);
    h.store.insert_download(&task).unwrap();

    let err = call(
        &h.manager,
        "download.refresh",
        json!({ "task_id": "generic2" }),
    )
    .await
    .expect_err("a link whose final URL is itself cannot be refreshed");
    assert_eq!(err.0, 1089, "{err:?}");
    let after = h.store.get("generic2").unwrap().unwrap();
    assert_eq!(after.status, DownloadStatus::Failed);
    assert_eq!(after.url, server.url("/signed-new"));
    assert_eq!(after.refresh_count, 0);
}

/// Store contract of the substitution itself: only `url`, `final_url`
/// and `refresh_count` move; bytes, validators and segments stay.
#[test]
fn apply_refresh_only_touches_url_final_url_and_the_counter() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("segmenta.db")).unwrap();
    let mut task = record(
        "store1",
        DownloadStatus::Failed,
        "http://a.test/old",
        dir.path(),
    );
    task.final_url = Some("http://a.test/old-final".to_string());
    task.downloaded_bytes = 42;
    task.etag = Some("\"v9\"".to_string());
    task.last_modified = Some("Wed, 01 Jan 2025 00:00:00 GMT".to_string());
    task.error_code = Some(1022);
    store.insert_download(&task).unwrap();

    assert!(store.apply_refresh("store1", "http://a.test/new").unwrap());
    assert!(!store.apply_refresh("missing", "http://a.test/new").unwrap());
    let after = store.get("store1").unwrap().unwrap();
    assert_eq!(after.url, "http://a.test/new");
    assert_eq!(after.final_url, None);
    assert_eq!(after.refresh_count, 1);
    assert_eq!(after.downloaded_bytes, 42);
    assert_eq!(after.etag.as_deref(), Some("\"v9\""));
    assert_eq!(
        after.last_modified.as_deref(),
        Some("Wed, 01 Jan 2025 00:00:00 GMT")
    );
    assert_eq!(after.error_code, Some(1022));
    assert_eq!(after.status, DownloadStatus::Failed);
}
/// (b, manual) The re-resolution returns the very link the task already
/// has: `download.refresh` answers the typed `ERR_REFRESH_UNCHANGED`
/// (1089) and the task stays exactly as it was.
#[tokio::test]
async fn a_manual_refresh_with_the_same_link_is_err_refresh_unchanged() {
    let mock = Mock::new();
    mock.set(
        "api.real-debrid.com",
        200,
        r#"{"download":"https://cdn.example/same.bin"}"#,
    );
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    add_account(&h).await;

    let downloads = h.dir.path().join("downloads");
    let mut task = record(
        "manual1",
        DownloadStatus::Failed,
        "https://cdn.example/same.bin",
        &downloads,
    );
    task.source_url = Some("https://hoster.example/file.bin".to_string());
    task.error_code = Some(1022);
    h.store.insert_download(&task).unwrap();

    let err = call(
        &h.manager,
        "download.refresh",
        json!({ "task_id": "manual1" }),
    )
    .await
    .expect_err("a refresh without a new link must fail");
    assert_eq!(err.0, 1089, "ERR_REFRESH_UNCHANGED: {err:?}");
    let after = h.store.get("manual1").unwrap().unwrap();
    assert_eq!(after.status, DownloadStatus::Failed);
    assert_eq!(after.error_code, Some(1022));
    assert_eq!(after.url, "https://cdn.example/same.bin");
    assert_eq!(after.refresh_count, 0);
}

/// (e) `download.refresh` on a task that is not failed or paused is a
/// state error, and the task is untouched.
#[tokio::test]
async fn a_manual_refresh_on_a_running_task_is_rejected() {
    let mock = Mock::new();
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    let downloads = h.dir.path().join("downloads");
    let task = record(
        "manual2",
        DownloadStatus::Downloading,
        "http://127.0.0.1:9/file.bin",
        &downloads,
    );
    h.store.insert_download(&task).unwrap();
    let err = call(
        &h.manager,
        "download.refresh",
        json!({ "task_id": "manual2" }),
    )
    .await
    .expect_err("a running task cannot be refreshed");
    assert_eq!(err.0, 1003, "{err:?}");
    let after = h.store.get("manual2").unwrap().unwrap();
    assert_eq!(after.status, DownloadStatus::Downloading);
    assert_eq!(after.refresh_count, 0);
}
