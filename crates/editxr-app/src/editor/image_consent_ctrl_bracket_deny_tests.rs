//! R1138-471-IBD-01..03: Ctrl+[ denies a live image-consent dialog in both
//! `Phase::Consent` and `Phase::Fallback` from either focus without granting or
//! invoking the provider worker, stays Pending while unarmed, preserves dirty
//! Unicode document/selection/clipboard/history state against the existing
//! cancel oracle, leaves printable '[' and stray 'y' Pending, preserves focused
//! Allow+Enter grant, and respects closed/modal/higher-priority owner routes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::DirtyExit;
use editxr_document::History;
use editxr_imagegen::provider::GeneratedImage;
use editxr_imagegen::worker::{ConsentTerms, EditorImageWorker, StubCredential};
use editxr_imagegen::{CancelFlag, ConsentNotice, ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::{ConsentFocus, ConsentOutcome, ImageConsentDialog};
use crate::editor::modal_editing::Mode;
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

fn decode_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key({expected}) for {event:?}");
    };
    assert_eq!(name, expected);
    name
}

fn decoded_ctrl_bracket(kind: KeyEventKind) -> String {
    decode_key(KeyCode::Char('['), KeyModifiers::CONTROL, kind, "ctrl+[")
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct OverlaySnapshot {
    modal: bool,
    pending: bool,
    lines: Option<Vec<String>>,
    notification: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParitySnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    cursor: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    clipboard: Option<String>,
    history: History,
    exit_phase: ExitPhase,
    readonly: bool,
    secondary_cursors: usize,
    overlay: OverlaySnapshot,
}

fn capture_parity_snapshot(app: &EditorApp) -> ParitySnapshot {
    ParitySnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        dirty: !app.editor_state.document.is_clean(),
        cursor: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        exit_phase: app.exit_phase,
        readonly: app.readonly,
        secondary_cursors: app.secondary_cursors().len(),
        overlay: OverlaySnapshot {
            modal: app.image_generation.modal(),
            pending: app.image_generation.pending(),
            lines: app.image_generation.lines(80),
            notification: app.notification.clone(),
        },
    }
}

fn setup_dirty_unicode_app(
    fallback: bool,
) -> (
    EditorApp,
    crate::testutil::ScratchDir,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let (mut app, dir, calls, lookups) = stub_app("café 界\nβeta 🚀\n", fallback);
    let _ = app.render_frame(80, 24);
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(4);
    app.clipboard.set_internal_buffer("saved-clip");
    (app, dir, calls, lookups)
}

