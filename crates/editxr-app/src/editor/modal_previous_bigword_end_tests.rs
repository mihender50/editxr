//! R1185-663-MGEU-01..04: Bare `gE` in Normal mode moves to the start byte of the final
//! grapheme of the nearest preceding whitespace-delimited WORD on the current logical line.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::Frame;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_core::WorkspaceTrust;
use editxr_document::{BufferRevision, History};

use super::super::tests::create_test_app;
use super::super::{loop_step, CellPosition, EditorApp, Screen};
use super::{motion_work, reset_motion_work, Mode};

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

fn assert_unicode_and_line_termination_routes() {
    let src = "カフェe\u{0301} 漢字👩\u{200d}💻 \r\nsecond,row!末\nthird--line";
    let (mut app, _dir) = normal_app(src);
    let snap0 = canonical_snapshot(&app);

    let row0_zwj_start = "カフェe\u{0301} 漢字".len();
    let row0_trailing_space = "カフェe\u{0301} 漢字👩\u{200d}💻".len();
    let row0_accent_start = "カフェ".len();

    app.cursor_row = 0;
    app.cursor_col = row0_trailing_space;
    app.goal_screen_col = Some(19);
    step_decoded_kind(
        &mut app,
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(app.modal_editing.pending.is_some());
    step_decoded_kind(
        &mut app,
        KeyCode::Char('E'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, row0_zwj_start),
        "end-of-whole-grapheme: gE must land on start byte of final Unicode grapheme cluster, not WORD start or internal scalar offset"
    );
    assert_eq!(app.goal_screen_col, None);
    assert_eq!(app.caret_focus, Some(0));
    assert!(app.modal_editing.pending.is_none());

    repeat_key(&mut app, 'g', KeyModifiers::NONE);
    repeat_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, row0_accent_start),
        "end-of-whole-grapheme: gE must land on start byte of combining cluster e+U+0301, not WORD start or internal scalar offset"
    );

    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, row0_accent_start),
        "with no preceding eligible WORD end on row 0, gE leaves caret unchanged"
    );

    // Row 1 (LF) and Row 2 (unterminated): never cross logical line boundaries backward.
    app.cursor_row = 1;
    app.cursor_col = "second,row".len();
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, "second,row".len()),
        "punctuation-does-not-split: inside first WORD on row 1, gE must not stop at comma or cross CRLF to row 0"
    );

    app.cursor_row = 2;
    app.cursor_col = "third--line".len();
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, "third--lin".len()),
        "from line.len() on unterminated final row, gE lands on final grapheme of third--line"
    );
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (2, "third--lin".len()),
        "punctuation-does-not-split: gE on third--line must not stop at -- or cross LF to row 1"
    );
    assert_eq!(canonical_snapshot(&app), snap0);

    // Empty and whitespace-only documents/lines keep caret unchanged.
    for (empty_src, start_col) in [("", 0), ("   \t  \n", 4)] {
        let (mut blank, _bdir) = normal_app(empty_src);
        blank.cursor_col = start_col;
        let b_snap = canonical_snapshot(&blank);
        press_key(&mut blank, 'g', KeyModifiers::NONE);
        press_key(&mut blank, 'E', KeyModifiers::SHIFT);
        assert_eq!((blank.cursor_row, blank.cursor_col), (0, start_col));
        assert_eq!(canonical_snapshot(&blank), b_snap);
    }
}

