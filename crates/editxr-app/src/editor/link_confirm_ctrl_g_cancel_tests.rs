//! R1080-253-LCCG-01..03: Open Link confirmation modal `Ctrl+G` (`Press` and `Repeat`) cancels
//! identically to `Esc` and `Ctrl+C` across fitting (`80x24`) and narrow non-fitting viewports
//! while `Release` is ignored, preserving trust flags, pending link opener effects, document
//! bytes, revision, dirty state, caret, selection, and undo/redo history, keeping printable `'g'`
//! inert inside the modal, and preserving closed-modal `Ctrl+G` Insert Image routing.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::WorkspaceTrust;
use editxr_terminal::decode_event;

use super::multi_cursor::SecondaryCursor;
use super::tests::create_test_app;
use super::{loop_step, CellPosition, EditorApp, Frame, Screen};

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkConfirmSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    is_clean: bool,
    path: PathBuf,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    secondary_cursors: Vec<SecondaryCursor>,
    history: editxr_document::History,
    active_tab: usize,
    parked_tabs: usize,
    link_trust: WorkspaceTrust,
    link_confirmed: [bool; 2],
    link_pending_active: bool,
}

fn snapshot(app: &EditorApp) -> LinkConfirmSnapshot {
    LinkConfirmSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        is_clean: app.editor_state.document.is_clean(),
        path: app.session.resolved_path().to_path_buf(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        secondary_cursors: app.secondary_cursors().to_vec(),
        history: app.editor_state.document.history().clone(),
        active_tab: app.tabs.active,
        parked_tabs: app.tabs.parked.len(),
        link_trust: app.link_trust,
        link_confirmed: app.link_confirmed,
        link_pending_active: app.link_pending.is_some(),
    }
}

fn frame_body_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for row in 0..frame.height().saturating_sub(1) {
        for col in 0..frame.width() {
            if let Some(cell) = frame.cell(CellPosition { row, col }) {
                if cell.width > 0 {
                    out.push_str(&cell.glyph);
                }
            }
        }
        out.push('\n');
    }
    out
}

fn send_decoded_event(app: &mut EditorApp, viewport: (u16, u16), event: &Event) -> InputEvent {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let ret = decoded.clone();
    let mut screen = Screen::default();
    let mut pending = Some(decoded);
    loop_step(
        app,
        &mut screen,
        viewport,
        &mut |_: &Frame| Ok(()),
        &mut |timeout| {
            if timeout.is_zero() {
                Ok(None)
            } else {
                Ok(pending.take())
            }
        },
    )
    .expect("loop_step succeeds");
    ret
}

fn send_ctrl_g(app: &mut EditorApp, viewport: (u16, u16), kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, viewport, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+g".to_owned()));
}

fn send_esc(app: &mut EditorApp, viewport: (u16, u16), kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Esc,
        KeyModifiers::NONE,
        kind,
    ));
    let decoded = send_decoded_event(app, viewport, &event);
    assert_eq!(decoded, InputEvent::Key("esc".to_owned()));
}

fn send_ctrl_c(app: &mut EditorApp, viewport: (u16, u16), kind: KeyEventKind) {
    let event = Event::Key(KeyEvent::new_with_kind(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        kind,
    ));
    let decoded = send_decoded_event(app, viewport, &event);
    assert_eq!(decoded, InputEvent::Key("ctrl+c".to_owned()));
}

fn open_dirty_link_confirmation(
    source: &str,
    viewport: (u16, u16),
) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(source);
    let _ = app.render_frame(viewport.0, viewport.1);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("down");
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert!(!app.editor_state.document.is_clean());

    app.cursor_row = 0;
    app.cursor_col = 1;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(4);
    app.link_trust = WorkspaceTrust::Trusted;
    let _ = app.render_frame(viewport.0, viewport.1);
    app.handle_key("ctrl+enter");
    assert!(
        app.link_confirmation.is_some(),
        "Ctrl+Enter on link at {viewport:?} must open link_confirmation"
    );
    (app, dir)
}

fn assert_enter_refused_on_narrow_viewport(url: &str, viewport: (u16, u16)) {
    let source = format!("[label]({url})\nsecond line\n");
    let (mut narrow_ctrl, _d) = open_dirty_link_confirmation(&source, viewport);
    assert!(!EditorApp::link_confirmation_fits(url, viewport));
    narrow_ctrl.link_trust = WorkspaceTrust::Restricted;
    narrow_ctrl.handle_key("enter");
    assert!(
        narrow_ctrl.link_confirmation.is_some(),
        "Enter on narrow non-fitting viewport {viewport:?} must refuse consent and keep modal open"
    );
    assert!(narrow_ctrl
        .notification
        .as_deref()
        .unwrap_or_default()
        .contains("enlarge terminal"));
}

