//! `R1112-253-CHBS-01..04`: `Ctrl+H` in the Find query prompt aliases the existing `Backspace` route.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::export::ExportFormat;
use editxr_core::find::{self, FindStep, MAX_FIND_QUERY_BYTES};
use editxr_core::history::HistoryIntent;
use editxr_core::save_as::{self, SaveAsStep};
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;
use crate::testutil::ScratchDir;

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let name = decode_key(code, modifiers, kind).unwrap_or_else(|| {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}")
    });
    app.handle_key(&name);
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    press_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
    type_decoded(app, path.to_str().expect("utf-8 scratch path"));
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn open_find_via_chord(app: &mut EditorApp) {
    assert_eq!(
        press_decoded(app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        "ctrl+f"
    );
    assert!(
        app.find_query.is_some(),
        "Ctrl+F must open the Find query prompt"
    );
}

type TabSnap = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    History,
);

#[derive(Debug, PartialEq, Eq)]
struct FindFullSnapshot {
    tabs: Vec<TabSnap>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    find_query: Option<String>,
    find_notice: Option<String>,
    open_prompt: Option<String>,
    save_as_destination: Option<String>,
    export_prompt: Option<(ExportFormat, String)>,
    intent_prompt_buffer: String,
    clipboard: Option<String>,
    notification: Option<String>,
    exit_phase: ExitPhase,
    link_trust: WorkspaceTrust,
    link_confirmed: [bool; 2],
    link_confirmation: Option<(String, BufferRevision)>,
    worker_flags: [bool; 9],
    #[cfg(unix)]
    ipc_attached: bool,
}

fn full_snapshot(app: &EditorApp) -> FindFullSnapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|idx| {
            let tab = app.tab_at(idx).expect("tab index valid");
            let resolved = tab.session.resolved_path().to_path_buf();
            let disk = std::fs::read(&resolved).expect("tab fixture disk bytes readable");
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                resolved,
                tab.document_bytes(),
                disk,
                tab.editor_state.document.is_clean(),
                (
                    tab.editor_state.document.revision(),
                    tab.editor_state.document.saved_revision(),
                ),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect();
    FindFullSnapshot {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        find_query: app.find_query.clone(),
        find_notice: app.find_notice.clone(),
        open_prompt: app.tabs.open_prompt.clone(),
        save_as_destination: app.save_as_destination.clone(),
        export_prompt: app.export_prompt.clone(),
        intent_prompt_buffer: app.intent_prompt_buffer.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        exit_phase: app.exit_phase,
        link_trust: app.link_trust,
        link_confirmed: app.link_confirmed,
        link_confirmation: app.link_confirmation.clone(),
        worker_flags: [
            app.link_edit_prompt.is_some(),
            app.intent_input_active,
            app.link_pending.is_some(),
            app.trust_prompt.is_some(),
            app.consent_preview.is_some(),
            app.image_generation.modal(),
            app.image_generation.pending(),
            app.autosave_in_flight,
            app.parked_save.is_some(),
        ],
        #[cfg(unix)]
        ipc_attached: app.ipc.is_some(),
    }
}

fn two_dirty_find_tabs() -> (EditorApp, ScratchDir, PathBuf, PathBuf) {
    let initial = "alpha fox one\nbeta middle e\u{0301}界\ngamma fox two\n";
    let (mut app, dir) = create_test_app(initial);
    let a = app.session.resolved_path().to_path_buf();

    let b_raw = dir.write("second-漢字.md", "Other fox tab\nsecond row\n".as_bytes());
    open_doc_via_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).expect("tab b canonicalized");
    app.handle_key("!");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;

    app.handle_key("alt+1");
    app.cursor_row = 1;
    app.cursor_col = "beta middle e\u{0301}界".len();
    app.handle_key("!");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(6);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-find-clipboard-文");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b)
}

// mutant: M1 remove only "ctrl+h" => "backspace" normalization from EditorApp::handle_find_key in crates/editxr-app/src/editor.rs.
// traceability: untraced - R1112-253-CHBS-01, R1112-253-CHBS-04 (#253) decoded Ctrl+H Press and Repeat match Backspace on twin Find query prompts with independent expected ASCII deletion assertions and find_notice clearing while Release yields None; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1112_253_chbs_01_decoded_alias_matches_backspace() {
    assert_eq!(
        decode_key(
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );

    let (mut alias_app, _alias_dir, _a1, _b1) = two_dirty_find_tabs();
    let (mut ref_app, _ref_dir, _a2, _b2) = two_dirty_find_tabs();

    for app in [&mut alias_app, &mut ref_app] {
        open_find_via_chord(app);
        type_decoded(app, "foxes");
        app.find_notice = Some("1 of 2 matches".to_owned());
        app.notification = Some("keep-status-notice".to_owned());
    }

    assert_eq!(
        press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL),
        "ctrl+h"
    );
    assert_eq!(
        press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE),
        "backspace"
    );
    assert_eq!(
        alias_app.find_query.as_deref(),
        Some("foxe"),
        "Ctrl+H Press must remove one trailing ASCII byte from open find_query"
    );
    assert_eq!(
        alias_app.find_notice, None,
        "editing find_query via Ctrl+H must clear stale find_notice like Backspace"
    );
    assert_eq!(
        alias_app.notification.as_deref(),
        Some("keep-status-notice")
    );
    assert_eq!(alias_app.find_query, ref_app.find_query);
    assert_eq!(alias_app.find_notice, ref_app.find_notice);
    assert_eq!(alias_app.notification, ref_app.notification);

    assert_eq!(
        press_decoded_kind(
            &mut alias_app,
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Repeat,
        ),
        "ctrl+h"
    );
    assert_eq!(
        press_decoded_kind(
            &mut ref_app,
            KeyCode::Backspace,
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        ),
        "backspace"
    );
    assert_eq!(
        alias_app.find_query.as_deref(),
        Some("fox"),
        "Ctrl+H Repeat must remove the next trailing ASCII byte from open find_query"
    );
    assert_eq!(alias_app.find_query, ref_app.find_query);
    assert_eq!(alias_app.find_notice, ref_app.find_notice);
    assert_eq!((alias_app.cursor_row, alias_app.cursor_col), (1, 2));
}

