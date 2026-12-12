//! UTL: distinguish untitled switcher entries without changing their documents.
use super::tests::create_test_app;
use super::*;

type TabSnapshot = (
    Option<editxr_core::state::DocumentKey>,
    Vec<u8>,
    editxr_document::History,
    bool,
    Option<(usize, usize)>,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnapshot> {
    (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            (
                tab.editor_state.document_key,
                tab.editor_state.document.rope().to_bytes(),
                tab.editor_state.document.history().clone(),
                tab.editor_state.document.is_clean(),
                tab.selection_range(),
            )
        })
        .collect()
}

// traceability: untraced - UTL-01/03 post-v1 #659, untitled picker position and ownership.
// mutant: reuse [untitled] for all untitled entries or number only untitled entries.
#[test]
fn utl_multiple_untitled_labels_follow_current_positions_and_preserve_documents() {
    let (mut app, _dir) = create_test_app("file\n");
    app.new_untitled_tab();
    app.handle_key("a");
    app.new_untitled_tab();
    app.handle_key("b");
    app.move_active_tab(false);
    assert_eq!(app.tabs.active, 1);
    let before = snapshot(&app);
    let selected = before[2].0;
    app.open_tab_switcher();
    assert_eq!(
        app.tabs.switcher.as_ref().unwrap().labels(),
        vec!["test.md", "[untitled 2]", "[untitled 3]"]
    );
    for width in [0usize, 1, 2, 3, 20] {
        for line in app.tab_switcher_lines(width) {
            assert!(editxr_core::markdown_projection::text_columns(&line) <= width);
        }
    }
    app.handle_key("end");
    app.handle_key("enter");
    assert_eq!(app.editor_state.document_key, selected);
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - UTL-02 post-v1 #659, single untitled picker label and markers.
// mutant: number the sole untitled entry.
#[test]
fn utl_single_untitled_keeps_its_label_and_dirty_marker() {
    let (mut app, _dir) = create_test_app("file\n");
    app.new_untitled_tab();
    app.handle_key("x");
    let before = snapshot(&app);
    app.open_tab_switcher();
    assert_eq!(
        app.tabs.switcher.as_ref().unwrap().labels(),
        vec!["test.md", "[untitled]"]
    );
    assert!(app.tab_switcher_lines(80)[2].contains("*[untitled]"));
    assert_eq!(snapshot(&app), before);
}

// traceability: untraced - UTL-01/02 post-v1 #659, file collision does not corrupt untitled ordinals.
// mutant: recompute the untitled label from its absent path during collision handling.
#[test]
fn utl_untitled_ordinals_survive_collision_with_a_file_name() {
    let (mut app, dir) = create_test_app("file\n");
    let path = dir.write("[untitled 3]", b"other\n");
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    app.new_untitled_tab();
    app.new_untitled_tab();
    app.open_tab_switcher();
    let labels = app.tabs.switcher.as_ref().unwrap().labels();
    assert_eq!(labels[2], "[untitled 3]");
    assert_eq!(labels[3], "[untitled 4]");
    assert_ne!(labels[1], labels[2]);
}
