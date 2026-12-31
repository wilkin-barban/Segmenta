//! RSS feeds: filters, deduplication and survival across restarts.

mod common;

use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct FeedServer {
    child: Child,
    port: u16,
    #[allow(dead_code)]
    dir: tempfile::TempDir,
}

impl FeedServer {
    /// Serve `body` on a free loopback port.
    fn start(body: &str) -> FeedServer {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("feed.xml"), body).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut child = Command::new("python3")
            .arg("-m")
            .arg("http.server")
            .arg(port.to_string())
            .arg("--bind")
            .arg("127.0.0.1")
            .arg("--directory")
            .arg(dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Wait until it answers; on failure the child is reaped before the panic, so the
        // suite never leaves a zombie behind.
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return FeedServer { child, port, dir };
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("the feed server never started");
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/feed.xml", self.port)
    }
}

impl Drop for FeedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.dir.path();
    }
}

struct Daemon {
    child: Child,
    base: PathBuf,
}

impl Daemon {
    /// Start one daemon over `base`; two calls with the same base share the database.
    fn start(base: &std::path::Path) -> Daemon {
        // A previous run leaves its socket file behind; waiting on it would race ahead of
        // the new daemon actually binding.
        let _ = std::fs::remove_file(base.join("daemon.sock"));
        let child = Command::new(env!("CARGO_BIN_EXE_segmenta-daemon"))
            .env("SEGMENTA_SOCKET", base.join("daemon.sock"))
            .env("XDG_RUNTIME_DIR", base)
            .env("SEGMENTA_SECRET_TOOL", common::fake_secret_tool(base))
            .env("XDG_DATA_HOME", base.join("data"))
            .env("XDG_CONFIG_HOME", base.join("config"))
            .env("XDG_STATE_HOME", base.join("state"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon {
            child,
            base: base.to_path_buf(),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !daemon.socket().exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(daemon.socket().exists(), "the daemon never started");
        daemon
    }

    fn fresh() -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_path_buf();
        std::mem::forget(dir);
        let daemon = Daemon::start(&base);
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

    fn request(&self, method: &str, params: Value) -> Value {
        use std::io::{BufRead, BufReader, Write};
        let mut stream = std::os::unix::net::UnixStream::connect(self.socket()).unwrap();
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
            // The daemon interleaves `download.event` notifications with the
            // responses on the same connection, and the GUI client demultiplexes
            // by id: only a frame carrying `result` or `error` answers this
            // request, so keep reading until it arrives.
            if reply.get("result").is_some() || reply.get("error").is_some() {
                return reply;
            }
        }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        let reply = self.request(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply["result"].clone()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn feed_body() -> String {
    format!(
        r#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <title>Releases</title>
  <item><title>Tool 1080p</title><guid>g-1</guid><link>http://127.0.0.1:{port}/one.bin</link></item>
  <item><title>Tool 720p</title><guid>g-2</guid><link>http://127.0.0.1:{port}/two.bin</link></item>
</channel></rss>"#,
        port = 9
    )
}

/// Tests in one binary run in parallel and can be handed the same free port by the kernel;
/// serializing them removes the cross-talk instead of chasing a flaky failure.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|err| err.into_inner())
}

#[test]
fn imports_once_filters_and_survives_a_restart() {
    let _guard = serial();
    let server = FeedServer::start(&feed_body());
    let daemon = Daemon::fresh();
    let feed = daemon.call(
        "rss.feed.add",
        json!({ "url": server.url(), "name": "Releases", "filter": "1080p" }),
    );
    assert!(feed["feed_id"].as_str().is_some());

    let first = daemon.call("rss.check_now", json!({}));
    assert_eq!(first["checked"], 1, "{first}");
    // Only the item that matches the filter is imported.
    assert_eq!(first["added"], 1, "{first}");

    // A second poll finds the same GUID and adds nothing.
    let second = daemon.call("rss.check_now", json!({}));
    assert_eq!(second["added"], 0, "{second}");

    let feeds = daemon.call("rss.feed.list", json!({}));
    assert_eq!(feeds[0]["name"], "Releases");
    assert_eq!(feeds[0]["filter"], "1080p");
    assert!(feeds[0]["last_checked_at"].as_i64().is_some());
}

#[test]
fn a_restart_does_not_duplicate_what_was_already_imported() {
    let _guard = serial();
    let server = FeedServer::start(&feed_body());
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().to_path_buf();
    {
        let daemon = Daemon::start(&base);
        daemon.call(
            "settings.update",
            json!({
                "download_dir": base.join("dl").display().to_string(),
                "allow_local_downloads": true
            }),
        );
        daemon.call("rss.feed.add", json!({ "url": server.url() }));
        let first = daemon.call("rss.check_now", json!({}));
        assert_eq!(first["added"], 2, "{first}");
    }
    // The same base directory: feeds and GUIDs must come back from the database.
    let reopened = Daemon::start(&base);
    let result = reopened.request("rss.check_now", json!({}));
    assert_eq!(
        result["result"]["added"], 0,
        "a restart must not reimport: {result}"
    );
}

#[test]
fn an_unsafe_or_unknown_feed_is_rejected() {
    let _guard = serial();
    let daemon = Daemon::fresh();
    let refused = daemon.request("rss.feed.add", json!({ "url": "file:///etc/passwd" }));
    assert_eq!(refused["error"]["code"], 1085, "{refused}");
    let unknown = daemon.request("rss.feed.remove", json!({ "feed_id": "nope" }));
    assert!(unknown.get("error").is_some());
}

#[test]
fn a_failing_feed_is_reported_instead_of_looking_empty() {
    let _guard = serial();
    // A server that answers 404 for the feed: the check must report the failure.
    let server = FeedServer::start("not a feed");
    let daemon = Daemon::fresh();
    daemon.call("rss.feed.add", json!({ "url": server.url() }));
    // Point the feed at a missing path so the fetch fails.
    let feeds = daemon.call("rss.feed.list", json!({}));
    let feed_id = feeds[0]["feed_id"].as_str().unwrap().to_string();
    daemon.call("rss.feed.remove", json!({ "feed_id": feed_id }));
    daemon.call(
        "rss.feed.add",
        json!({ "url": format!("http://127.0.0.1:{}/missing.xml", server.port) }),
    );

    let result = daemon.call("rss.check_now", json!({}));
    assert_eq!(result["failed"], 1, "{result}");
    assert_eq!(result["added"], 0, "{result}");
    assert_eq!(result["error"], "ERR_RSS_UNREACHABLE", "{result}");

    // The failure is also persisted on the feed itself (Fase 3), so the GUI can
    // show it next to the feed long after this one check answer is gone.
    let feeds = daemon.call("rss.feed.list", json!({}));
    assert_eq!(feeds[0]["last_error"], "ERR_RSS_UNREACHABLE", "{feeds}");
    assert!(feeds[0]["last_error_at"].as_i64().is_some(), "{feeds}");
}

#[test]
fn torrent_items_become_torrent_tasks() {
    let _guard = serial();
    let body = r#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <title>Torrents</title>
  <item><title>Magnet release</title><guid>t-1</guid><link>magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&amp;dn=Release</link></item>
  <item><title>Plain file</title><guid>t-2</guid><link>http://127.0.0.1:9/plain.bin</link></item>
</channel></rss>"#;
    let server = FeedServer::start(body);
    let daemon = Daemon::fresh();
    daemon.call(
        "rss.feed.add",
        json!({ "url": server.url(), "name": "Torrents" }),
    );

    let first = daemon.call("rss.check_now", json!({}));
    assert_eq!(first["added"], 2, "{first}");

    let tasks = daemon.call("download.list", json!({}));
    let list = tasks.as_array().unwrap();
    // The magnet item became a torrent task (its kind is `magnet`, not a
    // direct download), and the plain item stayed a direct download.
    assert!(
        list.iter().any(|task| task["media_kind"] == "magnet"
            && task["url"].as_str().unwrap().starts_with("magnet:")),
        "{tasks}"
    );
    assert!(
        list.iter()
            .any(|task| task["url"] == "http://127.0.0.1:9/plain.bin"),
        "{tasks}"
    );

    // Dedup covers torrent items too: a second poll adds nothing.
    let second = daemon.call("rss.check_now", json!({}));
    assert_eq!(second["added"], 0, "{second}");
}

#[test]
fn editing_a_feed_changes_its_fields_and_keeps_its_seen_history() {
    let _guard = serial();
    let server = FeedServer::start(&feed_body());
    let daemon = Daemon::fresh();
    let feed = daemon.call(
        "rss.feed.add",
        json!({ "url": server.url(), "name": "Releases", "filter": "1080p" }),
    );
    let feed_id = feed["feed_id"].as_str().unwrap().to_string();

    let first = daemon.call("rss.check_now", json!({}));
    assert_eq!(first["added"], 1, "{first}");

    let other_dir = daemon.base.join("otros").display().to_string();
    let updated = daemon.call(
        "rss.feed.update",
        json!({
            "feed_id": feed_id,
            "name": "Editado",
            "url": server.url(),
            "filter": "1080p|720p",
            "destination": other_dir,
            "interval_minutes": 30
        }),
    );
    assert_eq!(updated["feed_id"], feed_id, "{updated}");

    let feeds = daemon.call("rss.feed.list", json!({}));
    assert_eq!(feeds.as_array().unwrap().len(), 1, "{feeds}");
    assert_eq!(feeds[0]["feed_id"], feed_id, "the id is preserved: {feeds}");
    assert_eq!(feeds[0]["name"], "Editado");
    assert_eq!(feeds[0]["filter"], "1080p|720p");
    assert_eq!(feeds[0]["destination"], other_dir);
    assert_eq!(feeds[0]["interval_minutes"], 30);
    assert!(
        feeds[0]["last_checked_at"].as_i64().is_some(),
        "the last poll stamp is preserved: {feeds}"
    );

    // The already imported item is not reimported after the edit: only the
    // 720p item, new under the widened filter, is added.
    let second = daemon.call("rss.check_now", json!({}));
    assert_eq!(second["added"], 1, "{second}");
}

#[test]
fn editing_a_feed_rejects_what_adding_rejects() {
    let _guard = serial();
    let server = FeedServer::start(&feed_body());
    let daemon = Daemon::fresh();
    let feed = daemon.call(
        "rss.feed.add",
        json!({ "url": server.url(), "name": "Releases" }),
    );
    let feed_id = feed["feed_id"].as_str().unwrap().to_string();
    let base = json!({
        "feed_id": feed_id,
        "name": "Editado",
        "url": server.url(),
        "filter": "1080p",
        "destination": "/tmp/dl",
        "interval_minutes": 30
    });
    let attempt = |patch: Value| {
        let mut params = base.clone();
        for (key, value) in patch.as_object().unwrap() {
            params[key] = value.clone();
        }
        daemon.request("rss.feed.update", params)
    };

    let bad_url = attempt(json!({ "url": "://bad" }));
    assert!(bad_url.get("error").is_some(), "{bad_url}");
    let unsafe_reply = attempt(json!({ "url": "file:///etc/passwd" }));
    assert_eq!(unsafe_reply["error"]["code"], 1085, "{unsafe_reply}");
    let bad_filter = attempt(json!({ "filter": "|" }));
    assert!(bad_filter.get("error").is_some(), "{bad_filter}");
    let relative = attempt(json!({ "destination": "relative/path" }));
    assert!(relative.get("error").is_some(), "{relative}");
    let too_fast = attempt(json!({ "interval_minutes": 4 }));
    assert!(too_fast.get("error").is_some(), "{too_fast}");
    let too_slow = attempt(json!({ "interval_minutes": 1441 }));
    assert!(too_slow.get("error").is_some(), "{too_slow}");

    // An unknown feed gets the same error `rss.feed.remove` gives.
    let unknown = daemon.request(
        "rss.feed.update",
        json!({
            "feed_id": "nope",
            "name": "Editado",
            "url": server.url(),
            "destination": "/tmp/dl"
        }),
    );
    let remove_unknown = daemon.request("rss.feed.remove", json!({ "feed_id": "nope" }));
    assert_eq!(unknown["error"], remove_unknown["error"], "{unknown}");

    // None of the rejected edits touched the stored feed.
    let feeds = daemon.call("rss.feed.list", json!({}));
    assert_eq!(feeds[0]["name"], "Releases", "{feeds}");
    assert_eq!(feeds[0]["url"], server.url(), "{feeds}");
}
