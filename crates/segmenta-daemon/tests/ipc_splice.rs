//! Regression test: a request frame split across two writes must survive
//! event delivery on the same connection.
//!
//! The daemon's per-connection loop used to create a fresh `read_frame`
//! future on every `tokio::select!` round. `read_frame` consumes partial
//! frame bytes from the `BufReader` into a future-local buffer, so when a
//! `download.event` won the `select!` mid-frame, the future was dropped and
//! the already-consumed prefix was lost; the rest of the line was then
//! parsed as a new frame and answered with a spurious `PARSE_ERROR`
//! (`invalid type: string ","` for a request cut right after
//! `{"jsonrpc":"2.0`). This is the failure that surfaced as the RSS edit
//! test intermittent in CI (run 53068699580).
//!
//! Method: one connection sends a request in two writes, cut exactly where
//! the CI failure was cut. Between the writes, continuous event traffic is
//! delivered on that same connection (each drained notification proves the
//! event branch of the `select!` ran while the partial frame was
//! outstanding). With the fix, every round must be answered with the normal
//! result and the events must still arrive. A control round does the same
//! split write on a quiet daemon.

mod common;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Daemon {
    child: Child,
    base: PathBuf,
}

impl Daemon {
    fn fresh() -> Daemon {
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
        daemon.call(
            "settings.update",
            json!({
                "download_dir": daemon.base.join("dl").display().to_string(),
                "allow_local_downloads": true
            }),
        );
        daemon
    }

    fn socket(&self) -> PathBuf {
        self.base.join("daemon.sock")
    }

    /// One request on a throwaway connection (same helper shape as rss.rs).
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
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const PREFIX: &str = "{\"jsonrpc\":\"2.0";
const SUFFIX: &str = "\",\"id\":1,\"method\":\"system.hello\",\"params\":{}}\n";

/// Read frames from `reader` until a reply (result/error) shows up or the
/// deadline passes. Returns (reply, notifications_seen).
fn read_reply(reader: &mut BufReader<UnixStream>, wait: Duration) -> (Option<Value>, usize) {
    let deadline = Instant::now() + wait;
    let mut notifications = 0;
    loop {
        if Instant::now() > deadline {
            return (None, notifications);
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return (None, notifications),
            Ok(_) => {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if value.get("method").is_some() {
                    notifications += 1;
                    continue;
                }
                if value.get("result").is_some() || value.get("error").is_some() {
                    return (Some(value), notifications);
                }
            }
            Err(_) => return (None, notifications),
        }
    }
}

/// One split-write round: write the prefix, let the daemon consume it (and,
/// if traffic is running, let events be delivered on this connection), then
/// complete the frame. Returns the reply and how many notifications were
/// seen on the connection before the reply.
fn split_round(daemon: &Daemon, settle: Duration) -> (Option<Value>, usize) {
    let mut stream = UnixStream::connect(daemon.socket()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    // Write only the prefix: no newline, so the daemon's frame reader
    // consumes it into its buffer and pends waiting for the rest of the line.
    stream.write_all(PREFIX.as_bytes()).unwrap();
    stream.flush().unwrap();
    // Let the daemon consume the prefix and deliver any pending events on
    // this connection while the partial frame is outstanding.
    std::thread::sleep(settle);
    // Drain whatever notifications arrived meanwhile (proof the event branch
    // ran on this connection), then complete the frame. The drain is bounded
    // in lines and in time: under continuous traffic a notification-only
    // drain would never see the read timeout and never finish.
    let mut drained = 0usize;
    let drain_deadline = Instant::now() + Duration::from_millis(700);
    loop {
        if drained >= 60 || Instant::now() > drain_deadline {
            break;
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                if line.contains("\"method\"") {
                    drained += 1;
                }
            }
            Err(_) => break,
        }
    }
    stream.write_all(SUFFIX.as_bytes()).unwrap();
    stream.flush().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (reply, more) = read_reply(&mut reader, Duration::from_secs(5));
    (reply, drained + more)
}

#[test]
fn split_write_without_events_is_harmless() {
    let daemon = Daemon::fresh();
    let (reply, _) = split_round(&daemon, Duration::from_millis(400));
    let reply = reply.expect("the daemon must answer the completed frame");
    assert!(
        reply.get("result").is_some(),
        "control round must succeed without event traffic: {reply}"
    );
}

#[test]
fn split_write_with_events_must_not_splice_the_frame() {
    let daemon = Daemon::fresh();

    // Continuous event traffic: a background thread keeps adding downloads
    // that fail instantly (127.0.0.1:9 refuses), so the bus publishes
    // task_added / state_changed envelopes to every connection non-stop.
    let stop = Arc::new(AtomicBool::new(false));
    let traffic = {
        let socket = daemon.socket();
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                if let Ok(mut stream) = UnixStream::connect(&socket) {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let req = json!({
                        "jsonrpc": "2.0", "id": 1, "method": "download.add",
                        "params": { "url": format!("http://127.0.0.1:9/f{n}.bin") }
                    });
                    let _ = writeln!(stream, "{req}");
                    let mut reader = BufReader::new(stream);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        if Instant::now() > deadline {
                            break;
                        }
                        let mut line = String::new();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                if line.contains("\"result\"") || line.contains("\"error\"") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        })
    };

    let rounds = 20;
    let mut clean = 0;
    let mut parse_errors = 0;
    let mut other = 0;
    let mut notifications_total = 0usize;
    for round in 0..rounds {
        let (reply, notifications) = split_round(&daemon, Duration::from_millis(350));
        notifications_total += notifications;
        match &reply {
            Some(reply) if reply.get("result").is_some() => {
                clean += 1;
            }
            Some(reply) if reply["error"]["data"]["code"] == json!("PARSE_ERROR") => {
                parse_errors += 1;
                println!("round {round}: SPLICED FRAME (PARSE_ERROR): {reply}");
            }
            other_reply => {
                other += 1;
                println!("round {round}: unexpected outcome: {other_reply:?}");
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _ = traffic.join();
    println!(
        "SUMMARY: clean {clean}/{rounds}, parse_errors {parse_errors}/{rounds}, \
         other {other}/{rounds}, notifications seen {notifications_total}"
    );
    assert!(
        notifications_total > 0,
        "no event was delivered during the split frames; the overlap was never exercised"
    );
    assert_eq!(
        parse_errors, 0,
        "a split frame was spliced by event delivery in {parse_errors}/{rounds} rounds"
    );
    assert_eq!(
        clean, rounds,
        "every split frame must be answered with its normal result ({clean}/{rounds} clean)"
    );
}
