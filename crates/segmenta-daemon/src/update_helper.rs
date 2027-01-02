//! The privileged half of the self-update (0.8.1, design §4.2): the daemon
//! binary re-executed as root through pkexec, bound by the polkit action
//! `org.segmenta.update` to exactly this mode (`segmenta-daemon update-helper`).
//!
//! The helper takes NO arguments and trusts the invoking user for exactly one
//! thing: which version is pending, read from `pending.json` in that user's
//! update state directory. Everything that decides whether bytes land on the
//! system is re-derived here, as root: the release is fetched again from the
//! GitHub API, the staged package must hash to the SHA-256 the API publishes
//! for that release, and only then does `dpkg -i` run. The outcome is written
//! to `install-result.json` next to the staged package, where the (possibly
//! restarted) daemon reads it during its startup reconciliation.

use serde_json::{json, Value};
use std::path::PathBuf;

/// The systemd user unit the package installs for the daemon
/// (`packaging/segmenta.service`, shipped to `usr/lib/systemd/user/`).
/// After an update the helper asks the session manager to restart
/// exactly this unit: any other name restarts nothing and strands the
/// update cycle in `installing`. The regression tests below pin this
/// name to the packaged unit file, so the two cannot drift apart again.
const DAEMON_UNIT: &str = "segmenta.service";

/// Entry point of the helper mode. Returns the process exit code.
pub fn run() -> i32 {
    match run_inner() {
        Ok(()) => 0,
        Err(message) => {
            eprintln!("segmenta update-helper: {message}");
            // Best effort: leave the failure where the daemon will find it.
            if let Some((_, home)) = invoking_user() {
                let _ = write_result(&home, false, "", false, &message);
            }
            1
        }
    }
}

/// The transient-unit command that restarts the daemon two seconds
/// from now, run as the session user (see `run_inner`): the delay lets
/// this helper and pkexec exit before the restart lands.
fn restart_argv() -> [&'static str; 8] {
    [
        "systemd-run",
        "--user",
        "--on-active=2",
        "--collect",
        "/usr/bin/systemctl",
        "--user",
        "restart",
        DAEMON_UNIT,
    ]
}

fn run_inner() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("the update helper must run as root (through pkexec)".to_string());
    }
    let (user, home) = invoking_user().ok_or_else(|| {
        "cannot tell which user asked for the update (PKEXEC_UID/SUDO_UID missing)".to_string()
    })?;
    let updates = home.join(".local/state/segmenta/updates");
    let pending = std::fs::read_to_string(updates.join("pending.json"))
        .map_err(|err| format!("cannot read the pending update marker: {err}"))?;
    let pending: Value =
        serde_json::from_str(&pending).map_err(|err| format!("bad pending marker: {err}"))?;
    let version = pending
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| crate::update::parse_version(version).is_some())
        .ok_or_else(|| "the pending marker names no valid version".to_string())?
        .to_string();
    let staged = updates.join(crate::update::deb_file_name(&version));
    if !staged.is_file() {
        return Err(format!(
            "the staged package {} is missing",
            staged.display()
        ));
    }

    // Re-derive the truth from the API, as root: the digest of this version's
    // package. A release without a published digest installs nothing.
    let release = fetch_release(&version)?;
    let deb = release
        .deb
        .ok_or_else(|| format!("release {version} ships no .deb package"))?;
    let expected = deb
        .sha256
        .ok_or_else(|| format!("release {version} publishes no SHA-256 for its package"))?;
    let actual = crate::update::sha256_file(&staged)?;
    if actual != expected {
        return Err(format!(
            "the staged package does not match the SHA-256 GitHub publishes for {version}; refusing to install"
        ));
    }

    let status = std::process::Command::new("dpkg")
        .arg("-i")
        .arg(&staged)
        .status()
        .map_err(|err| format!("cannot run dpkg: {err}"))?;
    if !status.success() {
        return Err(format!("dpkg failed with {status}"));
    }

    // The package is in. Ask the user's session manager (from a transient
    // unit outside this service's cgroup, so the restart cannot kill the
    // request itself) to reload and restart the daemon in two seconds: time
    // enough for this helper and pkexec to be gone.
    let runtime_dir = format!("/run/user/{}", uid_of(&user, &home));
    let reload = run_as_user(
        &user,
        &runtime_dir,
        &["systemctl", "--user", "daemon-reload"],
    );
    let restart = run_as_user(&user, &runtime_dir, &restart_argv());
    let restart_requested = reload.is_ok() && restart.is_ok();
    write_result(&home, true, &version, restart_requested, "")?;
    Ok(())
}

/// The user who invoked the helper through pkexec (or sudo, for a manual
/// test): `(name, home)` from the passwd database.
fn invoking_user() -> Option<(String, PathBuf)> {
    let uid: u32 = std::env::var("PKEXEC_UID")
        .ok()
        .or_else(|| std::env::var("SUDO_UID").ok())
        .and_then(|value| value.parse().ok())?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd_user(&passwd, uid)
}

