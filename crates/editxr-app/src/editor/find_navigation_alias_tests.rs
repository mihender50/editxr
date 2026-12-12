//! `FNA-01..03` (`r1175-253-find-down-and-shift-enter-navigation`, issue `#253`):
//! Find prompt `Down` aliases `Enter` (`FindStep::Confirm`) and `Shift+Enter` aliases `Up` (`FindStep::Previous`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::export::ExportFormat;
use editxr_core::find::{self, FindStep};
use editxr_core::history::HistoryIntent;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_core::Frame;
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{loop_step, EditorApp, Screen};
use crate::testutil::ScratchDir;

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?} {kind:?}: {other:?}"),
    }
}

fn dispatch_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let name = decode_key(code, modifiers, kind).unwrap_or_else(|| {
        panic!("decode_event produced no key for {code:?} {modifiers:?} {kind:?}")
    });
    let mut screen = Screen::default();
    let mut paint = |_: &Frame| Ok(());
    let mut event = Some(InputEvent::Key(name.clone()));
    let mut next_event = |_: Duration| Ok(event.take());
    loop_step(app, &mut screen, (80, 24), &mut paint, &mut next_event)
        .expect("headless loop_step must succeed");
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    dispatch_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn open_find_with_query(app: &mut EditorApp, query: &str) {
    assert_eq!(
        press_decoded(app, KeyCode::Char('f'), KeyModifiers::CONTROL),
        "ctrl+f"
    );
    type_decoded(app, query);
    assert_eq!(app.find_query.as_deref(), Some(query));
}

type TabRecord = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (Option<usize>, Option<usize>),
    History,
);

#[derive(Debug, PartialEq, Eq)]
struct NonCaretState {
    tabs: Vec<TabRecord>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    find_query: Option<String>,
    clipboard: Option<String>,
    notification: Option<String>,
    exit_phase: ExitPhase,
}

