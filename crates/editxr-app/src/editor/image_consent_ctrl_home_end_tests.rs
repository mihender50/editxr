//! R1073-471-ICCE-01..03: Ctrl+Home and Ctrl+End focus Deny and Allow respectively
//! inside a live, armed image-consent dialog without granting, issuing a provider call,
//! or capturing unarmed/non-consent routes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_imagegen::provider::GeneratedImage;
use editxr_imagegen::worker::{ConsentTerms, EditorImageWorker, StubCredential};
use editxr_imagegen::{CancelFlag, ConsentNotice, ImageError, ImageProvider};
use editxr_terminal::decode_event;

use super::{ConsentFocus, ConsentOutcome, ImageConsentDialog};
use crate::editor::tests::create_test_app;
use crate::editor::{paint_admitted_frame, EditorApp, Screen};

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

fn create_recording_app(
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
    app.image_generation
        .set_worker_for_test(EditorImageWorker::recording_stub(
            Arc::new(RecordingProvider {
                calls: Arc::clone(&calls),
            }),
            Arc::new(move || {
                lookup_count.fetch_add(1, Ordering::SeqCst);
                Ok(StubCredential::Ready)
            }),
        ));
    (app, dir, calls, lookups)
}

fn wait_for_image_idle(app: &mut EditorApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.image_generation.pending() || app.image_generation.modal() {
        assert!(
            Instant::now() < deadline,
            "recording image worker did not finish: {:?}",
            app.notification
        );
        app.poll_image_generation();
        std::thread::yield_now();
    }
}

type DocSnapshot = (
    Vec<u8>,
    editxr_document::BufferRevision,
    (usize, usize),
    (Option<usize>, Option<usize>),
    editxr_document::History,
);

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

fn decode_ctrl_edge(code: KeyCode, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::CONTROL, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for Ctrl+{code:?} ({kind:?})");
    };
    name
}

fn send_ctrl_edge(app: &mut EditorApp, code: KeyCode, kind: KeyEventKind) -> String {
    let key = decode_ctrl_edge(code, kind);
    app.handle_key(&key);
    key
}

