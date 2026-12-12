//! MOD5: Visual x deletes the same selection as d.
use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::EditorApp;
use crate::testutil::ScratchDir;

fn normal_app(source: &str) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    (app, dir)
}

fn visual_app(source: &str, start: (usize, usize), end: (usize, usize)) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = normal_app(source);
    (app.cursor_row, app.cursor_col) = start;
    app.handle_key("v");
    (app.cursor_row, app.cursor_col) = end;
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    (app, dir)
}

// mutant: remove the Visual-mode `x` dispatch arm from handle_modal_subset_key.
// traceability: untraced - MOD5-01/02 Visual x single-line deletion, post-v1 #663 (EX-663).
#[test]
fn visual_x_matches_d_on_single_line_and_undoes_in_one_step() {
    let source = "alpha beta\n";
    let (mut x, _x_dir) = visual_app(source, (0, 0), (0, 6));
    let (mut d, _d_dir) = visual_app(source, (0, 0), (0, 6));
    assert_eq!(x.selection_range(), Some((0, 6)));
    d.handle_key("d");
    x.handle_key("x");
    assert_eq!(x.document_bytes(), b"beta\n");
    assert_eq!(x.document_bytes(), d.document_bytes());
    assert_eq!(x.modal_editing.mode, Mode::Normal);
    assert_eq!(x.editor_state.document.history().applied().len(), 1);
    x.handle_key("ctrl+z");
    assert_eq!(x.document_bytes(), source.as_bytes());
    assert!(!x.editor_state.document.history().can_undo());
}

// mutant: remove the Visual-mode `x` dispatch arm from handle_modal_subset_key.
// traceability: untraced - MOD5-01/02 Visual x multiline deletion, post-v1 #663 (EX-663).
#[test]
fn visual_x_matches_d_on_reversed_multiline_selection() {
    let source = "alpha\nbeta\ngamma\n";
    let (mut x, _x_dir) = visual_app(source, (1, 2), (0, 2));
    let (mut d, _d_dir) = visual_app(source, (1, 2), (0, 2));
    assert_eq!(x.selection_range(), Some((2, 8)));
    d.handle_key("d");
    x.handle_key("x");
    assert_eq!(x.document_bytes(), b"alta\ngamma\n");
    assert_eq!(x.document_bytes(), d.document_bytes());
    assert_eq!(x.modal_editing.mode, Mode::Normal);
    assert_eq!(x.editor_state.document.history().applied().len(), 1);
    x.handle_key("ctrl+z");
    assert_eq!(x.document_bytes(), source.as_bytes());
    assert!(!x.editor_state.document.history().can_undo());
}

// mutant: disable the read-only guard in modal_delete.
// traceability: untraced - MOD5-03 Visual x read-only refusal, post-v1 #663 (EX-663).
#[test]
fn visual_x_readonly_reports_existing_notice_without_editing() {
    let source = "alpha beta\n";
    let (mut app, _dir) = visual_app(source, (0, 0), (0, 6));
    app.readonly = true;
    let revision = app.editor_state.document.revision();
    let history = app.editor_state.document.history().clone();
    app.handle_key("x");
    assert_eq!(
        app.notification.as_deref(),
        Some("Cannot edit: document is read-only")
    );
    assert_eq!(app.document_bytes(), source.as_bytes());
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.history(), &history);
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

// mutant: change Normal x to delete a scalar instead of a grapheme.
// traceability: untraced - MOD5-04 Normal x retains grapheme deletion, post-v1 #663 (EX-663).
#[test]
fn normal_x_still_deletes_one_grapheme() {
    let source = "e\u{301}👩‍💻!\n";
    let (mut app, _dir) = normal_app(source);
    app.handle_key("x");
    assert_eq!(app.document_bytes(), "👩‍💻!\n".as_bytes());
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), source.as_bytes());
}