fn assert_unsupported_and_stale_refusals(app: &mut EditorApp) {
    app.cursor_row = 0;
    app.cursor_col = "alpha,beta gamma".len();

    // 1. Visual mode gE is refused without moving caret, losing Visual anchor, or mutating state.
    app.handle_key("v");
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    let visual_before = canonical_snapshot(app);
    let visual_pos = (app.cursor_row, app.cursor_col);
    press_key(app, 'g', KeyModifiers::NONE);
    press_key(app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        visual_pos,
        "unsupported-context unchanged-state: Visual/counted/stale gE must be refused without moving caret or mutating state"
    );
    assert_eq!(
        canonical_snapshot(app),
        visual_before,
        "unsupported-context unchanged-state: Visual gE must preserve mode, selection anchor, bytes, and history"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset sequence")
    );
    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);

    // 2. Counted and operator-prefixed gE refuse without moving or replaying suffix E.
    for prefix in ["1", "3", "99", "d", "c", "2d", "2c"] {
        app.cursor_row = 0;
        app.cursor_col = "alpha,beta gamma".len();
        app.notification = None;
        let before = canonical_snapshot(app);
        for ch in prefix.chars() {
            press_key(app, ch, KeyModifiers::NONE);
        }
        press_key(app, 'g', KeyModifiers::NONE);
        press_key(app, 'E', KeyModifiers::SHIFT);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, "alpha,beta gamma".len()),
            "unsupported-context unchanged-state: prefix {prefix}gE must not move caret"
        );
        assert_eq!(canonical_snapshot(app), before, "prefix={prefix}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Unsupported modal subset sequence"),
            "prefix={prefix}"
        );
    }

    // 3. 3-digit count overflow before gE refuses with count error and no motion.
    app.cursor_col = "alpha,beta gamma".len();
    let over_before = canonical_snapshot(app);
    for ch in ['1', '0', '0', 'g'] {
        press_key(app, ch, KeyModifiers::NONE);
    }
    assert_eq!(
        app.notification.as_deref(),
        Some("Invalid modal count: use 1-99")
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "alpha,beta gamma".len())
    );
    assert_eq!(canonical_snapshot(app), over_before);

    // 4. Stale pending context (caret move, Esc, Ctrl+[, revision change) cancels pending g without moving.
    press_key(app, 'g', KeyModifiers::NONE);
    assert!(app.modal_editing.pending.is_some());
    app.cursor_col = "alpha,beta gamma ".len();
    let stale_before = canonical_snapshot(app);
    press_key(app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "alpha,beta gamma ".len()),
        "unsupported-context unchanged-state: stale pending gE must cancel without moving caret"
    );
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

    // Character-find f/F/t/T operands (+, -, |, J, e, E) keep their operand meaning and are not bare commands.
    app.cursor_row = 0;
    app.cursor_col = 0;
    for (op, operand, expected_col) in [
        ('f', '+', 1),
        ('f', '-', 3),
        ('f', '|', 5),
        ('f', 'J', 7),
        ('f', 'e', 8),
        ('f', 'E', 9),
        ('F', 'e', 8),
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
            "char-find {op}{operand} must retain its operand destination"
        );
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
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, '_', KeyModifiers::SHIFT);
    assert_eq!((app.cursor_row, app.cursor_col), (0, "a+b-c|dJeE en".len()));
    app.handle_key("esc");
}

