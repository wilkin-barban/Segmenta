//! Partial ZIP repair using HTTP Range requests.
//!
//! Contract: T7 (S4) of `odd/tasks/segmenta-hito3-debrid-archivos-torrents.md`.
//!
//! # Safety Invariant
//!
//! This code modifies a file the user already possesses on disk.
//! The only allowable outcomes are:
//! 1. All re-downloaded byte ranges arrive, are buffered in memory, written at their exact
//!    offsets, and `check_archive` passes `Integrity::Ok`; or
//! 2. **Nothing in the file changed at all**.
//!
//! The target file is never opened for writing until every required range has been
//! received and validated into memory. If the remote answers with anything other than `206`
//! (such as `200 OK`), the operation aborts immediately leaving the file byte-identical.
//!
//! Before applying any changes, the original bytes of every affected range are captured.
//! If any positioned write fails mid-loop, or if a panic occurs during write/verify, or if
//! `check_archive` after writing does not report `Integrity::Ok`, all original bytes are
//! restored to their exact offsets via positioned writes and `sync_all()`.
//! The error message explicitly states whether "the original bytes were restored" or, if the
//! restore itself failed, "the file may be in a mixed state".

use crate::extract::{check_archive, zip_corrupted_ranges, ExtractError, Integrity};
use std::path::Path;

/// Maximum total size of damaged spans permitted for in-memory repair (256 MiB).
pub const MAX_REPAIR_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Test-only injection hook to simulate mid-loop write failure.
#[doc(hidden)]
#[cfg(debug_assertions)]
pub static INJECT_WRITE_FAILURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only injection hook to simulate rollback failure.
#[doc(hidden)]
#[cfg(debug_assertions)]
pub static INJECT_ROLLBACK_FAILURE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only injection hook to simulate panic after write.
#[doc(hidden)]
#[cfg(debug_assertions)]
pub static INJECT_PANIC_AFTER_WRITE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Typed errors that can occur during ZIP partial repair.
#[derive(Debug, thiserror::Error)]
pub enum RepairError {
    /// Failure during extraction or archive structure inspection.
    #[error("extract error: {0}")]
    Extract(#[from] ExtractError),

    /// Local filesystem I/O error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Server answered 200 OK instead of 206 Partial Content: remote changed or ranges unsupported.
    #[error("server answered 200 OK: remote changed or does not support ranges")]
    ServerRefusedRange {
        /// HTTP status code (200).
        status: u16,
        /// Explanation message.
        message: String,
    },

    /// Server returned an unexpected HTTP status code.
    #[error("unexpected server status {status}: {message}")]
    UnexpectedStatus {
        /// Received HTTP status code.
        status: u16,
        /// Status explanation.
        message: String,
    },

    /// Network or HTTP transport error.
    #[error("network error: {0}")]
    Network(String),

    /// Response body was shorter or longer than the requested range span.
    #[error("short body: expected {expected} bytes, received {received} bytes")]
    ShortBody {
        /// Expected range byte length.
        expected: usize,
        /// Actual received byte length.
        received: usize,
    },

    /// Damaged byte spans exceed the in-memory repair limit.
    #[error("damaged span or total damaged bytes ({requested} bytes) exceeds repair limit of {limit} bytes: download the file again")]
    SpanTooLarge {
        /// Requested or total span bytes.
        requested: u64,
        /// Maximum permitted repair bytes.
        limit: u64,
    },

    /// A write error occurred while applying repaired ranges.
    #[error("write error: {message}")]
    WriteFailed {
        /// Detailed message describing the failure and rollback outcome.
        message: String,
    },

    /// Repaired bytes were written to disk, but subsequent archive verification failed.
    #[error("post-write verification failed: {message}")]
    PostWriteVerificationFailed {
        /// Detailed failure message describing verification and rollback outcome.
        message: String,
    },
}

fn rollback(
    file: &std::fs::File,
    original_ranges: &[(u64, Vec<u8>)],
) -> Result<(), std::io::Error> {
    #[cfg(debug_assertions)]
    if INJECT_ROLLBACK_FAILURE.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(std::io::Error::other("injected rollback failure"));
    }
    use std::os::unix::fs::FileExt;
    for (start_offset, orig_data) in original_ranges {
        file.write_all_at(orig_data, *start_offset)?;
    }
    file.sync_all()?;
    Ok(())
}

