//! R1077-471-IPCC: Ctrl+C cancels the Generate Image prompt like Esc without opening consent.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::*;

struct RecordingProvider {
    calls: Arc<AtomicUsize>,
}

fn stub_generated_image() -> GeneratedImage {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    bytes.extend_from_slice(&1_u32.to_be_bytes());
    let info = editxr_imagegen::image_check::inspect(&bytes).expect("valid stub PNG");
    GeneratedImage {
        bytes,
        info,
        model_version: None,
    }
}

impl ImageProvider for RecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(stub_generated_image())
    }
}

fn stub_app(
    initial: &str,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir) = create_test_app(initial);
    let calls = Arc::new(AtomicUsize::new(0));
    let lookups = Arc::new(AtomicUsize::new(0));
    let lookup_count = Arc::clone(&lookups);
    app.image_generation.worker = EditorImageWorker::recording_stub(
        Arc::new(RecordingProvider {
            calls: Arc::clone(&calls),
        }),
        Arc::new(move || {
            lookup_count.fetch_add(1, Ordering::SeqCst);
            Ok(StubCredential::Ready)
        }),
    );
    (app, dir, calls, lookups)
}

fn decoded_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded key event, got {other:?}"),
    }
}

fn decoded_ctrl_c(kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+c", "Ctrl+C must decode to canonical ctrl+c");
    key
}

fn decoded_esc() -> String {
    let key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "esc", "Esc must decode to canonical esc");
    key
}

fn open_prompt_via_palette(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty via command palette"
    );
    app.notification = None;
}

fn type_text(app: &mut EditorApp, text: &str) {
    for ch in text.chars() {
        if ch == ' ' {
            app.handle_key("space");
        } else {
            app.handle_key(&ch.to_string());
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    clipboard_internal: Option<String>,
    pending_graphics: Vec<u8>,
    notification: Option<String>,
    modal_open: bool,
    prompt_caret: Option<usize>,
    flush_input: bool,
}

fn snapshot(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        clipboard_internal: app.clipboard.internal_buffer().map(str::to_owned),
        pending_graphics: app.pending_graphics.clone(),
        notification: app.notification.clone(),
        modal_open: app.image_generation.modal(),
        prompt_caret: app.image_generation.prompt_caret,
        flush_input: app.flush_input_before_read,
    }
}

// traceability: untraced - R1077-471-IPCC-01 (#471) decoded Ctrl+C (Press and Repeat, with Release ignored) cancels the visible Generate Image prompt like Esc/Ctrl+G across empty, ASCII, and Unicode mid-caret prompts.
// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key: omit "ctrl+c" from the cancel arm so Ctrl+C leaves Phase::Prompt open and prompt_caret set.
#[test]
fn r1077_471_ipcc_01_ctrl_c_cancels_prompt_and_clears_caret_like_esc() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "Ctrl+C Release must be ignored by terminal event decoding"
    );

    let cases: [(&str, usize, KeyEventKind); 3] = [
        ("", 0, KeyEventKind::Press),
        ("make a blue bird", 4, KeyEventKind::Press),
        ("cafe\u{301} 界 bird", 5, KeyEventKind::Repeat),
    ];

    for (prompt_text, left_steps, kind) in cases {
        let (mut ctrl_c_app, _dir_c, calls_c, lookups_c) = stub_app("alpha\nbeta\ngamma\n");
        let (mut esc_app, _dir_e, calls_e, lookups_e) = stub_app("alpha\nbeta\ngamma\n");

        open_prompt_via_palette(&mut ctrl_c_app);
        open_prompt_via_palette(&mut esc_app);
        type_text(&mut ctrl_c_app, prompt_text);
        type_text(&mut esc_app, prompt_text);
        for _ in 0..left_steps {
            ctrl_c_app.handle_key("left");
            esc_app.handle_key("left");
        }
        if left_steps > 0 {
            assert!(
                ctrl_c_app.image_generation.prompt_caret.is_some(),
                "mid-prompt caret must be active before Ctrl+C cancellation"
            );
            assert_eq!(
                ctrl_c_app.image_generation.prompt_caret,
                esc_app.image_generation.prompt_caret
            );
        }

        let ctrl_c = decoded_ctrl_c(kind);
        let esc = decoded_esc();
        ctrl_c_app.handle_key(&ctrl_c);
        esc_app.handle_key(&esc);

        assert!(
            matches!(ctrl_c_app.image_generation.phase, Phase::Idle),
            "Ctrl+C must leave Phase::Prompt and return to Phase::Idle (case {prompt_text:?})"
        );
        assert_eq!(
            ctrl_c_app.image_generation.prompt_caret, None,
            "Ctrl+C must clear prompt-only caret state (case {prompt_text:?})"
        );
        assert_eq!(
            snapshot(&ctrl_c_app),
            snapshot(&esc_app),
            "Ctrl+C cancellation state must match Esc twin (case {prompt_text:?})"
        );
        assert_eq!(calls_c.load(Ordering::SeqCst), 0);
        assert_eq!(lookups_c.load(Ordering::SeqCst), 0);
        assert_eq!(calls_e.load(Ordering::SeqCst), 0);
        assert_eq!(lookups_e.load(Ordering::SeqCst), 0);
        assert!(!ctrl_c_app.image_generation.worker.occupied());

        // Reopening after Ctrl+C cancellation starts with an empty prompt and cleared caret.
        open_prompt_via_palette(&mut ctrl_c_app);
        assert_eq!(ctrl_c_app.image_generation.prompt_caret, None);
        ctrl_c_app.handle_key(&esc);
    }
}

