//! Palette entry "Edit front matter" (F-040, ADR-390-007 O2).
//!
//! Keys go through `handle_key`, the door the terminal loop uses. Bytes are
//! read back from the rope and, for the save, from the scratch file.

use super::tests::{create_test_app, settle_saves};
use super::*;

const FM: &str = "---\ntitle: Old\ntags: a\n---\n\nBody text\n";
const FM_EDITED: &str = "---\ntitle: OldX\ntags: a\n---\n\nBody text\n";
const NO_FRONT_MATTER: &str = "No front matter in this document";
const UNCLOSED_FRONT_MATTER: &str = "Unclosed front matter in this document";
const EMPTY_FRONT_MATTER: &str = "Front matter is empty in this document";

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("the fixtures are UTF-8")
}

fn revision(app: &EditorApp) -> u64 {
    app.editor_state.document.revision().get()
}

fn open_edit_front_matter_palette(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open(), "ctrl+p opens the palette");
    for ch in "Edit front matter".chars() {
        app.handle_key(&ch.to_string());
    }
    let matches = app.command_palette.filtered_commands();
    assert_eq!(
        matches.len(),
        1,
        "Edit front matter must be the only palette hit, got {matches:?}"
    );
    assert_eq!(matches[0].title, "Edit front matter");
    assert_eq!(matches[0].id, "edit.front_matter");
}

fn run_edit_front_matter(app: &mut EditorApp) {
    open_edit_front_matter_palette(app);
    app.handle_key("enter");
    assert!(
        !app.command_palette.is_open(),
        "Enter closes the palette after running the entry"
    );
}

fn status_notice(app: &EditorApp) -> Option<String> {
    app.status_line(160).2
}

// traceability: F-040-UBI-01
#[test]
fn front_matter_palette_entry_lands_on_first_property() {
    let source = format!("{FM}{}", "Long body line\n".repeat(100));
    let (mut app, _dir) = create_test_app(&source);
    for _ in 0..80 {
        app.handle_key("down");
    }
    app.handle_key("end");
    app.handle_key("shift+up");
    app.notification = Some("Stale notice".to_owned());
    app.render_frame(80, 24);
    assert!(app.scroll_offset > 1);
    assert!(app.selection_range().is_some());
    let opened = revision(&app);
    open_edit_front_matter_palette(&mut app);
    app.goal_screen_col = Some(15);
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(doc_text(&app), source);
    assert_eq!(app.selection_range(), None);
    let frame = app.render_frame(80, 24);
    let rendered = editxr_testkit::golden::render_frame(&frame);
    assert!(
        rendered.lines().any(|line| line.contains("title: Old")),
        "raw front matter line is visible:\n{rendered}"
    );
    assert!(
        app.line_revealed(1),
        "the palette command engages the raw content row"
    );
    assert!(
        app.scroll_offset <= app.cursor_row,
        "viewport includes the caret row"
    );
    let screen_caret = frame.cursor().expect("caret is visible after the jump");
    assert_eq!(
        usize::from(screen_caret.row),
        app.screen_row_for_line(app.cursor_row)
    );
    assert_eq!(revision(&app), opened);
    assert!(app.editor_state.document.is_clean());
    assert_eq!(app.notification, None);
    let status = app.status_line(160).0;
    assert!(
        !status.contains("[+]"),
        "a caret jump is not an edit: {status}"
    );
    app.handle_key("down");
    assert_eq!((app.cursor_row, app.cursor_col), (2, 0));
}

// traceability: F-040-UBI-01
#[test]
fn empty_front_matter_entry_lands_on_blank_raw_line_and_keeps_fences_editable() {
    let source = "---\n\n---\nBody\n";
    let (mut app, _dir) = create_test_app(source);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert_eq!(app.notification, None);
    assert!(app.line_revealed(1));
    app.handle_key("x");
    assert_eq!(doc_text(&app), "---\nx\n---\nBody\n");
}

// traceability: untraced - F-040 blank CRLF content line remains editable; features.yaml mapping is assigned to slice 427b
#[test]
fn crlf_empty_front_matter_entry_lands_on_blank_raw_line() {
    let source = "---\r\n\r\n---\r\nBody\r\n";
    let (mut app, _dir) = create_test_app(source);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert_eq!(app.notification, None);
    assert!(app.line_revealed(1));
    app.handle_key("x");
    assert_eq!(doc_text(&app), "---\r\nx\r\n---\r\nBody\r\n");
}

