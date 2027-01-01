//! Torrent download orchestration using `librqbit`.
//!
//! [`probe_torrent`] reads the metainfo and reports what the daemon persists:
//!
//! - Multi-file metainfo (`info.files`) reports `total_bytes` as the sum of the file
//!   lengths (never `info.length`, which BEP 3 forbids alongside `files`), `name` from
//!   `info.name`, and one `files` entry per `info.files` entry with `index` contiguous
//!   from 0, the sanitized relative `path`, its `length` and `selected`. Nothing tracks
//!   a per-file selection yet, so `selected` is always `true`.
//! - Single-file metainfo (`info.length`, no `files`) keeps its 0.1.x shape:
//!   `total_bytes` is `info.length` and `files` carries exactly one entry (`index` 0,
//!   `path` from `info.name`, its `length`, `selected: true`). The array is empty only
//!   when there is no file to report (magnets, and a degenerate `info.files: []`), so a
//!   decoded single-file `.torrent` always reports exactly one entry. That is the single
//!   decision for the whole module.
//! - Every path component goes through [`segmenta_core::filename::sanitize_filename`],
//!   which drops directory prefixes (so `../escape.bin`, `/etc/passwd` and
//!   `dir\..\evil.dll` collapse to plain file names) and removes control characters.
//!   A component with nothing usable left (`..`, `.`, empty) rejects the metainfo with
//!   the same invalid-params error used for undecodable bencode instead of being
//!   repaired into an escaping path. `name` is still reported raw (lossy UTF-8) with
//!   its original meaning: [`sanitize_torrent_path`] is what guards the filesystem
//!   write.
//! - The declared `pieces` budget has to cover the summed length exactly (one 20-byte
//!   hash per `piece length` slice, the last one possibly partial). A metainfo whose
//!   hashes disagree with the lengths is rejected with that same invalid-params error
//!   rather than silently reporting a truncated total.

use crate::rpc::RpcError;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn sanitize_torrent_path(base_dir: &Path, raw_path: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw_path);
    if path.is_absolute() {
        return Err(format!("absolute path rejected: {raw_path}"));
    }
    let mut resolved = base_dir.to_path_buf();
    for component in path.components() {
        match component {
            std::path::Component::Normal(s) => {
                let s_str = s.to_string_lossy();
                if s_str == ".." || s_str == "." {
                    return Err(format!("directory traversal rejected: {raw_path}"));
                }
                if let Some(safe_comp) = segmenta_core::filename::sanitize_filename(&s_str) {
                    resolved.push(safe_comp);
                } else {
                    return Err(format!("invalid path component: {s_str}"));
                }
            }
            std::path::Component::ParentDir | std::path::Component::CurDir => {
                return Err(format!("directory traversal rejected: {raw_path}"));
            }
            _ => {
                return Err(format!("invalid component in path: {raw_path}"));
            }
        }
    }
    if !resolved.starts_with(base_dir) {
        return Err(format!("path escapes base directory: {raw_path}"));
    }
    Ok(resolved)
}

/// One file reported by the probe.
struct ProbeFile {
    index: usize,
    path: String,
    length: u64,
    selected: bool,
    /// Whether something already sits at this file's destination path
    /// (Fase 5, item 9). The probe itself has no destination or store, so it
    /// reports `false` and the manager fills the real value in.
    exists: bool,
    /// Whether that destination path belongs to a registered task.
    owned: bool,
}

impl ProbeFile {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "path": self.path,
            "length": self.length,
            "selected": self.selected,
            "exists": self.exists,
            "owned": self.owned,
        })
    }
}

/// Sanitize one `info.files[].path` list into a relative path.
///
/// Components keep their order and are joined with `/`. A component that sanitizes to
/// nothing is hostile input (a bare `..`, `.` or an empty string) and rejects the
/// metainfo: there is no name to invent that would stay inside the download directory.
fn sanitize_path_components(components: &[&[u8]]) -> Result<String, RpcError> {
    if components.is_empty() {
        return Err(RpcError::invalid_params(
            "invalid .torrent: a file entry has no path components",
        ));
    }
    let mut parts = Vec::with_capacity(components.len());
    for component in components {
        let raw = String::from_utf8_lossy(component);
        let Some(safe) = segmenta_core::filename::sanitize_filename(&raw) else {
            return Err(RpcError::invalid_params(format!(
                "invalid .torrent: unusable path component `{raw}`"
            )));
        };
        parts.push(safe);
    }
    Ok(parts.join("/"))
}