// mutant: M1 crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (remove `"ctrl+["` from the ConsentOutcome::Denied arm).
// traceability: untraced - R1138-471-IBD-01 (#471) decoded Ctrl+[ (Press and Repeat, Release ignored) denies a live ImageConsentDialog in Phase::Consent and Phase::Fallback from Deny or Allow focus without granting or dispatching the provider; F-059 manifest mapping is protected.
#[test]
fn ibd_01_alias_matches_existing_cancel() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "Ctrl+[ Release must decode to None"
    );

    let notice = sample_notice();
    for key in [
        decoded_ctrl_bracket(KeyEventKind::Press),
        decoded_ctrl_bracket(KeyEventKind::Repeat),
        "CTRL+[".to_owned(),
    ] {
        let mut deny_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(deny_focused.focus(), ConsentFocus::Deny);
        assert_eq!(
            deny_focused.handle_key(&key),
            ConsentOutcome::Denied,
            "Ctrl+[ ({key}) on Deny focus must return Denied"
        );
    }

    for focus_key in ["tab", "end", "right", "j", "l", "down"] {
        let ctrl_bracket = decoded_ctrl_bracket(KeyEventKind::Press);
        let mut allow_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(allow_focused.handle_key(focus_key), ConsentOutcome::Pending);
        assert_eq!(allow_focused.focus(), ConsentFocus::Allow);
        assert_eq!(
            allow_focused.handle_key(&ctrl_bracket),
            ConsentOutcome::Denied,
            "Ctrl+[ with Allow focused via {focus_key} must return Denied and never a grant token"
        );
    }

    // Phase::Consent end-to-end via EditorApp::handle_key (Allow+Press and Deny+Repeat).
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
        let ctrl_bracket = decoded_ctrl_bracket(kind);
        app.handle_key(&ctrl_bracket);
        assert!(
            !app.image_generation.modal(),
            "armed Phase::Consent must close on decoded Ctrl+[ ({kind:?})"
        );
        assert!(!app.image_generation.pending());
        assert!(app.image_generation.lines(80).is_none());
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    // Phase::Fallback end-to-end via EditorApp::handle_key (Deny+Repeat and Allow+Press).
    for (focus_allow, kind) in [(false, KeyEventKind::Repeat), (true, KeyEventKind::Press)] {
        let (mut fallback_app, _fb_dir, fb_calls, fb_lookups) = stub_app("alpha\nbeta\n", true);
        let _ = fallback_app.render_frame(80, 24);
        open_consent_overlay(&mut fallback_app);
        arm_consent_overlay(&mut fallback_app);
        fallback_app.handle_key("tab");
        fallback_app.handle_key("enter");
        poll_until_fallback_consent(&mut fallback_app);
        let lookups_before = fb_lookups.load(Ordering::SeqCst);
        let calls_before = fb_calls.load(Ordering::SeqCst);
        assert_eq!(lookups_before, 1);
        assert_eq!(calls_before, 0);

        arm_consent_overlay(&mut fallback_app);
        if focus_allow {
            fallback_app.handle_key("tab");
            let fb_lines = fallback_app
                .image_generation
                .lines(80)
                .expect("fallback consent open");
            assert!(fb_lines.iter().any(|l| l.contains("[ Allow ]")));
        }
        let ctrl_bracket = decoded_ctrl_bracket(kind);
        fallback_app.handle_key(&ctrl_bracket);
        assert!(
            !fallback_app.image_generation.modal(),
            "armed Phase::Fallback must close on decoded Ctrl+[ ({kind:?})"
        );
        assert!(!fallback_app.image_generation.pending());
        assert!(fallback_app.image_generation.lines(80).is_none());
        assert_eq!(
            fb_lookups.load(Ordering::SeqCst),
            lookups_before,
            "Ctrl+[ denial in Phase::Fallback must perform no new credential lookup"
        );
        assert_eq!(
            fb_calls.load(Ordering::SeqCst),
            calls_before,
            "Ctrl+[ denial in Phase::Fallback must never invoke the image provider"
        );
        // Clean Fallback dismissal releases phase/slot so another generation prompt can open.
        fallback_app.start_image_generation();
        assert!(
            fallback_app.image_generation.modal(),
            "post-fallback cancellation cleanup allows opening a fresh generation prompt"
        );
    }
}