// traceability: untraced - F-040 CRLF delimiter offsets land before a non-ASCII raw property; features.yaml row is slice 427b
#[test]
fn crlf_front_matter_entry_lands_on_non_ascii_first_property() {
    let source = "---\r\n名前: Café\r\n---\r\nBody\r\n";
    let (mut app, _dir) = create_test_app(source);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert_eq!(app.notification, None);
    assert!(app.line_revealed(1));
    let frame = app.render_frame(80, 24);
    let caret = frame.cursor().expect("wide-key line caret is visible");
    assert_eq!(usize::from(caret.row), app.screen_row_for_line(1));
    assert_eq!(caret.col, app.gutter_width());
    app.handle_key("x");
    assert_eq!(doc_text(&app), "---\r\nx名前: Café\r\n---\r\nBody\r\n");
}

// traceability: untraced - F-040 TOML front matter lands on a wide-character first property; features.yaml row is slice 427b
#[test]
fn toml_front_matter_entry_lands_on_wide_first_property() {
    let source = "+++\r\n名前 = \"Café\"\r\n+++\r\nBody\r\n";
    let (mut app, _dir) = create_test_app(source);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert_eq!(app.notification, None);
    assert!(app.line_revealed(1));
    let frame = app.render_frame(80, 24);
    let caret = frame.cursor().expect("wide-key line caret is visible");
    assert_eq!(usize::from(caret.row), app.screen_row_for_line(1));
    assert_eq!(caret.col, app.gutter_width());
    app.handle_key("x");
    assert_eq!(doc_text(&app), "+++\r\nx名前 = \"Café\"\r\n+++\r\nBody\r\n");
}

// traceability: untraced - F-040 closed empty block without a content line is reported without mutation; 427a owns the palette behavior
#[test]
fn adjacent_front_matter_fences_report_empty_without_mutation() {
    let source = "---\n---\nBody\n";
    let (mut app, _dir) = create_test_app(source);
    let caret = (app.cursor_row, app.cursor_col);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!(app.notification.as_deref(), Some(EMPTY_FRONT_MATTER));
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
}

// traceability: untraced - F-040 TOML adjacent-fence app coverage; P3 follow-up #427, no manifest reach change
#[test]
fn toml_adjacent_front_matter_fences_report_empty_without_mutation() {
    let source = "+++\n+++\nBody\n";
    let (mut app, _dir) = create_test_app(source);
    let caret = (app.cursor_row, app.cursor_col);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!(app.notification.as_deref(), Some(EMPTY_FRONT_MATTER));
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
}

// traceability: untraced - F-040 later delimiter candidates retain precedence on the palette path; features.yaml row is slice 427b
#[test]
fn front_matter_palette_matches_shared_parser_for_later_close_candidates() {
    for source in [
        "---\n---\nfoo: bar\n---\nBody\n",
        "---\n---\n# T\n\n---\nmore\n",
        "---\r\n---\r\nfoo: bar\r\n---\r\nBody\r\n",
        "+++\n+++\nk = 1\n+++\nBody\n",
    ] {
        let (mut app, _dir) = create_test_app(source);
        let opened = revision(&app);
        run_edit_front_matter(&mut app);
        assert_eq!((app.cursor_row, app.cursor_col), (1, 0));
        assert_eq!(app.notification, None);
        assert_eq!(doc_text(&app), source);
        assert_eq!(revision(&app), opened);
    }

    for source in [
        "---\n---\n# T\n\n----\n",
        "---\n---\nfoo\n--- \nBody\n",
        "---\r\n---\r\n# T\r\n\r\n----\r\n",
    ] {
        let (mut app, _dir) = create_test_app(source);
        let caret = (app.cursor_row, app.cursor_col);
        let opened = revision(&app);
        run_edit_front_matter(&mut app);
        assert_eq!(
            app.notification.as_deref(),
            Some(UNCLOSED_FRONT_MATTER),
            "malformed later delimiter candidate is rejected: {source:?}"
        );
        assert_eq!((app.cursor_row, app.cursor_col), caret);
        assert_eq!(doc_text(&app), source);
        assert_eq!(revision(&app), opened);
    }
}

