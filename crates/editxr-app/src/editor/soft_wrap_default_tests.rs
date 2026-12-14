//! wrap-default1 (#1320): soft wrap starts off, follows the resolved `soft_wrap` key, yields to `EDITXR_SOFT_WRAP`, and the
//! session state (soft wrap, workspace root) reaches every tab.

use super::*;
use crate::testutil::ScratchDir;
use editxr_core::{AppConfig, ConfigManager};

const LONG_LINE: &str =
    "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango.\n";

fn row_text(frame: &Frame, row: u16, width: u16) -> String {
    (0..width)
        .filter_map(|col| {
            frame
                .cell(CellPosition { row, col })
                .map(|cell| cell.glyph.clone())
        })
        .collect()
}

fn manager(soft_wrap: bool) -> ConfigManager {
    let mut manager = ConfigManager::new();
    manager
        .load_config(AppConfig {
            soft_wrap,
            ..AppConfig::default()
        })
        .unwrap();
    manager
}

/// An app built the way the binary builds it: no pin, so the starting value is what the product starts with.
fn unpinned_app(configured: Option<bool>) -> (EditorApp, ScratchDir) {
    let dir = ScratchDir::new("soft-wrap-default");
    let path = dir.write("long.md", LONG_LINE.as_bytes());
    let (session, document) = Session::open(&path).unwrap();
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let app = match configured {
        Some(value) => EditorApp::new_with_config(session, &document, &options, manager(value)),
        None => EditorApp::new(session, &document, &options),
    };
    (app, dir)
}

fn no_ambient_override() {
    assert!(
        std::env::var_os("EDITXR_SOFT_WRAP").is_none(),
        "precondition: these tests read the starting value, so EDITXR_SOFT_WRAP must be unset"
    );
}

// traceability: F-031-UBI-02 - R1: with no config and no variable the editor starts truncating: the default stays off.
#[test]
fn default_editor_starts_with_soft_wrap_off_and_truncates_a_long_line() {
    no_ambient_override();
    let (mut app, _dir) = unpinned_app(None);
    assert!(!app.soft_wrap());
    let frame = app.render_frame(40, 10);
    assert!(row_text(&frame, 0, 40).contains("Alpha bravo"));
    assert!(
        !row_text(&frame, 1, 40).contains("foxtrot"),
        "truncate mode must not continue the line on row 1"
    );
}

// traceability: F-031-UBI-02 - R3: a resolved soft_wrap = true starts wrapping a long line over several rows.
#[test]
fn configured_soft_wrap_true_starts_wrapping_a_long_line() {
    no_ambient_override();
    let (mut app, _dir) = unpinned_app(Some(true));
    assert!(app.soft_wrap());
    assert_wrapped(&app.render_frame(40, 10));
}

// traceability: F-031-UBI-02 - R3: a resolved soft_wrap = false starts truncated.
#[test]
fn configured_soft_wrap_false_starts_truncated() {
    no_ambient_override();
    let (app, _dir) = unpinned_app(Some(false));
    assert!(!app.soft_wrap());
}

fn assert_wrapped(frame: &Frame) {
    let rows_with_text = (0..10u16)
        .filter(|row| !row_text(frame, *row, 40).trim().is_empty())
        .count();
    assert!(
        rows_with_text >= 3,
        "a 120-character line at width 40 needs three rows, got {rows_with_text}"
    );
    let all_rows: String = (0..10u16).map(|row| row_text(frame, row, 40)).collect();
    assert!(
        all_rows.contains("tango."),
        "the end of the line must be visible on a continuation row, got {all_rows:?}"
    );
}

// traceability: F-031-UBI-02 - R4: the environment value wins over the configured one, both ways.
#[test]
fn environment_override_beats_the_configured_value() {
    for (configured, env, expected) in [
        (false, Some("1"), true),
        (false, Some("true"), true),
        (false, Some("TRUE"), true),
        (false, Some("True"), true),
        (true, Some("0"), false),
        (true, Some("false"), false),
        (true, Some("FALSE"), false),
        (true, Some("False"), false),
    ] {
        assert_eq!(
            resolve_soft_wrap(configured, env),
            expected,
            "configured={configured} env={env:?}"
        );
    }
}

// traceability: F-031-UBI-02 - R4: anything else, or no variable, leaves the configured value alone.
#[test]
fn other_environment_values_leave_the_configured_value() {
    for configured in [true, false] {
        for env in [
            None,
            Some(""),
            Some("yes"),
            Some("on"),
            Some("2"),
            Some(" 1"),
            Some("tru"),
        ] {
            assert_eq!(
                resolve_soft_wrap(configured, env),
                configured,
                "configured={configured} env={env:?}"
            );
        }
    }
}

// traceability: F-031-UBI-02 - R3/R4: the value is taken from the config when it is attached, including a later attach (trust grant).
#[test]
fn attaching_a_config_applies_its_soft_wrap_value() {
    no_ambient_override();
    let (mut app, _dir) = unpinned_app(None);
    assert!(!app.soft_wrap());
    app.attach_config(manager(true));
    assert!(app.soft_wrap());
    app.attach_config(manager(false));
    assert!(!app.soft_wrap());
}

