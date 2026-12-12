//! R1075-674-TLJ-01..05: stateless ASCII navigation over captured presentation labels.
use super::super::tests::create_test_app;
use super::super::{EditorApp, ExitPhase, OpenOptions, Session};
use super::{SwitcherEntry, TabSwitcher};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::command::InputEvent;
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

fn fixture(names: &[&str]) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app("first\nsecond\n");
    app.handle_key("!");
    for name in names {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{name}\nsecond\n")).unwrap();
        open(&mut app, &path);
        app.handle_key("x");
        app.handle_key("y");
        app.handle_key("ctrl+z");
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
    }
    (app, dir)
}

fn snapshot(app: &EditorApp) -> Vec<String> {
    (0..app.tab_count())
        .map(|i| {
            let tab = app.tab_at(i).unwrap();
            let state = &tab.editor_state;
            format!(
                "{:?}",
                (
                    state.document_key,
                    &state.path_key,
                    tab.session.resolved_path(),
                    tab.document_bytes(),
                    state.document.is_clean(),
                    state.document.revision(),
                    (tab.cursor_row, tab.cursor_col),
                    (tab.selection_anchor_row, tab.selection_anchor_col),
                    state.document.history()
                )
            )
        })
        .collect()
}
fn bindings(app: &EditorApp) -> Vec<String> {
    app.tabs
        .switcher
        .as_ref()
        .unwrap()
        .entries
        .iter()
        .map(|e| format!("{:?}", (e.key, &e.path, &e.label)))
        .collect()
}
fn selected(app: &EditorApp) -> usize {
    assert!(
        app.tabs.switcher.is_some(),
        "letter jump must keep the picker open"
    );
    app.tabs.switcher.as_ref().unwrap().selected
}
fn alt(app: &mut EditorApp, letter: char) {
    let event = Event::Key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::ALT));
    let Some(InputEvent::Key(key)) = editxr_terminal::decode_event(&event) else {
        panic!("Alt-letter must decode")
    };
    assert_eq!(key, format!("alt+{letter}"));
    app.handle_key(&key);
}

// mutant: wrong direction, no wrap, current-first, case-sensitive, or activation on a letter.
// traceability: untraced - R1075-674-TLJ-01/03 (#674) post-v1 captured-label navigation, outside features.yaml.
#[test]
fn tlj_01_cycle_case_wrap_preserves_every_document_until_enter() {
    let (mut app, _dir) = fixture(&["alpha.md", "beta.md", "Amber.md", "atom.md"]);
    app.open_tab_switcher();
    app.handle_key("2");
    let before = snapshot(&app);
    let captured = bindings(&app);
    let active = app.editor_state.document_key;
    let generation = app.tabs.generation;
    for want in [3, 4, 1, 3] {
        alt(&mut app, 'a');
        assert_eq!(selected(&app), want, "cycle after current in model order");
        assert_eq!(app.editor_state.document_key, active);
        assert_eq!(app.tabs.generation, generation);
        assert_eq!(snapshot(&app), before);
        assert_eq!(bindings(&app), captured);
    }
    alt(&mut app, 't');
    assert_eq!(selected(&app), 0, "wrap to first captured entry");
    alt(&mut app, 'a');
    assert_eq!(selected(&app), 1);
    let wanted = app.tabs.switcher.as_ref().unwrap().entries[1].key;
    app.handle_key("enter");
    assert!(app.tabs.switcher.is_none());
    assert_eq!(app.editor_state.document_key, Some(wanted));
    assert_eq!(snapshot(&app), before);
}

