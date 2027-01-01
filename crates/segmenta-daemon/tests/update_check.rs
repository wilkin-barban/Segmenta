//! Self-update checker against a local fake releases feed (0.8.1).
//!
//! The daemon under test is a debug build, so `SEGMENTA_UPDATE_FEED_URL` may
//! point it at a loopback stand-in for the GitHub API (release builds ignore
//! the variable). The test walks the whole decision surface of the checker:
//! a find is persisted and offered, «postpone» silences it for a week, «skip»
//! silences it for good, and a second check rides the ETag (304) without
//! recording the same find twice.

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FEED_BODY: &str = r###"{
    "tag_name": "v99.0.0",
    "name": "Segmenta 99.0.0",
    "body": "## Novedades\n\n- Todo se actualiza solo.",
    "html_url": "https://example.test/releases/v99.0.0",
    "assets": [
        {
            "name": "segmenta_99.0.0-1_amd64.deb",
            "browser_download_url": "https://example.test/segmenta.deb",
            "size": 4242,
            "digest": "sha256:abababababababababababababababababababababababababababababababab"
        }
    ]
}"###;

/// Minimal HTTP/1.1 feed: 200 with an ETag the first time, 304 when the
/// client proves it already holds that ETag.
fn spawn_feed() -> (String, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let saw_conditional = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&saw_conditional);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 64 * 1024 {
                match stream.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => request.push(byte[0]),
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let response = if request.contains("if-none-match: \"seg-99\"") {
                flag.store(true, Ordering::SeqCst);
                "HTTP/1.1 304 Not Modified\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string()
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\netag: \"seg-99\"\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    FEED_BODY.len(),
                    FEED_BODY
                )
            };
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (
        format!("http://127.0.0.1:{port}/releases/latest"),
        saw_conditional,
    )
}

struct Daemon {
    child: Child,
    base: PathBuf,
}

impl Daemon {
    fn fresh(feed_url: &str) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        std::mem::forget(dir);
        let child = Command::new(env!("CARGO_BIN_EXE_segmenta-daemon"))
            .env("SEGMENTA_SOCKET", base.join("daemon.sock"))
            .env("XDG_RUNTIME_DIR", &base)
            .env("SEGMENTA_SECRET_TOOL", common::fake_secret_tool(&base))
            .env("XDG_DATA_HOME", base.join("data"))
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_STATE_HOME", base.join("state"))
            .env("SEGMENTA_UPDATE_FEED_URL", feed_url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon { child, base };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !daemon.socket().exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(daemon.socket().exists(), "the daemon never started");
        daemon
    }

    fn socket(&self) -> PathBuf {
        self.base.join("daemon.sock")
    }

    fn call(&self, method: &str, params: Value) -> Value {
        let mut stream = UnixStream::connect(self.socket()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        writeln!(
            stream,
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply.get("result").is_some() || reply.get("error").is_some() {
                return reply;
            }
        }
    }

    fn status(&self) -> Value {
        self.call("update.status", json!({}))["result"].clone()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn the_checker_finds_postpones_skips_and_revalidates() {
    let (feed_url, saw_conditional) = spawn_feed();
    let daemon = Daemon::fresh(&feed_url);

    // The startup check (or an explicit one) finds 99.0.0 and offers it.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut status = daemon.status();
    while status["latest"].is_null() && Instant::now() < deadline {
        let _ = daemon.call("update.check_now", json!({}));
        status = daemon.status();
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(status["latest"]["version"], "99.0.0", "status: {status}");
    assert_eq!(status["update_available"], true);
    assert_eq!(status["offered"], true);
    assert!(status["last_check_ms"].as_u64().unwrap() > 0);
    // The find is recorded a breath after the latest version is persisted (same
    // check, two writes): poll for the record instead of racing it.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = daemon.status();
    while !status["history"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["event"] == "found")
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
        status = daemon.status();
    }
    let finds = status["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["event"] == "found")
        .count();
    assert_eq!(finds, 1, "the find is recorded once: {status}");

    // «Ahora no»: the version is silenced, with a week-long window.
    let status = daemon.call("update.postpone", json!({ "version": "99.0.0" }))["result"].clone();
    assert_eq!(status["offered"], false);
    assert_eq!(status["postponed_version"], "99.0.0");
    assert!(
        status["postponed_until_ms"].as_u64().unwrap() > status["last_check_ms"].as_u64().unwrap()
    );

    // «Saltar esta versión»: never offered again.
    let status = daemon.call("update.skip", json!({ "version": "99.0.0" }))["result"].clone();
    assert_eq!(status["skipped_version"], "99.0.0");
    assert_eq!(status["offered"], false);

    // A second check revalidates with the stored ETag: 304, the find stands,
    // and no second `found` lands in the history.
    let status = daemon.call("update.check_now", json!({}))["result"].clone();
    assert!(
        saw_conditional.load(Ordering::SeqCst),
        "the second check must send If-None-Match"
    );
    assert_eq!(status["latest"]["version"], "99.0.0");
    let finds = status["history"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["event"] == "found")
        .count();
    assert_eq!(finds, 1, "a 304 does not re-record the find: {status}");
}