// mutant: crates/editxr-app/src/editor.rs::confirm_open_link (M1 omitting "ctrl+g" from the allowed-key guard or M2 failing to cancel link_confirmation on "ctrl+g" fails this test).
// traceability: untraced - R1080-253-LCCG-01 (#253) while link_confirmation owns input, decoded Ctrl+G Press and Repeat cancel identically to Esc and Ctrl+C across fitting (80x24) and narrow non-fitting viewports while Release yields None.
#[test]
fn r1080_253_lccg_01_ctrl_g_press_and_repeat_cancel_like_esc_and_ctrl_c_across_fitting_and_narrow_viewports(
) {
    for (code, mods) in [
        (KeyCode::Char('g'), KeyModifiers::CONTROL),
        (KeyCode::Esc, KeyModifiers::NONE),
        (KeyCode::Char('c'), KeyModifiers::CONTROL),
    ] {
        let rel = Event::Key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Release));
        assert_eq!(decode_event(&rel), None);
    }

    let short_url = "https://example.com/docs?q=1".to_owned();
    let long_url = format!("https://{}example:8443/path", "long-label.".repeat(20));
    assert!(EditorApp::link_confirmation_fits(&short_url, (80, 24)));
    assert!(!EditorApp::link_confirmation_fits(&long_url, (24, 8)));
    assert!(!EditorApp::link_confirmation_fits(&long_url, (3, 8)));
    assert_enter_refused_on_narrow_viewport(&long_url, (24, 8));
    assert_enter_refused_on_narrow_viewport(&long_url, (3, 8));

    for (url, viewport) in [
        (short_url.as_str(), (80_u16, 24_u16)),
        (long_url.as_str(), (80_u16, 24_u16)),
        (long_url.as_str(), (24_u16, 8_u16)),
        (long_url.as_str(), (3_u16, 8_u16)),
    ] {
        let source = format!("[label]({url})\nsecond line\n");
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let (mut cand_app, _dc) = open_dirty_link_confirmation(&source, viewport);
            let (mut esc_app, _de) = open_dirty_link_confirmation(&source, viewport);
            let (mut copy_app, _dcp) = open_dirty_link_confirmation(&source, viewport);

            let before_cand = snapshot(&cand_app);
            let before_esc = snapshot(&esc_app);
            let before_copy = snapshot(&copy_app);

            send_ctrl_g(&mut cand_app, viewport, kind);
            send_esc(&mut esc_app, viewport, kind);
            send_ctrl_c(&mut copy_app, viewport, kind);

            for (label, app, before) in [
                ("ctrl+g", &cand_app, &before_cand),
                ("esc", &esc_app, &before_esc),
                ("ctrl+c", &copy_app, &before_copy),
            ] {
                assert!(
                    app.link_confirmation.is_none(),
                    "{label} ({kind:?}) at {viewport:?} must clear link_confirmation"
                );
                assert_eq!(
                    app.notification.as_deref(),
                    Some("Open Link cancelled"),
                    "{label} ({kind:?}) at {viewport:?}"
                );
                assert_eq!(app.link_confirmed, [false, false]);
                assert!(app.link_pending.is_none());
                assert_eq!(&snapshot(app), before, "{label} ({kind:?}) at {viewport:?}");
            }

            let norm_cand = snapshot(&cand_app);
            let mut norm_esc = snapshot(&esc_app);
            let mut norm_copy = snapshot(&copy_app);
            norm_esc.path.clone_from(&norm_cand.path);
            norm_copy.path.clone_from(&norm_cand.path);
            assert_eq!(norm_cand, norm_esc);
            assert_eq!(norm_cand, norm_copy);
            assert_eq!(
                frame_body_text(&mut cand_app, viewport.0, viewport.1),
                frame_body_text(&mut esc_app, viewport.0, viewport.1)
            );
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::confirm_open_link (M2 falling through "ctrl+g" into URL execution / trust mutation or M1 omitting "ctrl+g" fails this test).
// traceability: untraced - R1080-253-LCCG-02 (#253) cancelling on Ctrl+G preserves link_confirmed trust flags, pending opener effects, document bytes, revision, dirty state, caret, selection, and real undo/redo history.
#[test]
fn r1080_253_lccg_02_ctrl_g_preserves_trust_opener_document_history_selection_and_undo_redo_replay()
{
    let (mut twin_a, _da) = create_test_app("alpha\n");
    let (mut twin_b, _db) = create_test_app("alpha\n");
    for k in ["x", "!", "ctrl+z"] {
        twin_a.handle_key(k);
    }
    for k in ["x", "?", "ctrl+z"] {
        twin_b.handle_key(k);
    }
    assert_ne!(snapshot(&twin_a), snapshot(&twin_b));

    let long_url = format!("https://{}example:8443/path", "long-label.".repeat(20));
    for (url, viewport, trust_after_open) in [
        (
            "https://example.com/x",
            (80_u16, 24_u16),
            WorkspaceTrust::Trusted,
        ),
        (
            "http://example.com/plain",
            (80_u16, 24_u16),
            WorkspaceTrust::Restricted,
        ),
        (long_url.as_str(), (24_u16, 8_u16), WorkspaceTrust::Trusted),
    ] {
        let source = format!("[label]({url})\nsecond line\n");
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let (mut app, _dir) = open_dirty_link_confirmation(&source, viewport);
            assert!(app.add_secondary_cursor_at(1, 1));
            app.link_trust = trust_after_open;
            let before = snapshot(&app);

            send_ctrl_g(&mut app, viewport, kind);
            assert!(app.link_confirmation.is_none());
            assert_eq!(app.notification.as_deref(), Some("Open Link cancelled"));
            assert_eq!(app.link_confirmed, [false, false]);
            assert!(app.link_pending.is_none());
            assert_eq!(snapshot(&app), before);

            // Real post-cancel undo and redo replay proves history stack integrity.
            let rev_before_redo = app.editor_state.document.revision();
            app.handle_key("ctrl+y");
            assert!(app.editor_state.document.revision() > rev_before_redo);
            app.handle_key("ctrl+z");
            assert_eq!(app.document_bytes(), before.bytes);
            assert_eq!(app.editor_state.document.history(), &before.history);
        }
    }
}

