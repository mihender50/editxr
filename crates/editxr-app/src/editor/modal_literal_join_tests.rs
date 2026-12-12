//! R1188-663-MGJ-01..04: Bare `gJ` in Normal mode literally joins the next logical line
//! by removing only the current line terminator (`\n` or `\r\n`), without inserting spaces
//! or trimming leading whitespace, in one transaction bounded by `JOIN_LINE_LIMIT` (64 KiB).

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::Frame;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::{loop_step, CellPosition, EditorApp, Screen};
use super::{Mode, JOIN_LINE_LIMIT};

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).unwrap()
}

fn decode_and_press_kind(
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

fn press_key(app: &mut EditorApp, ch: char, modifiers: KeyModifiers) -> String {
    decode_and_press_kind(app, KeyCode::Char(ch), modifiers, KeyEventKind::Press)
}

fn repeat_key(app: &mut EditorApp, ch: char, modifiers: KeyModifiers) -> String {
    decode_and_press_kind(app, KeyCode::Char(ch), modifiers, KeyEventKind::Repeat)
}

fn step_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let mut screen = Screen::default();
    let decoded = editxr_terminal::decode_event(&event);
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take().flatten()),
    )
    .unwrap();
}

fn enable_modal(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    assert_eq!(app.command_palette.filtered_commands().len(), 1);
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.notification = None;
}

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    enable_modal(&mut app);
    (app, dir)
}