// traceability: untraced - F-040 CRLF adjacent fences with trailing body report empty without mutation; slice 427a owns the palette path
#[test]
fn crlf_adjacent_front_matter_fences_report_empty_without_mutation() {
    let source = "---\r\n---\r\nBody\r\n";
    let (mut app, _dir) = create_test_app(source);
    let caret = (app.cursor_row, app.cursor_col);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!(app.notification.as_deref(), Some(EMPTY_FRONT_MATTER));
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
}

// traceability: F-040-UBI-01
#[test]
fn front_matter_raw_line_edit_keeps_canonical_source_bytes() {
    let (mut app, _dir) = create_test_app(FM);
    let path = app.session.path().to_path_buf();
    run_edit_front_matter(&mut app);
    app.handle_key("end");
    app.handle_key("X");
    assert_eq!(doc_text(&app), FM_EDITED);
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert_eq!(
        std::fs::read(&path).expect("saved file"),
        FM_EDITED.as_bytes()
    );
    assert_eq!(doc_text(&app), FM_EDITED);
    assert!(app.editor_state.document.is_clean());
    let status = app.status_line(160).0;
    assert!(
        !status.contains("[+]"),
        "save clears the dirty marker: {status}"
    );
}

// traceability: F-040-UNW-01
#[test]
fn front_matter_palette_entry_without_block() {
    let source = "Body\n";
    let (mut app, _dir) = create_test_app(source);
    app.handle_key("down");
    app.handle_key("end");
    assert_ne!((app.cursor_row, app.cursor_col), (0, 0));
    let opened = revision(&app);
    let caret = (app.cursor_row, app.cursor_col);
    let path = app.session.path().to_path_buf();
    let disk = std::fs::read(&path).expect("opened file");
    run_edit_front_matter(&mut app);
    assert_eq!(app.notification.as_deref(), Some(NO_FRONT_MATTER));
    assert_eq!(status_notice(&app).as_deref(), Some(NO_FRONT_MATTER));
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert_eq!(std::fs::read(&path).expect("file after save"), disk);
    assert_eq!(doc_text(&app), source);
}

// traceability: F-040-UNW-01
#[test]
fn front_matter_unterminated_is_reported_and_preserved() {
    let source = "---\ntitle: Old\n\nBody\n";
    let (mut app, _dir) = create_test_app(source);
    app.handle_key("down");
    app.handle_key("end");
    assert_ne!((app.cursor_row, app.cursor_col), (0, 0));
    let opened = revision(&app);
    let caret = (app.cursor_row, app.cursor_col);
    let path = app.session.path().to_path_buf();
    run_edit_front_matter(&mut app);
    assert_eq!(app.notification.as_deref(), Some(UNCLOSED_FRONT_MATTER));
    assert_eq!(status_notice(&app).as_deref(), Some(UNCLOSED_FRONT_MATTER));
    assert_ne!(app.notification.as_deref(), Some(NO_FRONT_MATTER));
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(doc_text(&app), source);
    assert_eq!(revision(&app), opened);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert_eq!(
        std::fs::read(&path).expect("file after save"),
        source.as_bytes()
    );
    assert_eq!(doc_text(&app), source);
}

// traceability: F-040-UBI-01
#[test]
fn front_matter_edit_undo_restores_bytes() {
    let (mut app, _dir) = create_test_app(FM);
    let opened = revision(&app);
    run_edit_front_matter(&mut app);
    assert_eq!(revision(&app), opened, "the caret jump is not an edit");
    assert_eq!(doc_text(&app), FM);
    assert_eq!(app.caret_focus, Some(1), "the raw content line is focused");
    app.handle_key("end");
    app.handle_key("X");
    assert_eq!(doc_text(&app), FM_EDITED);
    assert_eq!(
        revision(&app),
        opened + 1,
        "one typed character is one edit"
    );
    app.handle_key("ctrl+z");
    assert_eq!(doc_text(&app), FM);
    assert!(revision(&app) > opened, "undo commits forward");
    let path = app.session.path().to_path_buf();
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert_eq!(std::fs::read(&path).expect("saved file"), FM.as_bytes());
}
