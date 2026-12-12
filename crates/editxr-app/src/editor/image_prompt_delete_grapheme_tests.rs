//! R1076-471-IPDG-01..04: Delete in the Generate Image prompt removes the whole extended grapheme cluster after the normalized prompt caret.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_imagegen::provider::MAX_PROMPT_CHARS;
use editxr_imagegen::{ImageError, ImageProvider};
use editxr_terminal::decode_event;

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

fn decoded_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded key event, got {other:?}"),
    }
}

fn decoded_delete(kind: KeyEventKind) -> String {
    let key = decoded_key(KeyCode::Delete, KeyModifiers::NONE, kind);
    assert_eq!(
        key, "delete",
        "KeyCode::Delete must decode to canonical delete"
    );
    key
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
            "Generate Image prompt text mismatch after Delete"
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
    dirty: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    selection_range: Option<(usize, usize)>,
    scroll: usize,
    undo_depth: usize,
    redo_depth: usize,
}

fn snapshot_editor(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: app.editor_state.document.revision() != app.editor_state.document.saved_revision(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        selection_range: app.selection_range(),
        scroll: app.scroll_offset,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
    }
}

// traceability: untraced - R1076-471-IPDG-01, R1076-471-IPDG-02, R1076-471-IPDG-03 (#471) Delete in the Generate Image prompt removes the whole extended grapheme cluster beginning at the normalized prompt caret (combining mark, ZWJ emoji, CJK, ASCII) via decode_event while retaining the caret at the deletion start (None at end) and leaving document and provider state untouched.
// mutant: M1 ignore Delete in generation_prompt_key; M2 remove only one scalar or remove the preceding cluster instead of the forward cluster.
#[test]
fn r1076_471_ipdg_01_02_03_delete_removes_forward_cluster_and_preserves_caret_and_state() {
    let (mut app, _dir, calls, lookups) = stub_app("original line\nsecond line\n");
    app.handle_key("x");
    app.handle_key("right");
    app.handle_key("shift+right");
    let before = snapshot_editor(&app);

    let del_press = decoded_delete(KeyEventKind::Press);
    let del_repeat = decoded_delete(KeyEventKind::Repeat);
    assert!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Delete,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        )))
        .is_none(),
        "KeyEventKind::Release for Delete must be filtered by decode_event"
    );

    open_prompt(&mut app);

    // 1. Gherkin scenario: prompt "A" + combining cluster "e\u{0301}" + "B" with caret before "e\u{0301}".
    type_text(&mut app, "Ae\u{0301}B");
    assert_prompt_equals(&app, "Ae\u{0301}B");
    app.handle_key("left");
    app.handle_key("left");
    assert_eq!(app.image_generation.prompt_caret, Some(1));

    app.handle_key(&del_press);
    assert_prompt_equals(&app, "AB");
    assert_eq!(
        app.image_generation.prompt_caret,
        Some(1),
        "caret must remain at the deletion start before 'B'"
    );

    // Deleting the final cluster 'B' moves the caret to the end representation (None).
    app.handle_key(&del_repeat);
    assert_prompt_equals(&app, "A");
    assert_eq!(
        app.image_generation.prompt_caret, None,
        "caret at prompt end must normalize to None"
    );

    // 2. Single-cluster prompt deleted from Home leaves empty prompt with None caret.
    app.handle_key("home");
    assert_eq!(app.image_generation.prompt_caret, Some(0));
    app.handle_key(&del_press);
    assert_prompt_equals(&app, "");
    assert_eq!(app.image_generation.prompt_caret, None);

    // 3. Multi-cluster prompt at Home and interior: ZWJ family emoji and CJK character.
    let zwj_family = "👨\u{200d}👩\u{200d}👧\u{200d}👦";
    type_text(&mut app, &format!("A{zwj_family}界B"));
    app.handle_key("home");
    app.handle_key("right");
    assert_eq!(app.image_generation.prompt_caret, Some(1));

    app.handle_key(&del_press);
    assert_prompt_equals(&app, "A界B");
    assert_eq!(app.image_generation.prompt_caret, Some(1));

    app.handle_key(&del_press);
    assert_prompt_equals(&app, "AB");
    assert_eq!(app.image_generation.prompt_caret, Some(1));

    // Typing after Delete inserts at the retained caret before 'B'.
    type_text(&mut app, "!");
    assert_prompt_equals(&app, "A!B");
    assert_eq!(app.image_generation.prompt_caret, Some(2));

    // 4. Mid-cluster / non-boundary prompt_caret normalizes to the cluster start before deleting.
    app.handle_key("ctrl+u");
    type_text(&mut app, "Ae\u{0301}B");
    app.image_generation.prompt_caret = Some(2); // inside "e\u{0301}" (bytes 1..4)
    app.handle_key(&del_press);
    assert_prompt_equals(&app, "AB");
    assert_eq!(app.image_generation.prompt_caret, Some(1));

    assert!(app.image_generation.modal(), "prompt remains open");
    assert!(app.notification.is_none(), "Delete sets no error notice");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "zero provider calls");
    assert_eq!(lookups.load(Ordering::SeqCst), 0, "zero credential lookups");
    assert!(!app.image_generation.worker.occupied());
    assert_eq!(snapshot_editor(&app), before);

    app.handle_key("esc");
}

