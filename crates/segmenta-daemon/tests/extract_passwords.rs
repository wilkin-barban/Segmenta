//! Fase 5, items 6+7: the trash policy for extracted originals and the
//! extraction-password MRU list with its wait state and dialog RPC.
//!
//! Everything is hermetic: secrets live in a `FileSecretStore` inside a temp
//! dir and the encrypted ZIP fixture is built at test time with the system
//! `zip`. The manager-level flow (wait state, RPC, trash) lives in
//! `extract_trash_flow.rs`.

#![allow(clippy::await_holding_lock)]

use segmenta_daemon::extract::{
    archive_is_encrypted, extract_with_candidates, load_extract_passwords, record_extract_password,
    touch_extract_password, Extraction, PASSWORDS_ALIAS,
};
use segmenta_daemon::secrets::{FileSecretStore, SecretStore};
use std::path::{Path, PathBuf};

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|err| err.into_inner())
}

/// Build an encrypted ZIP with the system `zip` and return its bytes.
fn encrypted_zip_bytes(dir: &Path, password: &str) -> Vec<u8> {
    let work = dir.join("fixture");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("hello.txt"), b"contenido secreto").unwrap();
    let status = std::process::Command::new("zip")
        .args(["-q", "-P", password, "pack.zip", "hello.txt"])
        .current_dir(&work)
        .status()
        .expect("the system zip builds the fixture");
    assert!(status.success(), "zip fixture failed");
    std::fs::read(work.join("pack.zip")).unwrap()
}

fn path_search() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

#[test]
fn mru_keeps_order_dedups_caps_and_touch_never_adds() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let store = FileSecretStore::open(&dir.path().join("secrets.json")).unwrap();

    assert!(load_extract_passwords(&store).is_empty());
    for password in ["a", "b", "c"] {
        record_extract_password(&store, password).unwrap();
    }
    assert_eq!(load_extract_passwords(&store), vec!["c", "b", "a"]);

    // Re-recording an existing password moves it to the front, no duplicate.
    record_extract_password(&store, "a").unwrap();
    assert_eq!(load_extract_passwords(&store), vec!["a", "c", "b"]);

    // Touch (an MRU hit during extraction) reorders but never introduces.
    touch_extract_password(&store, "b").unwrap();
    assert_eq!(load_extract_passwords(&store), vec!["b", "a", "c"]);
    touch_extract_password(&store, "never-seen").unwrap();
    assert_eq!(load_extract_passwords(&store), vec!["b", "a", "c"]);

    // The cap is 10 and the list lives under the documented alias as JSON.
    for i in 0..12 {
        record_extract_password(&store, &format!("pw-{i}")).unwrap();
    }
    let list = load_extract_passwords(&store);
    assert_eq!(list.len(), 10);
    assert_eq!(list[0], "pw-11");
    let raw = store.lookup(PASSWORDS_ALIAS).unwrap().unwrap();
    assert!(raw.starts_with('['), "the MRU is a JSON list: {raw}");
}

#[test]
fn encrypted_zip_opens_with_the_second_candidate() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let bytes = encrypted_zip_bytes(dir.path(), "secreto1");
    let archive = dir.path().join("pack.zip");
    std::fs::write(&archive, &bytes).unwrap();
    assert!(archive_is_encrypted(&archive));

    let candidates = ["wrong", "secreto1"];
    let refs: Vec<&str> = candidates.to_vec();
    let (outcome, used) = extract_with_candidates(&archive, &refs, &path_search());

    assert!(
        matches!(outcome, Extraction::Succeeded { .. }),
        "{outcome:?}"
    );
    assert_eq!(used, Some(1), "the second candidate opened it");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("hello.txt")).unwrap(),
        "contenido secreto"
    );
    assert!(archive.exists(), "extract() never removes the original");
}

#[test]
fn encrypted_zip_with_no_opening_candidate_waits_and_stays_intact() {
    let _guard = serial();
    let dir = tempfile::tempdir().unwrap();
    let bytes = encrypted_zip_bytes(dir.path(), "secreto1");
    let archive = dir.path().join("pack.zip");
    std::fs::write(&archive, &bytes).unwrap();

    let (outcome, used) = extract_with_candidates(&archive, &["wrong"], &path_search());

    assert!(
        matches!(outcome, Extraction::PasswordRequired { .. }),
        "{outcome:?}"
    );
    assert_eq!(used, None);
    assert_eq!(std::fs::read(&archive).unwrap(), bytes, "bytes untouched");
    assert!(
        !dir.path().join("hello.txt").exists(),
        "nothing was extracted"
    );
}
