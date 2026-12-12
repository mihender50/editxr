//! CLIP-01..03: decoded Insert clipboard shortcuts follow the editor route.
use super::super::tests::create_test_app;
use super::super::{EditorApp, InputEvent};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_terminal::decode_event;

fn decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) {
    if let Some(InputEvent::Key(key)) =
        decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
    {
        app.handle_key(&key);
    }
}

fn select_unicode(app: &mut EditorApp) {
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.cursor_row = 0;
    app.cursor_col = "aé界".len();
}

fn compare_state(a: &EditorApp, b: &EditorApp) {
    assert_eq!(a.document_bytes(), b.document_bytes());
    assert_eq!(
        a.editor_state.document.revision(),
        b.editor_state.document.revision()
    );
    assert_eq!(
        a.editor_state.document.saved_revision(),
        b.editor_state.document.saved_revision()
    );
    assert_eq!(
        a.editor_state.document.is_clean(),
        b.editor_state.document.is_clean()
    );
    assert_eq!(
        a.editor_state.document.history(),
        b.editor_state.document.history()
    );
    assert_eq!((a.cursor_row, a.cursor_col), (b.cursor_row, b.cursor_col));
    assert_eq!(
        (a.selection_anchor_row, a.selection_anchor_col),
        (b.selection_anchor_row, b.selection_anchor_col)
    );
    assert_eq!(a.clipboard.internal_buffer(), b.clipboard.internal_buffer());
    assert_eq!(a.notification, b.notification);
    assert_eq!(a.caret_focus, b.caret_focus);
}

