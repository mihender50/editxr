//! R1069-471-IPCA: Ctrl+A clears the open Generate Image prompt and keeps it open.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use editxr_imagegen::{ImageError, ImageProvider};

use super::super::tests::create_test_app;
use super::*;

struct RecordingProvider {
    calls: Arc<AtomicUsize>,
}

impl ImageProvider for RecordingProvider {
    fn generate(
        &self,
        _request: &editxr_imagegen::ImageRequest,
        _cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        let info = editxr_imagegen::image_check::inspect(&bytes).expect("valid stub PNG");
        Ok(GeneratedImage {
            bytes,
            info,
            model_version: None,
        })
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

fn open_prompt(app: &mut EditorApp) {
    app.open_command_palette();
    app.command_palette.set_query("Generate image");
    app.handle_key("enter");
    assert!(
        matches!(&app.image_generation.phase, Phase::Prompt(p) if p.is_empty()),
        "Generate Image prompt must open empty"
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

fn assert_prompt_equals(app: &EditorApp, expected: &str) {
    match &app.image_generation.phase {
        Phase::Prompt(actual) => assert_eq!(
            actual, expected,
            "Generate Image prompt text mismatch after key handling"
        ),
        Phase::Idle => panic!("expected open Generate Image prompt, found Phase::Idle"),
        Phase::Consent { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Consent")
        }
        Phase::Flight(_) => panic!("expected open Generate Image prompt, found Phase::Flight"),
        Phase::Fallback { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Fallback")
        }
        Phase::Disposition { .. } => {
            panic!("expected open Generate Image prompt, found Phase::Disposition")
        }
    }
}

// traceability: untraced - R1069-471-IPCA-01, R1069-471-IPCA-03 (#471) Ctrl+A clears the open Generate Image prompt and keeps it open while preserving document state and Ctrl+U behavior.
// mutant: drop "ctrl+a" from the clear arm of generation_prompt_key, route Ctrl+A to document select-all, close the prompt, or enter consent.
#[test]
fn r1069_471_ipca_01_ctrl_a_clears_prompt_and_keeps_it_open() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    app.handle_key("right");
    app.handle_key("right");
    app.handle_key("shift+right");
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    let caret = (app.cursor_row, app.cursor_col);
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let selection_range = app.selection_range();
    let scroll = app.scroll_offset;

    open_prompt(&mut app);
    type_text(&mut app, "a café 🎨 cat");
    assert_prompt_equals(&app, "a café 🎨 cat");

    app.handle_key("ctrl+a");

    assert!(app.image_generation.modal(), "prompt dialog stays open");
    assert_prompt_equals(&app, "");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Ctrl+A must not invoke image provider"
    );
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        0,
        "Ctrl+A must not look up credentials"
    );
    assert!(
        !app.image_generation.worker.occupied(),
        "Ctrl+A must not start generation work"
    );
    assert!(app.notification.is_none(), "Ctrl+A sets no error notice");
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.saved_revision(), saved_revision);
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection
    );
    assert_eq!(
        app.selection_range(),
        selection_range,
        "Ctrl+A in the prompt must not route to document select-all"
    );
    assert_eq!(app.scroll_offset, scroll);

    // Prompt remains editable after clearing with Ctrl+A.
    type_text(&mut app, "sunset");
    assert_prompt_equals(&app, "sunset");

    // R1069-471-IPCA-03: Ctrl+U behavior remains unchanged.
    let (mut twin, _twin_dir, twin_calls, twin_lookups) = stub_app("original line\nsecond line\n");
    open_prompt(&mut twin);
    type_text(&mut twin, "a café 🎨 cat");
    twin.handle_key("ctrl+u");
    assert!(twin.image_generation.modal());
    assert_prompt_equals(&twin, "");
    assert_eq!(twin_calls.load(Ordering::SeqCst), 0);
    assert_eq!(twin_lookups.load(Ordering::SeqCst), 0);

    app.handle_key("esc");
    twin.handle_key("esc");
}

// traceability: untraced - R1069-471-IPCA-02, R1069-471-IPCA-03 (#471) Empty or non-prompt Ctrl+A does not create a prompt, request consent, start generation, or break Enter validation or document select-all.
// mutant: make Ctrl+A close the prompt, enter consent, route to document select-all while open, or open/consume Ctrl+A outside Phase::Prompt.
#[test]
fn r1069_471_ipca_02_empty_or_non_prompt_ctrl_a_does_not_start_generation() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();

    // 1. Empty prompt: Ctrl+A keeps prompt empty and open; Enter still hits empty-prompt validation.
    open_prompt(&mut app);
    app.handle_key("ctrl+a");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "");
    assert!(app.notification.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.selection_range(), None);

    app.handle_key("enter");
    assert_prompt_equals(&app, "");
    assert_eq!(
        app.notification.as_deref(),
        Some("Enter a prompt for a writable, named document (maximum 4000 characters)")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // 2. After clearing text with Ctrl+A (and pressing Ctrl+A again while empty), Enter must hit
    // empty-prompt validation rather than entering consent or starting generation.
    app.notification = None;
    type_text(&mut app, "red fox");
    app.handle_key("ctrl+a");
    app.handle_key("ctrl+a");
    app.handle_key("enter");
    assert_prompt_equals(&app, "");
    assert_eq!(
        app.notification.as_deref(),
        Some("Enter a prompt for a writable, named document (maximum 4000 characters)")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.selection_range(), None);

    // 3. Outside prompt (Phase::Idle): Ctrl+A keeps existing select-all behavior and starts nothing.
    app.handle_key("esc");
    app.notification = None;
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert!(!app.image_generation.modal());
    assert_eq!(app.selection_range(), None);

    app.handle_key("ctrl+a");
    assert!(
        matches!(app.image_generation.phase, Phase::Idle),
        "Ctrl+A outside prompt must not open a prompt or enter consent"
    );
    assert!(!app.image_generation.modal());
    assert_eq!(
        app.selection_range(),
        Some((0, bytes.len())),
        "outside the prompt phase, Ctrl+A keeps document select-all behavior"
    );
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());

    // 4. Non-prompt modal (Phase::Consent): Ctrl+A does not open a prompt or grant consent.
    open_prompt(&mut app);
    type_text(&mut app, "a cat");
    app.handle_key("enter");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "precondition: consent dialog open"
    );
    app.handle_key("ctrl+a");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Ctrl+A in consent phase must not start generation or reopen prompt"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);

    app.handle_key("esc");
}