// mutant: M2 crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (return ConsentOutcome::Granted(self.notice.token.clone()) on `"ctrl+["`).
// traceability: untraced - R1138-471-IBD-02 (#471) Ctrl+[ denial produces complete state parity with the existing cancel oracle across Phase::Consent and Phase::Fallback without grants, asset writes, or document/history/selection/clipboard mutation; F-059 manifest mapping is protected.
#[test]
fn ibd_02_no_grant_and_state_parity() {
    for fallback in [false, true] {
        for (focus_allow, kind) in [(true, KeyEventKind::Press), (false, KeyEventKind::Repeat)] {
            let mut oracle_snapshot = None;
            let mut bracket_snapshot = None;
            for use_ctrl_bracket in [false, true] {
                let (mut app, dir, calls, lookups) = setup_dirty_unicode_app(fallback);
                let baseline = capture_parity_snapshot(&app);
                open_consent_overlay(&mut app);
                if fallback {
                    arm_consent_overlay(&mut app);
                    app.handle_key("tab");
                    app.handle_key("enter");
                    poll_until_fallback_consent(&mut app);
                }
                let lookups_before = lookups.load(Ordering::SeqCst);
                let calls_before = calls.load(Ordering::SeqCst);
                arm_consent_overlay(&mut app);
                if focus_allow {
                    app.handle_key("tab");
                    let lines = app.image_generation.lines(80).expect("dialog open");
                    assert!(lines.iter().any(|l| l.contains("[ Allow ]")));
                }

                let key = if use_ctrl_bracket {
                    decoded_ctrl_bracket(kind)
                } else {
                    "esc".to_owned()
                };
                app.handle_key(&key);

                assert!(!app.image_generation.modal());
                assert!(!app.image_generation.pending());
                assert!(app.image_generation.lines(80).is_none());
                assert_eq!(lookups.load(Ordering::SeqCst), lookups_before);
                assert_eq!(calls.load(Ordering::SeqCst), calls_before);
                assert!(
                    !std::fs::read_dir(dir.path())
                        .unwrap()
                        .filter_map(Result::ok)
                        .any(|entry| entry.path().extension().is_some_and(|ext| ext == "png")),
                    "denial must write no image asset"
                );

                let after = capture_parity_snapshot(&app);
                assert_eq!(
                    (&after.bytes, after.revision, after.saved_revision, after.dirty, after.cursor, after.selection, &after.clipboard, &after.history, after.exit_phase, after.readonly, after.secondary_cursors),
                    (&baseline.bytes, baseline.revision, baseline.saved_revision, baseline.dirty, baseline.cursor, baseline.selection, &baseline.clipboard, &baseline.history, baseline.exit_phase, baseline.readonly, baseline.secondary_cursors),
                    "Ctrl+[ denial must preserve canonical dirty Unicode state (fallback={fallback}, focus_allow={focus_allow})"
                );

                if use_ctrl_bracket {
                    bracket_snapshot = Some(after);
                } else {
                    oracle_snapshot = Some(after);
                }
            }
            assert_eq!(
                bracket_snapshot, oracle_snapshot,
                "Ctrl+[ state must match existing Esc cancel oracle (fallback={fallback}, focus_allow={focus_allow})"
            );
        }
    }
}

fn assert_unarmed_ctrl_bracket_stays_pending(notice: &ConsentNotice) {
    let mut dialog = ImageConsentDialog::open(notice.clone());
    assert!(!dialog.is_live());
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    let before = dialog.clone();
    for key in [
        decoded_ctrl_bracket(KeyEventKind::Press),
        decoded_ctrl_bracket(KeyEventKind::Repeat),
        "CTRL+[".to_owned(),
    ] {
        assert_eq!(
            dialog.handle_key(&key),
            ConsentOutcome::Pending,
            "unarmed dialog must keep {key} Pending"
        );
        assert_eq!(dialog, before);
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
    let paused_before = dialog.clone();
    assert_eq!(
        dialog.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press)),
        ConsentOutcome::Pending,
        "paused dialog must keep Ctrl+[ Pending until re-armed"
    );
    assert_eq!(dialog, paused_before);

    let (mut unarmed_app, _u_dir, u_calls, u_lookups) = stub_app("alpha\nbeta\n", false);
    let _ = unarmed_app.render_frame(80, 24);
    open_consent_overlay(&mut unarmed_app);
    unarmed_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert!(
        unarmed_app.image_generation.modal(),
        "unarmed Consent overlay must ignore buffered Ctrl+["
    );
    assert!(!unarmed_app.image_generation.pending());
    assert_eq!(u_lookups.load(Ordering::SeqCst), 0);
    assert_eq!(u_calls.load(Ordering::SeqCst), 0);
    arm_consent_overlay(&mut unarmed_app);
    unarmed_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert!(!unarmed_app.image_generation.modal());
}