// mutant: move on no match or fail to wrap to the current-only match; empty modulo.
// traceability: untraced - R1075-674-TLJ-02 (#674) zero/one/maximum captured-cycle boundaries, post-v1.
#[test]
fn tlj_02_no_match_self_only_empty_one_and_maximum_are_bounded() {
    let (mut app, _dir) = fixture(&["beta.md"]);
    app.open_tab_switcher();
    app.handle_key("home");
    alt(&mut app, 'z');
    assert_eq!(selected(&app), 0);
    for _ in 0..3 {
        alt(&mut app, 'b');
        assert_eq!(selected(&app), 1);
    }
    let key = app.editor_state.document_key.unwrap();
    for count in [0, 1, 16] {
        app.tabs.switcher = Some(TabSwitcher {
            generation: app.tabs.generation,
            original: key,
            entries: (0..count)
                .map(|_| SwitcherEntry {
                    key,
                    path: app.editor_state.path_key.clone(),
                    label: "beta.md".into(),
                })
                .collect(),
            selected: 0,
        });
        alt(&mut app, 'z');
        assert_eq!(selected(&app), 0);
        alt(&mut app, 'b');
        assert_eq!(selected(&app), usize::from(count > 1));
    }
}

// mutant: use a basename/index as activation authority instead of the captured identity.
// traceability: untraced - R1075-674-TLJ-01/03/05 (#674) duplicate labels retain distinct lifetimes, post-v1.
#[test]
fn tlj_03_duplicate_basenames_cycle_distinct_captured_keys() {
    let (mut app, _dir) = fixture(&["one/alpha.md", "two/alpha.md"]);
    app.open_tab_switcher();
    app.handle_key("home");
    let entries = &app.tabs.switcher.as_ref().unwrap().entries;
    assert_ne!(entries[1].key, entries[2].key);
    let wanted = entries[2].key;
    for want in [1, 2, 1, 2] {
        alt(&mut app, 'a');
        assert_eq!(selected(&app), want);
    }
    app.handle_key("enter");
    assert_eq!(app.editor_state.document_key, Some(wanted));
    assert!(app.session.resolved_path().ends_with("two/alpha.md"));
}

// mutant: match path bytes instead of displayed labels or accept an inexact Alt suffix.
// traceability: untraced - R1075-674-TLJ-05 (#674) exact ASCII grammar and presentation-only initials, post-v1.
#[test]
fn tlj_05_exact_ascii_grammar_and_only_displayed_initials() {
    let (mut app, _dir) = fixture(&["alpha.md", "éclair.md", "!alpha.md", "阿.md"]);
    app.open_tab_switcher();
    app.handle_key("home");
    for key in [
        "alt+aa",
        "alt+",
        "alt+1",
        "alt+é",
        "alt+A",
        "ctrl+alt+a",
        "alt+shift+a",
        "a",
    ] {
        app.handle_key(key);
        assert_eq!(selected(&app), 0, "{key}");
    }
    app.tabs.switcher.as_mut().unwrap().entries[1].label = "Zebra.md".into();
    alt(&mut app, 'a');
    assert_eq!(selected(&app), 0, "path must not substitute for label");
    alt(&mut app, 'z');
    assert_eq!(selected(&app), 1);
    for label in ["[untitled]", ".alpha", "éalpha", "阿alpha", ""] {
        app.tabs.switcher.as_mut().unwrap().entries[1].label = label.into();
        app.handle_key("home");
        alt(&mut app, 'a');
        assert_eq!(selected(&app), 0, "{label}");
    }
    for width in [0, 1, 2, 3] {
        for line in app.tab_switcher_lines(width) {
            assert!(editxr_core::markdown_projection::text_columns(&line) <= width);
        }
    }
}

