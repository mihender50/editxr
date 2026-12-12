//! `OBC-01..03`: `Ctrl+[` cancels the Open document destination prompt like `Esc`.

use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, DocumentKey, ExitPhase, PathKey};
use editxr_document::{BufferRevision, History};

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::super::{loop_step, EditorApp, Frame, Screen};
use super::MAX_OPEN_PATH_BYTES;

fn send_event_via_loop_step(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let decoded = editxr_terminal::decode_event(&event).unwrap_or_else(|| {
        panic!("decode_event produced no event for {code:?} {modifiers:?} {kind:?}")
    });
    let InputEvent::Key(ref name) = decoded else {
        panic!("expected InputEvent::Key, got {decoded:?}");
    };
    let name = name.clone();
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending.take()),
    )
    .expect("loop_step succeeds");
    name
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    send_event_via_loop_step(app, code, modifiers, KeyEventKind::Press)
}

fn repeat_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    send_event_via_loop_step(app, code, modifiers, KeyEventKind::Repeat)
}

fn type_decoded(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        press_decoded(app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
}

fn open_prompt_via_palette(app: &mut EditorApp) {
    press_decoded(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    app.command_palette.set_query("open document");
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

fn open_doc_via_palette(app: &mut EditorApp, path: &Path) {
    open_prompt_via_palette(app);
    type_decoded(app, path.to_str().unwrap());
    press_decoded(app, KeyCode::Enter, KeyModifiers::NONE);
}

type TabSnapshot = (
    Option<DocumentKey>,
    Option<PathKey>,
    PathBuf,
    Vec<u8>,
    Vec<u8>,
    bool,
    (BufferRevision, BufferRevision),
    (usize, usize),
    (Option<usize>, Option<usize>),
    (usize, bool),
    History,
);

#[derive(Debug, PartialEq, Eq)]
struct FullAppSnapshot {
    tabs: Vec<TabSnapshot>,
    active_tab: usize,
    parked_count: usize,
    tab_generation: u64,
    open_prompt: Option<String>,
    notification: Option<String>,
    clipboard: Option<String>,
    viewport: (u16, u16),
    modal_mode: Mode,
    modal_has_pending: bool,
    readonly: bool,
    image_modal_and_pending: (bool, bool),
}

fn capture_snapshot(app: &EditorApp) -> FullAppSnapshot {
    let tabs = (0..=app.tabs.parked.len())
        .map(|idx| {
            let tab = app.tab_at(idx).expect("tab exists at index");
            let resolved = tab.session.resolved_path().to_path_buf();
            let disk = std::fs::read(&resolved).expect("tab fixture file readable");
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
                (tab.cursor_row, tab.cursor_col),
                (tab.selection_anchor_row, tab.selection_anchor_col),
                (tab.scroll_offset, tab.user_scrolled),
                tab.editor_state.document.history().clone(),
            )
        })
        .collect();
    FullAppSnapshot {
        tabs,
        active_tab: app.tabs.active,
        parked_count: app.tabs.parked.len(),
        tab_generation: app.tabs.generation,
        open_prompt: app.tabs.open_prompt.clone(),
        notification: app.notification.clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        viewport: app.viewport,
        modal_mode: app.modal_editing.mode,
        modal_has_pending: app.modal_editing.pending.is_some(),
        readonly: app.readonly,
        image_modal_and_pending: (app.image_generation.modal(), app.image_generation.pending()),
    }
}

fn assert_twin_parity(cb_snap: &FullAppSnapshot, esc_snap: &FullAppSnapshot) {
    assert_eq!(cb_snap.active_tab, esc_snap.active_tab);
    assert_eq!(cb_snap.parked_count, esc_snap.parked_count);
    assert_eq!(cb_snap.tab_generation, esc_snap.tab_generation);
    assert_eq!(cb_snap.open_prompt, esc_snap.open_prompt);
    assert_eq!(cb_snap.notification, esc_snap.notification);
    assert_eq!(cb_snap.clipboard, esc_snap.clipboard);
    assert_eq!(cb_snap.viewport, esc_snap.viewport);
    assert_eq!(cb_snap.modal_mode, esc_snap.modal_mode);
    assert_eq!(cb_snap.modal_has_pending, esc_snap.modal_has_pending);
    assert_eq!(cb_snap.readonly, esc_snap.readonly);
    assert_eq!(
        cb_snap.image_modal_and_pending,
        esc_snap.image_modal_and_pending
    );
    assert_eq!(cb_snap.tabs.len(), esc_snap.tabs.len());
    for (cb_tab, esc_tab) in cb_snap.tabs.iter().zip(esc_snap.tabs.iter()) {
        assert_eq!(
            cb_tab.0.map(|key| key.open_generation),
            esc_tab.0.map(|key| key.open_generation)
        );
        assert_eq!(cb_tab.3, esc_tab.3);
        assert_eq!(cb_tab.4, esc_tab.4);
        assert_eq!(cb_tab.5, esc_tab.5);
        assert_eq!(cb_tab.6, esc_tab.6);
        assert_eq!(cb_tab.7, esc_tab.7);
        assert_eq!(cb_tab.8, esc_tab.8);
        assert_eq!(cb_tab.9, esc_tab.9);
        assert_eq!(cb_tab.10, esc_tab.10);
    }
}

fn two_dirty_tabs() -> (EditorApp, crate::testutil::ScratchDir, PathBuf, PathBuf) {
    let (mut app, dir) = create_test_app("Alpha e\u{0301}cole\nrow two\nrow three\n");
    let a = app.session.resolved_path().to_path_buf();

    let b_raw = dir.write("b-漢字.md", "Beta 漢字\nsecond row\nthird row\n".as_bytes());
    open_doc_via_palette(&mut app, &b_raw);
    let b = std::fs::canonicalize(&b_raw).unwrap();
    app.handle_key("b");
    app.scroll_offset = 1;

    app.handle_key("alt+1");
    app.handle_key("a");
    app.handle_key("!");
    app.handle_key("ctrl+z");
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    app.clipboard
        .set_internal_buffer("seeded-open-doc-clipboard-文");
    assert_eq!(
        (app.tabs.active, app.session.resolved_path()),
        (0, a.as_path())
    );
    (app, dir, a, b)
}

fn assert_closed_and_modal_routes(cb_app: &mut EditorApp) {
    let closed_snap = capture_snapshot(cb_app);
    assert!(!cb_app.try_open_document_key("ctrl+["));
    assert_eq!(capture_snapshot(cb_app), closed_snap);

    let (mut modal_app, _modal_dir) = create_test_app("first line\nsecond line\n");
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    open_prompt_via_palette(&mut modal_app);
    press_decoded(&mut modal_app, KeyCode::Esc, KeyModifiers::NONE);
    let modal_baseline = capture_snapshot(&modal_app);
    assert_eq!(modal_baseline.modal_mode, Mode::Disabled);
    press_decoded(&mut modal_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(capture_snapshot(&modal_app), modal_baseline);

    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    modal_app.handle_key("i");
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    press_decoded(&mut modal_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    assert!(modal_app.tabs.open_prompt.is_none());
}

fn assert_shielded_and_retained_controls(cb_app: &mut EditorApp, third_raw: &Path) {
    let third_canon = std::fs::canonicalize(third_raw).unwrap();

    open_prompt_via_palette(cb_app);
    type_decoded(cb_app, "notes/");
    press_decoded(cb_app, KeyCode::Char('['), KeyModifiers::NONE);
    repeat_decoded(cb_app, KeyCode::Char('['), KeyModifiers::NONE);
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some("notes/[["));

    let max_buf = "x".repeat(MAX_OPEN_PATH_BYTES);
    cb_app.tabs.open_prompt = Some(max_buf.clone());
    press_decoded(cb_app, KeyCode::Char('['), KeyModifiers::NONE);
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some(max_buf.as_str()));

    cb_app.tabs.open_prompt = Some("notes/[1]".to_owned());
    press_decoded(cb_app, KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some("notes/[1"));

    cb_app.open_command_palette();
    assert!(cb_app.command_palette.is_open());
    press_decoded(cb_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(!cb_app.command_palette.is_open()); // palette cancellation shields Open Document
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some("notes/[1"));
    cb_app.command_palette.close();

    cb_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_decoded(cb_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(cb_app.exit_phase, ExitPhase::Editing);
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some("notes/[1"));
    cb_app.exit_phase = ExitPhase::Editing;

    press_decoded(
        cb_app,
        KeyCode::Esc,
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    assert_eq!(cb_app.notification.as_deref(), Some("No agents running"));
    assert_eq!(cb_app.tabs.open_prompt.as_deref(), Some("notes/[1"));

    press_decoded(cb_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert!(cb_app.tabs.open_prompt.is_none());
    assert_eq!(cb_app.notification.as_deref(), Some("Open cancelled"));

    for (key, label) in [('g', "ctrl-g"), ('c', "ctrl-c")] {
        open_prompt_via_palette(cb_app);
        type_decoded(cb_app, label);
        press_decoded(cb_app, KeyCode::Char(key), KeyModifiers::CONTROL);
        assert_eq!(
            (cb_app.tabs.open_prompt.clone(), cb_app.notification.clone()),
            (None, Some("Open cancelled".to_owned()))
        );
    }

    open_prompt_via_palette(cb_app);
    cb_app.tabs.open_prompt = Some(third_raw.to_string_lossy().into_owned());
    press_decoded(cb_app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(cb_app.tabs.open_prompt.is_none());
    assert_eq!(
        (
            cb_app.tabs.active,
            cb_app.tabs.parked.len(),
            cb_app.session.resolved_path()
        ),
        (2, 2, third_canon.as_path())
    );
}

// mutant: M1 omit "ctrl+[" from EditorApp::handle_open_document_key cancel alias arm in crates/editxr-app/src/editor/tab_state.rs; M3 consume "ctrl+[" in handle_open_document_key while leaving tabs.open_prompt active.
// traceability: untraced - OBC-01 (#674) decoded Ctrl+[ Press and Repeat cancel the Open document prompt with full Esc parity across empty, Unicode, max-length, and readable-file paths while Release decodes to None; post-v1 #674 slice outside features.yaml.
#[test]
fn obc_01_alias_matches_escape() {
    let release_event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Release,
    ));
    assert_eq!(editxr_terminal::decode_event(&release_event), None);

    let (mut app, dir, a, b) = two_dirty_tabs();
    let third_raw = dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());

    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "draft-文.md");
    assert_eq!(
        press_decoded(&mut app, KeyCode::Esc, KeyModifiers::NONE),
        "esc"
    );
    let esc_state = (app.tabs.open_prompt.clone(), app.notification.clone());
    assert_eq!(esc_state, (None, Some("Open cancelled".to_owned())));

    open_prompt_via_palette(&mut app);
    assert_eq!(app.tabs.open_prompt.as_deref(), Some(""));
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL),
        "ctrl+["
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state,
        "empty Open document prompt must close with Esc parity on Ctrl+[ Press"
    );

    open_prompt_via_palette(&mut app);
    type_decoded(&mut app, "dir/cafe\u{0301}-漢字x");
    press_decoded(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    type_decoded(&mut app, ".md");
    assert_eq!(
        app.tabs.open_prompt.as_deref(),
        Some("dir/cafe\u{0301}-漢字.md")
    );
    press_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state,
        "nonempty Unicode Open document prompt must close with Esc parity on Ctrl+[ Press"
    );

    open_prompt_via_palette(&mut app);
    app.tabs.open_prompt = Some(third_raw.to_string_lossy().into_owned());
    let gen_before = app.tabs.generation;
    assert_eq!(
        repeat_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL),
        "ctrl+["
    );
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state,
        "Open document prompt holding a readable path must close on Ctrl+[ Repeat"
    );
    assert_eq!(
        (
            app.tabs.active,
            app.tabs.parked.len(),
            app.tabs.generation,
            app.session.resolved_path()
        ),
        (0, 1, gen_before, a.as_path())
    );

    open_prompt_via_palette(&mut app);
    app.tabs.open_prompt = Some(b.to_string_lossy().into_owned());
    press_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );
    assert_eq!(
        (
            app.tabs.active,
            app.tabs.parked.len(),
            app.tabs.generation,
            app.session.resolved_path()
        ),
        (0, 1, gen_before, a.as_path())
    );

    open_prompt_via_palette(&mut app);
    app.tabs.open_prompt = Some("p".repeat(MAX_OPEN_PATH_BYTES));
    press_decoded(&mut app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(
        (app.tabs.open_prompt.clone(), app.notification.clone()),
        esc_state
    );
}

