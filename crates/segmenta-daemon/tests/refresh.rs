//! Fase 5, item 2: link refresh — provenance and the automatic path.

mod refresh_support;

use refresh_support::*;
use segmenta_core::testserver::{RangeServer, ServerConfig};
use segmenta_daemon::store::DownloadStatus;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// (f) Provenance: a direct add and a `direct: true` add keep no
/// `source_url`; an add the provider actually resolved does.
#[tokio::test]
async fn add_persists_source_url_only_when_resolution_changed_the_link() {
    let mock = Mock::new();
    mock.set(
        "api.real-debrid.com",
        200,
        r#"{"download":"https://cdn.example/resolved.bin"}"#,
    );
    let h = harness(Arc::clone(&mock));
    configure(&h).await;

    // No account yet: nothing resolves, nothing is kept.
    let added = call(
        &h.manager,
        "download.add",
        json!({ "url": "http://127.0.0.1:9/plain.bin", "start_immediately": false }),
    )
    .await
    .unwrap();
    let plain = h
        .store
        .get(added["task_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(plain.url, "http://127.0.0.1:9/plain.bin");
    assert_eq!(plain.source_url, None);
    assert_eq!(plain.refresh_count, 0);

    add_account(&h).await;

    // The provider resolves the hoster link: the original is kept.
    let added = call(
        &h.manager,
        "download.add",
        json!({ "url": "https://hoster.example/f.bin", "start_immediately": false }),
    )
    .await
    .unwrap();
    let resolved = h
        .store
        .get(added["task_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(resolved.url, "https://cdn.example/resolved.bin");
    assert_eq!(
        resolved.source_url.as_deref(),
        Some("https://hoster.example/f.bin")
    );

    // `direct: true` skips the resolution: no provenance either.
    let added = call(
        &h.manager,
        "download.add",
        json!({ "url": "https://hoster.example/g.bin", "start_immediately": false, "direct": true }),
    )
    .await
    .unwrap();
    let direct = h
        .store
        .get(added["task_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(direct.url, "https://hoster.example/g.bin");
    assert_eq!(direct.source_url, None);

    // The view exposes both fields (the GUI offers the action from them).
    let status = call(
        &h.manager,
        "download.status",
        json!({ "task_id": resolved.id }),
    )
    .await
    .unwrap();
    assert_eq!(status["source_url"], "https://hoster.example/f.bin");
    assert_eq!(status["refresh_count"], 0);
}

/// (a) Automatic path: a partially downloaded task whose signed link dies
/// with 410 is re-resolved from its `source_url`, goes back to `pending`
/// with a new link, and keeps every byte and segment it already had.
#[tokio::test]
async fn a_gone_link_is_refreshed_automatically_and_keeps_the_downloaded_bytes() {
    let mock = Mock::new();
    mock.set(
        "api.real-debrid.com",
        200,
        r#"{"download":"https://cdn.example/new-signed.bin"}"#,
    );
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    add_account(&h).await;

    let body: Vec<u8> = (0..2 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let server = RangeServer::start(ServerConfig {
        body: body.clone(),
        slow: Some(Duration::from_millis(10)),
        chunk_size: 32 * 1024,
        ..ServerConfig::default()
    })
    .await;

    let downloads = h.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let mut task = record(
        "auto1",
        DownloadStatus::Paused,
        server.url().as_ref(),
        &downloads,
    );
    task.source_url = Some("https://hoster.example/file.bin".to_string());
    h.store.insert_download(&task).unwrap();

    // Partial download, then pause: bytes and segments are checkpointed.
    call(&h.manager, "download.resume", json!({ "task_id": "auto1" }))
        .await
        .unwrap();
    let partial = wait_for(&h.store, "auto1", Duration::from_secs(20), |r| {
        r.downloaded_bytes > 0 && r.downloaded_bytes < body.len() as u64
    })
    .await;
    call(&h.manager, "download.pause", json!({ "task_id": "auto1" }))
        .await
        .unwrap();
    let paused = wait_for(&h.store, "auto1", Duration::from_secs(10), |r| {
        r.status == DownloadStatus::Paused
    })
    .await;
    let downloaded_before = paused.downloaded_bytes;
    assert!(
        downloaded_before > 0,
        "the partial download must have bytes"
    );
    assert_eq!(
        downloaded_before,
        partial.downloaded_bytes.max(downloaded_before)
    );
    let segments_before = segment_tuples(&h.store, "auto1");
    assert!(!segments_before.is_empty());

    // The signed link expires: the server now answers 410 to everything.
    server.update(|config| config.force_status = Some(410));

    // Resuming runs into the 410; the automatic refresh must intervene
    // before the task is written off as failed.
    call(&h.manager, "download.resume", json!({ "task_id": "auto1" }))
        .await
        .unwrap();
    let refreshed = wait_for(&h.store, "auto1", Duration::from_secs(30), |r| {
        r.status == DownloadStatus::Pending || r.status == DownloadStatus::Failed
    })
    .await;
    assert_eq!(
        refreshed.status,
        DownloadStatus::Pending,
        "a refreshed task waits for the scheduler instead of failing: {refreshed:?}"
    );
    assert_eq!(refreshed.url, "https://cdn.example/new-signed.bin");
    assert_eq!(refreshed.refresh_count, 1);
    assert_eq!(refreshed.error_code, None);
    assert_eq!(
        refreshed.downloaded_bytes, downloaded_before,
        "the bytes downloaded before the expiry are kept"
    );
    assert_eq!(
        segment_tuples(&h.store, "auto1"),
        segments_before,
        "the segment table is untouched by the refresh"
    );
    assert_eq!(
        refreshed.source_url.as_deref(),
        Some("https://hoster.example/file.bin")
    );
    server.shutdown().await;
}

/// (b, automatic) When no path produces a new link, the task fails with
/// its original 1022 and nothing is substituted.
#[tokio::test]
async fn an_automatic_refresh_without_a_new_link_leaves_the_1022_failure() {
    let mock = Mock::new(); // the provider answers 404: link unavailable
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    add_account(&h).await;

    let server = RangeServer::start(ServerConfig {
        body: vec![1u8; 4096],
        force_status: Some(410),
        ..ServerConfig::default()
    })
    .await;
    let downloads = h.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let mut task = record(
        "auto2",
        DownloadStatus::Paused,
        server.url().as_ref(),
        &downloads,
    );
    task.source_url = Some("https://hoster.example/file.bin".to_string());
    h.store.insert_download(&task).unwrap();

    call(&h.manager, "download.resume", json!({ "task_id": "auto2" }))
        .await
        .unwrap();
    let failed = wait_for(&h.store, "auto2", Duration::from_secs(30), |r| {
        r.status == DownloadStatus::Failed
    })
    .await;
    assert_eq!(failed.error_code, Some(1022));
    assert_eq!(failed.refresh_count, 0);
    assert_eq!(failed.url, server.url().to_string());
    server.shutdown().await;
}

/// (d) The cap: a task that already used its 3 automatic refreshes is
/// never re-resolved again; it fails with 1022 at once.
#[tokio::test]
async fn the_automatic_refresh_stops_at_three() {
    let mock = Mock::new();
    mock.set(
        "api.real-debrid.com",
        200,
        r#"{"download":"https://cdn.example/another.bin"}"#,
    );
    let h = harness(Arc::clone(&mock));
    configure(&h).await;
    add_account(&h).await;

    let server = RangeServer::start(ServerConfig {
        body: vec![1u8; 4096],
        force_status: Some(410),
        ..ServerConfig::default()
    })
    .await;
    let downloads = h.dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let mut task = record(
        "auto3",
        DownloadStatus::Paused,
        server.url().as_ref(),
        &downloads,
    );
    task.source_url = Some("https://hoster.example/file.bin".to_string());
    task.refresh_count = 3;
    h.store.insert_download(&task).unwrap();

    call(&h.manager, "download.resume", json!({ "task_id": "auto3" }))
        .await
        .unwrap();
    let failed = wait_for(&h.store, "auto3", Duration::from_secs(30), |r| {
        r.status == DownloadStatus::Failed
    })
    .await;
    assert_eq!(failed.error_code, Some(1022));
    assert_eq!(failed.refresh_count, 3);
    assert_eq!(failed.url, server.url().to_string());
    assert_eq!(mock.calls(), 0, "the provider is not even asked at the cap");
    server.shutdown().await;
}
