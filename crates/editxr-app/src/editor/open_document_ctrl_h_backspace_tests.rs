//! `R1114-659-CHBS-01..04`: `Ctrl+H` in the Open Document prompt aliases the existing `Backspace` route.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::find::{self, FindStep};
use editxr_core::save_as::{self, SaveAsStep};
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::EditorApp;
use super::MAX_OPEN_PATH_BYTES;

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = editxr_terminal::decode_event(&event) else {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}");
    };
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

fn open_prompt_via_palette(app: &mut EditorApp) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    open_prompt_via_palette(app);
    type_decoded(app, path.to_str().unwrap());
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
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
struct OpenDocFullSnapshot {
    tabs: Vec<TabSnap>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    open_prompt: Option<String>,
    find_query: Option<String>,
    save_as_destination: Option<String>,
    export_prompt: Option<(editxr_core::export::ExportFormat, String)>,
    clipboard: Option<String>,
    notification: Option<String>,
    image_modal: bool,
    image_pending: bool,
}

fn full_snapshot(app: &EditorApp) -> OpenDocFullSnapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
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
    OpenDocFullSnapshot {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        open_prompt: app.tabs.open_prompt.clone(),
        find_query: app.find_query.clone(),
        save_as_destination: app.save_as_destination.clone(),
        export_prompt: app.export_prompt.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        image_modal: app.image_generation.modal(),
        image_pending: app.image_generation.pending(),
    }
}

fn two_dirty_tabs() -> (EditorApp, crate::testutil::ScratchDir, PathBuf, PathBuf) {
    let (mut app, dir) = create_test_app("Alpha e\u{301}cole\nrow two\nrow three\n");
    let a = app.session.resolved_path().to_path_buf();

    let b_raw = dir.write("b-漢字.md", "Beta 漢字\nsecond row\nthird row\n".as_bytes());
    open_doc_via_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).unwrap();
    app.handle_key("b");
    app.scroll_offset = 1;

    app.handle_key("alt+1");
    app.handle_key("a");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-open-doc-clipboard-文");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b)
}

// mutant: M1 omit "ctrl+h" => "backspace" normalization from EditorApp::handle_open_document_key in crates/editxr-app/src/editor/tab_state.rs.
// traceability: untraced - R1114-659-CHBS-01, R1114-659-CHBS-04 (#659) decoded Ctrl+H Press and Repeat match Backspace on twin Open Document prompts with an independent expected ASCII deletion assertion and 512-byte cap recovery; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1114_659_chbs_01_decoded_alias_matches_backspace() {
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(editxr_terminal::decode_event(&release_event), None);

    let (mut alias_app, _alias_dir, _a1, _b1) = two_dirty_tabs();
    let (mut ref_app, _ref_dir, _a2, _b2) = two_dirty_tabs();

    for app in [&mut alias_app, &mut ref_app] {
        open_prompt_via_palette(app);
        type_decoded(app, "notes/draft.md");
        app.notification = Some("keep-open-doc-notice".to_owned());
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
        alias_app.tabs.open_prompt.as_deref(),
        Some("notes/draft.m"),
        "Ctrl+H Press must remove one trailing ASCII byte from open_prompt"
    );
    assert_eq!(
        alias_app.notification.as_deref(),
        Some("keep-open-doc-notice")
    );
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);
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
        alias_app.tabs.open_prompt.as_deref(),
        Some("notes/draft."),
        "Ctrl+H Repeat must remove the next trailing ASCII byte from open_prompt"
    );
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);

    let cap_prefix = "a".repeat(MAX_OPEN_PATH_BYTES - 1);
    let capped = format!("{cap_prefix}z");
    alias_app.tabs.open_prompt = Some(capped.clone());
    ref_app.tabs.open_prompt = Some(capped);
    alias_app.handle_key("q");
    ref_app.handle_key("q");
    assert_eq!(
        alias_app.tabs.open_prompt.as_ref().map(String::len),
        Some(MAX_OPEN_PATH_BYTES)
    );
    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        alias_app.tabs.open_prompt.as_deref(),
        Some(cap_prefix.as_str())
    );
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);
}