// mutant: crates/editxr-app/src/editor.rs::confirm_open_link (M3 cancelling link_confirmation on printable "g" or breaking closed-confirmation Ctrl+G Insert Image routing fails this test).
// traceability: untraced - R1080-253-LCCG-03 (#253) printable "g" leaves link_confirmation open without mutating state, and closed-confirmation Ctrl+G preserves Insert Image routing.
#[test]
fn r1080_253_lccg_03_printable_g_keeps_confirmation_open_and_closed_ctrl_g_preserves_insert_image()
{
    let long_url = format!("https://{}example:8443/path", "long-label.".repeat(20));
    for (url, viewport) in [
        ("https://example.com/x", (80_u16, 24_u16)),
        (long_url.as_str(), (24_u16, 8_u16)),
    ] {
        let source = format!("[label]({url})\nsecond line\n");
        let (mut app, _dir) = open_dirty_link_confirmation(&source, viewport);
        let expected_confirm = app.link_confirmation.clone();
        let expected_notice = app.notification.clone();
        let before = snapshot(&app);

        for (ch, kind) in [
            ('g', KeyEventKind::Press),
            ('g', KeyEventKind::Repeat),
            ('G', KeyEventKind::Press),
        ] {
            let ev = Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char(ch),
                KeyModifiers::NONE,
                kind,
            ));
            let decoded = send_decoded_event(&mut app, viewport, &ev);
            assert_eq!(decoded, InputEvent::Key(ch.to_string()));
            assert_eq!(
                app.link_confirmation, expected_confirm,
                "printable {ch:?} ({kind:?}) must keep link_confirmation open at {viewport:?}"
            );
            assert_eq!(app.notification, expected_notice);
            assert_eq!(snapshot(&app), before);
        }

        // Subsequent Ctrl+G still cancels cleanly.
        send_ctrl_g(&mut app, viewport, KeyEventKind::Press);
        assert!(app.link_confirmation.is_none());
        assert_eq!(app.notification.as_deref(), Some("Open Link cancelled"));
        assert_eq!(snapshot(&app), before);
    }

    // Closed-confirmation Ctrl+G preserves Insert Image routing identically to Ctrl+Shift+I.
    let (mut closed_ctrl_g, _dcg) = create_test_app("hello world\nsecond line\n");
    let (mut primary_img, _dpi) = create_test_app("hello world\nsecond line\n");
    let _ = closed_ctrl_g.render_frame(80, 24);
    let _ = primary_img.render_frame(80, 24);
    assert!(closed_ctrl_g.link_confirmation.is_none());

    send_ctrl_g(&mut closed_ctrl_g, (80, 24), KeyEventKind::Press);
    primary_img.handle_key("ctrl+shift+i");

    assert!(closed_ctrl_g.link_confirmation.is_none());
    assert_eq!(closed_ctrl_g.document_bytes(), primary_img.document_bytes());
    assert_eq!(
        closed_ctrl_g.editor_state.document.revision(),
        primary_img.editor_state.document.revision()
    );
    assert_eq!(closed_ctrl_g.notification, primary_img.notification);
}