/// `(name, home)` of one uid in passwd file contents.
fn passwd_user(passwd: &str, uid: u32) -> Option<(String, PathBuf)> {
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 6 {
            continue;
        }
        if fields[2].parse::<u32>().ok() == Some(uid) {
            return Some((fields[0].to_string(), PathBuf::from(fields[5])));
        }
    }
    None
}

/// Numeric uid of a user name, re-read from passwd (the result file's owner
/// and the runtime dir both need it).
fn uid_of(user: &str, _home: &std::path::Path) -> u32 {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 3 && fields[0] == user {
            if let Ok(uid) = fields[2].parse() {
                return uid;
            }
        }
    }
    0
}

/// Run one command as the session user, inside their session environment.
fn run_as_user(user: &str, runtime_dir: &str, argv: &[&str]) -> Result<(), String> {
    let status = std::process::Command::new("runuser")
        .arg("-u")
        .arg(user)
        .arg("--")
        .arg("env")
        .arg(format!("XDG_RUNTIME_DIR={runtime_dir}"))
        .args(argv)
        .status()
        .map_err(|err| format!("cannot run {} as {user}: {err}", argv[0]))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{} as {user} failed with {status}", argv[0]))
    }
}

/// Fetch one release by tag from the GitHub API, directly (the root context
/// has no user proxy or relay; the machine's plain connection is used).
fn fetch_release(version: &str) -> Result<crate::update::ReleaseInfo, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("cannot start the helper runtime: {err}"))?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .map_err(|err| format!("cannot build the helper http client: {err}"))?;
        let url = format!("{}/releases/tags/v{version}", crate::update::API_BASE);
        let response = client
            .get(&url)
            .header(
                reqwest::header::USER_AGENT,
                concat!("segmenta/", env!("CARGO_PKG_VERSION")),
            )
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .map_err(|err| format!("cannot read the release from GitHub: {err}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub answered {} for release {version}",
                response.status()
            ));
        }
        let body = response
            .text()
            .await
            .map_err(|err| format!("cannot read the release from GitHub: {err}"))?;
        crate::update::parse_release(&body)
            .ok_or_else(|| format!("the GitHub answer for release {version} could not be parsed"))
    })
}

/// Leave the outcome where the daemon reads it at startup:
/// `<home>/.local/state/segmenta/updates/install-result.json`, owned by the
/// user so their daemon can also clean it up.
fn write_result(
    home: &std::path::Path,
    ok: bool,
    version: &str,
    restart_requested: bool,
    message: &str,
) -> Result<(), String> {
    let updates = home.join(".local/state/segmenta/updates");
    std::fs::create_dir_all(&updates)
        .map_err(|err| format!("cannot create {}: {err}", updates.display()))?;
    let path = updates.join("install-result.json");
    let body = json!({
        "ok": ok,
        "version": version,
        "restart_requested": restart_requested,
        "message": message,
        "at_ms": crate::update::now_ms(),
    });
    std::fs::write(&path, body.to_string())
        .map_err(|err| format!("cannot write the install result: {err}"))?;
    if let Some((user, _)) = invoking_user() {
        let uid = uid_of(&user, home);
        if uid != 0 {
            let _ = std::os::unix::fs::chown(&path, Some(uid), Some(uid));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwd_lookup_finds_name_and_home() {
        let passwd =
            "root:x:0:0:root:/root:/bin/bash\nwilkin:x:1000:1000:Wilkin:/home/wilkin:/bin/bash\n";
        let (name, home) = passwd_user(passwd, 1000).expect("user found");
        assert_eq!(name, "wilkin");
        assert_eq!(home, PathBuf::from("/home/wilkin"));
        assert!(passwd_user(passwd, 4242).is_none());
    }

    #[test]
    fn restart_targets_the_daemon_unit() {
        let argv = restart_argv();
        assert_eq!(argv[argv.len() - 2], "restart");
        assert_eq!(argv[argv.len() - 1], DAEMON_UNIT);
    }

    #[test]
    fn daemon_unit_matches_the_packaged_unit() {
        // The package ships exactly one unit file for the daemon, under
        // packaging/, and the deb assets install it into
        // usr/lib/systemd/user/. The helper's restart target must be that
        // unit's name: with any other name the restart silently restarts
        // nothing (the 0.8.2 self-update installed its package and then
        // waited forever for a daemon that never restarted).
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let packaged = root.join("packaging").join(DAEMON_UNIT);
        assert!(
            packaged.is_file(),
            "packaging/{DAEMON_UNIT} is not the unit file the package ships"
        );
        let gui_manifest = std::fs::read_to_string(root.join("crates/segmenta-gui/Cargo.toml"))
            .expect("read the GUI crate manifest");
        let asset = format!("packaging/{DAEMON_UNIT}\", \"usr/lib/systemd/user/\"");
        assert!(
            gui_manifest.contains(&asset),
            "the deb assets do not install packaging/{DAEMON_UNIT} as the user unit"
        );
    }
}
