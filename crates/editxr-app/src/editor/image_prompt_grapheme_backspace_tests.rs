//! R1072-471-IMAGE-PROMPT-BACKSPACE-GRAPHEME-01..03: Backspace in the Generate Image prompt removes one whole extended grapheme cluster (end-of-prompt and mid-prompt).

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
            "Generate Image prompt text mismatch after Backspace"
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

#[derive(Debug, PartialEq, Eq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    scroll: usize,
    history_len: usize,
}

fn snapshot_editor(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        selection_range: app.selection_range(),
        scroll: app.scroll_offset,
        history_len: app.editor_state.document.history().applied().len(),
    }
}

// traceability: untraced - R1072-471-IMAGE-PROMPT-BACKSPACE-GRAPHEME-01, R1072-471-IMAGE-PROMPT-BACKSPACE-GRAPHEME-03 (#471) Backspace in Generate Image prompt deletes one whole extended grapheme cluster at end-of-prompt and mid-prompt (ASCII, combining mark, CJK, ZWJ emoji) while preserving surrounding bytes and editor state.
// mutant: revert generation_prompt_key backspace to scalar prompt.pop(), clear all prompt text on Backspace, or advance to Phase::Consent on Backspace.
#[test]
fn r1072_471_ipbg_01_backspace_removes_one_extended_grapheme_cluster() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    app.handle_key("x");
    app.handle_key("right");
    app.handle_key("shift+right");
    let before = snapshot_editor(&app);

    open_prompt(&mut app);

    // 1. ASCII: removes one ASCII grapheme and keeps preceding text.
    type_text(&mut app, "ab");
    assert_prompt_equals(&app, "ab");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    // 2. Combining sequence (e + U+0301): removes the whole combining cluster, not just U+0301.
    type_text(&mut app, "e\u{0301}");
    assert_prompt_equals(&app, "ae\u{0301}");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    // 3. CJK character: removes one CJK cluster and keeps prefix.
    type_text(&mut app, "漢");
    assert_prompt_equals(&app, "a漢");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    // 4. ZWJ emoji sequence: removes the entire family ZWJ cluster in one Backspace.
    let zwj_family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    type_text(&mut app, zwj_family);
    assert_prompt_equals(&app, &format!("a{zwj_family}"));
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    // 5. Mixed multi-cluster prompt at end: successive Backspaces peel one extended grapheme at a time.
    type_text(&mut app, &format!(" e\u{0301}漢{zwj_family}"));
    assert_prompt_equals(&app, &format!("a e\u{0301}漢{zwj_family}"));
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a e\u{0301}漢");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a e\u{0301}");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a ");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    // 6. Mid-prompt caret (#886): Backspace before trailing suffix removes one whole combining
    // sequence and one whole ZWJ emoji while preserving both prefix and suffix.
    type_text(&mut app, "e\u{0301}z");
    assert_prompt_equals(&app, "ae\u{0301}z");
    app.handle_key("left");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "az");

    app.handle_key("end");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "a");

    type_text(&mut app, &format!("{zwj_family}z"));
    assert_prompt_equals(&app, &format!("a{zwj_family}z"));
    app.handle_key("left");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "az");

    assert!(app.image_generation.modal(), "prompt dialog stays open");
    assert!(app.notification.is_none(), "Backspace sets no error notice");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Backspace must not invoke image provider"
    );
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        0,
        "Backspace must not look up credentials"
    );
    assert!(
        !app.image_generation.worker.occupied(),
        "Backspace must not start generation work"
    );
    assert_eq!(
        snapshot_editor(&app),
        before,
        "document bytes, revision, caret, selection, scroll, and undo history stay unchanged"
    );

    app.handle_key("esc");
}

// traceability: untraced - R1072-471-IMAGE-PROMPT-BACKSPACE-GRAPHEME-02, R1072-471-IMAGE-PROMPT-BACKSPACE-GRAPHEME-03 (#471) Backspace on an empty prompt keeps it empty and open without submitting or calling an adapter, and preserves non-prompt phases and editor Backspace routing.
// mutant: revert generation_prompt_key backspace to scalar prompt.pop(), advance to Phase::Consent on Backspace, or consume Backspace outside Phase::Prompt.
#[test]
fn r1072_471_ipbg_02_03_empty_prompt_and_other_phases_preserve_state() {
    let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n");
    app.handle_key("right");
    app.handle_key("right");
    app.handle_key("shift+right");
    let before = snapshot_editor(&app);

    // 1. Freshly opened empty prompt: pressing Backspace twice keeps it empty and open.
    open_prompt(&mut app);
    app.handle_key("backspace");
    app.handle_key("backspace");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "");
    assert!(app.notification.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(snapshot_editor(&app), before);

    // 2. Deleting a single multi-scalar combining cluster empties the prompt in one Backspace,
    // and two additional Backspaces on empty leave it empty and open without consent or calls.
    type_text(&mut app, "e\u{0301}");
    assert_prompt_equals(&app, "e\u{0301}");
    app.handle_key("backspace");
    assert_prompt_equals(&app, "");
    app.handle_key("backspace");
    app.handle_key("backspace");
    assert!(app.image_generation.modal());
    assert_prompt_equals(&app, "");
    assert!(app.notification.is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(snapshot_editor(&app), before);

    // 3. Another phase owns input (Phase::Consent): Backspace stays in Consent, starts nothing,
    // and leaves editor state untouched.
    type_text(&mut app, "sunset");
    app.handle_key("enter");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "precondition: consent dialog open"
    );
    app.handle_key("backspace");
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Backspace in Consent must not reopen prompt, grant consent, or close dialog"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(snapshot_editor(&app), before);
    app.handle_key("esc");

    // 4. Editor surface owns input (Phase::Idle): Backspace preserves normal document deletion
    // and never opens the Generate Image prompt.
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert!(!app.image_generation.modal());
    let rev_before_edit = app.editor_state.document.revision().get();
    app.handle_key("backspace");
    assert!(
        matches!(app.image_generation.phase, Phase::Idle),
        "Backspace in editor must not open Generate Image prompt"
    );
    assert!(!app.image_generation.modal());
    assert_eq!(
        app.document_bytes(),
        b"alha\nbeta\n",
        "editor Backspace deleted the selected 'p' normally"
    );
    assert_eq!(
        app.editor_state.document.revision().get(),
        rev_before_edit + 1
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
}
