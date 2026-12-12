//! R1246-659: hash highlights the previous dirty document without activation.

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_document::{BufferRevision, History};
use std::path::Path;

fn open(app: &mut EditorApp, path: &Path) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("open document");
    app.handle_key("enter");
    for ch in path.to_str().unwrap().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert_eq!(
        app.session.resolved_path(),
        std::fs::canonicalize(path).unwrap()
    );
}

fn open_switcher(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query("switch tab");
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_some());
}

fn hash(app: &mut EditorApp, kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('#'),
        KeyModifiers::SHIFT,
        kind,
    ));
    match editxr_terminal::decode_event(&event) {
        Some(InputEvent::Key(key)) => {
            assert_ne!(kind, KeyEventKind::Release);
            assert_eq!(key, "#");
            app.handle_key(&key);
        }
        None => assert_eq!(kind, KeyEventKind::Release),
        other => panic!("unexpected hash decoding: {other:?}"),
    }
}

type TabSnap = (
    Option<DocumentKey>,
    Option<PathKey>,
    Vec<u8>,
    bool,
    BufferRevision,
    BufferRevision,
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    History,
);

fn snapshot(app: &EditorApp) -> Vec<TabSnap> {
    (0..app.tab_count())
        .map(|index| {
            let tab = app.tab_at(index).unwrap();
            let document = &tab.editor_state.document;
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                tab.document_bytes(),
                document.is_clean(),
                document.revision(),
                document.saved_revision(),
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                document.history().clone(),
            )
        })
        .collect()
}

fn four_tabs() -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app("Alpha\nsecond\nthird\n");
    for (name, text, dirty) in [
        ("b.md", b"Beta\nsecond\nthird\n".as_slice(), true),
        ("c.md", b"Gamma\nsecond\nthird\n".as_slice(), false),
        ("d.md", b"Delta\nsecond\nthird\n".as_slice(), true),
    ] {
        let path = dir.write(name, text);
        open(&mut app, &path);
        if dirty {
            app.handle_key("x");
            app.handle_key("!");
            app.handle_key("ctrl+z");
            assert!(app.editor_state.document.history().can_undo());
            assert!(app.editor_state.document.history().can_redo());
        }
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
        app.scroll_offset = 1;
    }
    app.handle_key("alt+3");
    assert_eq!(app.tabs.active, 2);
    (app, dir)
}

// mutant: omitted-key or accidental-activation; hash must select before Enter.
// traceability: untraced - R1246-PDIRTY-01/04 (#659) post-v1 reverse dirty navigation and document-owned history outside features.yaml.
#[test]
fn r1246_previous_dirty_wraps_without_activation_and_preserves_history() {
    let (mut app, _dir) = four_tabs();
    let before = snapshot(&app);
    assert!(before[0].3 && !before[1].3 && before[2].3 && !before[3].3);
    let generation = app.tabs.generation;
    open_switcher(&mut app);
    app.handle_key("2");
    let picker = app.tabs.switcher.as_mut().unwrap();
    picker.entries[0].label = "*dirty-looking".into();
    picker.entries[3].label = "clean-looking".into();
    for (kind, expected) in [(KeyEventKind::Press, 3), (KeyEventKind::Repeat, 1)] {
        hash(&mut app, kind);
        assert_eq!(app.tabs.active, 2);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, expected);
        assert_eq!(app.tabs.generation, generation);
        assert_eq!(snapshot(&app), before);
    }
    hash(&mut app, KeyEventKind::Release);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
    assert_eq!(snapshot(&app), before);
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 1);
    assert_eq!(snapshot(&app), before);

    for (key, original, edited, redone) in [
        (
            "alt+2",
            b"Beta\nsecond\nthird\n".as_slice(),
            b"xBeta\nsecond\nthird\n".as_slice(),
            b"x!Beta\nsecond\nthird\n".as_slice(),
        ),
        (
            "alt+4",
            b"Delta\nsecond\nthird\n".as_slice(),
            b"xDelta\nsecond\nthird\n".as_slice(),
            b"x!Delta\nsecond\nthird\n".as_slice(),
        ),
    ] {
        app.handle_key(key);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), redone);
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), edited);
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), original);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
    }
}