fn doc_snapshot(app: &EditorApp) -> DocSnapshot {
    (
        app.document_bytes(),
        app.editor_state.document.revision(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.editor_state.document.history().clone(),
    )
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

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (ignoring or swapping ctrl+home/ctrl+end or granting instead of focusing fails this test).
// traceability: untraced - R1073-471-ICCE-01 (#471) Live armed image-consent dialog focuses Deny on Ctrl+Home and Allow on Ctrl+End across both Press/Repeat and both starting focuses; F-059 manifest mapping is protected.
#[test]
fn r1073_471_icce_01_live_ctrl_home_end_focus_edges_from_either_focus() {
    let notice = sample_notice();

    // 1. Focused dialog checks across Press, Repeat, and case-insensitive spelling,
    //    matching existing Home/End parity from both Deny and Allow starting focuses.
    for (home_kind, end_kind) in [
        (KeyEventKind::Press, KeyEventKind::Press),
        (KeyEventKind::Repeat, KeyEventKind::Repeat),
    ] {
        let ctrl_home = decode_ctrl_edge(KeyCode::Home, home_kind);
        let ctrl_end = decode_ctrl_edge(KeyCode::End, end_kind);
        assert_eq!(ctrl_home, "ctrl+home");
        assert_eq!(ctrl_end, "ctrl+end");

        let mut dialog = ImageConsentDialog::new(notice.clone());
        assert_eq!(dialog.focus(), ConsentFocus::Deny);

        // Idempotent Ctrl+Home on Deny stays on Deny and returns Pending.
        assert_eq!(dialog.handle_key(&ctrl_home), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Deny);

        // Ctrl+End from Deny -> Allow and returns Pending.
        assert_eq!(dialog.handle_key(&ctrl_end), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Allow);

        // Idempotent Ctrl+End on Allow stays on Allow and returns Pending.
        assert_eq!(dialog.handle_key(&ctrl_end), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Allow);

        // Ctrl+Home from Allow -> Deny and returns Pending.
        assert_eq!(dialog.handle_key(&ctrl_home), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Deny);

        // Uppercase spelling behaves identically.
        assert_eq!(dialog.handle_key("CTRL+END"), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Allow);
        assert_eq!(dialog.handle_key("CTRL+HOME"), ConsentOutcome::Pending);
        assert_eq!(dialog.focus(), ConsentFocus::Deny);
    }

    // 2. Live EditorApp consent route via decode_event + recording provider stub:
    //    Gherkin Scenario 1: Ctrl+End then Ctrl+Home focuses Allow then Deny with zero provider calls.
    let (mut app, _dir, calls, lookups) = create_recording_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    open_consent_overlay(&mut app);
    arm_consent_overlay(&mut app);
    let before = doc_snapshot(&app);

    let key_end = send_ctrl_edge(&mut app, KeyCode::End, KeyEventKind::Press);
    assert_eq!(key_end, "ctrl+end");
    assert!(app.image_generation.modal());
    assert!(!app.image_generation.pending());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    let allow_lines = app
        .image_generation
        .lines(80)
        .expect("consent overlay stays open after Ctrl+End");
    assert!(
        allow_lines.iter().any(|l| l.contains("[ Allow ]")),
        "Ctrl+End must focus Allow in live overlay: {allow_lines:?}"
    );

    let key_home = send_ctrl_edge(&mut app, KeyCode::Home, KeyEventKind::Repeat);
    assert_eq!(key_home, "ctrl+home");
    assert!(app.image_generation.modal());
    assert!(!app.image_generation.pending());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);
    let deny_lines = app
        .image_generation
        .lines(80)
        .expect("consent overlay stays open after Ctrl+Home");
    assert!(
        deny_lines.iter().any(|l| l.contains("[ Deny ]")),
        "Ctrl+Home must focus Deny in live overlay: {deny_lines:?}"
    );
    assert_eq!(doc_snapshot(&app), before);
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (returning Granted on ctrl+home or ctrl+end fails this test).
// traceability: untraced - R1073-471-ICCE-02 (#471) Ctrl+Home and Ctrl+End return Pending without issuing a grant token or launching a provider call, while retaining explicit Enter/Esc/Ctrl+G boundaries; F-059 manifest mapping is protected.
#[test]
fn r1073_471_icce_02_edge_navigation_stays_pending_and_preserves_enter_and_deny() {
    let notice = sample_notice();
    let ctrl_end = decode_ctrl_edge(KeyCode::End, KeyEventKind::Press);
    let ctrl_home = decode_ctrl_edge(KeyCode::Home, KeyEventKind::Press);

    let mut d = ImageConsentDialog::new(notice.clone());
    for _ in 0..3 {
        assert_eq!(d.handle_key(&ctrl_end), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Allow);
        assert_eq!(d.handle_key(&ctrl_home), ConsentOutcome::Pending);
        assert_eq!(d.focus(), ConsentFocus::Deny);
    }
    // Preserved Enter on Deny -> Denied.
    assert_eq!(d.handle_key("enter"), ConsentOutcome::Denied);

    // Preserved Enter after Ctrl+End -> Granted(token).
    let mut grant_after_end = ImageConsentDialog::new(notice.clone());
    assert_eq!(
        grant_after_end.handle_key(&ctrl_end),
        ConsentOutcome::Pending
    );
    assert_eq!(grant_after_end.focus(), ConsentFocus::Allow);
    assert_eq!(
        grant_after_end.handle_key("enter"),
        ConsentOutcome::Granted(notice.token)
    );

    // Preserved Esc/Ctrl+G denial after Ctrl+End -> Denied.
    for cancel in ["esc", "ctrl+g"] {
        let mut denied = ImageConsentDialog::new(sample_notice());
        assert_eq!(denied.handle_key(&ctrl_end), ConsentOutcome::Pending);
        assert_eq!(denied.focus(), ConsentFocus::Allow);
        assert_eq!(denied.handle_key(cancel), ConsentOutcome::Denied);
    }

    // Live EditorApp consent overlay with recording stub: repeated Ctrl+End records 0 provider
    // and credential calls, and Esc denies cleanly. Then confirm in a second armed overlay that
    // explicit Enter after Ctrl+End really invokes the recording provider once (proving wiring).
    let (mut app, _dir, calls, lookups) = create_recording_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    open_consent_overlay(&mut app);
    arm_consent_overlay(&mut app);

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        send_ctrl_edge(&mut app, KeyCode::End, kind);
        assert!(app.image_generation.modal());
        assert!(
            !app.image_generation.pending(),
            "Ctrl+End must never start a provider call"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "Ctrl+End must record zero provider calls"
        );
        assert_eq!(
            lookups.load(Ordering::SeqCst),
            0,
            "Ctrl+End must record zero credential lookups"
        );
    }
    app.handle_key("esc");
    assert!(!app.image_generation.modal());
    assert!(!app.image_generation.pending());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    // Non-vacuity positive control: explicit Enter after Ctrl+End dispatches once through the stub.
    let (mut grant_app, _g_dir, grant_calls, grant_lookups) = create_recording_app("alpha\nbeta\n");
    let _ = grant_app.render_frame(80, 24);
    open_consent_overlay(&mut grant_app);
    arm_consent_overlay(&mut grant_app);
    send_ctrl_edge(&mut grant_app, KeyCode::End, KeyEventKind::Press);
    assert_eq!(grant_calls.load(Ordering::SeqCst), 0);
    assert_eq!(grant_lookups.load(Ordering::SeqCst), 0);
    grant_app.handle_key("enter");
    wait_for_image_idle(&mut grant_app);
    assert_eq!(grant_lookups.load(Ordering::SeqCst), 1);
    assert_eq!(grant_calls.load(Ordering::SeqCst), 1);
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (handling ctrl+home or ctrl+end before the !self.live arming guard fails this test).
// traceability: untraced - R1073-471-ICCE-03 (#471) Unarmed consent dialogs ignore buffered Ctrl+Home/Ctrl+End, and closed/non-consent editor routing preserves normal Ctrl+Home/Ctrl+End document navigation; F-059 manifest mapping is protected.
#[test]
fn r1073_471_icce_03_unarmed_dialog_and_non_consent_routes_preserve_behavior() {
    // 1. Gherkin Scenario 2: unarmed dialog ignores buffered Ctrl+End/Ctrl+Home and Enter.
    let notice = sample_notice();
    let mut unarmed = ImageConsentDialog::open(notice.clone());
    assert!(!unarmed.is_live());
    assert_eq!(unarmed.focus(), ConsentFocus::Deny);
    let snapshot_before = unarmed.clone();

    let ctrl_end = decode_ctrl_edge(KeyCode::End, KeyEventKind::Press);
    let ctrl_home = decode_ctrl_edge(KeyCode::Home, KeyEventKind::Press);
    for buffered in [ctrl_end.as_str(), ctrl_home.as_str(), "enter"] {
        assert_eq!(unarmed.handle_key(buffered), ConsentOutcome::Pending);
        assert_eq!(unarmed, snapshot_before);
        assert_eq!(unarmed.focus(), ConsentFocus::Deny);
        assert!(!unarmed.is_live());
    }

    // Pausing an armed dialog re-enforces the guard against Ctrl+End.
    unarmed.accept_input();
    assert_eq!(unarmed.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(unarmed.focus(), ConsentFocus::Allow);
    unarmed.pause_input();
    assert!(!unarmed.is_live());
    assert_eq!(unarmed.focus(), ConsentFocus::Deny);
    assert_eq!(unarmed.handle_key(&ctrl_end), ConsentOutcome::Pending);
    assert_eq!(unarmed.focus(), ConsentFocus::Deny);

    // 2. Live EditorApp unarmed overlay with recording stub: buffered Ctrl+End + Enter neither
    //    focuses Allow nor triggers any provider/credential call.
    let (mut live_unarmed, _dir, unarmed_calls, unarmed_lookups) =
        create_recording_app("alpha\nbeta\n");
    let _ = live_unarmed.render_frame(80, 24);
    open_consent_overlay(&mut live_unarmed);
    let before_doc = doc_snapshot(&live_unarmed);

    live_unarmed.handle_key(&ctrl_end);
    live_unarmed.handle_key("enter");
    assert!(live_unarmed.image_generation.modal());
    assert!(!live_unarmed.image_generation.pending());
    assert_eq!(unarmed_calls.load(Ordering::SeqCst), 0);
    assert_eq!(unarmed_lookups.load(Ordering::SeqCst), 0);
    assert!(!live_unarmed.image_generation.pending());
    let lines = live_unarmed
        .image_generation
        .lines(80)
        .expect("unarmed overlay stays open");
    assert!(
        lines.iter().any(|l| l.contains("[ Deny ]")),
        "unarmed Ctrl+End must leave focus on Deny: {lines:?}"
    );
    assert_eq!(doc_snapshot(&live_unarmed), before_doc);

    // 3. Preserved control when no consent dialog is open:
    //    decoded Ctrl+End / Ctrl+Home navigate document edges without opening consent.
    let (mut editor_app, _e_dir) = create_test_app("alpha\nbeta");
    let _ = editor_app.render_frame(80, 24);
    let before_bytes = editor_app.document_bytes();
    let before_rev = editor_app.editor_state.document.revision();

    send_ctrl_edge(&mut editor_app, KeyCode::End, KeyEventKind::Press);
    assert!(!editor_app.image_generation.modal());
    assert_eq!((editor_app.cursor_row, editor_app.cursor_col), (1, 4));

    send_ctrl_edge(&mut editor_app, KeyCode::Home, KeyEventKind::Press);
    assert!(!editor_app.image_generation.modal());
    assert_eq!((editor_app.cursor_row, editor_app.cursor_col), (0, 0));
    assert_eq!(editor_app.document_bytes(), before_bytes);
    assert_eq!(editor_app.editor_state.document.revision(), before_rev);
}