// traceability: untraced - CLIP-01 (#253) post-v1 Insert shortcut copy parity has no authorized manifest mapping (EX-253).
#[test]
fn clip_insert_copy_matches_ctrl_c() {
    for (kind, readonly) in [
        (KeyEventKind::Press, false),
        (KeyEventKind::Repeat, false),
        (KeyEventKind::Press, true),
    ] {
        let (mut alias, _ad) = create_test_app("aé界z\nsecond");
        let (mut control, _cd) = create_test_app("aé界z\nsecond");
        alias.readonly = readonly;
        control.readonly = readonly;
        select_unicode(&mut alias);
        select_unicode(&mut control);
        alias.clipboard.set_internal_buffer("old");
        control.clipboard.set_internal_buffer("old");
        decoded(&mut alias, KeyCode::Insert, KeyModifiers::CONTROL, kind);
        decoded(
            &mut control,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            kind,
        );
        assert_eq!(
            alias.clipboard.internal_buffer(),
            Some("é界"),
            "Ctrl+Insert must copy the selected Unicode text"
        );
        compare_state(&alias, &control);
        assert_eq!(alias.document_bytes(), "aé界z\nsecond".as_bytes());
    }
    let (mut alias, _ad) = create_test_app("abc");
    let (mut control, _cd) = create_test_app("abc");
    alias.clipboard.set_internal_buffer("keep");
    control.clipboard.set_internal_buffer("keep");
    decoded(
        &mut alias,
        KeyCode::Insert,
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    decoded(
        &mut control,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    compare_state(&alias, &control);
}

// traceability: untraced - CLIP-02 (#253) post-v1 Insert shortcut paste parity has no authorized manifest mapping (EX-253).
#[test]
fn clip_insert_paste_matches_ctrl_v_and_history() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let (mut alias, _ad) = create_test_app("aé界z\nsecond");
        let (mut control, _cd) = create_test_app("aé界z\nsecond");
        select_unicode(&mut alias);
        select_unicode(&mut control);
        alias.clipboard.set_internal_buffer("漢\n🙂");
        control.clipboard.set_internal_buffer("漢\n🙂");
        decoded(&mut alias, KeyCode::Insert, KeyModifiers::SHIFT, kind);
        decoded(
            &mut control,
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
            kind,
        );
        assert_eq!(
            alias.document_bytes(),
            "a漢\n🙂z\nsecond".as_bytes(),
            "Shift+Insert must paste and replace the selection"
        );
        compare_state(&alias, &control);
        alias.handle_key("ctrl+z");
        control.handle_key("ctrl+z");
        assert_eq!(alias.document_bytes(), "aé界z\nsecond".as_bytes());
        compare_state(&alias, &control);
        alias.handle_key("ctrl+y");
        control.handle_key("ctrl+y");
        assert_eq!(alias.document_bytes(), "a漢\n🙂z\nsecond".as_bytes());
        compare_state(&alias, &control);
    }
    // The default rendered view must engage the caret just like Ctrl+V.
    let (mut alias, _ad) = create_test_app("# heading\n");
    let (mut control, _cd) = create_test_app("# heading\n");
    alias.clipboard.set_internal_buffer("X");
    control.clipboard.set_internal_buffer("X");
    decoded(
        &mut alias,
        KeyCode::Insert,
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    decoded(
        &mut control,
        KeyCode::Char('v'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    compare_state(&alias, &control);
    for (readonly, clip) in [(false, ""), (true, "text")] {
        let (mut alias, _ad) = create_test_app("abc");
        let (mut control, _cd) = create_test_app("abc");
        alias.readonly = readonly;
        control.readonly = readonly;
        alias.clipboard.set_internal_buffer(clip);
        control.clipboard.set_internal_buffer(clip);
        decoded(
            &mut alias,
            KeyCode::Insert,
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        );
        decoded(
            &mut control,
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        compare_state(&alias, &control);
        assert_eq!(alias.document_bytes(), b"abc");
    }
}

// traceability: untraced - CLIP-03 (#253) post-v1 Insert shortcut owner and release controls have no authorized manifest mapping (EX-253).
#[test]
fn clip_insert_respects_owners_modifiers_and_release() {
    for modifier in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
        let (mut app, _dir) = create_test_app("aé界z");
        select_unicode(&mut app);
        app.clipboard.set_internal_buffer("seed");
        let before = app.editor_state.document.history().clone();
        decoded(&mut app, KeyCode::Insert, modifier, KeyEventKind::Release);
        assert_eq!(app.clipboard.internal_buffer(), Some("seed"));
        assert_eq!(app.document_bytes(), "aé界z".as_bytes());
        assert_eq!(app.editor_state.document.history(), &before);
        app.find_query = Some("query".to_owned());
        decoded(&mut app, KeyCode::Insert, modifier, KeyEventKind::Press);
        assert_eq!(app.find_query.as_deref(), Some("query"));
        assert_eq!(app.clipboard.internal_buffer(), Some("seed"));
        assert_eq!(app.document_bytes(), "aé界z".as_bytes());
    }
    for profile in [
        "Edit: Toggle modal editing subset",
        "Toggle Emacs-style subset",
    ] {
        let (mut app, _dir) = create_test_app("aé界z");
        app.handle_key("ctrl+r");
        app.handle_key("ctrl+p");
        app.command_palette.set_query(profile);
        app.handle_key("enter");
        select_unicode(&mut app);
        app.clipboard.set_internal_buffer("seed");
        let before = app.editor_state.document.history().clone();
        for modifier in [KeyModifiers::CONTROL, KeyModifiers::SHIFT] {
            decoded(&mut app, KeyCode::Insert, modifier, KeyEventKind::Press);
            assert_eq!(
                app.clipboard.internal_buffer(),
                Some("seed"),
                "{profile} owns its Insert shortcuts"
            );
            assert_eq!(app.document_bytes(), "aé界z".as_bytes());
            assert_eq!(app.editor_state.document.history(), &before);
        }
    }
    let (mut app, _dir) = create_test_app("abc");
    app.clipboard.set_internal_buffer("seed");
    decoded(
        &mut app,
        KeyCode::Insert,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(app.document_bytes(), b"abc");
    assert_eq!(app.clipboard.internal_buffer(), Some("seed"));
}