fn non_caret_state(app: &EditorApp) -> NonCaretState {
    let tabs = (0..=app.tabs.parked.len())
        .map(|idx| {
            let tab = app.tab_at(idx).expect("valid tab index");
            let resolved = tab.session.resolved_path().to_path_buf();
            let disk = std::fs::read(&resolved).expect("tab disk fixture readable");
            (
                tab.editor_state.document_key,
                tab.editor_state.path_key.clone(),
                resolved,
                tab.document_bytes(),
                disk,
                tab.editor_state.document.is_clean(),
                (
                    tab.editor_state.document.revision(),
                    tab.editor_state.document.saved_revision(),
                ),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect();
    NonCaretState {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        find_query: app.find_query.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        notification: app.notification.clone(),
        exit_phase: app.exit_phase,
    }
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
    type_decoded(app, path.to_str().expect("utf-8 scratch path"));
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn two_dirty_unicode_tabs() -> (EditorApp, ScratchDir) {
    let doc = "alpha fox e\u{0301}界\r\nbeta middle 🦀 line\r\ngamma fox tail\r\n";
    let (mut app, dir) = create_test_app(doc);
    let second = dir.write("second-漢字.md", b"parked fox tab\r\nrow two\r\n");
    open_doc_via_palette(&mut app, &second);
    app.handle_key("!");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(3);
    app.handle_key("alt+1");
    app.cursor_row = 1;
    app.cursor_col = 4;
    app.handle_key("!");
    app.handle_key("?");
    app.apply_history(HistoryIntent::Undo);
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(6);
    app.clipboard.set_internal_buffer("seeded-fna-clipboard-文");
    app.notification = Some("keep-status-notice".to_owned());
    (app, dir)
}

fn assert_forward_down_matches_enter() {
    let fixture = "alpha e\u{0301}界 one\r\nbeta e\u{0301}界 middle\r\ngamma e\u{0301}界 end\r\n";
    let (mut down_app, _d1) = create_test_app(fixture);
    let (mut enter_app, _d2) = create_test_app(fixture);
    for app in [&mut down_app, &mut enter_app] {
        app.cursor_row = 1;
        app.cursor_col = "beta ".len();
        open_find_with_query(app, "e\u{0301}界");
    }
    let baseline = non_caret_state(&down_app);

    let steps = [
        (KeyEventKind::Press, (2, "gamma ".len()), "Match 3 of 3"),
        (
            KeyEventKind::Repeat,
            (0, "alpha ".len()),
            "Match 1 of 3 (wrapped to the top)",
        ),
        (KeyEventKind::Press, (1, "beta ".len()), "Match 2 of 3"),
    ];
    for (kind, expected_pos, expected_notice) in steps {
        assert_eq!(
            dispatch_decoded_kind(&mut down_app, KeyCode::Down, KeyModifiers::NONE, kind),
            "down"
        );
        assert_eq!(
            dispatch_decoded_kind(&mut enter_app, KeyCode::Enter, KeyModifiers::NONE, kind),
            "enter"
        );
        assert_eq!((down_app.cursor_row, down_app.cursor_col), expected_pos);
        assert_eq!(down_app.find_notice.as_deref(), Some(expected_notice));
        assert_eq!(
            (down_app.cursor_row, down_app.cursor_col),
            (enter_app.cursor_row, enter_app.cursor_col)
        );
        assert_eq!(down_app.find_notice, enter_app.find_notice);
        assert_eq!(down_app.find_prompt_lines(), enter_app.find_prompt_lines());
        assert_eq!(non_caret_state(&down_app), baseline);
    }
}

fn assert_backward_shift_enter_matches_up() {
    let fixture = "alpha e\u{0301}界 one\r\nbeta e\u{0301}界 middle\r\ngamma e\u{0301}界 end\r\n";
    let (mut alias_app, _d1) = create_test_app(fixture);
    let (mut up_app, _d2) = create_test_app(fixture);
    for app in [&mut alias_app, &mut up_app] {
        app.cursor_row = 1;
        app.cursor_col = "beta ".len();
        open_find_with_query(app, "e\u{0301}界");
    }
    let baseline = non_caret_state(&alias_app);

    let steps = [
        (KeyEventKind::Press, (0, "alpha ".len()), "Match 1 of 3"),
        (
            KeyEventKind::Repeat,
            (2, "gamma ".len()),
            "Match 3 of 3 (wrapped to the bottom)",
        ),
        (KeyEventKind::Press, (1, "beta ".len()), "Match 2 of 3"),
    ];
    for (kind, expected_pos, expected_notice) in steps {
        assert_eq!(
            dispatch_decoded_kind(&mut alias_app, KeyCode::Enter, KeyModifiers::SHIFT, kind),
            "shift+enter"
        );
        assert_eq!(
            dispatch_decoded_kind(&mut up_app, KeyCode::Up, KeyModifiers::NONE, kind),
            "up"
        );
        assert_eq!((alias_app.cursor_row, alias_app.cursor_col), expected_pos);
        assert_eq!(alias_app.find_notice.as_deref(), Some(expected_notice));
        assert_eq!(
            (alias_app.cursor_row, alias_app.cursor_col),
            (up_app.cursor_row, up_app.cursor_col)
        );
        assert_eq!(alias_app.find_notice, up_app.find_notice);
        assert_eq!(alias_app.find_prompt_lines(), up_app.find_prompt_lines());
        assert_eq!(non_caret_state(&alias_app), baseline);
    }
}

// mutant: M1 restore "down" => FindStep::Ignore in crates/editxr-core/src/find.rs::prompt_step_for_key; M2 route "shift+enter" => FindStep::Confirm in crates/editxr-core/src/find.rs::prompt_step_for_key.
// traceability: untraced - FNA-01 (#253) while Find owns input with a nonempty query, decoded Down and Shift+Enter Press/Repeat yield the exact next/previous targets, caret-equal skipping, and wrap notices as Enter and Up twins while Release decodes to None; post-v1 roadmap slice outside features.yaml.
#[test]
fn fna_01_decoded_aliases_match_existing_navigation() {
    assert_eq!(
        decode_key(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Release),
        None
    );
    assert_eq!(
        decode_key(KeyCode::Enter, KeyModifiers::SHIFT, KeyEventKind::Release),
        None
    );

    assert_forward_down_matches_enter();
    assert_backward_shift_enter_matches_up();

    assert_eq!(
        find::prompt_step_for_key("down", "e\u{0301}界"),
        FindStep::Confirm
    );
    assert_eq!(
        find::prompt_step_for_key("shift+enter", "e\u{0301}界"),
        FindStep::Previous
    );
}

fn assert_empty_and_unmatched_aliases() {
    let fixture = "alpha e\u{0301}界\r\nbeta 🦀\r\n";
    let (mut down_app, _d1) = create_test_app(fixture);
    let (mut enter_app, _d2) = create_test_app(fixture);
    let (mut shift_app, _d3) = create_test_app(fixture);
    let (mut up_app, _d4) = create_test_app(fixture);
    for app in [&mut down_app, &mut enter_app, &mut shift_app, &mut up_app] {
        app.cursor_row = 1;
        app.cursor_col = 2;
        open_find_with_query(app, "");
    }

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        dispatch_decoded_kind(&mut down_app, KeyCode::Down, KeyModifiers::NONE, kind);
        dispatch_decoded_kind(&mut enter_app, KeyCode::Enter, KeyModifiers::NONE, kind);
        dispatch_decoded_kind(&mut shift_app, KeyCode::Enter, KeyModifiers::SHIFT, kind);
        dispatch_decoded_kind(&mut up_app, KeyCode::Up, KeyModifiers::NONE, kind);
        for app in [&down_app, &enter_app, &shift_app, &up_app] {
            assert_eq!(app.find_query.as_deref(), Some(""));
            assert_eq!(app.find_notice, None);
            assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
        }
    }

    for app in [&mut down_app, &mut enter_app, &mut shift_app, &mut up_app] {
        type_decoded(app, "zzq-漢字");
    }
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        dispatch_decoded_kind(&mut down_app, KeyCode::Down, KeyModifiers::NONE, kind);
        dispatch_decoded_kind(&mut enter_app, KeyCode::Enter, KeyModifiers::NONE, kind);
        dispatch_decoded_kind(&mut shift_app, KeyCode::Enter, KeyModifiers::SHIFT, kind);
        dispatch_decoded_kind(&mut up_app, KeyCode::Up, KeyModifiers::NONE, kind);
        for app in [&down_app, &enter_app, &shift_app, &up_app] {
            assert_eq!(app.find_query.as_deref(), Some("zzq-漢字"));
            assert_eq!(
                app.find_notice.as_deref(),
                Some("No matches for \"zzq-漢字\"")
            );
            assert_eq!((app.cursor_row, app.cursor_col), (1, 2));
        }
        assert_eq!(down_app.find_prompt_lines(), enter_app.find_prompt_lines());
        assert_eq!(shift_app.find_prompt_lines(), up_app.find_prompt_lines());
    }
}

fn assert_single_and_capped_aliases() {
    let single = "prefix e\u{0301}界 suffix\r\n";
    let (mut down_single, _d1) = create_test_app(single);
    let (mut enter_single, _d2) = create_test_app(single);
    let (mut shift_single, _d3) = create_test_app(single);
    let (mut up_single, _d4) = create_test_app(single);
    for app in [
        &mut down_single,
        &mut enter_single,
        &mut shift_single,
        &mut up_single,
    ] {
        app.cursor_col = "prefix ".len();
        open_find_with_query(app, "e\u{0301}界");
    }
    press_decoded(&mut down_single, KeyCode::Down, KeyModifiers::NONE);
    press_decoded(&mut enter_single, KeyCode::Enter, KeyModifiers::NONE);
    press_decoded(&mut shift_single, KeyCode::Enter, KeyModifiers::SHIFT);
    press_decoded(&mut up_single, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(
        down_single.find_notice.as_deref(),
        Some("Match 1 of 1 (wrapped to the top)")
    );
    assert_eq!(
        shift_single.find_notice.as_deref(),
        Some("Match 1 of 1 (wrapped to the bottom)")
    );
    assert_eq!(down_single.find_notice, enter_single.find_notice);
    assert_eq!(shift_single.find_notice, up_single.find_notice);

    for (count, plus) in [(10_000usize, ""), (10_001usize, "+")] {
        let text = "a".repeat(count);
        let (mut down_cap, _c1) = create_test_app(&text);
        let (mut enter_cap, _c2) = create_test_app(&text);
        let (mut shift_cap, _c3) = create_test_app(&text);
        let (mut up_cap, _c4) = create_test_app(&text);
        for app in [&mut down_cap, &mut enter_cap, &mut shift_cap, &mut up_cap] {
            open_find_with_query(app, "a");
        }
        press_decoded(&mut down_cap, KeyCode::Down, KeyModifiers::NONE);
        press_decoded(&mut enter_cap, KeyCode::Enter, KeyModifiers::NONE);
        assert_eq!(down_cap.current_byte_offset(), 1);
        assert_eq!(
            down_cap.find_notice.as_deref(),
            Some(format!("Match 2 of 10000{plus}").as_str())
        );
        assert_eq!(down_cap.find_notice, enter_cap.find_notice);

        press_decoded(&mut shift_cap, KeyCode::Enter, KeyModifiers::SHIFT);
        press_decoded(&mut up_cap, KeyCode::Up, KeyModifiers::NONE);
        assert_eq!(shift_cap.current_byte_offset(), 9_999);
        assert_eq!(
            shift_cap.find_notice.as_deref(),
            Some(format!("Match 10000 of 10000{plus} (wrapped to the bottom)").as_str())
        );
        assert_eq!(shift_cap.find_notice, up_cap.find_notice);
    }
}

// mutant: M3 route "down" | "shift+enter" to FindStep::Cancel or FindStep::Edit in crates/editxr-core/src/find.rs::prompt_step_for_key.
// traceability: untraced - FNA-01, FNA-02 (#253) empty, unmatched, single-match caret-equal wrap, 10,000 exact-cap, and 10,001 capped-total queries keep the prompt and query open and match Enter and Up twins; post-v1 roadmap slice outside features.yaml.
#[test]
fn fna_02_empty_missing_capped_and_wrap() {
    assert_empty_and_unmatched_aliases();
    assert_single_and_capped_aliases();
}

fn assert_owned_find_ignored_keys_and_dirty_preservation() {
    let (mut app, _dir) = two_dirty_unicode_tabs();
    open_find_with_query(&mut app, "fox");
    let before = non_caret_state(&app);
    assert!(!before.tabs[0].5 && !before.tabs[1].5);
    assert_eq!(before.tabs[0].7, (Some(1), Some(6)));
    assert_eq!(before.tabs[1].7, (Some(0), Some(3)));
    assert!(!before.tabs[0].8.applied().is_empty());
    assert!(!before.tabs[0].8.redoable().is_empty());

    for ignored in [
        "left", "right", "tab", "pageup", "page-up", "f1", "ctrl+f", "ctrl+s", "ctrl+q",
    ] {
        app.handle_key(ignored);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, 2),
            "ignored key {ignored} while Find owns input must not jump to later match"
        );
        assert_eq!(app.find_query.as_deref(), Some("fox"));
        assert_eq!(app.find_notice, None);
        assert_eq!(non_caret_state(&app), before);
        assert_eq!(
            find::prompt_step_for_key(ignored, "fox"),
            FindStep::Ignore,
            "{ignored} must remain FindStep::Ignore"
        );
    }

    let mut expected_after_jump = before;
    expected_after_jump.tabs[0].7 = (None, None);

    press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!((app.cursor_row, app.cursor_col), (2, "gamma ".len()));
    assert_eq!(app.find_notice.as_deref(), Some("Match 2 of 2"));
    assert_eq!(non_caret_state(&app), expected_after_jump);

    press_decoded(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!((app.cursor_row, app.cursor_col), (0, "alpha ".len()));
    assert_eq!(app.find_notice.as_deref(), Some("Match 1 of 2"));
    assert_eq!(non_caret_state(&app), expected_after_jump);
}

fn assert_absent_and_shielded_find_routes() {
    let (mut closed, _dir) = two_dirty_unicode_tabs();
    closed.cursor_row = 0;
    closed.cursor_col = 2;
    let before_closed = non_caret_state(&closed);
    assert!(closed.find_query.is_none());
    press_decoded(&mut closed, KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(closed.cursor_row, 1);
    assert!(closed.find_query.is_none());
    press_decoded(&mut closed, KeyCode::Enter, KeyModifiers::SHIFT);
    assert!(closed.find_query.is_none());
    assert_eq!(
        closed.document_bytes(),
        before_closed.tabs[0].3,
        "Shift+Enter with Find absent must not mutate document bytes"
    );

    let shields: [fn(&mut EditorApp); 6] = [
        |app| app.open_command_palette(),
        |app| app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt),
        |app| app.save_as_destination = Some("dest.md".to_owned()),
        |app| app.export_prompt = Some((ExportFormat::Pdf, "out.pdf".to_owned())),
        |app| app.tabs.open_prompt = Some("next.md".to_owned()),
        |app| app.intent_input_active = true,
    ];
    for (idx, activate_shield) in shields.into_iter().enumerate() {
        let (mut app, _d) = two_dirty_unicode_tabs();
        open_find_with_query(&mut app, "fox");
        activate_shield(&mut app);
        press_decoded(&mut app, KeyCode::Down, KeyModifiers::NONE);
        press_decoded(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            (1, 2),
            "shield {idx} must prevent Find Down/Shift+Enter from jumping caret"
        );
        assert_eq!(app.find_query.as_deref(), Some("fox"));
        assert_eq!(app.find_notice, None);
    }
}

// mutant: M4 map unrelated "left" | "tab" => FindStep::Confirm in crates/editxr-core/src/find.rs::prompt_step_for_key.
// traceability: untraced - FNA-03 (#253) Down and Shift+Enter preserve dirty document bytes, revision, saved_revision, full undo/redo history, selection, clipboard, and tabs; unrelated keys stay ignored in Find; absent and higher-priority shielded Find routes remain unchanged; post-v1 roadmap slice outside features.yaml.
#[test]
fn fna_03_owner_and_document_state() {
    assert_owned_find_ignored_keys_and_dirty_preservation();
    assert_absent_and_shielded_find_routes();
}
