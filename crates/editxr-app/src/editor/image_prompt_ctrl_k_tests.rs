//! R1070-471-ICK: Ctrl+K removes the Generate Image prompt suffix from the caret through the end.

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
            "Generate Image prompt text mismatch after Ctrl+K"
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

// traceability: untraced - R1070-471-ICK-01 (#471) Ctrl+K removes the Generate Image prompt suffix from the caret to the end on grapheme boundaries without submitting or mutating the document.
// mutant: clear the whole prompt on Ctrl+K, delete only one grapheme on Ctrl+K, or submit into Phase::Consent on Ctrl+K.
#[test]
fn r1070_471_ick_01_ctrl_k_removes_prompt_suffix_preserving_graphemes() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    app.handle_key("down");
    app.handle_key("right");
    app.handle_key("shift+right");
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    let caret = (app.cursor_row, app.cursor_col);
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let scroll = app.scroll_offset;

    // Gherkin scenario: "make a blue bird" with caret after "blue" -> Ctrl+K -> "make a blue".
    open_prompt(&mut app);
    type_text(&mut app, "make a blue bird");
    for _ in 0..5 {
        app.handle_key("left");
    }
    app.handle_key("ctrl+k");

    assert!(
        app.image_generation.modal(),
        "prompt remains open after Ctrl+K"
    );
    assert_prompt_equals(&app, "make a blue");
    assert!(app.notification.is_none(), "Ctrl+K sets no error notice");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.saved_revision(), saved_revision);
    assert_eq!((app.cursor_row, app.cursor_col), caret);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection
    );
    assert_eq!(app.scroll_offset, scroll);

    // Caret stays at the end of the retained prefix so further typing appends cleanly.
    type_text(&mut app, " sky");
    assert_prompt_equals(&app, "make a blue sky");

    // Grapheme-boundary preservation: combining mark, wide CJK, and ZWJ emoji cluster.
    app.handle_key("ctrl+u");
    type_text(&mut app, "cafe\u{301} 界 👩‍💻!");
    // Step left across '!' (1 cluster) and '👩‍💻' (1 ZWJ cluster): caret sits before '👩‍💻'.
    app.handle_key("left");
    app.handle_key("left");
    app.handle_key("ctrl+k");
    assert_prompt_equals(&app, "cafe\u{301} 界 ");

    // Step left across ' ' and '界' and ' ': caret sits right after combining cluster "e\u{301}".
    app.handle_key("left");
    app.handle_key("left");
    app.handle_key("left");
    app.handle_key("ctrl+k");
    assert_prompt_equals(&app, "cafe\u{301}");

    // Home moves caret to byte 0; Ctrl+K removes the entire suffix while keeping the prompt open.
    app.handle_key("home");
    app.handle_key("ctrl+k");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "");

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
    app.handle_key("esc");
}

// traceability: untraced - R1070-471-ICK-02 (#471) Ctrl+K at prompt end is a no-op that never submits or starts work, and non-prompt routes stay unchanged.
// mutant: clear the whole prompt on Ctrl+K at end, delete only one grapheme, submit into Phase::Consent, or consume Ctrl+K outside Phase::Prompt.
#[test]
fn r1070_471_ick_02_ctrl_k_at_prompt_end_is_noop_and_preserves_other_routes() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();

    // 1. At end-of-prompt on non-empty text, Ctrl+K is a no-op and does not submit.
    open_prompt(&mut app);
    type_text(&mut app, "make a blue bird");
    app.handle_key("ctrl+k");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "make a blue bird");
    assert!(app.notification.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());

    // 2. Move left, kill suffix, then press Ctrl+K again at the new end-of-prompt (no-op).
    for _ in 0..5 {
        app.handle_key("left");
    }
    app.handle_key("ctrl+k");
    assert_prompt_equals(&app, "make a blue");
    app.handle_key("ctrl+k");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "make a blue");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // 3. Explicit Enter submits only the retained prefix to Phase::Consent.
    app.handle_key("enter");
    match &app.image_generation.phase {
        Phase::Consent { capture, .. } => {
            assert_eq!(capture.binding.prompt, "make a blue");
        }
        _ => panic!("Enter after Ctrl+K must open consent preview for retained prefix"),
    }

    // 4. Inside Phase::Consent, Ctrl+K does not grant consent or reopen the prompt.
    app.handle_key("ctrl+k");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Ctrl+K in consent phase must not start generation or reopen prompt"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    app.handle_key("esc");

    // 5. Empty prompt at end: Ctrl+K stays open and empty.
    open_prompt(&mut app);
    app.handle_key("ctrl+k");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "");
    app.handle_key("esc");

    // 6. Outside Phase::Prompt (Phase::Idle): try_image_generation_key does not consume Ctrl+K.
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert!(
        !app.try_image_generation_key("ctrl+k"),
        "outside the Generate prompt, Ctrl+K keeps its existing editor route"
    );
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), revision);
}