/// Check that `info.pieces` declares one 20-byte hash per `piece_length` slice of
/// `total`, the last piece possibly partial.
fn validate_piece_budget(total: u64, piece_length: u32, pieces_len: usize) -> Result<(), RpcError> {
    if piece_length == 0 {
        return Err(RpcError::invalid_params(
            "invalid .torrent: info.piece length is zero",
        ));
    }
    if pieces_len % 20 != 0 {
        return Err(RpcError::invalid_params(format!(
            "invalid .torrent: info.pieces is {pieces_len} bytes, not a whole number of 20-byte piece hashes"
        )));
    }
    let expected = total.div_ceil(u64::from(piece_length));
    let declared = (pieces_len / 20) as u64;
    if declared != expected {
        return Err(RpcError::invalid_params(format!(
            "invalid .torrent: {declared} piece hashes declared, {expected} needed for {total} bytes"
        )));
    }
    Ok(())
}

/// Turn a decoded `info` dict into the reported total and file list.
fn probe_metainfo(
    info: &librqbit::TorrentMetaV1Info<&[u8]>,
    name: &str,
) -> Result<(u64, Vec<ProbeFile>), RpcError> {
    if let Some(files) = info.files.as_ref() {
        let mut total = 0u64;
        let mut entries = Vec::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            total = total.checked_add(file.length).ok_or_else(|| {
                RpcError::invalid_params("invalid .torrent: file lengths overflow u64")
            })?;
            entries.push(ProbeFile {
                index,
                path: sanitize_path_components(&file.path)?,
                length: file.length,
                selected: true,
                exists: false,
                owned: false,
            });
        }
        validate_piece_budget(total, info.piece_length, info.pieces.len())?;
        return Ok((total, entries));
    }

    let length = info.length.unwrap_or(0);
    if info.length.is_some() {
        validate_piece_budget(length, info.piece_length, info.pieces.len())?;
    }
    let entries = vec![ProbeFile {
        index: 0,
        path: sanitize_path_components(&[name.as_bytes()])?,
        length,
        selected: true,
        exists: false,
        owned: false,
    }];
    Ok((length, entries))
}

pub async fn probe_torrent(
    client: &reqwest::Client,
    url_or_magnet: &str,
) -> Result<Value, RpcError> {
    if url_or_magnet.starts_with("magnet:") {
        let magnet = librqbit::Magnet::parse(url_or_magnet)
            .map_err(|err| RpcError::invalid_params(format!("invalid magnet URL: {err}")))?;
        let name = magnet
            .name
            .clone()
            .unwrap_or_else(|| "magnet_download".to_string());
        Ok(json!({
            "name": name,
            "info_hash": "",
            "total_bytes": null,
            "files": [],
            "collisions": [],
            "source_type": "magnet",
        }))
    } else {
        let parsed_url = url::Url::parse(url_or_magnet)
            .map_err(|err| RpcError::invalid_params(format!("invalid torrent URL: {err}")))?;
        let response = client
            .get(parsed_url.as_str())
            .send()
            .await
            .map_err(|err| RpcError::new(1004, "ERR_NETWORK", err.to_string()))?;
        let bytes = response
            .bytes()
            .await
            .map_err(|err| RpcError::new(1004, "ERR_NETWORK", err.to_string()))?;
        let meta = librqbit_bencode::from_bytes::<librqbit::TorrentMetaV1<&[u8]>>(&bytes)
            .map_err(|err| RpcError::invalid_params(format!("invalid .torrent bencode: {err}")))?;
        let name = String::from_utf8_lossy(meta.info.data.name.unwrap_or(b"torrent")).to_string();
        let (total_bytes, files) = probe_metainfo(&meta.info.data, &name)?;
        let files: Vec<Value> = files.iter().map(ProbeFile::to_json).collect();

        Ok(json!({
            "name": name,
            "info_hash": "",
            "total_bytes": total_bytes,
            "files": files,
            "collisions": [],
            "source_type": "torrent",
        }))
    }
}

/// Progress of a running torrent, as reported by `handle.stats()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TorrentProgress {
    /// Bytes already written.
    pub downloaded: u64,
    /// Declared total size.
    pub total: u64,
    /// The torrent finished downloading.
    pub finished: bool,
}

/// One process-wide session: `librqbit` must not be recreated per task or chunk.
static SESSION: tokio::sync::OnceCell<std::sync::Arc<librqbit::Session>> =
    tokio::sync::OnceCell::const_new();

/// Build the session options, binding every socket to `vpn_interface` when it is set.
///
/// librqbit documents `bind_device_name` as covering DHT, BT-UDP, BT-TCP, trackers and LSD
/// with `SO_BINDTODEVICE` on Linux. With a tunnel we also turn off the two things that could
/// talk outside it by design: LSD multicast and the inbound listener (no port is exposed
/// and no UPnP request is made). DHT stays enabled but bound, so discovery never leaves the
/// device either.
pub fn session_options(vpn_interface: Option<&str>) -> librqbit::SessionOptions {
    let mut options = librqbit::SessionOptions::default();
    let Some(interface) = vpn_interface.filter(|name| !name.trim().is_empty()) else {
        return options;
    };
    options.bind_device_name = Some(interface.to_string());
    options.disable_local_service_discovery = true;
    // Without a listener nothing can arrive from outside the tunnel, and no UPnP mapping
    // is requested; outgoing peers and trackers still work.
    options.listen = None;
    options
}

