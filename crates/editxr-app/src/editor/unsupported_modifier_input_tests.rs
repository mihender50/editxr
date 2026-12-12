//! R1190-253-UMR-03 (`r1190-253-terminal-unsupported-modifier-refusal`):
//! When unsupported-modifier keyboard events (`SUPER`, `HYPER`, `META`, or raw
//! modifier bits outside `CONTROL | ALT | SHIFT`) enter the ordinary editor
//! event path (`decode_event` -> `loop_step`), they do not request quit,
//! insert text, copy/cut, save, move consent focus, or authorize a consent
//! action; supported controls still execute through that same path.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_document::History;
use editxr_imagegen::provider::GeneratedImage;
use editxr_imagegen::worker::{EditorImageWorker, StubCredential};
use editxr_imagegen::{CancelFlag, ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{loop_step, paint_admitted_frame, EditorApp, Screen};

#[derive(Debug, Clone, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll_offset: usize,
    hscroll: usize,
    history: History,
    clipboard: Option<String>,
    exit_phase: ExitPhase,
    parked_tabs: usize,
    closed_tabs: usize,
    resolved_path: PathBuf,
    document_key: Option<editxr_core::state::DocumentKey>,
}

fn capture_snapshot(app: &EditorApp) -> EditorSnapshot {
    let revision = app.editor_state.document.revision().get();
    let saved_revision = app.editor_state.document.saved_revision().get();
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll_offset: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        history: app.editor_state.document.history().clone(),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        exit_phase: app.exit_phase,
        parked_tabs: app.tabs.parked.len(),
        closed_tabs: app.tabs.closed.len(),
        resolved_path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
    }
}

fn step_terminal_key(
    app: &mut EditorApp,
    screen: &mut Screen,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> Option<InputEvent> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let decoded = decode_event(&event);
    let mut once = Some(decoded.clone());
    loop_step(app, screen, (80, 24), &mut |_| Ok(()), &mut |_| {
        Ok(once.take().flatten())
    })
    .expect("loop_step through editor path");
    decoded
}

fn dirty_unicode_app() -> (EditorApp, crate::testutil::ScratchDir, Screen) {
    let initial = "αβγ 👩\u{200d}💻 line0\r\n  界e\u{301} line1\nthird line\n";
    let (mut app, dir) = create_test_app(initial);
    let mut screen = Screen::default();
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(7);
    app.scroll_offset = 1;
    app.handle_key("ctrl+c");
    paint_admitted_frame(&mut app, &mut screen, (80, 24), true, &mut |_| Ok(())).unwrap();
    (app, dir, screen)
}

struct StubProvider {
    calls: Arc<AtomicUsize>,
}

impl ImageProvider for StubProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ImageError::Cancelled)
    }
}

fn consent_has_focus(app: &EditorApp, expected_pill: &str) -> bool {
    app.image_generation
        .lines(80)
        .is_some_and(|lines| lines.iter().any(|l| l.contains(expected_pill)))
}

fn assert_quit_save_copy_cut_and_edit_refused() {
    let (mut app, _dir, mut screen) = dirty_unicode_app();
    let disk_before = std::fs::read(app.session.resolved_path()).expect("disk bytes before");
    let snap_before = capture_snapshot(&app);

    // 1. Ctrl+Super+Q (Press and Repeat) must not open the dirty-exit prompt.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let decoded = step_terminal_key(
            &mut app,
            &mut screen,
            KeyCode::Char('q'),
            KeyModifiers::CONTROL | KeyModifiers::SUPER,
            kind,
        );
        assert_eq!(
            app.exit_phase,
            ExitPhase::Editing,
            "no-dirty-exit: Ctrl+Super+Q ({kind:?}) must keep exit_phase in Editing"
        );
        assert_eq!(decoded, None);
        assert_eq!(capture_snapshot(&app), snap_before);
    }

    // 2. Super+X, Meta+C, Hyper+V, Ctrl+Super+C, Ctrl+Meta+X, Ctrl+Hyper+S must not insert, copy, cut, or save.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (code, mods) in [
            (KeyCode::Char('x'), KeyModifiers::SUPER),
            (
                KeyCode::Char('X'),
                KeyModifiers::SUPER | KeyModifiers::SHIFT,
            ),
            (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL | KeyModifiers::SUPER,
            ),
            (
                KeyCode::Char('x'),
                KeyModifiers::CONTROL | KeyModifiers::META,
            ),
            (
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::HYPER,
            ),
            (
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::from_bits_retain(0b0100_0000),
            ),
        ] {
            let decoded = step_terminal_key(&mut app, &mut screen, code, mods, kind);
            assert_eq!(
                app.document_bytes(),
                snap_before.bytes,
                "no-edit/focus: {code:?} with {mods:?} ({kind:?}) must not insert, cut, or mutate document bytes"
            );
            assert_eq!(decoded, None);
            assert_eq!(capture_snapshot(&app), snap_before);
            assert_eq!(
                std::fs::read(app.session.resolved_path()).expect("disk bytes"),
                disk_before,
                "unsupported chord {code:?} {mods:?} must not save to disk"
            );
        }
    }

    // 3. Supported Ctrl+Q without Super opens the ordinary dirty-exit prompt through the same route.
    let decoded_quit = step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Char('q'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert_eq!(decoded_quit, Some(InputEvent::Key("ctrl+q".to_owned())));
    assert_eq!(
        app.exit_phase,
        ExitPhase::DirtyExit(DirtyExit::Prompt),
        "supported Ctrl+Q without Super must open the ordinary dirty-exit prompt"
    );

    // Supported Esc cancels DirtyExit back to Editing, and supported 'x' inserts 'x'.
    step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.exit_phase, ExitPhase::Editing);
    app.clear_selection();
    let rev_before_insert = app.editor_state.document.revision();
    step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(app.editor_state.document.revision() > rev_before_insert);
}

