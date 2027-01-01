//! Local statistics (Fase 5, ítem 4): `stats.summary` aggregates the
//! `downloads` table in the daemon, with no network involved.
//!
//! The harness starts a real daemon on a temporary socket and seeds its
//! database directly with fixed relative dates (offsets from `date('now')`,
//! so the 30-day window is exercised deterministically on any day).

mod common;

use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
}

impl Daemon {
    fn start() -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_segmenta-daemon"))
            .env("SEGMENTA_SOCKET", dir.path().join("daemon.sock"))
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("SEGMENTA_SECRET_TOOL", common::fake_secret_tool(dir.path()))
            .env("XDG_DATA_HOME", dir.path().join("data"))
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .env("XDG_STATE_HOME", dir.path().join("state"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let daemon = Daemon { child, dir };
        let socket = daemon.socket();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(socket.exists(), "the daemon never created its socket");
        daemon
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("daemon.sock")
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("data/segmenta/segmenta.db")
    }

    fn call(&self, method: &str, params: Value) -> Value {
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
            if reply.get("result").is_some() || reply.get("error").is_some() {
                assert!(reply.get("error").is_none(), "{method}: {reply}");
                return reply["result"].clone();
            }
        }
    }

    /// Insert one task straight into the database. `completed_days_ago`
    /// positions `completed_at` that many days before today (UTC), or
    /// leaves it NULL when `None`.
    #[allow(clippy::too_many_arguments)]
    fn seed(
        &self,
        id: &str,
        status: &str,
        download_type: &str,
        category: Option<&str>,
        total_bytes: Option<i64>,
        downloaded_bytes: i64,
        completed_days_ago: Option<i64>,
    ) {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        conn.execute(
            "INSERT INTO downloads (id, url, final_path, status, queue_name, download_type,
                                    category, total_bytes, downloaded_bytes, completed_at)
             VALUES (?1, 'http://example.test/f.bin', '/tmp/f.bin', ?2, 'main', ?3, ?4, ?5, ?6,
                     CASE WHEN ?7 IS NULL THEN NULL ELSE datetime('now', '-' || ?7 || ' days') END)",
            rusqlite::params![
                id,
                status,
                download_type,
                category,
                total_bytes,
                downloaded_bytes,
                completed_days_ago
            ],
        )
        .unwrap();
    }

    /// The UTC date `days_ago` days before today, as SQLite computes it.
    fn date_days_ago(&self, days_ago: i64) -> String {
        let conn = rusqlite::Connection::open(self.db()).unwrap();
        conn.query_row(
            "SELECT date('now', '-' || ?1 || ' days')",
            rusqlite::params![days_ago],
            |row| row.get(0),
        )
        .unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn summary_counts_totals_groups_and_last_30_days_exactly() {
    let daemon = Daemon::start();
    // Completed inside the window: two share a day; one carries no
    // total_bytes, so its downloaded_bytes are what count.
    daemon.seed(
        "c1",
        "completed",
        "direct",
        Some("video"),
        Some(1000),
        900,
        Some(2),
    );
    daemon.seed(
        "c2",
        "completed",
        "direct",
        Some("video"),
        None,
        500,
        Some(2),
    );
    daemon.seed(
        "c3",
        "completed",
        "torrent",
        None,
        Some(2000),
        2000,
        Some(5),
    );
    // Completed outside the window: counts in the totals, not in the series.
    daemon.seed("c4", "completed", "hls", Some("audio"), None, 300, Some(40));
    // Not completed: they count as tasks, never as bytes.
    daemon.seed("f1", "failed", "direct", Some("documents"), None, 777, None);
    daemon.seed("x1", "cancelled", "magnet", None, None, 888, None);
    daemon.seed("p1", "paused", "direct", Some("video"), None, 111, None);
    daemon.seed(
        "q1",
        "pending",
        "youtube_video",
        Some("other"),
        None,
        0,
        None,
    );

    let summary = daemon.call("stats.summary", json!({}));

    let totals = &summary["totals"];
    assert_eq!(totals["downloads"], 8, "{summary}");
    assert_eq!(totals["completed"], 4, "{summary}");
    assert_eq!(totals["failed"], 1, "{summary}");
    assert_eq!(totals["cancelled"], 1, "{summary}");
    // 1000 (total) + 500 (downloaded, no total) + 2000 (total) + 300.
    assert_eq!(totals["bytes_downloaded"], 3800, "{summary}");

    assert_eq!(
        summary["by_status"],
        json!({"cancelled": 1, "completed": 4, "failed": 1, "paused": 1, "pending": 1}),
        "{summary}"
    );
    assert_eq!(
        summary["by_type"],
        json!({"direct": 4, "hls": 1, "magnet": 1, "torrent": 1, "youtube_video": 1}),
        "{summary}"
    );
    assert_eq!(
        summary["by_category"],
        json!({"audio": 1, "documents": 1, "none": 2, "other": 1, "video": 3}),
        "{summary}"
    );

    // Only days with activity, ascending; the 40-day-old completion is out.
    assert_eq!(
        summary["last_30_days"],
        json!([
            {"date": daemon.date_days_ago(5), "completed": 1, "bytes": 2000},
            {"date": daemon.date_days_ago(2), "completed": 2, "bytes": 1500},
        ]),
        "{summary}"
    );
}

#[test]
fn summary_of_an_empty_database_is_all_zeroes() {
    let daemon = Daemon::start();
    let summary = daemon.call("stats.summary", json!({}));
    assert_eq!(
        summary,
        json!({
            "totals": {
                "downloads": 0,
                "completed": 0,
                "failed": 0,
                "cancelled": 0,
                "bytes_downloaded": 0
            },
            "by_status": {},
            "by_type": {},
            "by_category": {},
            "last_30_days": []
        }),
        "{summary}"
    );
}