// traceability: untraced - R1076-471-IPDG-01, R1076-471-IPDG-02, R1076-471-IPDG-03 (#471) Delete is a no-op on empty and end-of-prompt fixtures (including out-of-range caret normalization), retires PROMPT_LIMIT_NOTICE only when deletion makes room below MAX_PROMPT_CHARS, and preserves unrelated notifications.
// mutant: M2 delete preceding cluster at end-of-prompt; M3 clear every notification unconditionally on Delete.
#[test]
fn r1076_471_ipdg_01_02_03_boundary_noops_and_cap_notice_recovery() {
    let (mut app, _dir, calls, lookups) = stub_app("original\n");
    let before = snapshot_editor(&app);
    let del = decoded_delete(KeyEventKind::Press);

    // 1. Empty prompt: Delete is a no-op.
    open_prompt(&mut app);
    app.handle_key(&del);
    assert_prompt_equals(&app, "");
    assert_eq!(app.image_generation.prompt_caret, None);

    // 2. End of non-empty prompt (None and out-of-range Some): Delete is a no-op and normalizes caret to None.
    type_text(&mut app, "cafe\u{0301}");
    assert_eq!(app.image_generation.prompt_caret, None);
    app.handle_key(&del);
    assert_prompt_equals(&app, "cafe\u{0301}");
    assert_eq!(app.image_generation.prompt_caret, None);

    app.image_generation.prompt_caret = Some(999);
    app.handle_key(&del);
    assert_prompt_equals(&app, "cafe\u{0301}");
    assert_eq!(app.image_generation.prompt_caret, None);

    // 3. At MAX_PROMPT_CHARS (4000 scalars): no-op Delete at end keeps PROMPT_LIMIT_NOTICE;
    //    moving before the last cluster and pressing Delete shortens the prompt and retires PROMPT_LIMIT_NOTICE.
    let full = "界".repeat(MAX_PROMPT_CHARS);
    app.image_generation.phase = Phase::Prompt(full.clone());
    app.image_generation.prompt_caret = None;
    app.handle_key("z");
    assert_eq!(app.notification.as_deref(), Some(PROMPT_LIMIT_NOTICE));

    app.handle_key(&del);
    assert_prompt_equals(&app, &full);
    assert_eq!(
        app.notification.as_deref(),
        Some(PROMPT_LIMIT_NOTICE),
        "no-op Delete at end of a 4000-char prompt must keep the limit notice"
    );

    app.handle_key("left");
    app.handle_key(&del);
    assert_eq!(
        match &app.image_generation.phase {
            Phase::Prompt(p) => p.chars().count(),
            _ => panic!("expected Phase::Prompt"),
        },
        MAX_PROMPT_CHARS - 1
    );
    assert_eq!(app.image_generation.prompt_caret, None);
    assert!(
        app.notification.is_none(),
        "Delete that shortens prompt below MAX_PROMPT_CHARS must retire PROMPT_LIMIT_NOTICE"
    );

    // Resumed typing is accepted up to MAX_PROMPT_CHARS without re-triggering the notice.
    app.handle_key("a");
    assert!(app.notification.is_none());

    // 4. Unrelated notification is preserved when Delete shortens the prompt.
    app.notification = Some("Unrelated notification".into());
    app.handle_key("home");
    app.handle_key(&del);
    assert_eq!(
        app.notification.as_deref(),
        Some("Unrelated notification"),
        "Delete must not clear unrelated notifications"
    );

    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(snapshot_editor(&app), before);
    app.handle_key("esc");
}

// traceability: untraced - R1076-471-IPDG-04 (#471) Outside Phase::Prompt, Delete retains its existing consent/document routes and sibling prompt keys (Backspace, Ctrl+K, navigation, Enter, Esc) retain their behavior.
// mutant: consume Delete in Phase::Idle or Phase::Consent, or break sibling prompt editing keys.
#[test]
fn r1076_471_ipdg_04_other_owners_and_sibling_prompt_keys_retain_behavior() {
    let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n");
    let del = decoded_delete(KeyEventKind::Press);

    // 1. Sibling prompt keys (Home, Right, Backspace, Ctrl+K, Enter, Esc) cooperate with Delete.
    open_prompt(&mut app);
    type_text(&mut app, "ab\u{0301}cd");
    app.handle_key("home");
    app.handle_key("right");
    app.handle_key(&del); // removes "b\u{0301}", leaving "acd" with caret at 1
    assert_prompt_equals(&app, "acd");
    app.handle_key("backspace"); // removes "a", leaving "cd" with caret at 0
    assert_prompt_equals(&app, "cd");
    app.handle_key("right");
    app.handle_key("ctrl+k"); // removes "d", leaving "c" with caret at end (None)
    assert_prompt_equals(&app, "c");

    // 2. Enter transitions to Phase::Consent; inside Phase::Consent, Delete does not reopen the prompt or grant consent.
    app.handle_key("enter");
    assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    app.handle_key(&del);
    assert!(
        matches!(app.image_generation.phase, Phase::Consent { .. }),
        "Delete inside Phase::Consent must not grant consent or reopen Phase::Prompt"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    app.handle_key("esc");
    assert!(matches!(app.image_generation.phase, Phase::Idle));

    // 3. In Phase::Idle (document owner), Delete deletes the character after the document cursor normally.
    assert!(!app.try_image_generation_key(&del));
    let rev_before = app.editor_state.document.revision().get();
    app.handle_key(&del);
    assert!(matches!(app.image_generation.phase, Phase::Idle));
    assert_eq!(
        app.document_bytes(),
        b"lpha\nbeta\n",
        "document Delete at (0, 0) removes 'a'"
    );
    assert_eq!(app.editor_state.document.revision().get(), rev_before + 1);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
}
