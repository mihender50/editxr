//! R1084-471-ICCC-01..03: Ctrl+C denies a live image-consent dialog in both
//! `Phase::Consent` and `Phase::Fallback` from either focus without granting or
//! invoking the provider worker, stays Pending while unarmed, preserves dirty
//! Unicode document/selection/clipboard/history state, leaves printable 'c'
//! Pending, preserves closed-dialog Ctrl+C copy, and respects higher-priority
//! input owners.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::DirtyExit;
use editxr_imagegen::provider::GeneratedImage;
use editxr_imagegen::worker::{ConsentTerms, EditorImageWorker, StubCredential};
use editxr_imagegen::{CancelFlag, ConsentNotice, ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::{ConsentFocus, ConsentOutcome, ImageConsentDialog};
use crate::editor::tests::create_test_app;
use crate::editor::{paint_admitted_frame, EditorApp, ExitPhase, Screen};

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

fn sample_notice() -> ConsentNotice {
    let terms = ConsentTerms::new("generativelanguage.googleapis.com", "m-1", "cost line");
    ConsentNotice {
        host: "generativelanguage.googleapis.com".to_owned(),
        model: "m-1".to_owned(),
        prompt: "a cat".to_owned(),
        cost_note: "cost line".to_owned(),
        token: terms.token(),
    }
}

fn stub_app(
    initial: &str,
    fallback: bool,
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
    app.image_generation
        .set_worker_for_test(EditorImageWorker::recording_stub(
            Arc::new(RecordingProvider {
                calls: Arc::clone(&calls),
            }),
            Arc::new(move || {
                lookup_count.fetch_add(1, Ordering::SeqCst);
                Ok(if fallback {
                    StubCredential::Fallback
                } else {
                    StubCredential::Ready
                })
            }),
        ));
    (app, dir, calls, lookups)
}

fn decoded_ctrl_c(ch: char, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char(ch),
        KeyModifiers::CONTROL,
        kind,
    ));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for Ctrl+{ch}");
    };
    assert_eq!(name, "ctrl+c");
    name
}

fn decoded_printable_c(kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        kind,
    ));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for printable 'c'");
    };
    assert_eq!(name, "c");
    name
}

fn open_consent_overlay(app: &mut EditorApp) {
    app.start_image_generation();
    assert!(app.image_generation.modal());
    for key in ["a", "space", "c", "a", "t", "enter"] {
        app.handle_key(key);
    }
    let lines = app
        .image_generation
        .lines(80)
        .expect("consent overlay lines");
    assert!(
        lines.iter().any(|l| l.contains("[ Deny ]")),
        "consent overlay opens with Deny focused: {lines:?}"
    );
}

fn arm_consent_overlay(app: &mut EditorApp) {
    let mut screen = Screen::default();
    paint_admitted_frame(app, &mut screen, (80, 24), true, &mut |_| Ok(())).unwrap();
    app.image_generation.arm();
}

