//! Segmenta daemon library: persistence, IPC and task orchestration.
//!
//! The binary in `main.rs` is a thin shell around [`run`]; everything else lives here so
//! the CLI, the GUI and the integration tests share the same contract types.

pub mod browsers;
pub mod cnl2;
pub mod debrid_http;
pub mod debrid_torrent_job;
pub mod events;
pub mod extract;
pub mod gallery;
pub mod inhibit;
pub mod ipc;
pub mod logging;
pub mod manager;
pub mod media;
pub mod pairing;
pub mod postprocess;
pub mod remote;
pub mod remote_tls;
pub mod rpc;
pub mod rss;
pub mod scheduler;
pub mod secrets;
pub mod store;
pub mod stream_media;
pub mod torrent;
pub mod trash;
pub mod update;
pub mod update_helper;
pub mod vpn_relay;
pub mod ziprepair;

/// Re-export used by the integration tests to build a manager without importing the
/// module directly.
pub use self::secrets::{open_with as open_secret_store, SecretStore as SECRET_STORE_TRAIT};

/// Version reported by `system.hello` and `system.status`.
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Directory that holds the database and the fallback secret file.
pub fn data_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("XDG_DATA_HOME") {
        if !dir.is_empty() {
            return std::path::PathBuf::from(dir).join("segmenta");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    std::path::PathBuf::from(home).join(".local/share/segmenta")
}

/// Runtime directory of the socket, following OpenSpec 07 (`%t/segmenta/daemon.sock`).
pub fn runtime_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return std::path::PathBuf::from(dir).join("segmenta");
        }
    }
    // systemd always sets XDG_RUNTIME_DIR; the fallback keeps standalone runs working.
    std::path::PathBuf::from(format!("/tmp/segmenta-{}", unsafe { libc::getuid() }))
}

/// Socket path for the current session.
pub fn socket_path() -> std::path::PathBuf {
    runtime_dir().join("daemon.sock")
}
