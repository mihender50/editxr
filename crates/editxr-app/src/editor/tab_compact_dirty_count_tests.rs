//! R1237 #659: compact status counts live dirty documents.

use super::super::tests::{create_test_app, settle_saves};
use super::super::EditorApp;
use editxr_core::markdown_projection::text_columns;
use std::path::Path;

fn open(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
}

fn compact(app: &EditorApp, width: usize) -> Option<String> {
    app.tab_status_compact(width)
}

// traceability: untraced - R1237-DIRTYCOUNT-01/03/04 post-v1 #659, live dirty count and save transitions.
#[test]
fn r1237_dirtycount_live_count_tracks_save_and_edit() {
    let (mut app, dir) = create_test_app("Alpha\n");
    assert_eq!(compact(&app, 80), None);

    let b = dir.write("b.md", b"Beta\n");
    open(&mut app, &b);
    app.handle_key("b");
    let c = dir.write("c.md", b"Gamma\n");
    open(&mut app, &c);
    app.handle_key("c");
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/3:test.md>… +2*");

    app.handle_key("alt+2");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/3:test.md>… +1*");
    app.handle_key("alt+2");
    app.handle_key("x");
    assert_eq!(compact(&app, 80).unwrap(), "<2/3:*b.md>… +2*");

    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/3:test.md>… +1*");
    app.handle_key("alt+3");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/3:test.md>…");
}

// traceability: untraced - R1237-DIRTYCOUNT-01/02/03 post-v1 #659, candidate priority and width boundaries.
#[test]
fn r1237_dirtycount_narrow_widths_prefer_count_then_original_fallback() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let b = dir.write("b.md", b"Beta\n");
    open(&mut app, &b);
    app.handle_key("b");
    app.handle_key("alt+1");
    let expected = [
        None,
        Some("…"),
        Some("1…"),
        Some("1/…"),
        Some("1/2…"),
        Some("… +1*"),
        Some("1… +1*"),
        Some("1/… +1*"),
        Some("1/2… +1*"),
        Some("1/2… +1*"),
        Some("1/2… +1*"),
        Some("1/2… +1*"),
        Some("<1/2:t>… +1*"),
    ];
    for (width, expected) in expected.into_iter().enumerate() {
        let actual = compact(&app, width);
        assert_eq!(actual.as_deref(), expected, "width {width}");
        assert!(actual.as_deref().is_none_or(|s| text_columns(s) <= width));
    }
    assert_eq!(compact(&app, 13).unwrap(), "<1/2:te>… +1*");
    app.handle_key("alt+2");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 8).unwrap(), "<1/2:t>…");
    assert_eq!(compact(&app, 80).unwrap(), "<1/2:test.md>…");
}

type Snapshot = (
    Vec<u8>,
    u64,
    u64,
    usize,
    usize,
    Option<usize>,
    Option<usize>,
    usize,
);

fn snapshots(app: &EditorApp) -> Vec<Snapshot> {
    (0..=app.tabs.parked.len())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            let document = &tab.editor_state.document;
            (
                tab.document_bytes(),
                document.revision().get(),
                document.saved_revision().get(),
                tab.cursor_row,
                tab.cursor_col,
                tab.selection_anchor_row,
                tab.selection_anchor_col,
                tab.scroll_offset,
            )
        })
        .collect()
}

// traceability: untraced - R1237-DIRTYCOUNT-04/05 post-v1 #659, render preserves each driver's state and history.
#[test]
fn r1237_dirtycount_render_preserves_documents_and_undo_redo_ownership() {
    let (mut app, dir) = create_test_app("Alpha\n");
    app.handle_key("a");
    let b = dir.write("b.md", b"Beta\n");
    open(&mut app, &b);
    app.handle_key("b");
    app.handle_key("ctrl+z");
    let c = dir.write("c.md", b"Gamma\n");
    open(&mut app, &c);
    app.handle_key("c");
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    let before = snapshots(&app);
    assert_eq!(compact(&app, 80).unwrap(), "<3/3:*c.md>… +3*");
    for width in 0..=20 {
        compact(&app, width);
    }

    assert_eq!(snapshots(&app), before);

    app.handle_key("alt+2");
    assert_eq!(app.document_bytes(), b"Beta\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"bBeta\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Beta\n");
    for (key, original, edited) in [
        ("alt+1", b"Alpha\n".as_slice(), b"aAlpha\n".as_slice()),
        ("alt+3", b"Gamma\n".as_slice(), b"cGamma\n".as_slice()),
    ] {
        app.handle_key(key);
        app.selection_anchor_row = None;
        app.selection_anchor_col = None;
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), original);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
    }
}

// traceability: untraced - R1237-DIRTYCOUNT-04 post-v1 #659, Undo advances the revision and save clears the dirty count.
#[test]
fn r1237_dirtycount_undo_to_saved_bytes_stays_dirty_until_saved() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let b = dir.write("b.md", b"Beta\n");
    open(&mut app, &b);
    app.handle_key("b");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Beta\n");
    assert!(
        !app.editor_state.document.is_clean(),
        "undo advances the revision even when it restores saved bytes"
    );
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/2:test.md>… +1*");
    app.handle_key("alt+2");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    app.handle_key("alt+1");
    assert_eq!(compact(&app, 80).unwrap(), "<1/2:test.md>…");
}