fn run_palette(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(query);
    app.handle_key("enter");
}

/// File Open through the real prompt, as a user opens a second document.
fn open_second_document(app: &mut EditorApp, dir: &ScratchDir) -> std::path::PathBuf {
    let path = dir.write("second.md", LONG_LINE.as_bytes());
    run_palette(app, "open document");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(&path).unwrap(),
        "precondition: the second document is the active tab"
    );
    path
}

// traceability: F-031-UBI-02 - R3: a document opened after startup keeps the configured soft_wrap = true, active and parked.
#[test]
fn a_document_opened_after_startup_keeps_the_configured_wrap() {
    no_ambient_override();
    let (mut app, dir) = unpinned_app(Some(true));
    open_second_document(&mut app, &dir);
    assert_eq!(app.tabs.parked.len(), 1, "precondition: two tabs");
    assert!(app.soft_wrap(), "the new active tab must wrap");
    app.handle_key("alt+1");
    assert_eq!(app.tabs.active, 0, "precondition: back on the first tab");
    assert!(app.soft_wrap(), "the first tab must still wrap");
    app.handle_key("alt+2");
    assert!(
        app.soft_wrap(),
        "the parked-then-reactivated second tab must wrap"
    );
    assert_wrapped(&app.render_frame(40, 10));
}

// traceability: F-031-UBI-02 - R3: a new untitled tab keeps the configured soft_wrap = true.
#[test]
fn a_new_untitled_tab_keeps_the_configured_wrap() {
    no_ambient_override();
    let (mut app, _dir) = unpinned_app(Some(true));
    app.new_untitled_tab();
    assert_eq!(app.tabs.parked.len(), 1, "precondition: two tabs");
    assert!(app.soft_wrap());
    app.handle_key("alt+1");
    assert!(app.soft_wrap());
}

// traceability: F-031-UBI-02 - R3: a reopened closed tab keeps the configured soft_wrap = true.
#[test]
fn a_reopened_closed_tab_keeps_the_configured_wrap() {
    no_ambient_override();
    let (mut app, dir) = unpinned_app(Some(true));
    let path = open_second_document(&mut app, &dir);
    app.handle_key("ctrl+w");
    assert!(
        app.tabs.parked.is_empty(),
        "precondition: the second tab is closed"
    );
    run_palette(&mut app, "reopen closed");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(&path).unwrap()
    );
    assert!(app.soft_wrap(), "the reopened tab must wrap");
}

// traceability: F-031-UBI-02 - R1: with the default configuration a tab opened later truncates as well.
#[test]
fn a_document_opened_after_startup_truncates_under_the_default_configuration() {
    no_ambient_override();
    let (mut app, dir) = unpinned_app(None);
    open_second_document(&mut app, &dir);
    assert!(!app.soft_wrap());
    app.handle_key("alt+1");
    assert!(!app.soft_wrap());
}

// traceability: F-031-UBI-02 - R3/R4: attaching a config reaches the parked tabs, both ways (the trust-grant path).
#[test]
fn attaching_a_config_reaches_parked_tabs() {
    no_ambient_override();
    for (before, after) in [(true, false), (false, true)] {
        let (mut app, _dir) = unpinned_app(Some(before));
        app.new_untitled_tab();
        assert_eq!(app.tabs.parked.len(), 1, "precondition: one parked tab");
        app.attach_config(manager(after));
        assert_eq!(
            app.soft_wrap(),
            after,
            "the active tab follows the attached config"
        );
        app.handle_key("alt+1");
        assert_eq!(
            app.tabs.active, 0,
            "precondition: switched to the parked tab"
        );
        assert_eq!(
            app.soft_wrap(),
            after,
            "the parked tab must follow the attached config too (before={before})"
        );
    }
}

// traceability: F-031-UBI-02 - R6: the explicit workspace root is session state; opened, reopened and untitled tabs keep it.
#[test]
fn tabs_opened_later_keep_the_workspace_root() {
    no_ambient_override();
    let (mut app, dir) = unpinned_app(None);
    let root = dir.path().to_path_buf();
    app.lsp_workspace_root = Some(root.clone());
    let path = open_second_document(&mut app, &dir);
    assert_eq!(
        app.lsp_workspace_root.as_ref(),
        Some(&root),
        "an opened tab keeps the root"
    );
    app.new_untitled_tab();
    assert_eq!(
        app.lsp_workspace_root.as_ref(),
        Some(&root),
        "an untitled tab keeps the root"
    );
    app.handle_key("ctrl+w");
    app.handle_key("ctrl+w");
    run_palette(&mut app, "reopen closed");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(&path).unwrap(),
        "precondition: the closed second document was reopened"
    );
    assert_eq!(
        app.lsp_workspace_root.as_ref(),
        Some(&root),
        "a reopened tab keeps the root"
    );
    app.handle_key("alt+1");
    assert_eq!(
        app.tabs.active, 0,
        "precondition: switched to the first tab"
    );
    assert_eq!(
        app.lsp_workspace_root.as_ref(),
        Some(&root),
        "the first tab keeps the root after the swaps"
    );
}