// traceability: untraced - R1077-471-IPCC-02 (#471) Ctrl+C cancellation never opens Phase::Consent, invokes a provider, or mutates document bytes, revision, dirty state, caret, selection, clipboard, or undo/redo history.
// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key: route "ctrl+c" into the Enter/Phase::Consent branch instead of cancelling directly to Phase::Idle.
#[test]
fn r1077_471_ipcc_02_ctrl_c_cancel_never_opens_consent_or_mutates_state() {
    let (mut app, _dir, calls, lookups) = stub_app("first line\nsecond line\nthird line\n");
    app.handle_key("x");
    app.handle_key("y");
    app.apply_history(HistoryIntent::Undo);
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("shift+right");
    app.clipboard.set_internal_buffer("sentinel-clipboard");
    app.pending_graphics.clear();
    app.notification = None;

    let before = snapshot(&app);
    assert!(
        before.dirty,
        "expected dirty document state before opening prompt"
    );
    assert!(before.undo_depth > 0, "expected active undo history");
    assert!(before.redo_depth > 0, "expected active redo history");
    assert!(
        before.selection.0.is_some() && before.selection.1.is_some(),
        "expected active selection before opening prompt"
    );
    assert_eq!(
        before.clipboard_internal.as_deref(),
        Some("sentinel-clipboard")
    );

    open_prompt_via_palette(&mut app);
    type_text(&mut app, "sunset over alpine mountains");
    for _ in 0..6 {
        app.handle_key("left");
    }
    assert!(app.image_generation.prompt_caret.is_some());

    let ctrl_c = decoded_ctrl_c(KeyEventKind::Press);
    app.handle_key(&ctrl_c);

    assert!(
        !matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Ctrl+C must never open Phase::Consent"
    );
    assert!(
        matches!(app.image_generation.phase, Phase::Idle),
        "Ctrl+C must cancel directly to Phase::Idle"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "provider must not be called on Ctrl+C cancel"
    );
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        0,
        "credentials must not be looked up on Ctrl+C cancel"
    );
    assert!(
        !app.image_generation.worker.occupied(),
        "worker must not start on Ctrl+C cancel"
    );
    assert_eq!(
        snapshot(&app),
        before,
        "Ctrl+C cancellation must preserve document bytes, revision, dirty state, caret, selection, clipboard, history, and notices"
    );
}

// traceability: untraced - R1077-471-IPCC-03 (#471) ordinary printable "c" inserts into the open Generate Image prompt at the prompt caret, and closed-prompt Ctrl+C preserves normal editor copy behavior.
// mutant: crates/editxr-app/src/editor/image_generation.rs::EditorApp::generation_prompt_key: include printable "c" in the cancel arm so typing "c" cancels the open Generate Image prompt.
#[test]
fn r1077_471_ipcc_03_printable_c_and_closed_prompt_ctrl_c_copy_preserved() {
    // 1. Open Generate Image prompt: decoded printable 'c' inserts at the prompt caret instead of cancelling.
    let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n");
    open_prompt_via_palette(&mut app);
    type_text(&mut app, "abde");
    app.handle_key("left");
    app.handle_key("left");
    assert_eq!(app.image_generation.prompt_caret, Some(2));

    let printable_c = decoded_key(KeyCode::Char('c'), KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(printable_c, "c");
    app.handle_key(&printable_c);

    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p == "abcde"),
        "printable 'c' must insert at the mid-prompt caret without cancelling"
    );
    assert_eq!(
        app.image_generation.prompt_caret,
        Some(3),
        "prompt caret must advance by one byte after inserting 'c'"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // 2. Closed prompt (Phase::Idle) with an active document selection: decoded Ctrl+C copies the selection.
    let (mut copy_app, _dir_copy, calls_copy, lookups_copy) = stub_app("cobalt sky\nsecond line\n");
    copy_app.clipboard.set_internal_buffer("before-copy");
    for _ in 0..6 {
        copy_app.handle_key("shift+right");
    }
    let before_doc = copy_app.document_bytes();
    let before_rev = copy_app.editor_state.document.revision();

    let ctrl_c = decoded_ctrl_c(KeyEventKind::Press);
    assert!(
        !copy_app.try_image_generation_key(&ctrl_c),
        "closed Generate Image phase must not consume Ctrl+C"
    );
    copy_app.handle_key(&ctrl_c);

    assert!(matches!(copy_app.image_generation.phase, Phase::Idle));
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("cobalt"),
        "closed-prompt Ctrl+C must copy the active selection into the editor clipboard"
    );
    assert_eq!(copy_app.document_bytes(), before_doc);
    assert_eq!(copy_app.editor_state.document.revision(), before_rev);
    assert_eq!(calls_copy.load(Ordering::SeqCst), 0);
    assert_eq!(lookups_copy.load(Ordering::SeqCst), 0);
}