fn assert_printable_and_grant_controls(notice: &ConsentNotice) {
    let mut armed = ImageConsentDialog::new(notice.clone());
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        let bracket = decode_key(KeyCode::Char('['), KeyModifiers::NONE, kind, "[");
        assert_eq!(armed.handle_key(&bracket), ConsentOutcome::Pending);
        assert_eq!(armed.focus(), ConsentFocus::Deny);
    }
    assert_eq!(armed.handle_key("y"), ConsentOutcome::Pending);
    assert_eq!(armed.focus(), ConsentFocus::Deny);
    assert_eq!(armed.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(armed.focus(), ConsentFocus::Allow);
    let bracket_press = decode_key(
        KeyCode::Char('['),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "[",
    );
    assert_eq!(armed.handle_key(&bracket_press), ConsentOutcome::Pending);
    assert_eq!(armed.handle_key("y"), ConsentOutcome::Pending);
    assert_eq!(armed.focus(), ConsentFocus::Allow);
    assert_eq!(
        armed.handle_key("enter"),
        ConsentOutcome::Granted(notice.token.clone()),
        "Allow+Enter must still grant the shown notice token"
    );

    let (mut control_app, _c_dir, c_calls, c_lookups) = stub_app("alpha\nbeta\n", false);
    let _ = control_app.render_frame(80, 24);
    let initial_bytes = control_app.document_bytes();
    open_consent_overlay(&mut control_app);
    arm_consent_overlay(&mut control_app);
    control_app.handle_key(&bracket_press);
    control_app.handle_key("y");
    assert!(control_app.image_generation.modal());
    assert_eq!(control_app.document_bytes(), initial_bytes);
    assert_eq!(c_lookups.load(Ordering::SeqCst), 0);
    assert_eq!(c_calls.load(Ordering::SeqCst), 0);
    control_app.handle_key("tab");
    control_app.handle_key("enter");
    let deadline = Instant::now() + Duration::from_secs(5);
    while c_calls.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        control_app.poll_image_generation();
        std::thread::yield_now();
    }
    assert_eq!(c_lookups.load(Ordering::SeqCst), 1);
    assert_eq!(c_calls.load(Ordering::SeqCst), 1);
}

fn assert_shielded_and_closed_ctrl_bracket_routes() {
    let (mut shield_app, _s_dir, s_calls, s_lookups) = stub_app("alpha\nbeta\n", false);
    let _ = shield_app.render_frame(80, 24);
    open_consent_overlay(&mut shield_app);
    arm_consent_overlay(&mut shield_app);
    shield_app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    shield_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert_eq!(shield_app.exit_phase, ExitPhase::Editing);
    assert!(
        shield_app.image_generation.modal(),
        "higher-priority dirty-exit owner must shield active consent from Ctrl+["
    );
    shield_app.handle_key("c");
    assert_eq!(shield_app.exit_phase, ExitPhase::Editing);
    assert!(shield_app.image_generation.modal());
    arm_consent_overlay(&mut shield_app);
    shield_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert!(!shield_app.image_generation.modal());
    assert_eq!(s_lookups.load(Ordering::SeqCst), 0);
    assert_eq!(s_calls.load(Ordering::SeqCst), 0);

    let (mut modal_app, _m_dir) = create_test_app("alpha\nbeta\n");
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    modal_app.handle_key("i");
    assert_eq!(modal_app.modal_editing.mode, Mode::Insert);
    modal_app.selection_anchor_row = Some(0);
    modal_app.selection_anchor_col = Some(2);
    modal_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    assert_eq!(
        (
            modal_app.selection_anchor_row,
            modal_app.selection_anchor_col
        ),
        (None, None)
    );
    assert!(!modal_app.image_generation.modal());
    assert_eq!(modal_app.document_bytes(), b"alpha\nbeta\n");

    let (mut idle_app, _i_dir) = create_test_app("alpha\nbeta\n");
    idle_app.selection_anchor_row = Some(0);
    idle_app.selection_anchor_col = Some(2);
    idle_app.handle_key(&decoded_ctrl_bracket(KeyEventKind::Press));
    assert!(!idle_app.image_generation.modal());
    assert_eq!(idle_app.document_bytes(), b"alpha\nbeta\n");
    assert_eq!(
        (idle_app.selection_anchor_row, idle_app.selection_anchor_col),
        (Some(0), Some(2))
    );
}

// mutant: M3 crates/editxr-app/src/editor/image_consent.rs::ImageConsentDialog::handle_key (move `"ctrl+["` denial ahead of the `if !self.live` flush guard).
// traceability: untraced - R1138-471-IBD-03 (#471) unarmed !live dialogs keep Ctrl+[ Pending with unchanged focus, printable '[' and stray 'y' stay Pending, Allow+Enter still grants, shielded overlays stay unaffected, and closed-consent modal Ctrl+[ retains its route; F-059 manifest mapping is protected.
#[test]
fn ibd_03_controls_and_owner_precedence() {
    let notice = sample_notice();
    assert_unarmed_ctrl_bracket_stays_pending(&notice);
    assert_printable_and_grant_controls(&notice);
    assert_shielded_and_closed_ctrl_bracket_routes();
}
