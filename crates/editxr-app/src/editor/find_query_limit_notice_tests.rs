//! R1177-253-FQL-01..03: A printable Find append refused by the existing
//! `MAX_FIND_QUERY_BYTES` cap keeps the query unchanged and shows exactly
//! `Find query limit: 256 UTF-8 bytes` without searching, jumping, or editing
//! the document; exact-bound acceptance and non-printable Ignore keys stay
//! silent; later accepted edits, navigation, and cancellation recover notice
//! ownership as before.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::find::{self, FindStep, MAX_FIND_QUERY_BYTES};
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_core::CellPosition;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::EditorApp;
use crate::testutil::ScratchDir;

const LIMIT_NOTICE: &str = "Find query limit: 256 UTF-8 bytes";
const OLD_NOTICE: &str = "1 of 2 matches";

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    let name = decode_key(code, modifiers, KeyEventKind::Press)
        .unwrap_or_else(|| panic!("decode_event produced no key for {code:?} {modifiers:?}"));
    app.handle_key(&name);
    name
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

fn frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for r in 0..height {
        for c in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row: r, col: c }) {
                out.push_str(&cell.glyph);
            }
        }
        out.push('\n');
    }
    out
}

fn assert_limit_notice_rendered(app: &mut EditorApp, query: &str) {
    assert_eq!(app.find_query.as_deref(), Some(query));
    assert_eq!(app.find_query.as_ref().map(String::len), Some(query.len()));
    assert_eq!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    let screen = frame_text(app, 80, 24);
    assert!(
        screen.contains(LIMIT_NOTICE),
        "rendered Find prompt must show the exact UTF-8 limit notice; screen was:\n{screen}"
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
struct DocSnap {
    tabs: Vec<TabSnap>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    clipboard: Option<String>,
    notification: Option<String>,
    exit_phase: ExitPhase,
}

fn doc_snapshot(app: &EditorApp) -> DocSnap {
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
    DocSnap {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        exit_phase: app.exit_phase,
    }
}

fn seed_query(app: &mut EditorApp, bytes: usize) -> String {
    let query: String = "a".repeat(bytes);
    assert_eq!(query.len(), bytes);
    for ch in query.chars() {
        app.handle_key(&ch.to_string());
    }
    assert_eq!(app.find_query.as_deref(), Some(query.as_str()));
    query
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
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(4);
    app.scroll_offset = 0;
    (app, dir, a, b)
}

// mutant: M1 omit notice assignment in FindStep::Ignore -> exact rendered message fails;
// M4 truncate/partially append instead of retaining query -> exact query bytes fail.
// traceability: untraced - R1177-253-FQL-01 (#253) printable ASCII/space/multibyte refusal at the UTF-8 query cap keeps the query and shows Find query limit: 256 UTF-8 bytes.
#[test]
fn fql_01_ascii_and_multibyte_refusal_is_visible() {
    let (mut app, _dir) = create_test_app("fox one\ncafé 界 fox\nfox two\n");
    open_find_via_chord(&mut app);

    // 256 ASCII + one ASCII refused (255+ASCII is the exact-bound acceptance in FQL-02).
    let q_full = seed_query(&mut app, MAX_FIND_QUERY_BYTES);
    app.find_notice = Some(OLD_NOTICE.to_owned());
    let before = doc_snapshot(&app);
    assert_eq!(
        find::prompt_step_for_key("x", &q_full),
        FindStep::Ignore,
        "core must still Ignore a one-byte append past 256"
    );
    app.handle_key("x");
    assert_limit_notice_rendered(&mut app, &q_full);
    assert_eq!(doc_snapshot(&app), before);

    // 256 ASCII + space refused.
    app.find_notice = Some(OLD_NOTICE.to_owned());
    let before_space = doc_snapshot(&app);
    assert_eq!(
        find::prompt_step_for_key("space", &q_full),
        FindStep::Ignore
    );
    app.handle_key("space");
    assert_limit_notice_rendered(&mut app, &q_full);
    assert_eq!(doc_snapshot(&app), before_space);

    // 255 + two-byte printable refused whole (Gherkin primary).
    let q255b = "c".repeat(255);
    app.find_query = Some(q255b.clone());
    app.find_notice = Some(OLD_NOTICE.to_owned());
    let before_two = doc_snapshot(&app);
    assert_eq!(find::prompt_step_for_key("é", &q255b), FindStep::Ignore);
    app.handle_key("é");
    assert_limit_notice_rendered(&mut app, &q255b);
    assert_eq!(doc_snapshot(&app), before_two);

    // 253 + four-byte printable refused whole.
    let q253 = "d".repeat(253);
    app.find_query = Some(q253.clone());
    app.find_notice = Some(OLD_NOTICE.to_owned());
    let four = "\u{1F600}"; // 😀, 4 UTF-8 bytes
    assert_eq!(four.len(), 4);
    let before_four = doc_snapshot(&app);
    assert_eq!(find::prompt_step_for_key(four, &q253), FindStep::Ignore);
    app.handle_key(four);
    assert_limit_notice_rendered(&mut app, &q253);
    assert_eq!(doc_snapshot(&app), before_four);
}

// mutant: M2 compare characters rather than UTF-8 bytes -> 255+two-byte / 253+four-byte fail;
// M3 show the warning on every Ignore -> named/control parity fails.
// traceability: untraced - R1177-253-FQL-02 (#253) exact 256-byte acceptance, whole multibyte refusal, and silent Ignore for named/control/multi-character keys.
#[test]
fn fql_02_exact_bound_and_nonprintable_controls() {
    let (mut app, _dir) = create_test_app("needle fox\n");
    open_find_via_chord(&mut app);

    // 255 + ASCII accepted → exact 256.
    let q255 = seed_query(&mut app, 255);
    assert_eq!(
        find::prompt_step_for_key("z", &q255),
        FindStep::Edit(format!("{q255}z"))
    );
    app.handle_key("z");
    let q256 = format!("{q255}z");
    assert_eq!(app.find_query.as_deref(), Some(q256.as_str()));
    assert_eq!(
        app.find_query.as_ref().map(String::len),
        Some(MAX_FIND_QUERY_BYTES)
    );
    assert!(app.find_notice.is_none(), "accepted edit clears notice");

    // 254 + two-byte accepted.
    app.find_query = Some("e".repeat(254));
    let q254 = app.find_query.clone().unwrap();
    assert_eq!(
        find::prompt_step_for_key("é", &q254),
        FindStep::Edit(format!("{q254}é"))
    );
    app.handle_key("é");
    let expected_two = format!("{q254}é");
    assert_eq!(app.find_query.as_deref(), Some(expected_two.as_str()));
    assert_eq!(
        app.find_query.as_ref().map(String::len),
        Some(MAX_FIND_QUERY_BYTES)
    );

    // At a full query, named/control/multi-character keys must not manufacture the warning.
    app.find_query = Some("f".repeat(MAX_FIND_QUERY_BYTES));
    let q_full = app.find_query.clone().unwrap();
    app.find_notice = Some(OLD_NOTICE.to_owned());
    for key in [
        "ctrl+s",
        "left",
        "f1",
        "shift+tab",
        "not-a-real-key",
        "ab", // multi-character non-key string
    ] {
        assert_eq!(find::prompt_step_for_key(key, &q_full), FindStep::Ignore);
        app.handle_key(key);
        assert_eq!(app.find_query.as_deref(), Some(q_full.as_str()));
        assert_eq!(
            app.find_notice.as_deref(),
            Some(OLD_NOTICE),
            "unrelated Ignore key {key:?} must retain the prior notice, not invent the limit warning"
        );
    }

    // Core Ignore at the cap remains Ignore (UI notice is orthogonal).
    assert_eq!(find::prompt_step_for_key("x", &q_full), FindStep::Ignore);
}

// mutant: M5 fail to clear/replace the warning on the next accepted action -> recovery fails.
// traceability: untraced - R1177-253-FQL-03 (#253) Backspace/Ctrl+U recovery, Enter/Up navigation, Esc cancel, and empty/no-owner/higher-owner routes preserve notice lifecycle and document invariants.
#[test]
fn fql_03_notice_recovery_and_owner_state() {
    let (mut app, _dir, _a, _b) = two_dirty_find_tabs();
    open_find_via_chord(&mut app);

    let q_full = "g".repeat(MAX_FIND_QUERY_BYTES);
    app.find_query = Some(q_full.clone());
    app.handle_key("x");
    assert_eq!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));

    // Backspace then accepted typing clears the limit notice.
    app.handle_key("backspace");
    assert!(app.find_notice.is_none());
    assert_eq!(
        app.find_query.as_deref(),
        Some(&q_full[..MAX_FIND_QUERY_BYTES - 1])
    );
    app.handle_key("y");
    let after_type = format!("{}y", &q_full[..MAX_FIND_QUERY_BYTES - 1]);
    assert_eq!(app.find_query.as_deref(), Some(after_type.as_str()));
    assert!(app.find_notice.is_none());

    // Rebuild full query + limit notice, then Ctrl+U clears query and notice.
    app.find_query = Some(q_full.clone());
    app.handle_key("x");
    assert_eq!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    app.handle_key("ctrl+u");
    assert_eq!(app.find_query.as_deref(), Some(""));
    assert!(app.find_notice.is_none());

    // Owned Ctrl+W: only when Find's pure table owns it (r1176). Otherwise stay silent.
    if matches!(
        find::prompt_step_for_key("ctrl+w", "word trailing"),
        FindStep::Edit(_)
    ) {
        app.find_query = Some("word trailing".to_owned());
        app.find_notice = Some(LIMIT_NOTICE.to_owned());
        app.handle_key("ctrl+w");
        assert!(app.find_notice.is_none());
        assert_ne!(app.find_query.as_deref(), Some("word trailing"));
    }

    // Navigation replaces the limit notice with an outcome notice.
    app.find_query = Some("fox".to_owned());
    app.find_notice = Some(LIMIT_NOTICE.to_owned());
    let caret_before = (app.cursor_row, app.cursor_col);
    app.handle_key("enter");
    assert_ne!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    assert!(app.find_notice.is_some());
    assert_ne!((app.cursor_row, app.cursor_col), caret_before);

    app.find_notice = Some(LIMIT_NOTICE.to_owned());
    app.handle_key("up");
    assert_ne!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    assert!(app.find_notice.is_some());

    // r1175 aliases when present on this base.
    for alias in ["down", "shift+enter"] {
        if matches!(
            find::prompt_step_for_key(alias, "fox"),
            FindStep::Confirm | FindStep::Previous
        ) {
            app.find_notice = Some(LIMIT_NOTICE.to_owned());
            app.handle_key(alias);
            assert_ne!(
                app.find_notice.as_deref(),
                Some(LIMIT_NOTICE),
                "{alias} must replace the limit notice when owned"
            );
        }
    }

    // Esc cancels and clears.
    app.find_notice = Some(LIMIT_NOTICE.to_owned());
    let before_cancel = doc_snapshot(&app);
    app.handle_key("esc");
    assert!(app.find_query.is_none());
    assert!(app.find_notice.is_none());
    assert_eq!(doc_snapshot(&app), before_cancel);

    // Closed / no-owner: try_find_key returns false; document untouched.
    let closed = doc_snapshot(&app);
    assert!(!app.try_find_key("x"));
    assert_eq!(doc_snapshot(&app), closed);

    // Higher-priority owners shield an open Find prompt (including a pending limit notice).
    open_find_via_chord(&mut app);
    app.find_query = Some(q_full.clone());
    app.find_notice = Some(LIMIT_NOTICE.to_owned());

    app.open_command_palette();
    app.command_palette.set_query("find");
    press_decoded(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.find_query.as_deref(), Some(q_full.as_str()));
    assert_eq!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    app.command_palette.close();

    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(app.find_query.as_deref(), Some(q_full.as_str()));
    assert_eq!(app.find_notice.as_deref(), Some(LIMIT_NOTICE));
    app.exit_phase = ExitPhase::Editing;

    // Empty Find query: printable still accepted; no false limit warning.
    app.find_query = Some(String::new());
    app.find_notice = None;
    app.handle_key("a");
    assert_eq!(app.find_query.as_deref(), Some("a"));
    assert!(app.find_notice.is_none());
}