fn assert_unicode_boundaries(alias_app: &mut EditorApp, ref_app: &mut EditorApp) {
    for (seed, expected) in [
        ("fox\u{00e9}", "fox"),
        ("fox界", "fox"),
        ("fox\u{1f680}", "fox"),
    ] {
        alias_app.find_query = Some(seed.to_owned());
        ref_app.find_query = Some(seed.to_owned());
        press_decoded(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
        press_decoded(ref_app, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(alias_app.find_query.as_deref(), Some(expected));
        assert_eq!(alias_app.find_query, ref_app.find_query);
        assert_eq!((alias_app.cursor_row, alias_app.cursor_col), (1, 2));
    }

    let unicode_seed =
        "Cafe\u{0301}-\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466}-界!";
    alias_app.find_query = Some(unicode_seed.to_owned());
    ref_app.find_query = Some(unicode_seed.to_owned());
    let mut step = 0usize;
    while !alias_app
        .find_query
        .as_deref()
        .expect("Find prompt must remain open while deleting")
        .is_empty()
    {
        let prev_len = alias_app.find_query.as_ref().unwrap().len();
        let kind = if step % 2 == 0 {
            KeyEventKind::Press
        } else {
            KeyEventKind::Repeat
        };
        press_decoded_kind(alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL, kind);
        press_decoded_kind(ref_app, KeyCode::Backspace, KeyModifiers::NONE, kind);
        assert_eq!(alias_app.find_query, ref_app.find_query);
        assert_eq!(alias_app.find_notice, ref_app.find_notice);
        assert!(alias_app.find_query.as_ref().unwrap().len() < prev_len);
        assert_eq!((alias_app.cursor_row, alias_app.cursor_col), (1, 2));
        step += 1;
    }
}

// mutant: M2 map "ctrl+h" to "enter" (or invoke confirm) in EditorApp::handle_find_key in crates/editxr-app/src/editor.rs.
// traceability: untraced - R1112-253-CHBS-02, R1112-253-CHBS-04 (#253) empty, combining, ZWJ, CJK, multibyte, and 256-byte cap boundaries match Backspace without confirming/jumping caret, cancelling, or mutating document/clipboard/tabs/history/disk/worker state; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1112_253_chbs_02_boundaries_and_preservation() {
    let (mut alias_app, dir, _a, _b) = two_dirty_find_tabs();
    let (mut ref_app, _ref_dir, _ra, _rb) = two_dirty_find_tabs();
    let witness_path = dir.write("witness-文.md", "Untouched witness bytes\n".as_bytes());
    let witness_before = std::fs::read(&witness_path).unwrap();

    open_find_via_chord(&mut alias_app);
    press_decoded(&mut alias_app, KeyCode::Esc, KeyModifiers::NONE);
    alias_app.notification = Some("baseline-find-notice".to_owned());
    let snap_before = full_snapshot(&alias_app);
    assert!(
        !snap_before.tabs[0].10.applied().is_empty()
            && !snap_before.tabs[0].10.redoable().is_empty(),
        "fixture must carry both undo and redo entries"
    );
    assert!(!snap_before.tabs[0].5 && !snap_before.tabs[1].5);

    open_find_via_chord(&mut alias_app);
    open_find_via_chord(&mut ref_app);
    alias_app.notification = Some("baseline-find-notice".to_owned());
    ref_app.notification = Some("baseline-find-notice".to_owned());

    // 1. Non-empty matching query ("fox") while caret sits at (1, 2) between matches on rows 0 and 2:
    // M2 (mapping ctrl+h -> enter/Confirm) jumps caret to (2, 6), sets find_notice, and leaves find_query == "fox"!
    type_decoded(&mut alias_app, "fox");
    type_decoded(&mut ref_app, "fox");
    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        (alias_app.cursor_row, alias_app.cursor_col),
        (1, 2),
        "Ctrl+H must never invoke Confirm or jump the document caret to a match"
    );
    assert_eq!(alias_app.find_notice, None);
    assert_eq!(alias_app.find_query.as_deref(), Some("fo"));
    assert_eq!(alias_app.find_query, ref_app.find_query);

    // 2. Empty query across Press and Repeat keeps prompt open without search or mutation.
    alias_app.handle_key("ctrl+u");
    ref_app.handle_key("ctrl+u");
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        press_decoded_kind(
            &mut alias_app,
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            kind,
        );
        press_decoded_kind(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE, kind);
        assert_eq!(alias_app.find_query.as_deref(), Some(""));
        assert_eq!(alias_app.find_notice, None);
        assert_eq!((alias_app.cursor_row, alias_app.cursor_col), (1, 2));
        assert_eq!(alias_app.find_query, ref_app.find_query);
    }

    // 3. Multibyte (2-byte UTF-8, 3-byte CJK, 4-byte emoji), combining, and ZWJ sequences.
    assert_unicode_boundaries(&mut alias_app, &mut ref_app);

    // 4. Exact MAX_FIND_QUERY_BYTES (256 / 255) cap boundary & recovery.
    let capped = "q".repeat(MAX_FIND_QUERY_BYTES);
    alias_app.find_query = Some(capped.clone());
    ref_app.find_query = Some(capped);
    alias_app.handle_key("x");
    ref_app.handle_key("x");
    assert_eq!(
        alias_app.find_query.as_ref().map(String::len),
        Some(MAX_FIND_QUERY_BYTES)
    );
    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        alias_app.find_query.as_ref().map(String::len),
        Some(MAX_FIND_QUERY_BYTES - 1)
    );
    assert_eq!(alias_app.find_query, ref_app.find_query);
    alias_app.handle_key("z");
    ref_app.handle_key("z");
    assert_eq!(
        alias_app.find_query.as_ref().map(String::len),
        Some(MAX_FIND_QUERY_BYTES)
    );
    assert_eq!(alias_app.find_query, ref_app.find_query);

    // 5. Cancel Find and verify zero canonical document/tab/clipboard/history/disk/worker mutations.
    press_decoded(&mut alias_app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(alias_app.find_query.is_none());
    assert_eq!(full_snapshot(&alias_app), snap_before);
    assert_eq!(std::fs::read(&witness_path).unwrap(), witness_before);
}