// mutant: M2 handle "ctrl+[" in EditorApp::handle_open_document_key as confirm/enter instead of cancel; M4 treat printable "[" in handle_open_document_key as cancel.
// traceability: untraced - OBC-02, OBC-03 (#674) Ctrl+[ matches Esc across full app state without opening/mutating files, printable "[" edits open_prompt normally, closed-owner modal Ctrl+[ routes to Normal mode, higher-priority owners shield open_prompt, and retained Enter/Ctrl+G/Ctrl+C/navigation controls remain intact; post-v1 #674 slice outside features.yaml.
#[test]
fn obc_02_owner_controls_and_state() {
    let (mut esc_app, esc_dir, esc_a, _esc_b) = two_dirty_tabs();
    let (mut cb_app, cb_dir, cb_a, cb_b) = two_dirty_tabs();
    let esc_third = esc_dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());
    let cb_third = cb_dir.write("third-文.md", "Gamma 文\nrow two\n".as_bytes());
    let cb_third_disk_before = std::fs::read(&cb_third).unwrap();

    for app in [&mut esc_app, &mut cb_app] {
        open_prompt_via_palette(app);
        press_decoded(app, KeyCode::Esc, KeyModifiers::NONE);
    }

    open_prompt_via_palette(&mut esc_app);
    esc_app.tabs.open_prompt = Some(esc_third.to_string_lossy().into_owned());
    press_decoded(&mut esc_app, KeyCode::Esc, KeyModifiers::NONE);

    open_prompt_via_palette(&mut cb_app);
    press_decoded(&mut cb_app, KeyCode::Esc, KeyModifiers::NONE);
    let cb_initial_snap = capture_snapshot(&cb_app);

    open_prompt_via_palette(&mut cb_app);
    cb_app.tabs.open_prompt = Some(cb_third.to_string_lossy().into_owned());
    press_decoded(&mut cb_app, KeyCode::Char('['), KeyModifiers::CONTROL);

    assert!(cb_app.tabs.open_prompt.is_none());
    assert_eq!(cb_app.notification.as_deref(), Some("Open cancelled"));
    assert_eq!(capture_snapshot(&cb_app), cb_initial_snap);
    assert_eq!(
        (cb_app.tabs.active, cb_app.session.resolved_path()),
        (0, cb_a.as_path())
    );
    assert_eq!(
        (esc_app.tabs.active, esc_app.session.resolved_path()),
        (0, esc_a.as_path())
    );
    assert_twin_parity(&capture_snapshot(&cb_app), &capture_snapshot(&esc_app));
    assert_eq!(std::fs::read(&cb_third).unwrap(), cb_third_disk_before);

    let cb_before = capture_snapshot(&cb_app);
    open_prompt_via_palette(&mut cb_app);
    cb_app.tabs.open_prompt = Some(cb_b.to_string_lossy().into_owned());
    repeat_decoded(&mut cb_app, KeyCode::Char('['), KeyModifiers::CONTROL);
    assert_eq!(capture_snapshot(&cb_app), cb_before);

    let rev_before = cb_app.editor_state.document.revision();
    let bytes_before = cb_app.document_bytes();
    press_decoded(&mut cb_app, KeyCode::Char('y'), KeyModifiers::CONTROL);
    assert!(cb_app.editor_state.document.revision() > rev_before);
    press_decoded(&mut cb_app, KeyCode::Char('z'), KeyModifiers::CONTROL);
    assert_eq!(cb_app.document_bytes(), bytes_before);

    assert_closed_and_modal_routes(&mut cb_app);
    assert_shielded_and_retained_controls(&mut cb_app, &cb_third);
}