fn open_same_path_app(path: &Path) -> EditorApp {
    let (session, doc) = crate::session::Session::open(path).unwrap();
    let opts = crate::cli::OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new(session, &doc, &opts)
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalSnap {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: History,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    resolved_path: PathBuf,
    link_trust: WorkspaceTrust,
    clipboard: Option<String>,
    active_tab: usize,
    parked_tabs: usize,
    tab_generation: u64,
    mode: Mode,
    selection_anchor: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    secondary_cursors: usize,
    flags: (bool, bool, bool, bool),
}

fn canonical_snapshot(app: &EditorApp) -> CanonicalSnap {
    let st = &app.editor_state;
    CanonicalSnap {
        bytes: app.document_bytes(),
        revision: st.document.revision(),
        saved_revision: st.document.saved_revision(),
        history: st.document.history().clone(),
        document_key: st.document_key,
        path_key: st.path_key.clone(),
        resolved_path: app.session.resolved_path().to_path_buf(),
        link_trust: app.link_trust,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        mode: app.modal_editing.mode,
        selection_anchor: (app.selection_anchor_row, app.selection_anchor_col),
        selection_range: app.selection_range(),
        secondary_cursors: app.secondary_cursors().len(),
        flags: (
            st.document.is_clean(),
            app.modal_editing.pending.is_some(),
            app.readonly,
            app.raw_view,
        ),
    }
}

fn assert_unicode_phantom_and_limit_boundaries() {
    // 1. Unicode grapheme clusters (combining accents, CJK, ZWJ emoji) + Repeat via loop_step.
    let uni_src = "カフェe\u{0301}\r\n\t 漢字👩\u{200d}💻\n末";
    let (mut uni, _udir) = normal_app(uni_src);
    uni.cursor_row = 0;
    uni.cursor_col = 0;
    uni.goal_screen_col = Some(11);
    step_decoded_kind(
        &mut uni,
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert!(uni.modal_editing.pending.is_some());
    step_decoded_kind(
        &mut uni,
        KeyCode::Char('J'),
        KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
    );
    assert_eq!(
        text(&uni),
        "カフェe\u{0301}\t 漢字👩\u{200d}💻\n末",
        "CRLF preservation and N/N+1 limit: gJ must remove full CRLF before Unicode tab/space prefix without leaving lone CR"
    );
    assert_eq!(
        (uni.cursor_row, uni.cursor_col),
        (0, "カフェe\u{0301}".len())
    );
    assert_eq!(uni.goal_screen_col, None);
    assert_eq!(uni.caret_focus, Some(0));

    // 2. Empty trailing phantom row may be joined by removing the preceding terminator; last unterminated row refuses.
    let (mut phantom, _pdir) = normal_app("trail\r\n");
    phantom.cursor_row = 0;
    phantom.cursor_col = 2;
    press_key(&mut phantom, 'g', KeyModifiers::NONE);
    press_key(&mut phantom, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        text(&phantom),
        "trail",
        "gJ on line before empty trailing phantom row removes the trailing terminator"
    );
    assert_eq!((phantom.cursor_row, phantom.cursor_col), (0, 5));

    let last_before = canonical_snapshot(&phantom);
    press_key(&mut phantom, 'g', KeyModifiers::NONE);
    press_key(&mut phantom, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        phantom.notification.as_deref(),
        Some("Nothing to join: last line")
    );
    assert_eq!((phantom.cursor_row, phantom.cursor_col), (0, 5));
    assert_eq!(canonical_snapshot(&phantom), last_before);

    // Blank line and empty document cases.
    let (mut blank, _bdir) = normal_app("a\n\nb\n");
    press_key(&mut blank, 'g', KeyModifiers::NONE);
    press_key(&mut blank, 'J', KeyModifiers::SHIFT);
    assert_eq!(text(&blank), "a\nb\n");
    assert_eq!((blank.cursor_row, blank.cursor_col), (0, 1));

    let (mut empty_doc, _edir) = normal_app("");
    let empty_before = canonical_snapshot(&empty_doc);
    press_key(&mut empty_doc, 'g', KeyModifiers::NONE);
    press_key(&mut empty_doc, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        empty_doc.notification.as_deref(),
        Some("Nothing to join: last line")
    );
    assert_eq!(canonical_snapshot(&empty_doc), empty_before);

    // 3. Exact JOIN_LINE_LIMIT (65536 admitted vs 65537 refused).
    let half = "a".repeat(JOIN_LINE_LIMIT / 2);
    let exact_src = format!("{half}\r\n{half}\ntail\n");
    let (mut exact_app, _exdir) = normal_app(&exact_src);
    press_key(&mut exact_app, 'g', KeyModifiers::NONE);
    press_key(&mut exact_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        exact_app.current_line_content().len(),
        JOIN_LINE_LIMIT,
        "CRLF preservation and N/N+1 limit: exactly 65536 joined bytes must be admitted"
    );
    assert_eq!(
        (exact_app.cursor_row, exact_app.cursor_col),
        (0, JOIN_LINE_LIMIT / 2)
    );

    let over_src = format!("{half}\r\n{half}b\ntail\n");
    let (mut over_app, _ovdir) = normal_app(&over_src);
    over_app.cursor_col = 7;
    let over_before = canonical_snapshot(&over_app);
    press_key(&mut over_app, 'g', KeyModifiers::NONE);
    press_key(&mut over_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        over_app.notification.as_deref(),
        Some("Join refused: line exceeds 64 KiB"),
        "CRLF preservation and N/N+1 limit: gJ must remove full CRLF and enforce 65536 vs 65537 JOIN_LINE_LIMIT"
    );
    assert_eq!((over_app.cursor_row, over_app.cursor_col), (0, 7));
    assert_eq!(
        canonical_snapshot(&over_app),
        over_before,
        "CRLF preservation and N/N+1 limit: 65537 joined bytes must be refused without mutating document or history"
    );
}

fn assert_readonly_denial_and_single_transaction() {
    let (mut app, _dir) = normal_app("first\r\n  second\nthird\n");
    app.cursor_row = 0;
    app.cursor_col = 1;
    assert!(app.add_secondary_cursor_at(1, 1));
    assert_eq!(app.secondary_cursors().len(), 1);

    // 1. Read-only denial preserves bytes, revision, history, caret, and secondary cursors.
    app.readonly = true;
    let ro_before = canonical_snapshot(&app);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col, app.secondary_cursors().len()),
        (0, 1, 1),
        "no-write denial and single-undo: readonly or denied gJ must not mutate or clear secondary cursors, and successful gJ must undo in one step"
    );
    assert_eq!(
        canonical_snapshot(&app),
        ro_before,
        "no-write denial and single-undo: readonly gJ must leave bytes, revision, and history unchanged"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only"),
        "no-write denial and single-undo: readonly gJ must set read-only refusal notice"
    );

    // 2. Writable gJ commits in exactly ONE transaction, clears secondary cursors, and undoes in one step.
    app.readonly = false;
    app.notification = None;
    let undo_before = app.editor_state.document.history().applied().len();
    let rev_before = app.editor_state.document.revision();
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'J', KeyModifiers::SHIFT);
    assert_eq!(text(&app), "first  second\nthird\n");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 5));
    assert_eq!(app.secondary_cursors().len(), 0);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_before + 1,
        "no-write denial and single-undo: readonly or denied gJ must not mutate or clear secondary cursors, and successful gJ must undo in one step"
    );
    assert!(app.editor_state.document.revision() > rev_before);

    // Single modal 'u' restores the exact pre-join CRLF document.
    press_key(&mut app, 'u', KeyModifiers::NONE);
    assert_eq!(
        text(&app),
        "first\r\n  second\nthird\n",
        "no-write denial and single-undo: one undo step must restore the exact pre-gJ CRLF bytes"
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_before
    );
}

