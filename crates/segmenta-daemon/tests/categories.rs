//! Category routing at add time (Fase 5, ítem 1): the switch is off by
//! default, a mapped category folder wins over the general one only when the
//! destination comes from the settings, and the resolved category is the
//! task's persisted data.

use std::path::Path;
use std::sync::Arc;

use segmenta_daemon::events::EventBus;
use segmenta_daemon::ipc::RpcHandler;
use segmenta_daemon::manager::Manager;
use segmenta_daemon::secrets::{open_with, SecretStore};
use segmenta_daemon::store::Store;
use serde_json::{json, Value};
use tokio::sync::watch;

struct Harness {
    manager: Arc<Manager>,
    store: Arc<Store>,
}

fn harness(dir: &Path) -> Harness {
    let store = Arc::new(Store::open(&dir.join("segmenta.db")).unwrap());
    let secrets: Arc<dyn SecretStore> = Arc::from(open_with(dir, None).unwrap());
    let bus = Arc::new(EventBus::new());
    let (shutdown, _rx) = watch::channel(false);
    let manager = Arc::new(Manager::new(
        Arc::clone(&store),
        secrets,
        Arc::clone(&bus),
        shutdown,
    ));
    Harness { manager, store }
}

async fn call(manager: &Arc<Manager>, method: &str, params: Value) -> Result<Value, (i64, String)> {
    manager
        .call(method, Some(params))
        .await
        .map_err(|err| (err.code, err.message))
}

/// Point the daemon at `base` as its general folder, with `videos` mapped to
/// the `video` category; the switch state is the caller's choice.
async fn configure(h: &Harness, base: &Path, videos: &Path, enabled: bool) {
    call(
        &h.manager,
        "settings.update",
        json!({
            "download_dir": base.display().to_string(),
            "categories_enabled": enabled,
            "category_dirs": { "video": videos.display().to_string() },
        }),
    )
    .await
    .unwrap();
}

async fn add(h: &Harness, params: Value) -> Value {
    call(&h.manager, "download.add", params).await.unwrap()
}

#[tokio::test]
async fn switch_off_keeps_the_default_destination_and_a_null_category() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, false).await;

    let added = add(
        &h,
        json!({
            "url": "https://example.test/movie.mkv",
            "start_immediately": false,
        }),
    )
    .await;
    assert_eq!(added["destination_dir"], json!(base.display().to_string()));
    let task_id = added["task_id"].as_str().unwrap();
    assert_eq!(h.store.get(task_id).unwrap().unwrap().category, None);
}

#[tokio::test]
async fn switch_on_routes_a_mapped_video_and_persists_its_category() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, true).await;

    let added = add(
        &h,
        json!({
            "url": "https://example.test/Movie.MKV",
            "start_immediately": false,
        }),
    )
    .await;
    assert_eq!(
        added["destination_dir"],
        json!(videos.display().to_string())
    );
    let task_id = added["task_id"].as_str().unwrap().to_string();
    let record = h.store.get(&task_id).unwrap().unwrap();
    assert_eq!(record.category.as_deref(), Some("video"));
    assert_eq!(
        record.final_path,
        videos.join("Movie.MKV").display().to_string()
    );

    // The category is part of the public views.
    let listed = call(&h.manager, "download.list", json!({})).await.unwrap();
    let view = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["task_id"] == json!(task_id))
        .expect("the task is listed");
    assert_eq!(view["category"], json!("video"));
    let status = call(&h.manager, "download.status", json!({ "task_id": task_id }))
        .await
        .unwrap();
    assert_eq!(status["category"], json!("video"));
}

#[tokio::test]
async fn an_unmapped_category_falls_back_to_the_general_folder() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, true).await;

    let added = add(
        &h,
        json!({
            "url": "https://example.test/paper.pdf",
            "start_immediately": false,
        }),
    )
    .await;
    // No subfolder is invented: the general folder is the destination, and
    // the category is still recorded.
    assert_eq!(added["destination_dir"], json!(base.display().to_string()));
    let task_id = added["task_id"].as_str().unwrap();
    assert_eq!(
        h.store.get(task_id).unwrap().unwrap().category.as_deref(),
        Some("documents")
    );
}

#[tokio::test]
async fn an_explicit_destination_wins_over_the_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    let chosen = dir.path().join("chosen");
    configure(&h, &base, &videos, true).await;

    let added = add(
        &h,
        json!({
            "url": "https://example.test/movie.mkv",
            "destination_dir": chosen.display().to_string(),
            "start_immediately": false,
        }),
    )
    .await;
    assert_eq!(
        added["destination_dir"],
        json!(chosen.display().to_string())
    );
}

#[tokio::test]
async fn a_forced_category_wins_over_the_extension() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, true).await;

    let added = add(
        &h,
        json!({
            "url": "https://example.test/movie.mkv",
            "category": "documents",
            "start_immediately": false,
        }),
    )
    .await;
    // `documents` has no mapping, so the folder is the general one, but the
    // task's category is the forced one, not the extension's.
    assert_eq!(added["destination_dir"], json!(base.display().to_string()));
    let task_id = added["task_id"].as_str().unwrap();
    assert_eq!(
        h.store.get(task_id).unwrap().unwrap().category.as_deref(),
        Some("documents")
    );
}

#[tokio::test]
async fn an_unknown_category_is_a_parameter_error() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, true).await;

    let error = call(
        &h.manager,
        "download.add",
        json!({
            "url": "https://example.test/movie.mkv",
            "category": "peliculas",
            "start_immediately": false,
        }),
    )
    .await
    .expect_err("an unknown category must be rejected");
    assert_eq!(error.0, -32602, "{error:?}");
    assert!(h.store.list(None, 10, 0).unwrap().is_empty());
}

#[tokio::test]
async fn torrent_add_routes_by_the_torrent_name() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path());
    let base = dir.path().join("general");
    let videos = dir.path().join("videos");
    configure(&h, &base, &videos, true).await;

    // The add carries the probe result, like a caller that just probed.
    let added = call(
        &h.manager,
        "torrent.add",
        json!({
            "url": "https://example.test/movie.torrent",
            "name": "movie.mkv",
            "info_hash": "0123456789abcdef0123456789abcdef01234567",
            "source_type": "torrent",
            "total_bytes": 4,
            "files": [{ "index": 0, "path": "movie.mkv", "length": 4 }],
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        added["destination_dir"],
        json!(videos.display().to_string())
    );
    let task_id = added["task_id"].as_str().unwrap().to_string();
    let record = h.store.get(&task_id).unwrap().unwrap();
    assert_eq!(record.category.as_deref(), Some("video"));
    assert!(
        record.final_path.starts_with(&videos.display().to_string()),
        "final_path {} must be under {}",
        record.final_path,
        videos.display()
    );
}