// mutant: wrong-direction, start at selected, or fail to wrap from the first entry.
// traceability: untraced - R1246-PDIRTY-01/04 (#659) post-v1 reverse order distinguished from forward order outside features.yaml.
#[test]
fn r1246_previous_dirty_uses_reverse_order_at_first_and_last_positions() {
    let (mut app, _dir) = four_tabs();
    app.handle_key("alt+1");
    app.handle_key("a");
    app.handle_key("alt+3");
    let before = snapshot(&app);
    open_switcher(&mut app);
    app.handle_key("2");
    for (kind, expected) in [
        (KeyEventKind::Press, 0),
        (KeyEventKind::Repeat, 3),
        (KeyEventKind::Press, 1),
    ] {
        hash(&mut app, kind);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, expected);
        assert_eq!(app.tabs.active, 2);
        assert_eq!(snapshot(&app), before);
    }
}

// mutant: match clean documents or exclude the selected entry after a full wrap.
// traceability: untraced - R1246-PDIRTY-02/04 (#659) post-v1 no-match and sole-dirty boundaries outside features.yaml.
#[test]
fn r1246_previous_dirty_no_match_and_only_dirty_wrap() {
    for dirty in [None, Some(0), Some(1)] {
        let (mut app, dir) = create_test_app("Alpha\n");
        if dirty == Some(0) {
            app.handle_key("x");
        }
        let path = dir.write("b.md", b"Beta\n");
        open(&mut app, &path);
        if dirty == Some(1) {
            app.handle_key("x");
        }
        let before = snapshot(&app);
        open_switcher(&mut app);
        for (edge, selected) in [("home", 0), ("end", 1)] {
            app.handle_key(edge);
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                hash(&mut app, kind);
                assert_eq!(
                    app.tabs.switcher.as_ref().unwrap().selected,
                    dirty.unwrap_or(selected)
                );
                assert_eq!(app.tabs.active, 1);
                assert_eq!(snapshot(&app), before);
            }
        }
    }
}

// mutant: stale-model, skip captured generation/order/identity validation.
// traceability: untraced - R1246-PDIRTY-03 (#659) post-v1 stale picker dismissal without activation outside features.yaml.
#[test]
fn r1246_previous_dirty_stale_model_dismisses_without_activation() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for change in ["generation", "reorder", "identity"] {
            let (mut app, _dir) = four_tabs();
            open_switcher(&mut app);
            app.handle_key("2");
            match change {
                "generation" => app.tabs.generation += 1,
                "reorder" => app.tabs.parked.swap(0, 1),
                _ => app.tabs.switcher.as_mut().unwrap().entries[0].path = None,
            }
            let before = snapshot(&app);
            hash(&mut app, kind);
            assert!(app.tabs.switcher.is_none(), "{change} {kind:?}");
            assert_eq!(
                app.notification.as_deref(),
                Some("Switch Tab cancelled: tabs changed")
            );
            assert_eq!(app.tabs.active, 2);
            assert_eq!(snapshot(&app), before);
        }
    }
}

// mutant: dispatch Release or steal hash from a higher-priority owner/closed picker.
// traceability: untraced - R1246-PDIRTY-04 (#659) post-v1 hash routing and negative ownership controls outside features.yaml.
#[test]
fn r1246_previous_dirty_release_and_existing_input_owners_are_unchanged() {
    let (mut app, _dir) = four_tabs();
    open_switcher(&mut app);
    app.handle_key("2");
    let before = snapshot(&app);
    app.link_confirmation = Some((
        "https://example.com".into(),
        app.editor_state.document.revision(),
    ));
    for kind in [
        KeyEventKind::Press,
        KeyEventKind::Repeat,
        KeyEventKind::Release,
    ] {
        hash(&mut app, kind);
        assert!(app.link_confirmation.is_some());
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
        assert_eq!(app.tabs.active, 2);
        assert_eq!(snapshot(&app), before);
    }
    app.link_confirmation = None;
    app.recovery_diagnostic = Some("diagnostic".into());
    hash(&mut app, KeyEventKind::Press);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
    assert_eq!(snapshot(&app), before);
    app.handle_key("esc");
    assert!(!app.try_tab_switcher_key("#"));
    hash(&mut app, KeyEventKind::Release);
    assert_eq!(snapshot(&app), before);
    app.selection_anchor_row = None;
    app.selection_anchor_col = None;
    app.cursor_row = 0;
    app.cursor_col = 0;
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        hash(&mut app, kind);
    }
    assert_eq!(app.document_bytes(), b"##Gamma\nsecond\nthird\n");
    let after = snapshot(&app);
    for index in [0, 1, 3] {
        assert_eq!(after[index], before[index]);
    }
    assert_eq!(app.tabs.active, 2);
}
