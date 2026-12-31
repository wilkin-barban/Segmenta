//! Moving a file to the desktop trash (XDG) instead of deleting it.
//!
//! Contract: Fase 5, ítem 6 of `odd/tasks/segmenta-fase5.md` (closes T9 of the
//! hito3). The extracted original is valuable until the user empties the trash
//! themselves, so this module never falls back to `remove_file`: when the trash
//! command is missing or fails, the caller keeps the original in place and says
//! so in the extraction message.
//!
//! The command is `gio trash -- <path>` (the route the S5 decision named). The
//! binary is resolved through `SEGMENTA_TRASH_BIN` when set — tests point it at
//! a fake script that records its argv and moves the file into a simulated
//! trash directory — and as `gio` from `PATH` otherwise.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variable that overrides the trash binary (tests, diagnostics).
pub const TRASH_BIN_ENV: &str = "SEGMENTA_TRASH_BIN";

/// Failure of a trash attempt. The original file is untouched in every case.
#[derive(Debug, thiserror::Error)]
pub enum TrashError {
    /// The trash binary could not be executed at all.
    #[error("trash command `{binary}` could not be run: {source}")]
    Spawn {
        /// Binary that was attempted.
        binary: String,
        /// Underlying io error.
        source: std::io::Error,
    },
    /// The trash binary ran and refused (non-zero exit).
    #[error("trash command `{binary}` failed with {status}: {stderr}")]
    Refused {
        /// Binary that was attempted.
        binary: String,
        /// Exit status as text.
        status: String,
        /// Bounded stderr of the command.
        stderr: String,
    },
}

/// The trash binary to run: `SEGMENTA_TRASH_BIN` when set and non-empty, else `gio`.
pub fn trash_binary() -> PathBuf {
    match std::env::var_os(TRASH_BIN_ENV) {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("gio"),
    }
}

/// Move `path` to the desktop trash with the resolved binary.
///
/// On success the file is gone from its place (it lives in the trash now); the
/// returned path is the original location, which is what callers report. On any
/// failure the file stays exactly where it was.
pub fn move_to_trash(path: &Path) -> Result<PathBuf, TrashError> {
    move_to_trash_with(&trash_binary(), path)
}

/// Same as [`move_to_trash`] with an explicit binary (tests).
pub fn move_to_trash_with(binary: &Path, path: &Path) -> Result<PathBuf, TrashError> {
    let output = Command::new(binary)
        .arg("trash")
        .arg("--")
        .arg(path)
        .output()
        .map_err(|source| TrashError::Spawn {
            binary: binary.display().to_string(),
            source,
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim().chars().take(300).collect::<String>();
        return Err(TrashError::Refused {
            binary: binary.display().to_string(),
            status: output.status.to_string(),
            stderr,
        });
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fake_trash(dir: &Path, body: &str) -> PathBuf {
        let bin = dir.join("fake-trash");
        let staging = dir.join("fake-trash.tmp");
        std::fs::write(&staging, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&staging, &bin).unwrap();
        bin
    }

    #[test]
    fn moves_the_file_with_the_expected_argv() {
        let dir = tempfile::tempdir().unwrap();
        let trash_dir = dir.path().join("trash");
        std::fs::create_dir(&trash_dir).unwrap();
        let log = dir.path().join("argv.log");
        let bin = fake_trash(
            dir.path(),
            &format!(
                "printf '%s\\n' \"$@\" >> '{}'\nfor last; do :; done\n/bin/mv -- \"$last\" '{}'",
                log.display(),
                trash_dir.display()
            ),
        );
        let file = dir.path().join("bundle.zip");
        std::fs::write(&file, b"archive").unwrap();

        move_to_trash_with(&bin, &file).unwrap();

        assert!(!file.exists(), "the original leaves its place");
        assert_eq!(
            std::fs::read(trash_dir.join("bundle.zip")).unwrap(),
            b"archive"
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("trash\n--\n{}\n", file.display())
        );
    }

    #[test]
    fn a_failing_binary_leaves_the_original_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let bin = fake_trash(dir.path(), "echo 'no trash here' >&2\nexit 3");
        let file = dir.path().join("bundle.zip");
        std::fs::write(&file, b"archive").unwrap();

        let err = move_to_trash_with(&bin, &file).unwrap_err();

        assert!(matches!(err, TrashError::Refused { .. }), "{err:?}");
        assert_eq!(std::fs::read(&file).unwrap(), b"archive");
    }

    #[test]
    fn a_missing_binary_leaves_the_original_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("bundle.zip");
        std::fs::write(&file, b"archive").unwrap();

        let err = move_to_trash_with(&dir.path().join("no-such-bin"), &file).unwrap_err();

        assert!(matches!(err, TrashError::Spawn { .. }), "{err:?}");
        assert!(file.exists());
    }
}
