use super::modal_editing::Mode;
use super::tests::create_test_app;
use super::*;
use editxr_document::BufferRevision;

fn normal_app(source: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    app.handle_key("ctrl+r");
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    (app, dir)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StateSnapshot {
    document_bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: editxr_document::History,
    mode: Mode,
    cursor: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
}

fn state(app: &EditorApp) -> StateSnapshot {
    StateSnapshot {
        document_bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        history: app.editor_state.document.history().clone(),
        mode: app.modal_editing.mode,
        cursor: (app.cursor_row, app.cursor_col),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
    }
}

fn document_state(
    app: &EditorApp,
) -> (
    Vec<u8>,
    BufferRevision,
    BufferRevision,
    editxr_document::History,
) {
    (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        app.editor_state.document.history().clone(),
    )
}

// mutant: remove the Visual-mode `o` arm from handle_modal_subset_key.
// traceability: untraced - R1256 MOD4-01/02 Visual `o` contract is outside the feature-manifest scope (EX-663).
#[test]
fn visual_o_swaps_selection_ends_without_editing_document() {
    let (mut app, _dir) = normal_app("alpha beta\n");
    app.handle_key("v");
    for _ in 0..4 {
        app.handle_key("l");
    }
    assert_eq!((app.cursor_row, app.cursor_col), (0, 4));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(0))
    );
    let selected = app.selection_range();
    assert_eq!(selected, Some((0, 4)));
    let before = document_state(&app);

    app.handle_key("o");

    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(4))
    );
    assert_eq!(app.selection_range(), selected);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(document_state(&app), before);
}

// mutant: omit the anchor update in the Visual `o` arm; the second swap fails to restore the original endpoints.
// traceability: untraced - R1256 MOD4-03 double Visual `o` is issue-specific and unmanifested (EX-663).
#[test]
fn visual_o_twice_restores_original_selection_ends() {
    let (mut app, _dir) = normal_app("alpha beta\n");
    app.handle_key("v");
    for _ in 0..4 {
        app.handle_key("l");
    }
    let before = state(&app);
    let selected = app.selection_range();

    app.handle_key("o");
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(0), Some(4))
    );
    assert_eq!(app.selection_range(), selected);
    app.handle_key("o");

    assert_eq!(state(&app), before);
    assert_eq!(app.selection_range(), selected);
}

// mutant: restrict the Visual `o` swap to same-row selections; this multi-line selection then keeps the wrong caret.
// traceability: untraced - R1256 MOD4-01/02 multi-line Visual `o` contract is issue-specific (EX-663).
#[test]
fn visual_o_swaps_multiline_selection_ends() {
    let (mut app, _dir) = normal_app("alpha beta\nsecond line\n");
    app.cursor_col = 2;
    app.handle_key("v");
    app.handle_key("j");
    assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
    let selected = app.selection_range();
    assert!(selected.is_some_and(|(start, end)| end > start));
    let before = document_state(&app);

    app.handle_key("o");

    assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        (Some(1), Some(2))
    );
    assert_eq!(app.selection_range(), selected);
    assert_eq!(app.modal_editing.mode, Mode::Visual);
    assert_eq!(document_state(&app), before);
}

// mutant: move the caret or omit the existing refusal notice when the Visual anchor is absent; this test detects either change.
// traceability: untraced - R1256 MOD4-04 missing-anchor refusal is issue-specific and unmanifested (EX-663).
#[test]
fn visual_o_without_anchor_refuses_without_moving_caret() {
    let (mut app, _dir) = normal_app("alpha beta\n");
    app.cursor_col = 4;
    app.modal_editing.mode = Mode::Visual;
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
    app.notification = None;
    let before = state(&app);

    app.handle_key("o");

    assert_eq!(state(&app), before);
    assert_eq!(
        app.notification.as_deref(),
        Some("Unsupported modal subset key")
    );
}
