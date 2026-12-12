//! MMBP-01..03: bare modal percent is a bounded bracket motion.
use super::super::tests::create_test_app;
use super::super::{EditorApp, InputEvent};
use super::{motion_work, reset_motion_work, Mode};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_terminal::decode_event;

fn normal(app: &mut EditorApp) {
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn percent(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('%'),
        KeyModifiers::NONE,
        kind,
    ));
    if let Some(InputEvent::Key(key)) = decode_event(&event) {
        app.handle_key(&key);
    }
}

// traceability: untraced - MMBP-01 modal percent bracket motion is post-v1 with no authorized manifest mapping (EX-663).
#[test]
fn mmbp_01_matches_nested_multiline_brackets_and_visual_extension() {
    let source = "héllo (a (b)\n c) — café";
    let (mut app, _dir) = create_test_app(source);
    normal(&mut app);
    let before = app.document_bytes();
    let history = app.editor_state.document.history().clone();
    app.cursor_col = "héllo ".len();
    percent(&mut app, KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 2),
        "outer nested closer"
    );
    assert_eq!(app.caret_focus, Some(1));
    percent(&mut app, KeyEventKind::Repeat);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (0, "héllo ".len()),
        "reverse to opener"
    );
    app.cursor_col = 0;
    app.handle_key("v");
    percent(&mut app, KeyEventKind::Press);
    assert_eq!(
        (app.cursor_row, app.cursor_col),
        (1, 2),
        "search first bracket on current line"
    );
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    assert_eq!(app.document_bytes(), before);
    assert_eq!(app.editor_state.document.history(), &history);
    for (source, opener, closer) in [("[a[b]c]", 0, 6), ("{x{y}z}", 0, 6)] {
        let (mut pair, _dir) = create_test_app(source);
        normal(&mut pair);
        pair.cursor_col = opener;
        percent(&mut pair, KeyEventKind::Press);
        assert_eq!(pair.cursor_col, closer);
        percent(&mut pair, KeyEventKind::Press);
        assert_eq!(pair.cursor_col, opener);
    }
}

// traceability: untraced - MMBP-02 bounded no-op and read-only bracket controls are post-v1 (EX-663).
#[test]
fn mmbp_02_unmatched_scan_bound_unicode_and_readonly_safety() {
    for source in [
        "héllo without brackets\n(next)".to_owned(),
        "[unmatched".to_owned(),
        "(\n".to_owned() + &"x".repeat(65_536) + ")",
    ] {
        let (mut app, _dir) = create_test_app(&source);
        normal(&mut app);
        app.readonly = true;
        let before = app.document_bytes();
        let revision = app.editor_state.document.revision();
        let saved = app.editor_state.document.saved_revision();
        let history = app.editor_state.document.history().clone();
        reset_motion_work();
        percent(&mut app, KeyEventKind::Press);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
        assert!(
            motion_work() <= 65_536,
            "bounded bracket work: {}",
            motion_work()
        );
        assert_eq!(app.document_bytes(), before);
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.editor_state.document.saved_revision(), saved);
        assert_eq!(app.editor_state.document.history(), &history);
    }
    let (mut app, _dir) = create_test_app("é [x]");
    normal(&mut app);
    app.readonly = true;
    app.cursor_col = "é ".len();
    percent(&mut app, KeyEventKind::Press);
    assert_eq!(app.cursor_col, "é [x".len());
    // U+0600 is a grapheme Prepend character: the following opener is not
    // a valid grapheme boundary, so reverse motion must not land inside it.
    let (mut grapheme, _grapheme_dir) = create_test_app("\u{600}(x)");
    normal(&mut grapheme);
    grapheme.cursor_col = "\u{600}(x".len();
    percent(&mut grapheme, KeyEventKind::Press);
    assert_eq!(grapheme.cursor_col, "\u{600}(x".len());
    for (distance, expected) in [(65_535usize, true), (65_536, false)] {
        let source = format!("({})", "x".repeat(distance - 1));
        let (mut bounded, _dir) = create_test_app(&source);
        normal(&mut bounded);
        reset_motion_work();
        percent(&mut bounded, KeyEventKind::Press);
        assert_eq!(
            bounded.cursor_col == distance,
            expected,
            "boundary {distance}"
        );
        assert!(motion_work() <= 65_536);
    }
}

// traceability: untraced - MMBP-03 insert, disabled, counted, operator and release controls are post-v1 (EX-663).
#[test]
fn mmbp_03_insert_disabled_counted_operator_and_release_controls() {
    let (mut app, _dir) = create_test_app("(x)");
    normal(&mut app);
    for sequence in ["2", "d", "c"] {
        app.handle_key(sequence);
        percent(&mut app, KeyEventKind::Press);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
        assert_eq!(app.document_bytes(), b"(x)");
        app.handle_key("esc");
    }
    percent(&mut app, KeyEventKind::Release);
    assert_eq!(app.cursor_col, 0);
    app.handle_key("i");
    percent(&mut app, KeyEventKind::Press);
    assert_eq!(app.document_bytes(), b"%(x)");
    let (mut owner, _owner_dir) = create_test_app("(x)");
    normal(&mut owner);
    owner.find_query = Some(String::new());
    percent(&mut owner, KeyEventKind::Press);
    assert_eq!(owner.find_query.as_deref(), Some("%"));
    assert_eq!((owner.cursor_row, owner.cursor_col), (0, 0));
    let (mut disabled, _other) = create_test_app("(x)");
    disabled.handle_key("ctrl+r");
    percent(&mut disabled, KeyEventKind::Press);
    assert_eq!(disabled.document_bytes(), b"%(x)");
}
