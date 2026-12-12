//! Status rendering for the post-v1 Emacs active-mark slice (#668).

use super::tests::create_test_app;
use super::*;
use crate::testutil::ScratchDir;

fn raw_app() -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app("a漢👩‍💻\n");
    let _ = app.render_frame(80, 8);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.emacs_toggle();
    app.notification = None;
    (app, dir)
}

fn snapshot(app: &EditorApp) -> (Vec<u8>, u64, usize, usize) {
    (
        app.document_bytes(),
        app.editor_state.document.revision().get(),
        app.cursor_row,
        app.cursor_col,
    )
}

fn status(app: &mut EditorApp, width: u16) -> String {
    let before = snapshot(app);
    let frame = app.render_frame(width, 8);
    assert_eq!(
        snapshot(app),
        before,
        "render must not change the document or caret"
    );
    let mut row = String::new();
    for col in 0..width {
        row.push_str(&frame.cell(CellPosition { row: 7, col }).unwrap().glyph);
    }
    row
}

// mutant: always show "Emacs subset", or require a nonempty selection for "Emacs mark".
// traceability: untraced - MSTAT-01/02 (#668) post-v1 mark status follows set, motion and cancel.
#[test]
fn emacs_active_mark_status_tracks_empty_and_nonempty_selection() {
    let (mut app, _dir) = raw_app();
    let initial = snapshot(&app);
    assert!(status(&mut app, 80).starts_with("Emacs subset | "));
    app.handle_key("ctrl+space");
    assert_eq!(snapshot(&app), initial);
    assert_eq!(app.selection_range(), None);
    assert!(status(&mut app, 80).starts_with("Emacs mark | "));
    app.handle_key("right");
    assert_eq!(app.selection_range(), Some((0, 1)));
    assert_eq!(&snapshot(&app).0, &initial.0);
    assert_eq!(snapshot(&app).1, initial.1);
    assert!(status(&mut app, 80).starts_with("Emacs mark | "));
    let moved = snapshot(&app);
    app.handle_key("ctrl+g");
    assert_eq!(snapshot(&app), moved);
    assert!(status(&mut app, 80).starts_with("Emacs subset | "));
}

// mutant: always show "Emacs subset", or require a nonempty selection for "Emacs mark".
// traceability: untraced - MSTAT-02 (#668) post-v1 interruptions, reset and disable refresh status.
#[test]
fn emacs_active_mark_status_clears_on_interruption_reset_and_disable() {
    let (mut app, _dir) = raw_app();
    let initial = snapshot(&app);
    app.handle_key("ctrl+space");
    assert!(status(&mut app, 80).starts_with("Emacs mark | "));
    app.emacs_interrupt();
    assert_eq!(snapshot(&app), initial);
    assert!(status(&mut app, 80).starts_with("Emacs subset | "));
    app.handle_key("ctrl+space");
    assert!(status(&mut app, 80).starts_with("Emacs mark | "));
    app.emacs_reset();
    assert_eq!(snapshot(&app), initial);
    assert!(!status(&mut app, 80).starts_with("Emacs "));
    app.emacs_toggle();
    app.handle_key("ctrl+space");
    assert!(status(&mut app, 80).starts_with("Emacs mark | "));
    app.emacs_toggle();
    assert_eq!(snapshot(&app), initial);
    assert!(!status(&mut app, 80).starts_with("Emacs "));
}

// mutant: always show "Emacs subset", or require a nonempty selection for "Emacs mark".
// traceability: untraced - MSTAT-03 (#668) post-v1 width threshold preserves errors and other tags.
#[test]
fn emacs_active_mark_status_respects_width_and_other_status_content() {
    let (mut app, _dir) = raw_app();
    app.handle_key("ctrl+space");
    app.notification = Some("Cannot edit: fixture denial".into());
    let before = snapshot(&app);
    for width in [1, 2, 3, 23, 24, 25, 80] {
        app.line_numbers = if width >= 23 {
            LineNumberMode::Visible
        } else {
            LineNumberMode::Hidden
        };
        let (line, severity, message) = app.status_line(width);
        assert!(
            text_columns(&line) <= usize::from(width),
            "{width}: {line:?}"
        );
        assert_eq!(severity, Some(NotificationSeverity::Error));
        assert_eq!(message.as_deref(), Some("Cannot edit: fixture denial"));
        let rendered = status(&mut app, width);
        if width < 24 {
            assert!(!line.contains("Emacs "));
            assert!(!rendered.contains("Emacs "));
        } else {
            assert!(line.starts_with("Emacs mark LN | "), "{width}: {line:?}");
            assert!(
                rendered.starts_with("Emacs mark LN | "),
                "{width}: {rendered:?}"
            );
        }
        if width == 80 {
            assert!(line.contains("Cannot edit: fixture denial"));
            assert!(rendered.contains("Cannot edit: fixture denial"));
        }
    }
    assert_eq!(snapshot(&app), before);
}