// mutant: M2 map "ctrl+h" to "enter" (or invoke confirm) in EditorApp::handle_open_document_key in crates/editxr-app/src/editor/tab_state.rs.
// traceability: untraced - R1114-659-CHBS-02, R1114-659-CHBS-04 (#659) empty, CJK, combining, ZWJ, and multibyte Open Document path boundaries match Backspace without confirming, opening a tab, or mutating document/clipboard/tabs/history/disk state; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1114_659_chbs_02_boundaries_and_preservation() {
    let (mut alias_app, dir, a, _b) = two_dirty_tabs();
    let (mut ref_app, _ref_dir, _ra, _rb) = two_dirty_tabs();
    let third_raw = dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());
    let third_disk_before = std::fs::read(&third_raw).unwrap();

    open_prompt_via_palette(&mut alias_app);
    press_decoded(&mut alias_app, KeyCode::Esc, KeyModifiers::NONE);
    alias_app.notification = Some("keep-open-doc-notice".to_owned());
    let snap_before = full_snapshot(&alias_app);
    assert!(
        !snap_before.tabs[0].10.applied().is_empty()
            && !snap_before.tabs[0].10.redoable().is_empty()
    );
    assert!(!snap_before.tabs[0].5 && !snap_before.tabs[1].5);

    open_prompt_via_palette(&mut alias_app);
    open_prompt_via_palette(&mut ref_app);
    alias_app.notification = Some("keep-open-doc-notice".to_owned());
    ref_app.notification = Some("keep-open-doc-notice".to_owned());

    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(alias_app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);

    press_decoded_kind(
        &mut alias_app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press_decoded_kind(
        &mut ref_app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(alias_app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);

    let third_str = third_raw.to_string_lossy().into_owned();
    let third_len = third_str.len();
    let third_plus_cjk = format!("{third_str}界");
    assert_eq!(third_plus_cjk.len(), third_len + "界".len());
    alias_app.tabs.open_prompt = Some(third_plus_cjk.clone());
    ref_app.tabs.open_prompt = Some(third_plus_cjk);

    press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(
        alias_app.tabs.open_prompt.as_deref(),
        Some(third_str.as_str()),
        "Ctrl+H must delete trailing 3-byte CJK scalar"
    );
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);

    press_decoded_kind(
        &mut alias_app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    press_decoded_kind(
        &mut ref_app,
        KeyCode::Backspace,
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    let expected_trimmed = &third_str[..third_len - 1];
    assert_eq!(expected_trimmed.len(), third_len - 1);
    assert_eq!(
        alias_app.tabs.open_prompt.as_deref(),
        Some(expected_trimmed),
        "Ctrl+H on an existing readable path must delete the last byte, never confirm/open the file"
    );
    assert_eq!(alias_app.tabs.parked.len(), 1);
    assert_eq!(
        (alias_app.tabs.active, alias_app.session.resolved_path()),
        (0, a.as_path())
    );
    assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);

    let unicode_seed = "dir/cafe\u{0301}-👨\u{200d}👩\u{200d}👧\u{200d}👦-界!";
    alias_app.tabs.open_prompt = Some(unicode_seed.to_owned());
    ref_app.tabs.open_prompt = Some(unicode_seed.to_owned());
    while !alias_app
        .tabs
        .open_prompt
        .as_deref()
        .expect("Open Document prompt remains open")
        .is_empty()
    {
        let prev_len = alias_app.tabs.open_prompt.as_ref().unwrap().len();
        press_decoded(&mut alias_app, KeyCode::Char('h'), KeyModifiers::CONTROL);
        press_decoded(&mut ref_app, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(alias_app.tabs.open_prompt, ref_app.tabs.open_prompt);
        assert!(alias_app.tabs.open_prompt.as_ref().unwrap().len() < prev_len);
        assert_eq!(alias_app.tabs.parked.len(), 1);
    }

    press_decoded(&mut alias_app, KeyCode::Esc, KeyModifiers::NONE);
    alias_app.notification = Some("keep-open-doc-notice".to_owned());
    assert_eq!(full_snapshot(&alias_app), snap_before);
    assert_eq!(std::fs::read(&third_raw).unwrap(), third_disk_before);
}

// mutant: M3 map printable "h" to "backspace" in EditorApp::handle_open_document_key in crates/editxr-app/src/editor/tab_state.rs.
// traceability: untraced - R1114-659-CHBS-03, R1114-659-CHBS-04 (#659) printable h appends to open_prompt, Ctrl+H Release yields None, shared core prompt helpers and closed Open Document ignore Ctrl+H, and higher-priority owners shield open_prompt; post-v1 roadmap slice outside features.yaml.
#[test]
fn r1114_659_chbs_03_closed_and_shielded_routes() {
    assert_eq!(
        save_as::prompt_step_for_key("ctrl+h", "notes.md"),
        SaveAsStep::Ignore
    );
    assert_eq!(find::find_intent_for_key("ctrl+h"), None);
    assert_eq!(find::prompt_step_for_key("ctrl+h", "fox"), FindStep::Ignore);

    let (mut app, _dir, _a, _b) = two_dirty_tabs();
    let closed_snap = full_snapshot(&app);
    assert!(
        !app.try_open_document_key("ctrl+h"),
        "closed Open Document prompt must return false on ctrl+h"
    );
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(app.tabs.open_prompt.is_none());
    assert_eq!(full_snapshot(&app), closed_snap);

    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "dir/");
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
    press_decoded_kind(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    press_decoded(&mut app, KeyCode::Char('H'), KeyModifiers::SHIFT);
    assert_eq!(
        app.tabs.open_prompt.as_deref(),
        Some("dir/hhH"),
        "printable h (Press/Repeat) and H must append to open_prompt rather than delete"
    );

    app.open_command_palette();
    app.command_palette.set_query("open");
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.tabs.open_prompt.as_deref(),
        Some("dir/hhH"),
        "CommandPalette must shield open_prompt from Ctrl+H"
    );
    app.command_palette.close();

    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(
        app.tabs.open_prompt.as_deref(),
        Some("dir/hhH"),
        "DirtyExit::Prompt must shield open_prompt from Ctrl+H"
    );
    app.exit_phase = ExitPhase::Editing;

    app.recovery_diagnostic = Some("recovery notice".to_owned());
    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(
        app.tabs.open_prompt.as_deref(),
        Some("dir/hhH"),
        "recovery_diagnostic dismissal must shield open_prompt from Ctrl+H"
    );

    press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some("dir/hh"));
}