fn assert_unsupported_and_stale_refusals(app: &mut EditorApp) {
    app.cursor_row = 0;
    app.cursor_col = 1;

    // Visual mode gJ is refused without joining, moving caret, or losing Visual selection anchor.
    app.handle_key("v");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    let visual_before = canonical_snapshot(app);
    press_key(app, 'g', KeyModifiers::NONE);
    press_key(app, 'J', KeyModifiers::SHIFT);
    assert_eq!(canonical_snapshot(app), visual_before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset sequence")
    );
    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);

    // Counted and operator-prefixed gJ refuse without joining or replaying suffix J.
    for prefix in ["1", "3", "99", "d", "c", "2d", "2c"] {
        app.cursor_row = 0;
        app.cursor_col = 1;
        app.notification = None;
        let before = canonical_snapshot(app);
        for ch in prefix.chars() {
            press_key(app, ch, KeyModifiers::NONE);
        }
        press_key(app, 'g', KeyModifiers::NONE);
        press_key(app, 'J', KeyModifiers::SHIFT);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 1), "prefix={prefix}");
        assert_eq!(canonical_snapshot(app), before, "prefix={prefix}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "prefix={prefix}"
        );
    }

    // Stale pending context (caret move before J) cancels without joining.
    press_key(app, 'g', KeyModifiers::NONE);
    assert!(app.modal_editing.pending.is_some());
    app.cursor_col = 2;
    let stale_before = canonical_snapshot(app);
    press_key(app, 'J', KeyModifiers::SHIFT);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        app.notification.as_deref(),
        Some("Modal operator cancelled: document/caret changed")
    );
    assert!(app.modal_editing.pending.is_none());
    assert_eq!(canonical_snapshot(app).bytes, stale_before.bytes);
}

fn assert_preserved_gg_g_underscore_and_char_find_operands() {
    let src = "a+b-c|dJeE end  \nsecond row\n";
    let (mut app, _dir) = normal_app(src);

    // Character-find f/F/t/T operands (+, -, |, J, e, E) keep their operand meaning and do not trigger join.
    app.cursor_row = 0;
    app.cursor_col = 0;
    for (op, operand, expected_col) in [
        ('f', '+', 1),
        ('f', '-', 3),
        ('f', '|', 5),
        ('f', 'J', 7),
        ('f', 'e', 8),
        ('f', 'E', 9),
        ('F', 'J', 7),
        ('t', 'E', 8),
        ('T', '+', 2),
    ] {
        let mods = if operand.is_ascii_uppercase() || matches!(operand, '+' | '|') {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        let op_mods = if op.is_ascii_uppercase() {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        press_key(&mut app, op, op_mods);
        press_key(&mut app, operand, mods);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, expected_col),
            "char-find {op}{operand} must retain its operand destination without joining lines"
        );
        assert_eq!(text(&app), src);
    }

    // gg and g_ remain intact in Normal and Visual modes.
    app.cursor_row = 0;
    app.cursor_col = 0;
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, '_', KeyModifiers::SHIFT);
    assert_eq!((app.cursor_row, app.cursor_col), (0, "a+b-c|dJeE en".len()));

    app.handle_key("v");
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some("a+b-c|dJeE en".len()))
    );
    app.handle_key("esc");
}

