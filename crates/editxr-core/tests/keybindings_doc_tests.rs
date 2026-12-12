//! docs/keybindings.md is generated from the keymap in code (DOC-EX2).
//!
//! Three tables are produced from live data: the default config chords
//! (`AppConfig::default`), the shortcuts the command palette advertises
//! (`CommandPalette` catalogue) and the conflict-modal rows. They sit between
//! `BEGIN GENERATED` / `END GENERATED` markers. Run with `EDITXR_BLESS_DOCS=1`
//! to rewrite them after a keymap change.
//!
//! The editor, modal (Normal/Visual) and Emacs keys are match arms with no
//! table behind them, so the doc lists them by hand. The second test checks
//! that every key the doc lists still appears as a string literal in the source
//! file the doc names for it.

use editxr_core::command_palette::{CommandPalette, PaletteContext};
use editxr_core::config::AppConfig;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn doc_path() -> PathBuf {
    repo_root().join("docs/keybindings.md")
}

fn generated_defaults() -> String {
    let mut rows: Vec<(String, String)> = AppConfig::default().keybindings.into_iter().collect();
    rows.sort();
    let mut out = String::from("| Chord | Action ID |\n|-------|-----------|\n");
    out.extend(
        rows.into_iter()
            .map(|(chord, action)| format!("| `{chord}` | `{action}` |\n")),
    );
    out
}

fn palette_rows(conflict: bool) -> Vec<String> {
    let mut palette = CommandPalette::new();
    palette.open(PaletteContext {
        in_conflict_modal: conflict,
        ..Default::default()
    });
    palette
        .filtered_commands()
        .into_iter()
        .filter_map(|c| {
            let key = c.keybinding.as_deref()?;
            Some(format!(
                "| `{key}` | `{}` | {} | {:?} |\n",
                c.id, c.title, c.category
            ))
        })
        .collect()
}

fn palette_table(conflict: bool) -> String {
    let mut out = String::from(
        "| Chord | Command ID | Title | Category |\n|-------|------------|-------|----------|\n",
    );
    for row in palette_rows(conflict) {
        out.push_str(&row);
    }
    out
}

fn section(name: &str) -> String {
    match name {
        "defaults" => generated_defaults(),
        "palette" => palette_table(false),
        "conflict" => palette_table(true),
        other => panic!("unknown generated section {other}"),
    }
}

const SECTIONS: [&str; 3] = ["defaults", "palette", "conflict"];

fn splice(doc: &str, name: &str, body: &str) -> String {
    let begin = format!("<!-- BEGIN GENERATED: {name} -->\n");
    let end = format!("<!-- END GENERATED: {name} -->");
    let start = doc
        .find(&begin)
        .unwrap_or_else(|| panic!("docs/keybindings.md has no `{begin}` marker"))
        + begin.len();
    let stop = doc[start..]
        .find(&end)
        .unwrap_or_else(|| panic!("docs/keybindings.md has no `{end}` marker"))
        + start;
    format!("{}{}{}", &doc[..start], body, &doc[stop..])
}

// traceability: untraced - documentation drift check (DOC-EX2), not a product requirement
#[test]
fn keybindings_doc_matches_the_keymap_in_code() {
    let doc = std::fs::read_to_string(doc_path()).expect("read docs/keybindings.md");
    let mut expected = doc.clone();
    for name in SECTIONS {
        expected = splice(&expected, name, &section(name));
    }
    if expected != doc {
        if std::env::var("EDITXR_BLESS_DOCS").as_deref() == Ok("1") {
            std::fs::write(doc_path(), &expected).expect("write docs/keybindings.md");
            return;
        }
        panic!(
            "docs/keybindings.md differs from the keymap in code; run \
             `EDITXR_BLESS_DOCS=1 cargo test -p editxr-core --test keybindings_doc_tests` \
             to regenerate the tables between the GENERATED markers"
        );
    }
}

/// Rows of the hand-checked tables: `| `key` | ... | `source/path.rs` |`.
fn hand_checked_rows(doc: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut on = false;
    for line in doc.lines() {
        if line.starts_with("<!-- BEGIN HAND-CHECKED") {
            on = true;
        } else if line.starts_with("<!-- END HAND-CHECKED") {
            on = false;
        } else if on && line.starts_with("| `") {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            let keys = cells[1].trim_matches('`');
            let source = cells[cells.len() - 2].trim_matches('`');
            for key in keys.split("` / `") {
                rows.push((key.trim_matches('`').to_string(), source.to_string()));
            }
        }
    }
    rows
}

// traceability: untraced - documentation drift check (DOC-EX2), not a product requirement
#[test]
fn keybindings_doc_hand_checked_keys_still_exist_in_their_source_files() {
    let doc = std::fs::read_to_string(doc_path()).expect("read docs/keybindings.md");
    let rows = hand_checked_rows(&doc);
    assert!(
        rows.len() >= 30,
        "hand-checked tables went missing: {}",
        rows.len()
    );
    let mut missing = Vec::new();
    for (key, source) in rows {
        let text = std::fs::read_to_string(repo_root().join(&source))
            .unwrap_or_else(|e| panic!("source {source} named by the doc is unreadable: {e}"));
        if !text.contains(&format!("\"{key}\"")) {
            missing.push(format!("{key} not found in {source}"));
        }
    }
    assert!(
        missing.is_empty(),
        "documented keys gone from code: {missing:?}"
    );
}

// traceability: untraced - documentation drift check (DOC-EX2), not a product requirement
#[test]
fn keybindings_doc_states_the_image_insert_shortcut_ships() {
    let doc = std::fs::read_to_string(doc_path()).expect("read docs/keybindings.md");
    assert!(!doc.contains("pending #432"), "stale pending #432 claim");
    assert!(palette_rows(false)
        .iter()
        .any(|r| r.contains("`ctrl+shift+i` | `image.insert_reference`")));
}