// mutant: M3 map printable "h" to "backspace" in EditorApp::handle_find_key in crates/editxr-app/src/editor.rs.
// traceability: untraced - R1112-253-CHBS-03, R1112-253-CHBS-04 (#253) printable h/H append to find_query, Ctrl+H Release yields None, shared core prompt helpers and closed Find ignore Ctrl+H, and higher-priority owners shield open Find; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1112_253_chbs_03_closed_and_shielded_routes() {
    assert_eq!(
        decode_key(
            KeyCode::Char('h'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(find::find_intent_for_key("ctrl+h"), None);
    assert_eq!(find::prompt_step_for_key("ctrl+h", "fox"), FindStep::Ignore);
    assert_eq!(
        save_as::prompt_step_for_key("ctrl+h", "notes.md"),
        SaveAsStep::Ignore
    );

    let (mut app, _dir, _a, _b) = two_dirty_find_tabs();
    let closed_snap = full_snapshot(&app);
    assert!(
        !app.try_find_key("ctrl+h"),
        "closed Find prompt must return false on ctrl+h"
    );
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(app.find_query.is_none());
    assert_eq!(full_snapshot(&app), closed_snap);

    open_find_via_chord(&mut app);
    type_decoded(&mut app, "go-");
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    press_decoded(&mut app, KeyCode::Char('H'), KeyModifiers::SHIFT);
    assert_eq!(
        app.find_query.as_deref(),
        Some("go-hhH"),
        "printable h (Press/Repeat) and H must append to find_query rather than delete"
    );

    // Higher-priority modals shield open find_query from Ctrl+H.
    app.open_command_palette();
    app.command_palette.set_query("find");
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.find_query.as_deref(),
        Some("go-hhH"),
        "CommandPalette must shield find_query from Ctrl+H"
    );
    app.command_palette.close();

    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.find_query.as_deref(),
        Some("go-hhH"),
        "DirtyExit::Prompt must shield find_query from Ctrl+H"
    );
    app.exit_phase = ExitPhase::Editing;

    app.save_as_destination = Some("dest.md".to_owned());
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.find_query.as_deref(),
        Some("go-hhH"),
        "higher-priority Save As prompt must shield find_query from Ctrl+H"
    );
    app.save_as_destination = None;

    app.intent_input_active = true;
    app.intent_prompt_buffer = "ask".to_owned();
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.find_query.as_deref(),
        Some("go-hhH"),
        "active intent prompt must shield find_query from Ctrl+H"
    );
    app.intent_input_active = false;
    app.intent_prompt_buffer.clear();

    // Once higher-priority modals are closed, decoded Ctrl+H acts on Find again.
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(app.find_query.as_deref(), Some("go-hh"));
}
