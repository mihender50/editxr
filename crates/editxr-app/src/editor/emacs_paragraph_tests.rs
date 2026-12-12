//! R1067-668-01..03: Alt+} and Alt+{ move by paragraph in the Emacs profile.

use super::super::tests::create_test_app;
use super::super::EditorApp;

fn text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn emacs_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(80, 24);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    assert!(app.raw_view);
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Toggle Emacs-style subset");
    let command = app
        .command_palette
        .selected_command()
        .expect("palette action exists");
    assert_eq!(command.id.as_str(), "edit.toggle_emacs_subset");
    app.handle_key("enter");
    assert!(app.status_line(120).0.contains("Emacs subset"));
    (app, dir)
}

// traceability: untraced - R1067-668-01..03 post-v1 Emacs paragraph motion Alt+}/Alt+{, no authorized manifest row (EX-668).
// mutant: drop the alt+}/alt+{ arm in emacs_key, invert the forward boolean, or omit clearing non-mark selections.
#[test]
fn r1067_668_emacs_paragraph_01_03_alt_braces_move_by_paragraph() {
    let doc = "para1 line1\npara1 line2\n\npara2 line1\n\npara3 line1\npara3 line2";
    let (mut app, _dir) = emacs_app(doc);
    app.cursor_row = 0;
    app.cursor_col = 3;

    // R1067-668-01 & Gherkin: Alt+} twice moves to the first blank line, then the second blank line.
    app.handle_key("alt+}");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    app.handle_key("alt+shift+}");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 0));

    // R1067-668-02 & Gherkin: Alt+{ moves back to the first blank line, then to the start of the document.
    app.handle_key("alt+{");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    app.handle_key("alt+shift+{");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));

    // R1067-668-01: forward from the second blank line reaches the end of the final paragraph.
    app.cursor_row = 4;
    app.cursor_col = 0;
    app.handle_key("alt+}");
    assert_eq!((app.cursor_row, app.cursor_col), (6, "para3 line2".len()));

    // R1067-668-02: backward from inside the third paragraph lands on the second blank line.
    app.cursor_row = 6;
    app.cursor_col = 5;
    app.handle_key("alt+shift+{");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 0));

    // R1067-668-03: without an active mark, a prior selection is cleared even when clamped at (0, 0).
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(4);
    assert!(app.selection_range().is_some());
    app.handle_key("alt+{");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.selection_range(), None);

    // R1067-668-03: with an active mark, Alt+} and Alt+{ extend the region from the original anchor.
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.handle_key("ctrl+space");
    let anchor_offset = app.offset_for(1, 2);
    app.handle_key("alt+}");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(
        app.selection_range(),
        Some((anchor_offset, app.offset_for(2, 0)))
    );
    app.handle_key("alt+shift+}");
    assert_eq!((app.cursor_row, app.cursor_col), (4, 0));
    assert_eq!(
        app.selection_range(),
        Some((anchor_offset, app.offset_for(4, 0)))
    );
    app.handle_key("alt+{");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
    assert_eq!(
        app.selection_range(),
        Some((anchor_offset, app.offset_for(2, 0)))
    );

    // R1067-668-03: document bytes, revision and history are unchanged.
    assert_eq!(text(&app), doc);
    assert_eq!(revision(&app), 0);
    assert!(app.editor_state.document.history().applied().is_empty());
}
