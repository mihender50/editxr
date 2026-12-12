//! R1235-659: star highlights the next dirty tab without activating it.

use super::super::tests::{create_test_app, settle_saves};
use super::super::EditorApp;
use super::{bounded_label, SwitcherEntry, TabSwitcher};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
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

fn star(app: &mut EditorApp) {
    let event = Event::Key(KeyEvent::new(KeyCode::Char('*'), KeyModifiers::SHIFT));
    let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
        panic!("star must decode as a key");
    };
    assert_eq!(key, "*");
    app.handle_key(&key);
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
    app.handle_key("a");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    let b = dir.write("b.md", b"Beta\nsecond\nthird\n");
    open(&mut app, &b);
    app.handle_key("b");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;

    let c = dir.write("c.md", b"Gamma\nsecond\nthird\n");
    open(&mut app, &c);
    app.handle_key("c");
    app.handle_key("ctrl+s");
    settle_saves(&mut app);
    assert!(app.editor_state.document.is_clean());
    let d = dir.write("d.md", b"Delta\nsecond\nthird\n");
    open(&mut app, &d);
    app.handle_key("d");
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.scroll_offset = 2;
    app.handle_key("alt+3");
    assert_eq!(app.tabs.active, 2);
    (app, dir)
}

// mutant: omit star, start at selected, match clean tabs, or activate before Enter.
// traceability: untraced - R1235-NEXTDIRTY-01/04 (#659) post-v1 next-dirty navigation and tab-owned undo/redo outside features.yaml.
#[test]
fn r1235_next_dirty_cycles_without_activation_and_preserves_history() {
    let (mut app, _dir) = four_tabs();
    let before = snapshot(&app);
    assert!(before[0].3 && !before[1].3 && before[2].3 && !before[3].3);
    assert!(before[1].9.can_undo() && before[1].9.can_redo());
    app.open_tab_switcher();
    app.handle_key("2");
    // Labels are presentation only, including misleading dirty-looking labels.
    let picker = app.tabs.switcher.as_mut().unwrap();
    picker.entries[0].label = "*dirty-looking".into();
    picker.entries[3].label = "clean-looking".into();
    for want in [3, 1] {
        star(&mut app);
        assert_eq!(app.tabs.active, 2);
        assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, want);
        assert_eq!(snapshot(&app), before);
    }
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.tabs.active, 1);
    assert_eq!(snapshot(&app), before);

    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"b!Beta\nsecond\nthird\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"bBeta\nsecond\nthird\n");
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Beta\nsecond\nthird\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"bBeta\nsecond\nthird\n");
    app.handle_key("alt+4");
    assert_eq!(app.tabs.active, 3);
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), b"Delta\nsecond\nthird\n");
    app.handle_key("ctrl+y");
    assert_eq!(app.document_bytes(), b"dDelta\nsecond\nthird\n");
    for (key, original, edited) in [
        (
            "alt+1",
            &b"Alpha\nsecond\nthird\n"[..],
            &b"aAlpha\nsecond\nthird\n"[..],
        ),
        (
            "alt+3",
            &b"Gamma\nsecond\nthird\n"[..],
            &b"cGamma\nsecond\nthird\n"[..],
        ),
    ] {
        app.handle_key(key);
        assert!(app.editor_state.document.history().can_undo());
        app.handle_key("ctrl+z");
        assert_eq!(app.document_bytes(), original);
        app.handle_key("ctrl+y");
        assert_eq!(app.document_bytes(), edited);
    }
}

// mutant: match clean entries or stop before wrapping to the sole dirty entry.
// traceability: untraced - R1235-NEXTDIRTY-01/02 (#659) post-v1 no-match and sole-dirty wrap boundaries outside features.yaml.
#[test]
fn r1235_next_dirty_no_match_and_only_dirty_wrap() {
    let (mut app, dir) = create_test_app("Alpha\n");
    let b = dir.write("b.md", b"Beta\n");
    open(&mut app, &b);
    app.open_tab_switcher();
    let before = snapshot(&app);
    star(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
    assert_eq!(snapshot(&app), before);
    app.handle_key("esc");
    app.handle_key("x");
    app.open_tab_switcher();
    app.handle_key("home");
    star(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
    let before = snapshot(&app);
    star(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 1);
    assert_eq!(snapshot(&app), before);
    for width in [0, 1, 2, 3] {
        for line in app.tab_switcher_lines(width) {
            assert!(editxr_core::markdown_projection::text_columns(&line) <= width);
        }
    }
}

// mutant: skip captured-model validation before star searches candidates.
// traceability: untraced - R1235-NEXTDIRTY-03 (#659) post-v1 stale generation and identity refuse star outside features.yaml.
#[test]
fn r1235_next_dirty_stale_model_dismisses_without_activation() {
    for change in ["generation", "reorder", "identity"] {
        let (mut app, _dir) = four_tabs();
        app.open_tab_switcher();
        app.handle_key("2");
        match change {
            "generation" => app.tabs.generation += 1,
            "reorder" => app.tabs.parked.swap(0, 1),
            _ => app.tabs.switcher.as_mut().unwrap().entries[0].path = None,
        }
        let active = app.editor_state.document_key;
        let before = snapshot(&app);
        star(&mut app);
        assert!(app.tabs.switcher.is_none(), "{change}");
        assert_eq!(
            app.notification.as_deref(),
            Some("Switch Tab cancelled: tabs changed")
        );
        assert_eq!(app.editor_state.document_key, active);
        assert_eq!(app.tabs.active, 2);
        assert_eq!(snapshot(&app), before);
    }
}

// mutant: change closed-picker routing or mishandle the one-entry wrap.
// traceability: untraced - R1235-NEXTDIRTY-01/05 (#659) post-v1 single-tab and closed-picker controls outside features.yaml.
#[test]
fn r1235_next_dirty_single_and_closed_picker_controls() {
    let (mut app, _dir) = create_test_app("Solo\n");
    assert!(!app.try_tab_switcher_key("*"));
    star(&mut app);
    assert_eq!(app.document_bytes(), b"*Solo\n");
    app.open_tab_switcher();
    assert!(app.tabs.switcher.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Switcher unavailable: only one tab")
    );
    let key = app.editor_state.document_key.unwrap();
    app.tabs.switcher = Some(TabSwitcher {
        generation: app.tabs.generation,
        original: key,
        entries: vec![SwitcherEntry {
            key,
            path: app.editor_state.path_key.clone(),
            label: bounded_label(app.session.resolved_path_opt(), 0),
        }],
        selected: 0,
    });
    let before = snapshot(&app);
    star(&mut app);
    assert_eq!(app.tabs.switcher.as_ref().unwrap().selected, 0);
    assert_eq!(snapshot(&app), before);
}