fn assert_modes_and_higher_owner_shields() {
    // Disabled and Insert modes type literal "gE" into the document.
    let (mut app, _dir) = create_test_app("seed\n");
    assert_eq!(app.modal_editing.mode, Mode::Disabled);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(text(&app), "gEseed\n");
    assert!(app.modal_editing.pending.is_none());

    enable_modal(&mut app);
    press_key(&mut app, 'i', KeyModifiers::NONE);
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(text(&app), "gEgEseed\n");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
    app.handle_key("esc");
    assert_eq!(app.modal_editing.mode, Mode::Normal);

    // Higher-priority owners (command palette, Find, Intent, recovery_diagnostic, DirtyExit) shield modal gE.
    let (mut shield_app, _sdir) = normal_app("alpha,beta gamma \n");
    shield_app.handle_key("a");
    shield_app.handle_key("!");
    shield_app.handle_key("esc");
    shield_app.cursor_row = 0;
    shield_app.cursor_col = "alpha,beta gamma ".len();
    let start_pos = (shield_app.cursor_row, shield_app.cursor_col);

    // Command palette shield
    shield_app.handle_key("ctrl+p");
    assert!(shield_app.command_palette.is_open());
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'E', KeyModifiers::SHIFT);
    assert_eq!(shield_app.command_palette.query(), "gE");
    assert_eq!((shield_app.cursor_row, shield_app.cursor_col), start_pos);
    shield_app.handle_key("esc");

    // Find prompt shield
    shield_app.handle_key("ctrl+f");
    assert!(shield_app.find_query.is_some());
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'E', KeyModifiers::SHIFT);
    assert_eq!(shield_app.find_query.as_deref(), Some("gE"));
    assert_eq!((shield_app.cursor_row, shield_app.cursor_col), start_pos);
    shield_app.handle_key("esc");

    // Intent prompt shield
    shield_app.handle_key("ctrl+i");
    assert!(shield_app.intent_input_active);
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'E', KeyModifiers::SHIFT);
    assert_eq!((shield_app.cursor_row, shield_app.cursor_col), start_pos);
    shield_app.handle_key("esc");
    assert!(!shield_app.intent_input_active);

    // DirtyExit prompt shield
    shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_key(&mut shield_app, 'g', KeyModifiers::NONE);
    press_key(&mut shield_app, 'E', KeyModifiers::SHIFT);
    assert_eq!((shield_app.cursor_row, shield_app.cursor_col), start_pos);
    assert!(shield_app.modal_editing.pending.is_none());
    shield_app.exit_phase = ExitPhase::Editing;
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_operator and bigword_prev_end (M1 omit g/E suffix dispatch; M2 reuse small-word classes and stop at punctuation; M3 use preceding WORD start or scalar offset instead of start byte of final grapheme).
// traceability: untraced - MGEU-01 MGEU-04 (#663) bare gE in Normal mode moves strictly backward on the current logical line to the start byte of the final grapheme of the nearest preceding whitespace-delimited WORD whose final grapheme starts before the caret, stepping over punctuation; post-v1 #663 slice outside features.yaml.
#[test]
fn mgeu_01_exact_route() {
    for (ch, mods) in [('g', KeyModifiers::NONE), ('E', KeyModifiers::SHIFT)] {
        let rel = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(ch),
            mods,
            KeyEventKind::Release,
        ));
        assert_eq!(editxr_terminal::decode_event(&rel), None);
    }

    // 1. Canonical spec fixture: "alpha,beta gamma "
    let (mut app, _dir) = normal_app("alpha,beta gamma ");
    let snap_before = canonical_snapshot(&app);
    app.cursor_row = 0;
    app.cursor_col = "alpha,beta gamma".len(); // byte 16, in trailing whitespace after gamma

    assert_eq!(press_key(&mut app, 'g', KeyModifiers::NONE), "g");
    assert!(app.modal_editing.pending.is_some());
    assert_eq!(press_key(&mut app, 'E', KeyModifiers::SHIFT), "E");
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "alpha,beta gamm".len()),
        "WORD-end exact caret: gE from after gamma must land on its last a at byte 15"
    );
    assert_eq!(app.notification, None);
    assert_eq!(canonical_snapshot(&app), snap_before);

    step_decoded_kind(
        &mut app,
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    step_decoded_kind(
        &mut app,
        KeyCode::Char('E'),
        KeyModifiers::SHIFT,
        KeyEventKind::Repeat,
    );
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "alpha,bet".len()),
        "WORD-end exact caret: second gE must land on last a of alpha,beta at byte 9"
    );

    // From byte 9 (on last 'a' of alpha,beta) and from byte 7 (inside "beta"), gE must NOT stop at the comma (byte 5) or 'a' of alpha (byte 4).
    for start_col in ["alpha,bet".len(), "alpha,b".len(), "alpha,".len(), 0] {
        app.cursor_col = start_col;
        press_key(&mut app, 'g', KeyModifiers::NONE);
        press_key(&mut app, 'E', KeyModifiers::SHIFT);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (0, start_col),
            "punctuation-does-not-split: gE must step over internal comma/punctuation without stopping at comma or small-word end"
        );
    }

    // 2. Punctuation fixture distinguishing gE from small-word motion across multiple punctuated runs.
    let (mut p_app, _p_dir) = normal_app("lead alpha,beta--tail! gamma ");
    p_app.cursor_col = "lead alpha,beta--tail! ".len();
    press_key(&mut p_app, 'g', KeyModifiers::NONE);
    press_key(&mut p_app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (p_app.cursor_row, p_app.cursor_col),
        (0, "lead alpha,beta--tail".len()),
        "gE from before gamma lands on trailing punctuation '!' of preceding WORD"
    );
    press_key(&mut p_app, 'g', KeyModifiers::NONE);
    press_key(&mut p_app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (p_app.cursor_row, p_app.cursor_col),
        (0, "lea".len()),
        "punctuation-does-not-split: gE from end of alpha,beta--tail! must jump across '--' and ',' to 'd' of lead at byte 3"
    );

    p_app.cursor_col = "lead alpha,be".len();
    press_key(&mut p_app, 'g', KeyModifiers::NONE);
    press_key(&mut p_app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (p_app.cursor_row, p_app.cursor_col),
        (0, "lea".len()),
        "punctuation-does-not-split: gE from inside alpha,beta--tail! must seek previous WORD end 'd' of lead at byte 3"
    );

    assert_unicode_and_line_termination_routes();

    // 3. Linear work bound witness on a 512-cluster line.
    let long_line = format!("head {} ", "a,b-".repeat(128));
    let (mut long_app, _ldir) = normal_app(&long_line);
    long_app.cursor_col = long_line.len() - 1;
    reset_motion_work();
    press_key(&mut long_app, 'g', KeyModifiers::NONE);
    press_key(&mut long_app, 'E', KeyModifiers::SHIFT);
    let work = motion_work();
    assert_eq!(long_app.cursor_col, long_line.len() - 2);
    assert!(
        work > 0 && work <= 1600,
        "expected single-pass linear cluster segmentation work, got {work}"
    );
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::modal_pending_operator (M4 allow Visual, counted, or stale gE instead of refusing with unchanged state; or M1 omit g/E dispatch).
// traceability: untraced - MGEU-02 MGEU-03 MGEU-04 (#663) gE preserves canonical bytes, revision, saved_revision, dirty state, full History, clipboard, session/tab identity, and tiny-viewport rendering, while Visual/counted/operator-prefixed/stale gE are refused without mutation or suffix replay and Disabled/Insert/shielded owners retain prior routing; post-v1 #663 slice outside features.yaml.
#[test]
fn mgeu_02_preservation_and_controls() {
    let (mut app, dir) = create_test_app("alpha,beta gamma \nsecond line\n");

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

    // Seed dirty document with both undo and redo entries on row 1 and distinct clipboard.
    app.handle_key("ctrl+r");
    app.cursor_row = 1;
    app.cursor_col = 0;
    app.handle_key("x");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.clipboard.set_internal_buffer("mgeu-seeded-clip");

    enable_modal(&mut app);
    app.cursor_row = 0;
    app.cursor_col = "alpha,beta gamma".len();
    let baseline = canonical_snapshot(&app);

    // Tiny viewports (1..3 columns and 20x5) render cleanly before and after gE without mutating canonical state.
    for (w, h) in [(1, 24), (2, 24), (3, 24), (20, 5)] {
        let frame = app.render_frame(w, h);
        assert!(frame.cell(CellPosition { row: 0, col: 0 }).is_some());
    }
    press_key(&mut app, 'g', KeyModifiers::NONE);
    press_key(&mut app, 'E', KeyModifiers::SHIFT);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "alpha,beta gamm".len())
    );
    assert_eq!(canonical_snapshot(&app), baseline);

    assert_unsupported_and_stale_refusals(&mut app);
    assert_preserved_gg_g_underscore_and_char_find_operands();
    assert_modes_and_higher_owner_shields();
}