/// Repair corrupted entries in `path` by re-downloading damaged byte ranges from `url`.
///
/// Returns the number of repaired ranges on success.
pub async fn repair_archive(
    path: &Path,
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    password: Option<&str>,
) -> Result<usize, RepairError> {
    let path_buf = path.to_path_buf();
    let pass = password.map(str::to_string);
    let ranges =
        tokio::task::spawn_blocking(move || zip_corrupted_ranges(&path_buf, pass.as_deref()))
            .await
            .map_err(|err| RepairError::Extract(ExtractError::Corrupted(err.to_string())))??;

    if ranges.is_empty() {
        let p = path.to_path_buf();
        let pass = password.map(str::to_string);
        let search = crate::postprocess::engine_search_path();
        let integrity =
            tokio::task::spawn_blocking(move || check_archive(&p, pass.as_deref(), &search))
                .await
                .unwrap_or(Integrity::Unsupported);

        if integrity == Integrity::Ok {
            return Ok(0);
        }
    }

    // Refuse damaged spans exceeding MAX_REPAIR_TOTAL_BYTES before buffering or writing.
    let mut total_span_bytes: u64 = 0;
    for &(start, end) in &ranges {
        if start > end {
            return Err(RepairError::Extract(ExtractError::Corrupted(
                "invalid byte range: start > end".to_string(),
            )));
        }
        let span_len = end - start + 1;
        if span_len > MAX_REPAIR_TOTAL_BYTES {
            return Err(RepairError::SpanTooLarge {
                requested: span_len,
                limit: MAX_REPAIR_TOTAL_BYTES,
            });
        }
        total_span_bytes = total_span_bytes.saturating_add(span_len);
        if total_span_bytes > MAX_REPAIR_TOTAL_BYTES {
            return Err(RepairError::SpanTooLarge {
                requested: total_span_bytes,
                limit: MAX_REPAIR_TOTAL_BYTES,
            });
        }
    }

    let client = reqwest::Client::builder()
        .build()
        .map_err(|err| RepairError::Network(err.to_string()))?;

    // Buffer ALL ranges in memory before opening the file for writing.
    let mut buffered_ranges = Vec::with_capacity(ranges.len());

    for &(start, end) in &ranges {
        let mut req = client
            .get(url)
            .header("Range", format!("bytes={start}-{end}"));

        if let Some(etag_val) = etag {
            req = req.header("If-Range", etag_val);
        } else if let Some(lm_val) = last_modified {
            req = req.header("If-Range", lm_val);
        }

        let response = req
            .send()
            .await
            .map_err(|err| RepairError::Network(err.to_string()))?;

        let status = response.status();
        if status == reqwest::StatusCode::OK {
            return Err(RepairError::ServerRefusedRange {
                status: 200,
                message: "server answered 200 OK: remote changed or does not support ranges"
                    .to_string(),
            });
        }
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(RepairError::UnexpectedStatus {
                status: status.as_u16(),
                message: format!("expected 206 Partial Content, got {status}"),
            });
        }

        let bytes = response
            .bytes()
            .await
            .map_err(|err| RepairError::Network(err.to_string()))?;

        let expected_len = (end - start + 1) as usize;
        if bytes.len() != expected_len {
            return Err(RepairError::ShortBody {
                expected: expected_len,
                received: bytes.len(),
            });
        }

        buffered_ranges.push((start, bytes.to_vec()));
    }

    // Every range has been downloaded and verified in memory.
    // Now and only now, open the target file for writing.
    let target_path = path.to_path_buf();
    let pass = password.map(str::to_string);
    let repaired_count = buffered_ranges.len();

    tokio::task::spawn_blocking(move || -> Result<(), RepairError> {
        use std::os::unix::fs::FileExt;

        let file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&target_path)
        {
            Ok(f) => f,
            Err(err) => {
                return Err(RepairError::WriteFailed {
                    message: format!(
                        "cannot open archive for writing: {err}; the original bytes were restored"
                    ),
                });
            }
        };

        // 1. Read current bytes of every range into memory before writing anything
        let mut original_ranges = Vec::with_capacity(buffered_ranges.len());
        for (start_offset, new_data) in &buffered_ranges {
            let mut orig_buf = vec![0u8; new_data.len()];
            if let Err(err) = file.read_exact_at(&mut orig_buf, *start_offset) {
                return Err(RepairError::WriteFailed {
                    message: format!(
                        "cannot read original bytes: {err}; the original bytes were restored"
                    ),
                });
            }
            original_ranges.push((*start_offset, orig_buf));
        }

        // 2. Wrap write + verify body with catch_unwind to ensure rollback on panic
        let write_and_verify_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || -> Result<(), RepairError> {
                for (_idx, (start_offset, data)) in buffered_ranges.iter().enumerate() {
                    #[cfg(debug_assertions)]
                    if INJECT_WRITE_FAILURE.load(std::sync::atomic::Ordering::SeqCst) && _idx > 0 {
                        let rollback_msg = match rollback(&file, &original_ranges) {
                            Ok(()) => "the original bytes were restored",
                            Err(_) => "the file may be in a mixed state",
                        };
                        return Err(RepairError::WriteFailed {
                            message: format!("simulated write failure; {rollback_msg}"),
                        });
                    }

                    if let Err(write_err) = file.write_all_at(data, *start_offset) {
                        let rollback_msg = match rollback(&file, &original_ranges) {
                            Ok(()) => "the original bytes were restored",
                            Err(_) => "the file may be in a mixed state",
                        };
                        return Err(RepairError::WriteFailed {
                            message: format!("write failed: {write_err}; {rollback_msg}"),
                        });
                    }
                }

                if let Err(sync_err) = file.sync_all() {
                    let rollback_msg = match rollback(&file, &original_ranges) {
                        Ok(()) => "the original bytes were restored",
                        Err(_) => "the file may be in a mixed state",
                    };
                    return Err(RepairError::WriteFailed {
                        message: format!("sync failed: {sync_err}; {rollback_msg}"),
                    });
                }

                #[cfg(debug_assertions)]
                if INJECT_PANIC_AFTER_WRITE.load(std::sync::atomic::Ordering::SeqCst) {
                    panic!("simulated panic after write");
                }

                // 3. Re-run check_archive and require Integrity::Ok
                let search = crate::postprocess::engine_search_path();
                let integrity = check_archive(&target_path, pass.as_deref(), &search);
                if integrity != Integrity::Ok {
                    let rollback_msg = match rollback(&file, &original_ranges) {
                        Ok(()) => "the original bytes were restored",
                        Err(_) => "the file may be in a mixed state",
                    };
                    let detail = match integrity {
                        Integrity::Corrupted { message } => message,
                        Integrity::Unsupported => "unsupported archive format".to_string(),
                        Integrity::Skipped { reason } => reason,
                        Integrity::Ok => unreachable!(),
                    };
                    return Err(RepairError::PostWriteVerificationFailed {
                        message: format!("verification failed: {detail}; {rollback_msg}"),
                    });
                }

                Ok(())
            },
        ));

        match write_and_verify_result {
            Ok(inner_res) => inner_res,
            Err(panic_payload) => {
                let panic_msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                let rollback_msg = match rollback(&file, &original_ranges) {
                    Ok(()) => "the original bytes were restored",
                    Err(_) => "the file may be in a mixed state",
                };
                Err(RepairError::WriteFailed {
                    message: format!("panic occurred during repair: {panic_msg}; {rollback_msg}"),
                })
            }
        }
    })
    .await
    .map_err(|err| RepairError::WriteFailed {
        message: format!("blocking task could not run: {err}; the file may be in a mixed state"),
    })??;

    Ok(repaired_count)
}
