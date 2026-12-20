//! The IPC↔GUI inventory is a living contract (Fase 3).
//!
//! `docs/ipc-gui-inventory.md` classifies every method the daemon dispatches:
//! `gui` when the capability has a screen or control in the application, and
//! `exception` —with a written reason— when it is deliberately API/CLI only.
//! A new daemon method without a row breaks this test, and so does a `gui` row
//! whose method never appears in the GUI sources (the Fase 2 permission suite
//! pattern, applied to the interface).

use std::collections::BTreeMap;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repo root")
}

/// Method names dispatched by the manager: match arms shaped `"a.b.c" =>`.
fn daemon_methods() -> Vec<String> {
    let source = std::fs::read_to_string(repo_root().join("crates/segmenta-daemon/src/manager.rs"))
        .expect("manager.rs");
    let mut methods: Vec<String> = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        let name = &rest[..end];
        let is_method = name.contains('.')
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_');
        if is_method && rest[end + 1..].trim_start().starts_with("=>") {
            methods.push(name.to_string());
        }
    }
    methods.sort();
    methods.dedup();
    methods
}

/// Inventory rows: method → (class, note).
fn inventory() -> BTreeMap<String, (String, String)> {
    let doc = std::fs::read_to_string(repo_root().join("docs/ipc-gui-inventory.md"))
        .expect("inventory doc");
    let mut rows = BTreeMap::new();
    for line in doc.lines() {
        let cells: Vec<&str> = line.split('|').map(str::trim).collect();
        if cells.len() < 5 {
            continue;
        }
        let method = cells[1].trim_matches('`');
        if method.contains('.') && !method.contains(' ') {
            rows.insert(
                method.to_string(),
                (cells[2].to_string(), cells[3].to_string()),
            );
        }
    }
    rows
}

/// Every GUI source concatenated: the surface a method literal can live in.
fn gui_sources() -> String {
    let mut sources = String::new();
    let mut stack = vec![repo_root().join("crates/segmenta-gui/src")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("gui src dir") {
            let path = entry.expect("gui src entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                sources.push_str(&std::fs::read_to_string(&path).expect("gui source"));
                sources.push('\n');
            }
        }
    }
    sources
}

#[test]
fn every_daemon_method_is_classified_and_no_row_is_stale() {
    let methods = daemon_methods();
    let rows = inventory();
    assert!(
        methods.len() > 50,
        "the dispatch extraction looks broken: {} methods",
        methods.len()
    );
    for method in &methods {
        assert!(
            rows.contains_key(method),
            "daemon method `{method}` has no row in docs/ipc-gui-inventory.md"
        );
    }
    for method in rows.keys() {
        assert!(
            methods.contains(method),
            "inventory row `{method}` is stale: the daemon no longer dispatches it"
        );
    }
}

#[test]
fn gui_rows_really_appear_in_the_gui_sources() {
    let rows = inventory();
    let sources = gui_sources();
    for (method, (class, _)) in &rows {
        if class != "gui" {
            continue;
        }
        // The collective package actions are built as `format!("package.{action}")`,
        // so for those the literal prefix is the honest needle.
        let needle: &str = if method.starts_with("package.") {
            "\"package."
        } else {
            method.as_str()
        };
        assert!(
            sources.contains(needle),
            "`{method}` is classified as gui but never appears in the GUI sources"
        );
    }
}

#[test]
fn exceptions_carry_a_written_reason() {
    for (method, (class, note)) in inventory() {
        assert!(
            class == "gui" || class == "exception",
            "`{method}` has an unknown class `{class}`"
        );
        if class == "exception" {
            assert!(
                note.chars().count() >= 20,
                "`{method}` is an exception without a written reason"
            );
        }
    }
}