fn assert_modes_and_higher_owner_shields() {
    // Disabled and Insert modes type literal "gJ" into the document.
    let (mut app, _dir) = create_test_app("seed\nnext\n");
    assert_eq!(app.modal_editing.mode, Mode::Disabled);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'J', KeyModifiers::SHIFT);
    assert_eq!(text(&app), "gJseed\nnext\n");
    assert!(app.modal_editing.pending.is_none());

    enable_modal(&mut app);
    press_key(&mut app, 'i', KeyModifiers::NONE);
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'J', KeyModifiers::SHIFT);
    assert_eq!(text(&app), "gJgJseed\nnext\n");
    app.handle_key("esc");

    // Higher-priority owners (Command Palette, Find, Intent, DirtyExit) shield modal gJ.
    let (mut shield_app, _sdir) = normal_app("one\r\n  two\n");
    shield_app.handle_key("a");
    shield_app.handle_key("!");
    shield_app.handle_key("esc");
    let expected_bytes = shield_app.document_bytes();

    shield_app.handle_key("ctrl+p");
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(shield_app.command_palette.query(), "gJ");
    assert_eq!(shield_app.document_bytes(), expected_bytes);
    shield_app.handle_key("esc");

    shield_app.handle_key("ctrl+f");
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(shield_app.find_query.as_deref(), Some("gJ"));
    assert_eq!(shield_app.document_bytes(), expected_bytes);
    shield_app.handle_key("esc");

    shield_app.handle_key("ctrl+i");
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(shield_app.document_bytes(), expected_bytes);
    shield_app.handle_key("esc");

    shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'J', KeyModifiers::SHIFT);
    assert_eq!(shield_app.document_bytes(), expected_bytes);
    assert!(shield_app.modal_editing.pending.is_none());
    shield_app.exit_phase = ExitPhase::Editing;
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_operator and modal_literal_join_line (M1 omit g/J dispatch; M2 reuse J trimming or separator insertion; M3 remove only LF from CRLF or skip JOIN_LINE_LIMIT).
// traceability: untraced - MGJ-01 MGJ-04 (#663) bare gJ in Normal mode removes only the current line terminator (LF or full CRLF) without trimming leading spaces/tabs or inserting a separator, places the caret at the original line-content end in one undoable transaction bounded by JOIN_LINE_LIMIT, and preserves J's trimming/one-space behavior; post-v1 #663 slice outside features.yaml.
#[test]
fn mgj_01_exact_route() {
    for (ch, mods) in [('g', KeyModifiers::NONE), ('J', KeyModifiers::SHIFT)] {
        let rel = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            mods,
            KeyEventKind::Release,
        ));
        assert_eq!(editxr_terminal::decode_event(&rel), None);
    }

    // 1. Canonical spec fixture: "one\r\n  two\nthree" -> "one  two\nthree"
    let src = "one\r\n  two\nthree";
    let (mut app, _dir) = normal_app(src);
    let (mut j_twin, _jdir) = normal_app(src);
    app.cursor_row = 0;
    app.cursor_col = 1;
    j_twin.cursor_row = 0;
    j_twin.cursor_col = 1;

    assert_eq!(press_key(&mut app, 'g', KeyModifiers::NONE), "g");
    assert!(app.modal_editing.pending.is_some());
    assert_eq!(press_key(&mut app, 'J', KeyModifiers::SHIFT), "J");

    assert_ne!(
        text(&app),
        src,
        "exact literal joined-bytes: gJ must remove only the current terminator without separator"
    );
    assert_eq!(
        text(&app),
        "one  two\nthree",
        "leading-whitespace exact-bytes: gJ must preserve leading spaces/tabs of next line and insert no separator"
    );
    assert!(
        !text(&app).contains('\r'),
        "CRLF preservation and N/N+1 limit: gJ must remove full CRLF and enforce 65536 vs 65537 JOIN_LINE_LIMIT"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, 3));
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    assert!(app.modal_editing.pending.is_none());

    // Contrast with unchanged J on the same fixture: J trims "  " and inserts one space ("one two\nthree").
    press_key(&mut j_twin, 'J', KeyModifiers::SHIFT);
    assert_eq!(text(&j_twin), "one two\nthree");
    assert_ne!(text(&app), text(&j_twin));

    // One undo restores the exact CRLF source, and redo restores the joined bytes.
    press_key(&mut app, 'u', KeyModifiers::NONE);
    assert_eq!(text(&app), src);
    app.handle_key("ctrl+y");
    assert_eq!(text(&app), "one  two\nthree");

    // 2. Second join on "one  two\nthree" (no leading spaces on "three") concatenates with NO inserted space ("one  twothree").
    repeat_key(&mut app, 'g', KeyModifiers::NONE);
    repeat_key(&mut app, 'J', KeyModifiers::SHIFT);
    assert_eq!(
        text(&app),
        "one  twothree",
        "leading-whitespace exact-bytes: gJ must preserve leading spaces/tabs of next line and insert no separator"
    );
    assert_eq!((app.cursor_row, app.cursor_col), (0, "one  two".len()));

    assert_unicode_phantom_and_limit_boundaries();
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_literal_join_line and modal_pending_operator (M4 bypass readonly/commit denial or split join into multiple transactions; or allow Visual/counted gJ).
// traceability: untraced - MGJ-02 MGJ-03 MGJ-04 (#663) gJ is a single transaction that respects readonly/commit denial without clearing secondary cursors, preserves full History, clipboard, session/tab identity, and tiny-viewport rendering, refuses Visual/counted/operator-prefixed/stale gJ without replay, and retains Disabled/Insert/shielded-owner routing; post-v1 #663 slice outside features.yaml.
#[test]
fn mgj_02_preservation_and_controls() {
    assert_readonly_denial_and_single_transaction();

    let (mut app, dir) = create_test_app("alpha\r\n  beta\ngamma\n");

    // Non-vacuous History inequality control.
    let probe_path = dir.write("hist-probe.md", b"Seed\n");
    let mut twin_a = open_same_path_app(&probe_path);
    let mut twin_b = open_same_path_app(&probe_path);
    twin_b.editor_state.document_key = twin_a.editor_state.document_key;
    for k in ["a", "!", "ctrl+z"] {
        twin_a.handle_key(k);
    }
    for k in ["a", "?", "ctrl+z"] {
        twin_b.handle_key(k);
    }
    assert_ne!(canonical_snapshot(&twin_a), canonical_snapshot(&twin_b));

    // Seed dirty document with both undo and redo entries on row 2 and distinct clipboard.
    app.handle_key("ctrl+r");
    app.cursor_row = 2;
    app.cursor_col = 0;
    app.handle_key("x");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.clipboard.set_internal_buffer("mgj-seeded-clip");

    enable_modal(&mut app);
    for (w, h) in [(1, 24), (2, 24), (3, 24), (20, 5)] {
        let frame = app.render_frame(w, h);
        assert!(frame.cell(CellPosition { row: 0, col: 0 }).is_some());
    }

    assert_unsupported_and_stale_refusals(&mut app);
    assert_preserved_gg_g_underscore_and_char_find_operands();
    assert_modes_and_higher_owner_shields();
}