fn assert_armed_consent_focus_and_authorization_refused() {
    let (mut app, _dir, mut screen) = dirty_unicode_app();
    let calls = Arc::new(AtomicUsize::new(0));
    app.image_generation
        .set_worker_for_test(EditorImageWorker::recording_stub(
            Arc::new(StubProvider {
                calls: Arc::clone(&calls),
            }),
            Arc::new(|| Ok(StubCredential::Ready)),
        ));
    app.start_image_generation();
    for key in ["c", "a", "t", "enter"] {
        app.handle_key(key);
    }
    paint_admitted_frame(&mut app, &mut screen, (80, 24), true, &mut |_| Ok(())).unwrap();
    app.flush_input_before_read = false;
    app.image_generation.arm();
    assert!(
        consent_has_focus(&app, "[ Deny ]"),
        "precondition: armed image consent starts on [ Deny ]"
    );
    let snap_before = capture_snapshot(&app);

    // Meta+Tab, Super+Tab, Super+Shift+BackTab, Super+Enter, and Meta+Y must not move focus or authorize.
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (code, mods) in [
            (KeyCode::Tab, KeyModifiers::META),
            (KeyCode::Tab, KeyModifiers::SUPER),
            (KeyCode::BackTab, KeyModifiers::SUPER | KeyModifiers::SHIFT),
            (KeyCode::Right, KeyModifiers::HYPER),
            (KeyCode::Enter, KeyModifiers::SUPER),
            (KeyCode::Char('y'), KeyModifiers::META),
        ] {
            let decoded = step_terminal_key(&mut app, &mut screen, code, mods, kind);
            assert!(
                consent_has_focus(&app, "[ Deny ]"),
                "no-edit/focus: {code:?} with {mods:?} ({kind:?}) must keep consent focus on [ Deny ]"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            assert_eq!(decoded, None);
            assert_eq!(capture_snapshot(&app), snap_before);
        }
    }

    // Supported Tab moves focus to [ Allow ], and Super+Enter on [ Allow ] still cannot authorize.
    let decoded_tab = step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Tab,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(decoded_tab, Some(InputEvent::Key("tab".to_owned())));
    assert!(
        consent_has_focus(&app, "[ Allow ]"),
        "supported Tab must move armed consent focus to [ Allow ]"
    );
    step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Enter,
        KeyModifiers::SUPER,
        KeyEventKind::Press,
    );
    assert!(
        app.image_generation.modal() && consent_has_focus(&app, "[ Allow ]"),
        "no-edit/focus: Super+Enter on [ Allow ] must not authorize image generation"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Visual transformation consent_preview: Super+Y and Ctrl+Meta+C cannot commit or reject.
    step_terminal_key(
        &mut app,
        &mut screen,
        KeyCode::Esc,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert!(!app.image_generation.modal());
    app.submit_intent_prompt("make heading".to_owned());
    assert!(
        app.consent_preview.is_some(),
        "precondition: submit_intent_prompt('make heading') must stage consent_preview"
    );
    app.flush_input_before_read = false;
    let preview_snap = capture_snapshot(&app);
    for (code, mods) in [
        (KeyCode::Char('y'), KeyModifiers::SUPER),
        (KeyCode::Char('n'), KeyModifiers::META),
        (
            KeyCode::Char('c'),
            KeyModifiers::CONTROL | KeyModifiers::SUPER,
        ),
    ] {
        step_terminal_key(&mut app, &mut screen, code, mods, KeyEventKind::Press);
        assert!(
            app.consent_preview.is_some(),
            "no-edit/focus: {code:?} {mods:?} must not commit or dismiss consent_preview"
        );
        assert_eq!(capture_snapshot(&app), preview_snap);
    }
}

// mutant: crates/editxr-terminal/src/input.rs::canonical_key (M2 guarding only pure unsupported modifiers and accepting CONTROL|SUPER fails the no-dirty-exit assertion; M4 stripping unsupported modifiers before validation fails the no-edit/focus assertion).
// traceability: untraced - R1190-253-UMR-03 (#253) unsupported-modifier events entering the ordinary editor event path cannot request quit, insert text, copy/cut, save, move consent focus, or authorize an action, while supported controls execute normally.
#[test]
fn umr_03_editor_events_cannot_quit_edit_or_confirm() {
    assert_quit_save_copy_cut_and_edit_refused();
    assert_armed_consent_focus_and_authorization_refused();
}
