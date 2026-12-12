//! R1072-471-IMAGE-CONSENT-CTRL-G-DENY-01..03: Ctrl+G denies a live image-consent
//! dialog from either focus without returning a grant token, remains ignored while
//! unarmed, and preserves ordinary Ctrl+G routing when the dialog is not active.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_imagegen::worker::ConsentTerms;
use editxr_imagegen::ConsentNotice;
use editxr_terminal::decode_event;

use super::{ConsentFocus, ConsentOutcome, ImageConsentDialog};
use crate::editor::tests::create_test_app;
use crate::editor::{paint_admitted_frame, EditorApp, Screen};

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

fn decoded_ctrl_g(ch: char, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char(ch),
        KeyModifiers::CONTROL,
        kind,
    ));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!("expected decode_event to produce InputEvent::Key for Ctrl+{ch}");
    };
    assert_eq!(name, "ctrl+g");
    name
}

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("fixtures are UTF-8")
}

fn open_consent_overlay(app: &mut EditorApp) {
    super::super::image_generation::enable_generation_for_test(app);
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

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (ignoring ctrl+g or mapping ctrl+g to Granted fails this test).
// traceability: untraced - R1072-471-IMAGE-CONSENT-CTRL-G-DENY-01 (#471) live image-consent dialog returns Denied on Ctrl+G from both Deny and Allow focus without returning a grant token; F-059 manifest mapping is protected.
#[test]
fn r1072_471_iccg_01_live_ctrl_g_denies_from_deny_and_allow_focus() {
    let notice = sample_notice();

    // Unchanged unknown-key and Enter-only grant controls on a live dialog.
    let mut control = ImageConsentDialog::new(notice.clone());
    for stray in ["y", "Y", "space", "ctrl+y", "alt+g", "g", "f1"] {
        assert_eq!(
            control.handle_key(stray),
            ConsentOutcome::Pending,
            "unknown key {stray:?} must stay Pending"
        );
        assert_eq!(control.focus(), ConsentFocus::Deny);
    }
    assert_eq!(control.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(control.focus(), ConsentFocus::Allow);
    assert_eq!(
        control.handle_key("enter"),
        ConsentOutcome::Granted(notice.token.clone()),
        "Enter on Allow still grants the notice token"
    );

    // Live dialog with default Deny focus: decoded Ctrl+G (press, repeat, uppercase) denies.
    for (ch, kind) in [
        ('g', KeyEventKind::Press),
        ('g', KeyEventKind::Repeat),
        ('G', KeyEventKind::Press),
    ] {
        let key = decoded_ctrl_g(ch, kind);
        let mut deny_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(deny_focused.focus(), ConsentFocus::Deny);
        assert_eq!(
            deny_focused.handle_key(&key),
            ConsentOutcome::Denied,
            "Ctrl+G on Deny focus must return Denied"
        );
    }
    let mut upper_raw = ImageConsentDialog::new(notice.clone());
    assert_eq!(upper_raw.handle_key("CTRL+G"), ConsentOutcome::Denied);

    // Gherkin Scenario 1: live dialog with Allow focused (via Tab or End) -> Ctrl+G returns Denied, never Granted.
    for focus_key in ["tab", "end", "right", "j", "l"] {
        let key = decoded_ctrl_g('g', KeyEventKind::Press);
        let mut allow_focused = ImageConsentDialog::new(notice.clone());
        assert_eq!(allow_focused.handle_key(focus_key), ConsentOutcome::Pending);
        assert_eq!(allow_focused.focus(), ConsentFocus::Allow);
        let outcome = allow_focused.handle_key(&key);
        assert_eq!(
            outcome,
            ConsentOutcome::Denied,
            "Ctrl+G with Allow focused via {focus_key} must return Denied and never a grant token"
        );
    }
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (moving ctrl+g cancellation ahead of the !self.live arming guard fails this test).
// traceability: untraced - R1072-471-IMAGE-CONSENT-CTRL-G-DENY-02 (#471) unarmed image-consent dialog ignores buffered Ctrl+G until accept_input arms the dialog; F-059 manifest mapping is protected.
#[test]
fn r1072_471_iccg_02_unarmed_ctrl_g_stays_pending_until_accept_input() {
    let notice = sample_notice();
    let mut dialog = ImageConsentDialog::open(notice.clone());
    assert!(!dialog.is_live(), "open dialog starts unarmed");
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    let snapshot_before = dialog.clone();

    // Gherkin Scenario 2: buffered Ctrl+G (and other keys) before accept_input returns Pending and changes nothing.
    let key = decoded_ctrl_g('g', KeyEventKind::Press);
    assert_eq!(
        dialog.handle_key(&key),
        ConsentOutcome::Pending,
        "unarmed dialog must ignore buffered Ctrl+G"
    );
    assert_eq!(dialog, snapshot_before);
    assert!(!dialog.is_live());
    assert_eq!(dialog.focus(), ConsentFocus::Deny);

    for buffered in ["CTRL+G", "tab", "end", "enter"] {
        assert_eq!(
            dialog.handle_key(buffered),
            ConsentOutcome::Pending,
            "unarmed dialog must ignore {buffered}"
        );
        assert_eq!(dialog, snapshot_before);
    }

    // Pausing an armed dialog also re-enforces the unarmed guard against Ctrl+G.
    dialog.accept_input();
    assert!(dialog.is_live());
    assert_eq!(dialog.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Allow);
    dialog.pause_input();
    assert!(!dialog.is_live());
    assert_eq!(dialog.focus(), ConsentFocus::Deny);
    assert_eq!(
        dialog.handle_key(&key),
        ConsentOutcome::Pending,
        "paused dialog must ignore Ctrl+G until re-armed"
    );

    // Once armed via accept_input, Ctrl+G denies from Allow focus (and existing token was preserved).
    dialog.accept_input();
    assert!(dialog.is_live());
    assert_eq!(dialog.handle_key("tab"), ConsentOutcome::Pending);
    assert_eq!(dialog.focus(), ConsentFocus::Allow);
    assert_eq!(
        dialog.handle_key(&key),
        ConsentOutcome::Denied,
        "armed dialog must deny on Ctrl+G"
    );
}

// mutant: crates/editxr-app/src/editor/image_consent.rs::handle_key (mapping ctrl+g to Granted or ignoring ctrl+g in the live consent overlay fails this test).
// traceability: untraced - R1072-471-IMAGE-CONSENT-CTRL-G-DENY-01 R1072-471-IMAGE-CONSENT-CTRL-G-DENY-03 (#471) EditorApp consent overlay cancels on decoded Ctrl+G without editing the document or expanding worker authority, and preserves ordinary Ctrl+G when the dialog is not the active input owner.
#[test]
fn r1072_471_iccg_03_overlay_cancel_keeps_doc_and_preserves_idle_ctrl_g() {
    // 1. Preserved control when the consent dialog is NOT the active input owner:
    //    In Emacs mode with active mark, Ctrl+G cancels the mark without editing.
    let (mut emacs_app, _emacs_dir) = create_test_app("alpha\nbeta\n");
    let _ = emacs_app.render_frame(80, 24);
    if !emacs_app.raw_view {
        emacs_app.handle_key("ctrl+r");
    }
    emacs_app.emacs_toggle();
    assert!(emacs_app.emacs.enabled);
    emacs_app.handle_key("ctrl+space");
    emacs_app.handle_key("right");
    assert_eq!(emacs_app.selection_range(), Some((0, 1)));
    let key = decoded_ctrl_g('g', KeyEventKind::Press);
    emacs_app.handle_key(&key);
    assert_eq!(
        emacs_app.selection_range(),
        None,
        "ordinary Emacs Ctrl+G cancels active mark when consent dialog is not open"
    );
    assert_eq!(doc_text(&emacs_app), "alpha\nbeta\n");

    // 2. Open the consent dialog on an EditorApp with history and selection.
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 0;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(4);

    open_consent_overlay(&mut app);
    let state_before = (
        app.document_bytes(),
        app.editor_state.document.revision(),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.editor_state.document.history().clone(),
    );

    // Buffered Ctrl+G before arming keeps the consent dialog open on Deny without editing.
    app.handle_key(&key);
    assert!(
        app.image_generation.modal(),
        "unarmed consent overlay stays open on buffered Ctrl+G"
    );
    assert!(!app.image_generation.pending());
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.editor_state.document.history().clone(),
        ),
        state_before
    );

    // Arm the consent dialog, focus Allow, and press decoded Ctrl+G:
    // must cancel the dialog without starting a worker flight or editing the document.
    arm_consent_overlay(&mut app);
    app.handle_key("tab");
    let allow_lines = app
        .image_generation
        .lines(80)
        .expect("consent overlay still open");
    assert!(
        allow_lines.iter().any(|l| l.contains("[ Allow ]")),
        "Allow is focused before Ctrl+G: {allow_lines:?}"
    );

    app.handle_key(&key);
    assert!(
        !app.image_generation.modal(),
        "armed consent overlay must close on Ctrl+G"
    );
    assert!(
        !app.image_generation.pending(),
        "Ctrl+G denial must never start a worker flight"
    );
    assert!(app.image_generation.lines(80).is_none());
    assert_eq!(
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.editor_state.document.history().clone(),
        ),
        state_before,
        "Ctrl+G cancellation must not edit the document or alter caret/selection/history"
    );

    // 3. Once the consent dialog is closed, Ctrl+G takes the ordinary default-profile route
    //    (inserting an image reference on the caret line, F-049-UBI-01).
    app.clear_selection();
    app.handle_key(&key);
    assert!(!app.image_generation.modal());
    assert!(!app.image_generation.pending());
    assert!(
        doc_text(&app).contains("![image]("),
        "when consent dialog is closed, ordinary Ctrl+G inserts an image reference: {:?}",
        doc_text(&app)
    );
}