/// Returns the shared session, creating it on first use.
pub async fn shared_session(
    output_dir: &Path,
    vpn_interface: Option<&str>,
) -> Result<std::sync::Arc<librqbit::Session>, String> {
    SESSION
        .get_or_try_init(|| async {
            librqbit::Session::new_with_opts(
                output_dir.to_path_buf(),
                session_options(vpn_interface),
            )
            .await
            .map_err(|err| err.to_string())
        })
        .await
        .cloned()
}

/// Adds a magnet or `.torrent` URL and drives it to completion.
///
/// Seeding stays off: the task stops as soon as the payload is complete, and a
/// cancellation deletes the torrent from the session without touching the data.
///
/// `sequential` asks librqbit for the first pieces of the payload, which is what makes an
/// early play possible. The backend has no whole-torrent sequential switch: opening a
/// [`librqbit::FileStream`] is the only public way to move piece priority, so one stream
/// per file is held open while the task runs and dropped with it — every file gets its
/// head prioritized, not only the first one. Without those handles the pieces come in
/// whatever order the peers offer, and the caller must not promise ordered playback.
/// The `only_files` for librqbit from the indexes the user selected
/// (Fase 5, item 8).
///
/// A strict subset maps to `Some(indexes)`; everything selected maps to
/// `None`, which is exactly the historical behaviour (no restriction).
pub fn only_files_for(selected: &[usize], file_count: usize) -> Option<Vec<usize>> {
    if selected.len() < file_count {
        Some(selected.to_vec())
    } else {
        None
    }
}

/// The options `run_torrent` hands librqbit.
///
/// `overwrite` stays `true`: files owned by Segmenta need it to resume, and
/// foreign files are guarded before the add, in `torrent.add`
/// (`ERR_FILE_COLLISION`), never by weakening this.
pub fn add_torrent_options(only_files: Option<Vec<usize>>) -> librqbit::AddTorrentOptions {
    librqbit::AddTorrentOptions {
        overwrite: true,
        paused: false,
        only_files,
        ..Default::default()
    }
}

pub async fn run_torrent(
    session: std::sync::Arc<librqbit::Session>,
    source: String,
    cancel: segmenta_core::engine::Canceller,
    sequential: bool,
    file_count: usize,
    only_files: Option<Vec<usize>>,
    mut on_progress: impl FnMut(TorrentProgress),
) -> Result<(), String> {
    let response = session
        .add_torrent(
            librqbit::AddTorrent::from_url(source),
            Some(add_torrent_options(only_files)),
        )
        .await
        .map_err(|err| err.to_string())?;
    let (id, handle) = match response {
        librqbit::AddTorrentResponse::Added(id, handle)
        | librqbit::AddTorrentResponse::AlreadyManaged(id, handle) => (id, handle),
        librqbit::AddTorrentResponse::ListOnly(_) => {
            return Err("the torrent was opened in list-only mode".to_string())
        }
    };
    // Held for the whole task: dropping a stream is what stops its prioritization.
    // One stream per file (capped: a torrent with thousands of files must not turn
    // the priority hint into a resource problem), so sequential mode covers the
    // whole payload instead of only the first file.
    let mut _priority = Vec::new();
    if sequential {
        for index in 0..file_count.min(64) {
            match handle.clone().stream(index).await {
                Ok(stream) => _priority.push(stream),
                Err(err) => {
                    tracing::info!(error = %err, file = index, "sequential priority is unavailable for this file");
                }
            }
        }
    }
    loop {
        if cancel.is_cancelled() {
            let _ = session
                .delete(librqbit::api::TorrentIdOrHash::Id(id), false)
                .await;
            return Err("cancelled".to_string());
        }
        let stats = handle.stats();
        on_progress(TorrentProgress {
            downloaded: stats.progress_bytes,
            total: stats.total_bytes,
            finished: stats.finished,
        });
        if stats.finished {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{add_torrent_options, only_files_for};

    #[test]
    fn only_files_is_none_when_everything_is_selected() {
        assert_eq!(only_files_for(&[0, 1, 2], 3), None);
        assert_eq!(only_files_for(&[], 0), None);
    }

    #[test]
    fn only_files_carries_exactly_the_selected_indexes_of_a_strict_subset() {
        assert_eq!(only_files_for(&[0, 2], 3), Some(vec![0, 2]));
        assert_eq!(only_files_for(&[], 3), Some(vec![]));
    }

    #[test]
    fn add_options_keep_overwrite_and_carry_only_files() {
        let options = add_torrent_options(Some(vec![1, 3]));
        assert!(options.overwrite);
        assert!(!options.paused);
        assert_eq!(options.only_files, Some(vec![1, 3]));
        assert_eq!(add_torrent_options(None).only_files, None);
    }
}
