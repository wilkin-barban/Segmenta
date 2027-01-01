//! Self-update download and verification against a local fake feed (0.8.1).
//!
//! The feed serves a release whose `.deb` asset is a tiny payload with a known
//! SHA-256, plus the running version's own release for the rollback kit. The
//! test walks the staged flow end to end: check → background download →
//! digest verification → `ready`, the package on disk byte for byte, the
//! rollback kit beside it, and `update.apply` accepting the staged update.

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PAYLOAD: &[u8] = b"segmenta fake deb payload for tests";
const PAYLOAD_SHA256: &str = "7178bf033cbf07359e07f845e6254bc7257b57b10a317d09b8ed015e0d6becb7";

fn release_body(tag: &str, version: &str, port: u16) -> String {
    format!(
        r###"{{
    "tag_name": "{tag}",
    "name": "Segmenta {version}",
    "body": "## Novedades\n\n- Mejoras.",
    "html_url": "https://example.test/releases/{tag}",
    "assets": [
        {{
            "name": "segmenta_{version}-1_amd64.deb",
            "browser_download_url": "http://127.0.0.1:{port}/segmenta.deb",
            "size": {size},
            "digest": "sha256:{PAYLOAD_SHA256}"
        }}
    ]
}}"###,
        size = PAYLOAD.len()
    )
}

/// Minimal HTTP/1.1 feed: the latest release, the running version's release
/// (for the rollback kit) and the package payload itself.
fn spawn_feed() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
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
            let request = String::from_utf8_lossy(&request).to_string();
            // The tag release echoes whatever tag was asked for, so the kit
            // always matches the daemon under test, whichever version it is.
            let tag_body = request.find("/releases/tags/").map(|start| {
                let tag = request[start + "/releases/tags/".len()..]
                    .split(|c: char| c.is_whitespace() || c == '/' || c == '?')
                    .next()
                    .unwrap_or("v0.0.0")
                    .to_string();
                let version = tag.strip_prefix('v').unwrap_or(&tag).to_string();
                release_body(&tag, &version, port)
            });
            let (status, content_type, body): (&str, &str, Vec<u8>) =
                if let Some(tag_body) = tag_body {
                    ("200 OK", "application/json", tag_body.into_bytes())
                } else if request.contains("/segmenta.deb") {
                    ("200 OK", "application/octet-stream", PAYLOAD.to_vec())
                } else {
                    (
                        "200 OK",
                        "application/json",
                        release_body("v99.0.0", "99.0.0", port).into_bytes(),
                    )
                };
            let response = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });
    format!("http://127.0.0.1:{port}/releases/latest")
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
fn a_found_release_is_downloaded_verified_and_staged() {
    let feed_url = spawn_feed();
    let daemon = Daemon::fresh(&feed_url);

    // The check finds 99.0.0 and the background download stages it.
    let _ = daemon.call("update.check_now", json!({}));
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut status = daemon.status();
    while status["phase"] != "ready" && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
        status = daemon.status();
    }
    assert_eq!(status["phase"], "ready", "status: {status}");
    assert_eq!(status["ready_version"], "99.0.0");

    // The rollback kit is best-effort and can land a moment after the phase
    // turns ready (a later check can flip the phase from the staged marker
    // while the kit is still downloading): wait for its file, then assert
    // on it and on its history event at full strength.
    let current = status["current_version"].as_str().unwrap().to_string();
    let updates = daemon.base.join("state/segmenta/updates");
    let kit_path = updates.join(format!("rollback/segmenta-{current}.deb"));
    let kit_deadline = Instant::now() + Duration::from_secs(20);
    while !kit_path.exists() && Instant::now() < kit_deadline {
        std::thread::sleep(Duration::from_millis(100));
        status = daemon.status();
    }
    assert!(kit_path.exists(), "the rollback kit never landed");
    let events: Vec<&str> = status["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["event"].as_str().unwrap())
        .collect();
    assert!(events.contains(&"downloaded"), "history: {events:?}");
    assert!(events.contains(&"verified"), "history: {events:?}");
    assert!(events.contains(&"rollback_ready"), "history: {events:?}");

    // The staged package is the payload, byte for byte, and the rollback kit
    // holds the running version's package beside it.
    let staged = std::fs::read(updates.join("segmenta-99.0.0.deb")).unwrap();
    assert_eq!(staged, PAYLOAD);
    let kit = std::fs::read(&kit_path).unwrap();
    assert_eq!(kit, PAYLOAD);

    // Apply accepts the staged update and moves the phase on.
    let status = daemon.call("update.apply", json!({}))["result"].clone();
    assert_eq!(status["phase"], "installing", "status: {status}");
}
