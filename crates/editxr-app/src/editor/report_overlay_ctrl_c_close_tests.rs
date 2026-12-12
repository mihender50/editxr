//! R1084-253-ROCC-01..03: While either the System Doctor report
//! (`doctor_report.is_some()`) or the Audit Trail report (`audit_report.is_some()`)
//! owns input, decoded `Ctrl+C` (`Press` and `Repeat`) closes the report
//! identically to `Esc`/`Ctrl+G`, clearing the report and `notification` and
//! resetting `view_offsets.overlay_scroll` to `0`, while preserving document
//! bytes, revision, saved revision, dirty flag, caret, selection, seeded
//! clipboard (`Some(...)` even with an active selection), and full
//! `editxr_document::History`, as well as overlay scrolling, printable `"c"`
//! no-op, higher-priority owner shielding (`CommandPalette`, `Find`), and
//! closed-overlay `Ctrl+C` selection copy.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_document::History;
use editxr_terminal::decode_event;

use super::tests::create_test_app;
use super::{CellPosition, EditorApp, Frame};

fn decoded_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key({expected:?}) for {code:?} {modifiers:?} {kind:?}"
        );
    };
    assert_eq!(name, expected);
    name
}

fn frame_text(frame: &Frame) -> String {
    (0..frame.height().saturating_sub(1))
        .map(|row| {
            (0..frame.width())
                .filter_map(|col| frame.cell(CellPosition { row, col }))
                .filter(|cell| cell.width != 0)
                .map(|cell| cell.glyph.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sample_unicode_report(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|idx| format!("{prefix} café e\u{301} 漢字 界 🚀 line {idx:02}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_doctor_via_palette(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    for ch in "doctor".chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert!(
        app.doctor_report.is_some(),
        "precondition: doctor report should open via Command Palette"
    );
}

fn seed_dirty_state_with_history_selection_and_clipboard(app: &mut EditorApp, clip: &str) {
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(
        app.editor_state.document.history().can_undo(),
        "precondition: undo history should be non-empty"
    );
    assert!(
        app.editor_state.document.history().can_redo(),
        "precondition: redo history should be non-empty"
    );
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision(),
        "precondition: document should be dirty"
    );
    app.cursor_row = 0;
    app.cursor_col = 0;
    for _ in 0..6 {
        app.handle_key("shift+right");
    }
    assert!(
        app.selection_anchor_row.is_some(),
        "precondition: active selection required"
    );
    app.clipboard.set_internal_buffer(clip);
    app.scroll_offset = 1;
    let _ = app.render_frame(60, 12);
}

#[derive(Debug, PartialEq, Eq)]
struct ReportCloseSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    overlay_scroll: usize,
    clipboard: Option<String>,
    history: History,
    notification: Option<String>,
    doctor_open: bool,
    audit_open: bool,
    palette_query: Option<String>,
    find_query: Option<String>,
}

fn snapshot(app: &EditorApp) -> ReportCloseSnapshot {
    let revision = app.editor_state.document.revision().get();
    let saved_revision = app.editor_state.document.saved_revision().get();
    ReportCloseSnapshot {
        bytes: app.document_bytes(),
        revision,
        saved_revision,
        dirty: revision != saved_revision,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        overlay_scroll: app.view_offsets.overlay_scroll,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        doctor_open: app.doctor_report.is_some(),
        audit_open: app.audit_report.is_some(),
        palette_query: app
            .command_palette
            .is_open()
            .then(|| app.command_palette.query().to_owned()),
        find_query: app.find_query.clone(),
    }
}

fn setup_twin_overlay(app: &mut EditorApp, is_doctor: bool, viewport: (u16, u16)) {
    seed_dirty_state_with_history_selection_and_clipboard(app, "sentinel-clip-漢字");
    let _ = app.render_frame(viewport.0, viewport.1);
    if is_doctor {
        open_doctor_via_palette(app);
        app.notification = Some("Doctor report notice".to_owned());
    } else {
        app.audit_report = Some(sample_unicode_report("[Approved]", 24));
        app.notification = Some("Audit report notice".to_owned());
    }
    for _ in 0..3 {
        app.handle_key("down");
    }
    assert_eq!(app.view_offsets.overlay_scroll, 3);
}

fn verify_overlay_scroll_controls(app: &mut EditorApp) {
    let _ = app.render_frame(60, 10);
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.handle_key("k");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("page-down");
    assert!(app.view_offsets.overlay_scroll > 0);
    app.handle_key("page-up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("end");
    let bottom = app.view_offsets.overlay_scroll;
    assert!(bottom > 0);
    app.handle_key("home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("ctrl+end");
    assert_eq!(app.view_offsets.overlay_scroll, bottom);
    app.handle_key("ctrl+home");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M1 omitting "ctrl+c" from try_doctor_key, M2 omitting "ctrl+c" from try_audit_key, or M3 omitting view_offsets.overlay_scroll = 0 reset on "ctrl+c" fails this test).
// traceability: untraced - R1084-253-ROCC-01 (#253) decoded Ctrl+C (Press and Repeat) closes scrolled Doctor and Audit reports identically to Esc and Ctrl+G, clearing report and notification and resetting overlay_scroll to 0 while Release yields None.
#[test]
fn r1084_253_rocc_01_ctrl_c_closes_scrolled_doctor_and_audit_reports_like_esc_and_ctrl_g() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+C"
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");
    let initial = "alpha café 界\nbeta e\u{301} 🚀\ngamma\ndelta\n";

    for (is_doctor, kind, viewport) in [
        (true, KeyEventKind::Press, (60u16, 12u16)),
        (true, KeyEventKind::Repeat, (24u16, 8u16)),
        (false, KeyEventKind::Press, (60u16, 12u16)),
        (false, KeyEventKind::Repeat, (24u16, 8u16)),
    ] {
        let close_key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
        let abort_key = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
        let (mut candidate_app, _dir_cand) = create_test_app(initial);
        let (mut escape_twin, _dir_escape) = create_test_app(initial);
        let (mut abort_twin, _dir_abort) = create_test_app(initial);

        setup_twin_overlay(&mut candidate_app, is_doctor, viewport);
        setup_twin_overlay(&mut escape_twin, is_doctor, viewport);
        setup_twin_overlay(&mut abort_twin, is_doctor, viewport);

        candidate_app.handle_key(&close_key);
        escape_twin.handle_key(&esc_key);
        abort_twin.handle_key(&abort_key);

        assert!(
            candidate_app.doctor_report.is_none() && candidate_app.audit_report.is_none(),
            "decoded ctrl+c ({kind:?}) must close open report (is_doctor={is_doctor})"
        );
        assert_eq!(candidate_app.notification, None);
        assert_eq!(candidate_app.view_offsets.overlay_scroll, 0);
        assert_eq!(
            candidate_app.clipboard.internal_buffer(),
            Some("sentinel-clip-漢字")
        );
        assert_eq!(snapshot(&candidate_app), snapshot(&escape_twin));
        assert_eq!(snapshot(&candidate_app), snapshot(&abort_twin));
        let candidate_frame = frame_text(&candidate_app.render_frame(viewport.0, viewport.1));
        assert_eq!(
            candidate_frame,
            frame_text(&escape_twin.render_frame(viewport.0, viewport.1))
        );
        assert_eq!(
            candidate_frame,
            frame_text(&abort_twin.render_frame(viewport.0, viewport.1))
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M1 omitting "ctrl+c" in try_doctor_key, M2 omitting "ctrl+c" in try_audit_key, or M3 failing to reset overlay_scroll / falling through to selection copy fails this test).
// traceability: untraced - R1084-253-ROCC-01, R1084-253-ROCC-02 (#253) closing Doctor or Audit on Ctrl+C preserves document bytes, revision, saved revision, dirty flag, caret, selection, seeded clipboard, overlay scrolling, and full History.
#[test]
fn r1084_253_rocc_02_ctrl_c_close_preserves_document_clipboard_selection_and_history() {
    let initial = "first café 界\nsecond e\u{301} line\nthird 🚀 line\n";
    let (mut app, _dir) = create_test_app(initial);
    seed_dirty_state_with_history_selection_and_clipboard(&mut app, "sentinel-clipboard-日本語");

    // 1. Scrolled Doctor report preserves navigation keys and closes on Ctrl+C Press without copying selection.
    app.doctor_report = Some(sample_unicode_report("Doctor:", 24));
    verify_overlay_scroll_controls(&mut app);
    app.notification = Some("Doctor notice before Ctrl+C".to_owned());
    app.view_offsets.overlay_scroll = 5;
    let before_doc = snapshot(&app);
    assert!(before_doc.dirty && before_doc.doctor_open);

    let ctrl_c_press = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    app.handle_key(&ctrl_c_press);
    let after_doc = snapshot(&app);
    assert!(!after_doc.doctor_open && !after_doc.audit_open);
    assert_eq!(after_doc.notification, None);
    assert_eq!(after_doc.overlay_scroll, 0);
    assert_eq!(
        after_doc.clipboard.as_deref(),
        Some("sentinel-clipboard-日本語")
    );
    assert_eq!(after_doc.bytes, before_doc.bytes);
    assert_eq!(after_doc.revision, before_doc.revision);
    assert_eq!(after_doc.saved_revision, before_doc.saved_revision);
    assert!(after_doc.dirty);
    assert_eq!(after_doc.caret, before_doc.caret);
    assert_eq!(after_doc.byte_offset, before_doc.byte_offset);
    assert_eq!(after_doc.selection, before_doc.selection);
    assert_eq!(after_doc.doc_scroll, before_doc.doc_scroll);
    assert_eq!(after_doc.hscroll, before_doc.hscroll);
    assert_eq!(after_doc.history, before_doc.history);

    // 2. Scrolled Audit report preserves navigation keys and closes on Ctrl+C Repeat without copying selection.
    app.audit_report = Some(sample_unicode_report("[Approved]", 24));
    verify_overlay_scroll_controls(&mut app);
    app.notification = Some("Audit notice before Ctrl+C".to_owned());
    app.view_offsets.overlay_scroll = 4;
    let before_aud = snapshot(&app);
    assert!(before_aud.audit_open);

    let ctrl_c_repeat = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+c",
    );
    app.handle_key(&ctrl_c_repeat);
    let after_aud = snapshot(&app);
    assert!(!after_aud.audit_open && !after_aud.doctor_open);
    assert_eq!(after_aud.notification, None);
    assert_eq!(after_aud.overlay_scroll, 0);
    assert_eq!(
        after_aud.clipboard.as_deref(),
        Some("sentinel-clipboard-日本語")
    );
    assert_eq!(after_aud.bytes, before_aud.bytes);
    assert_eq!(after_aud.revision, before_aud.revision);
    assert_eq!(after_aud.saved_revision, before_aud.saved_revision);
    assert!(after_aud.dirty);
    assert_eq!(after_aud.caret, before_aud.caret);
    assert_eq!(after_aud.byte_offset, before_aud.byte_offset);
    assert_eq!(after_aud.selection, before_aud.selection);
    assert_eq!(after_aud.doc_scroll, before_aud.doc_scroll);
    assert_eq!(after_aud.hscroll, before_aud.hscroll);
    assert_eq!(after_aud.history, before_aud.history);
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M3 closing Doctor or Audit on printable "c", or M1/M2 omitting "ctrl+c" after higher-priority CommandPalette/Find closes fails this test).
// traceability: untraced - R1084-253-ROCC-03 (#253) printable c (Press and Repeat) keeps Doctor and Audit open without altering overlay_scroll, CommandPalette and Find shield open reports, and closed-overlay Ctrl+C copies selection.
#[test]
fn r1084_253_rocc_03_printable_c_noop_higher_owners_shield_and_closed_copy_preserved() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))),
        None
    );
    let plain_c_press = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "c",
    );
    let plain_c_repeat = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "c",
    );
    let ctrl_c = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    // 1. Printable "c" in open Doctor is a non-closing no-op; CommandPalette shields Doctor on first Ctrl+C.
    let (mut doc_app, _dir_doc) = create_test_app("alpha\nbeta\ngamma\n");
    seed_dirty_state_with_history_selection_and_clipboard(&mut doc_app, "pal-clip");
    doc_app.doctor_report = Some(sample_unicode_report("Doctor:", 20));
    doc_app.notification = Some("Doctor active".to_owned());
    doc_app.view_offsets.overlay_scroll = 2;
    let before_doc_c = snapshot(&doc_app);

    doc_app.handle_key(&plain_c_press);
    doc_app.handle_key(&plain_c_repeat);
    assert_eq!(
        snapshot(&doc_app),
        before_doc_c,
        "printable c (Press and Repeat) must keep Doctor open and state unchanged"
    );

    doc_app.open_command_palette();
    doc_app.command_palette.set_query("doctor");
    assert!(doc_app.command_palette.is_open());
    doc_app.handle_key(&ctrl_c);
    assert!(
        !doc_app.command_palette.is_open(),
        "first Ctrl+C must close higher-priority CommandPalette"
    );
    assert!(
        doc_app.doctor_report.is_some(),
        "CommandPalette must shield underlying Doctor report on first Ctrl+C"
    );
    assert_eq!(doc_app.view_offsets.overlay_scroll, 2);
    assert_eq!(doc_app.clipboard.internal_buffer(), Some("pal-clip"));

    doc_app.handle_key(&ctrl_c);
    assert!(
        doc_app.doctor_report.is_none(),
        "uncovered Doctor report must close on subsequent Ctrl+C"
    );
    assert_eq!(doc_app.view_offsets.overlay_scroll, 0);
    assert_eq!(doc_app.notification, None);
    assert_eq!(doc_app.clipboard.internal_buffer(), Some("pal-clip"));

    // 2. Printable "c" in open Audit is a non-closing no-op; Find shields Audit while open.
    let (mut aud_app, _dir_aud) = create_test_app("alpha\nbeta\ngamma\n");
    seed_dirty_state_with_history_selection_and_clipboard(&mut aud_app, "find-clip");
    aud_app.audit_report = Some(sample_unicode_report("[Approved]", 20));
    aud_app.notification = Some("Audit active".to_owned());
    aud_app.view_offsets.overlay_scroll = 3;
    let before_aud_c = snapshot(&aud_app);

    aud_app.handle_key(&plain_c_press);
    aud_app.handle_key(&plain_c_repeat);
    assert_eq!(
        snapshot(&aud_app),
        before_aud_c,
        "printable c (Press and Repeat) must keep Audit open and state unchanged"
    );

    for cancel_key in [ctrl_c.as_str(), "esc"] {
        aud_app.find_query = Some("alpha".to_owned());
        aud_app.find_notice = Some("1 of 1 matches".to_owned());
        let mut expected = snapshot(&aud_app);
        expected.find_query = None;
        aud_app.handle_key(cancel_key);
        assert!(aud_app.find_query.is_none() && aud_app.find_notice.is_none());
        assert!(aud_app.audit_report.is_some() && aud_app.view_offsets.overlay_scroll == 3);
        assert_eq!(aud_app.clipboard.internal_buffer(), Some("find-clip"));
        assert_eq!(snapshot(&aud_app), expected);
        assert_eq!(snapshot(&aud_app), before_aud_c);
    }
    aud_app.handle_key(&ctrl_c);
    assert!(
        aud_app.audit_report.is_none(),
        "uncovered Audit report must close on Ctrl+C after Find closes"
    );
    assert_eq!(aud_app.view_offsets.overlay_scroll, 0);
    assert_eq!(aud_app.notification, None);
    assert_eq!(aud_app.clipboard.internal_buffer(), Some("find-clip"));

    // 3. Closed overlays preserve normal editor Ctrl+C selection copy.
    assert_closed_overlays_preserve_selection_copy(&ctrl_c);
}

fn assert_closed_overlays_preserve_selection_copy(ctrl_c: &str) {
    let (mut copy_app, _dir_copy) = create_test_app("cobalt café\nsecond line\n");
    copy_app.clipboard.set_internal_buffer("before-copy");
    for _ in 0..11 {
        copy_app.handle_key("shift+right");
    }
    let before_bytes = copy_app.document_bytes();
    let before_rev = copy_app.editor_state.document.revision();

    assert!(!copy_app.try_doctor_key(ctrl_c));
    assert!(!copy_app.try_audit_key(ctrl_c));
    copy_app.handle_key(ctrl_c);

    assert!(copy_app.doctor_report.is_none() && copy_app.audit_report.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("cobalt café"),
        "closed-overlay Ctrl+C must copy the active selection"
    );
    assert_eq!(copy_app.document_bytes(), before_bytes);
    assert_eq!(copy_app.editor_state.document.revision(), before_rev);
}