fn poll_until_fallback_consent(app: &mut EditorApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !app.image_generation.modal() {
        assert!(
            Instant::now() < deadline,
            "fallback consent did not settle: {:?}",
            app.notification
        );
        app.poll_image_generation();
        std::thread::yield_now();
    }
    let lines = app
        .image_generation
        .lines(80)
        .expect("fallback consent lines");
    assert!(
        lines.iter().any(|l| l.contains("Fake credential fallback")),
        "expected Phase::Fallback disclosure lines, got: {lines:?}"
    );
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (omitting "ctrl+c" from ConsentOutcome::Denied or returning ConsentOutcome::Granted on "ctrl+c" fails this test).
// traceability: untraced - R1084-471-ICCC-01 (#471) decoded Ctrl+C (Press and Repeat, with Release ignored) denies a live ImageConsentDialog in both Phase::Consent and Phase::Fallback from Deny or Allow focus without granting or invoking the image provider worker; F-059 manifest mapping is protected.
#[test]
fn r1084_471_iccc_01_decoded_ctrl_c_denies_live_consent_in_consent_and_fallback_phases_without_provider_calls(
) {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "Ctrl+C Release must be ignored by terminal event decoding"
    );

    let notice = sample_notice();
    for (ch, kind) in [
        ('c', KeyEventKind::Press),
        ('c', KeyEventKind::Repeat),
        ('C', KeyEventKind::Press),
    ] {
        let key = decoded_ctrl_c(ch, kind);
        let mut deny_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(deny_focused.focus(), ConsentFocus::Deny);
        assert_eq!(
            deny_focused.handle_key(&key),
            ConsentOutcome::Denied,
            "Ctrl+C on Deny focus must return Denied"
        );
    }
    let mut upper_raw = ImageConsentDialog::new(notice.clone());
    assert_eq!(upper_raw.handle_key("CTRL+C"), ConsentOutcome::Denied);

    for focus_key in ["tab", "end", "right", "j", "l"] {
        let key = decoded_ctrl_c('c', KeyEventKind::Press);
        let mut allow_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(allow_focused.handle_key(focus_key), ConsentOutcome::Pending);
        assert_eq!(allow_focused.focus(), ConsentFocus::Allow);
        assert_eq!(
            allow_focused.handle_key(&key),
            ConsentOutcome::Denied,
            "Ctrl+C with Allow focused via {focus_key} must return Denied and never a grant token"
        );
    }

    // Phase::Consent end-to-end via EditorApp::handle_key (Press on Allow focus, Repeat on Deny focus).
    for (focus_allow, kind) in [(true, KeyEventKind::Press), (false, KeyEventKind::Repeat)] {
        let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n", false);
        let _ = app.render_frame(80, 24);
        open_consent_overlay(&mut app);
        arm_consent_overlay(&mut app);
        if focus_allow {
            app.handle_key("tab");
            let lines = app.image_generation.lines(80).expect("consent open");
            assert!(lines.iter().any(|l| l.contains("[ Allow ]")));
        }
        let ctrl_c = decoded_ctrl_c('c', kind);
        app.handle_key(&ctrl_c);
        assert!(
            !app.image_generation.modal(),
            "armed Phase::Consent must close on decoded Ctrl+C"
        );
        assert!(!app.image_generation.pending());
        assert!(app.image_generation.lines(80).is_none());
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    // Phase::Fallback end-to-end via EditorApp::handle_key: grant initial consent to enter
    // Phase::Fallback, arm fallback dialog, focus Allow, and deny with decoded Ctrl+C.
    let (mut fallback_app, _fb_dir, fb_calls, fb_lookups) = stub_app("alpha\nbeta\n", true);
    let _ = fallback_app.render_frame(80, 24);
    open_consent_overlay(&mut fallback_app);
    arm_consent_overlay(&mut fallback_app);
    fallback_app.handle_key("tab");
    fallback_app.handle_key("enter");
    poll_until_fallback_consent(&mut fallback_app);
    assert_eq!(fb_lookups.load(Ordering::SeqCst), 1);
    assert_eq!(fb_calls.load(Ordering::SeqCst), 0);

    arm_consent_overlay(&mut fallback_app);
    fallback_app.handle_key("tab");
    let fb_lines = fallback_app
        .image_generation
        .lines(80)
        .expect("fallback consent open");
    assert!(fb_lines.iter().any(|l| l.contains("[ Allow ]")));

    let ctrl_c = decoded_ctrl_c('c', KeyEventKind::Press);
    fallback_app.handle_key(&ctrl_c);
    assert!(
        !fallback_app.image_generation.modal(),
        "armed Phase::Fallback must close on decoded Ctrl+C"
    );
    assert!(!fallback_app.image_generation.pending());
    assert!(fallback_app.image_generation.lines(80).is_none());
    assert_eq!(
        fb_calls.load(Ordering::SeqCst),
        0,
        "Ctrl+C denial in Phase::Fallback must never invoke the image provider"
    );
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (moving "ctrl+c" ahead of the !self.live guard or mutating document/clipboard/history on denial fails this test).
// traceability: untraced - R1084-471-ICCC-02 (#471) Ctrl+C on unarmed self.live == false stays Pending, and denying a live consent dialog on Ctrl+C preserves document bytes, revision, saved revision, dirty flag, caret, selection, clipboard, and full editxr_document::History; F-059 manifest mapping is protected.
#[test]
fn r1084_471_iccc_02_ctrl_c_denial_preserves_dirty_unicode_document_clipboard_history_and_unarmed_live_false_stays_pending(
) {
    let notice = sample_notice();
    let mut dialog = ImageConsentDialog::open(notice);
    assert!(!dialog.is_live(), "open dialog starts unarmed");
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    let dialog_before = dialog.clone();

    let ctrl_c = decoded_ctrl_c('c', KeyEventKind::Press);
    for key in [ctrl_c.as_str(), "CTRL+C"] {
        assert_eq!(
            dialog.handle_key(key),
            ConsentOutcome::Pending,
            "unarmed dialog must ignore {key}"
        );
        assert_eq!(dialog, dialog_before);
        assert!(!dialog.is_live());
        assert_eq!(dialog.focus(), ConsentFocus::Deny);
    }

    dialog.accept_input();
    assert!(dialog.is_live());
    assert_eq!(dialog.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Allow);
    dialog.pause_input();
    assert!(!dialog.is_live());
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    assert_eq!(
        dialog.handle_key(&ctrl_c),
        ConsentOutcome::Pending,
        "paused dialog must ignore Ctrl+C until re-armed"
    );

    let (mut app, _dir, calls, lookups) = stub_app("café 界\nβeta 🚀\n", false);
    let _ = app.render_frame(80, 24);
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(
        !app.editor_state.document.is_clean(),
        "document must be dirty"
    );
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(4);
    app.clipboard.set_internal_buffer("sentinel-clipboard-界");

    open_consent_overlay(&mut app);
    let expected_state = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        !app.editor_state.document.is_clean(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.clipboard.internal_buffer().map(str::to_owned),
        app.editor_state.document.history().clone(),
    );

    // Buffered Ctrl+C before arming stays Pending and preserves all state.
    app.handle_key(&ctrl_c);
    assert!(
        app.image_generation.modal(),
        "unarmed consent overlay must stay open on buffered Ctrl+C"
    );
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            !app.editor_state.document.is_clean(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.editor_state.document.history().clone(),
        ),
        expected_state
    );

    // Arm consent overlay, focus Allow, and deny with decoded Ctrl+C.
    arm_consent_overlay(&mut app);
    app.handle_key("tab");
    app.handle_key(&ctrl_c);
    assert!(!app.image_generation.modal());
    assert!(!app.image_generation.pending());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            !app.editor_state.document.is_clean(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.editor_state.document.history().clone(),
        ),
        expected_state,
        "Ctrl+C denial must preserve document bytes, revision, saved revision, dirty flag, caret, selection, clipboard, and full History"
    );
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (matching printable "c" in ConsentOutcome::Denied fails this test).
// traceability: untraced - R1084-471-ICCC-03 (#471) printable "c" (Press and Repeat) stays Pending while consent owns input, Tab/Shift+Tab focus toggles and Enter on Allow remain unchanged, closed-consent Ctrl+C copies the active selection, and higher-priority input owners shield an active consent dialog; F-059 manifest mapping is protected.
#[test]
fn r1084_471_iccc_03_printable_c_stays_pending_focus_and_enter_work_closed_ctrl_c_copies_selection_and_higher_owner_shields_consent(
) {
    let notice = sample_notice();
    let mut dialog = ImageConsentDialog::new(notice.clone());
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let c_key = decoded_printable_c(kind);
        assert_eq!(
            dialog.handle_key(&c_key),
            ConsentOutcome::Pending,
            "printable 'c' ({kind:?}) on Deny focus must stay Pending"
        );
        assert_eq!(dialog.focus(), ConsentFocus::Deny);
    }
    assert_eq!(dialog.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Allow);
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let c_key = decoded_printable_c(kind);
        assert_eq!(
            dialog.handle_key(&c_key),
            ConsentOutcome::Pending,
            "printable 'c' ({kind:?}) on Allow focus must stay Pending"
        );
        assert_eq!(dialog.focus(), ConsentFocus::Allow);
    }
    assert_eq!(dialog.handle_key("backtab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    assert_eq!(dialog.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Allow);
    assert_eq!(
        dialog.handle_key("enter"),
        ConsentOutcome::Granted(notice.token),
        "Enter on Allow must still grant the notice token"
    );

    // End-to-end EditorApp checks:
    // 1. Printable 'c' while armed consent owns input stays Pending without closing or editing.
    let (mut app, _dir, calls, lookups) = stub_app("alpha\nbeta\n", false);
    let _ = app.render_frame(80, 24);
    open_consent_overlay(&mut app);
    arm_consent_overlay(&mut app);
    let bytes_before = app.document_bytes();
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let c_key = decoded_printable_c(kind);
        app.handle_key(&c_key);
        assert!(
            app.image_generation.modal(),
            "printable 'c' ({kind:?}) must keep consent overlay open"
        );
    }
    assert_eq!(app.document_bytes(), bytes_before);

    // 2. Higher-priority input owner (ExitPhase::DirtyExit) shields the active consent dialog
    //    from Ctrl+C until the higher-priority owner is dismissed.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let ctrl_c = decoded_ctrl_c('c', KeyEventKind::Press);
    app.handle_key(&ctrl_c);
    assert_eq!(
        app.exit_phase,
        ExitPhase::Editing,
        "higher-priority dirty-exit prompt must consume Ctrl+C first"
    );
    assert!(
        app.image_generation.modal(),
        "active consent dialog must remain open when shielded by a higher-priority owner"
    );

    // Once dirty-exit is dismissed, re-arming and pressing Ctrl+C denies the consent dialog.
    arm_consent_overlay(&mut app);
    app.handle_key(&ctrl_c);
    assert!(!app.image_generation.modal());
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // 3. With consent closed, Ctrl+C on an active selection copies the selected text to the clipboard.
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(5);
    app.clipboard.set_internal_buffer("old-clipboard");
    app.handle_key(&ctrl_c);
    assert_eq!(
        app.clipboard.internal_buffer(),
        Some("alpha"),
        "closed-consent Ctrl+C must copy the active editor selection"
    );
}