fn replacement(path: &Path) -> EditorApp {
    let (session, document) = Session::open(path).unwrap();
    let options = OpenOptions {
        path: path.to_path_buf(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    EditorApp::new_with_startup_inputs(session, &document, &options, None, None)
}

// mutant: bypass switcher_is_current at Enter, or activate as soon as the letter arrives.
// traceability: untraced - R1075-674-TLJ-03/05 (#674) stale generation/reorder/same-path replacement never activate, post-v1.
#[test]
fn tlj_03_stale_generation_reorder_and_same_path_replacement_refuse_enter() {
    for case in ["generation", "reorder", "replacement"] {
        let (mut app, _dir) = fixture(&["alpha.md", "beta.md"]);
        app.open_tab_switcher();
        app.handle_key("home");
        let active = app.editor_state.document_key;
        match case {
            "generation" => app.tabs.generation += 1,
            "reorder" => app.tabs.parked.swap(0, 1),
            _ => {
                let path = app.tabs.parked[1].session.resolved_path().to_path_buf();
                let new = replacement(&path);
                assert_ne!(
                    new.editor_state.document_key,
                    app.tabs.parked[1].editor_state.document_key
                );
                app.tabs.parked[1] = new;
            }
        }
        let before = snapshot(&app);
        alt(&mut app, 'a');
        assert_eq!(selected(&app), 1, "{case}");
        assert_eq!(app.editor_state.document_key, active);
        assert_eq!(snapshot(&app), before);
        app.handle_key("enter");
        assert!(app.tabs.switcher.is_none());
        assert_eq!(app.editor_state.document_key, active, "{case}");
        assert_eq!(snapshot(&app), before);
        assert_eq!(
            app.notification.as_deref(),
            Some("Switch Tab cancelled: tabs changed")
        );
    }
}

// mutant: consume closed-picker Alt letters or bypass the higher-priority link owner.
// traceability: untraced - R1075-674-TLJ-04 (#674) existing routes and modal ownership stay intact, post-v1.
#[test]
fn tlj_04_existing_navigation_cancel_reserved_and_higher_owner() {
    let (mut app, _dir) = fixture(&["alpha.md", "beta.md"]);
    for key in ["alt+a", "alt+z"] {
        assert!(!app.try_tab_switcher_key(key));
    }
    app.open_tab_switcher();
    app.handle_key("home");
    app.link_confirmation = Some((
        "https://example.com".into(),
        app.editor_state.document.revision(),
    ));
    alt(&mut app, 'a');
    assert_eq!(selected(&app), 0);
    assert!(app.link_confirmation.is_some());
    app.link_confirmation = None;
    alt(&mut app, 'a');
    assert_eq!(selected(&app), 1);
    let before = snapshot(&app);
    for (key, want) in [
        ("down", 2),
        ("up", 1),
        ("j", 2),
        ("k", 1),
        ("tab", 2),
        ("shift+tab", 1),
        ("home", 0),
        ("end", 2),
        ("page-up", 0),
        ("page-down", 2),
        ("1", 0),
        ("9", 0),
    ] {
        app.handle_key(key);
        assert_eq!(selected(&app), want, "{key}");
        assert_eq!(snapshot(&app), before);
    }
    for key in ["esc", "ctrl+g"] {
        app.handle_key(key);
        assert!(app.tabs.switcher.is_none());
        assert_eq!(snapshot(&app), before);
        app.open_tab_switcher();
        alt(&mut app, 'a');
    }
    app.handle_key("ctrl+p");
    assert!(app.tabs.switcher.is_none());
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    app.open_tab_switcher();
    app.handle_key("ctrl+q");
    assert!(app.tabs.switcher.is_none());
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));

    // An actual ordinary Alt-letter command still runs exactly once with no picker.
    let (mut closed, _closed_dir) = create_test_app("alpha beta\n");
    let _ = closed.render_frame(80, 24);
    if !closed.raw_view {
        closed.handle_key("ctrl+r");
    }
    closed.handle_key("ctrl+p");
    closed
        .command_palette
        .set_query("Toggle Emacs-style subset");
    closed.handle_key("enter");
    assert!(closed.status_line(120).0.contains("Emacs subset"));
    let rev = closed.editor_state.document.revision().get();
    alt(&mut closed, 'd');
    assert_eq!(closed.document_bytes(), b" beta\n");
    assert_eq!(closed.editor_state.document.revision().get(), rev + 1);
    assert!(closed.tabs.switcher.is_none());
}
