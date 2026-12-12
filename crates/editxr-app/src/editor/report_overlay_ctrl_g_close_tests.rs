//! R1077-253-ROCG-01..03: While either the System Doctor report
//! (`doctor_report.is_some()`) or the Audit Trail report (`audit_report.is_some()`)
//! owns input, decoded `Ctrl+G` (Press and Repeat) closes the report identically
//! to `Esc`, clearing the report and `notification` and resetting
//! `view_offsets.overlay_scroll` to `0`, while leaving document bytes, revision,
//! dirty state, caret, selection, and undo/redo history unchanged, and preserving
//! printable `"g"` as a non-closing no-op, higher-priority owner shielding
//! (Command Palette and Find), and closed-report Insert Image routing.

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

fn seed_dirty_state_with_history_and_selection(app: &mut EditorApp) {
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
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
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
        history: app.editor_state.document.history().clone(),
        notification: app.notification.clone(),
        doctor_open: app.doctor_report.is_some(),
        audit_open: app.audit_report.is_some(),
        palette_query: app.command_palette.is_open().then(String::new),
        find_query: app.find_query.clone(),
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M1 omitting "ctrl+g" from try_doctor_key, M2 omitting "ctrl+g" from try_audit_key, or M3 failing to reset view_offsets.overlay_scroll to 0 on "ctrl+g" fails this test).
// traceability: untraced - R1077-253-ROCG-01 (#253) decoded Ctrl+G (Press and Repeat) closes scrolled Doctor and Audit reports identically to Esc, clearing report and notification and resetting overlay_scroll to 0 while Release decodes to None.
#[test]
fn r1077_253_rocg_01_ctrl_g_closes_scrolled_doctor_and_audit_reports_like_esc() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+G"
    );

    let esc_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (is_doctor, kind, viewport) in [
        (true, KeyEventKind::Press, (60u16, 12u16)),
        (true, KeyEventKind::Repeat, (24u16, 8u16)),
        (false, KeyEventKind::Press, (60u16, 12u16)),
        (false, KeyEventKind::Repeat, (24u16, 8u16)),
    ] {
        let ctrl_g = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");
        let initial = "alpha café 界\nbeta e\u{301} 🚀\ngamma\ndelta\n";
        let (mut cg_app, _dir_cg) = create_test_app(initial);
        let (mut esc_app, _dir_esc) = create_test_app(initial);
        let _ = cg_app.render_frame(viewport.0, viewport.1);
        let _ = esc_app.render_frame(viewport.0, viewport.1);

        if is_doctor {
            open_doctor_via_palette(&mut cg_app);
            open_doctor_via_palette(&mut esc_app);
            cg_app.notification = Some("Doctor report notice".to_owned());
            esc_app.notification = Some("Doctor report notice".to_owned());
        } else {
            let report = sample_unicode_report("[Approved]", 24);
            cg_app.audit_report = Some(report.clone());
            esc_app.audit_report = Some(report);
            cg_app.notification = Some("Audit report notice".to_owned());
            esc_app.notification = Some("Audit report notice".to_owned());
        }

        for _ in 0..3 {
            cg_app.handle_key("down");
            esc_app.handle_key("down");
        }
        assert_eq!(cg_app.view_offsets.overlay_scroll, 3);
        assert_eq!(esc_app.view_offsets.overlay_scroll, 3);

        cg_app.handle_key(&ctrl_g);
        esc_app.handle_key(&esc_key);

        assert!(
            cg_app.doctor_report.is_none(),
            "decoded ctrl+g ({kind:?}) must close Doctor report (is_doctor={is_doctor})"
        );
        assert!(
            cg_app.audit_report.is_none(),
            "decoded ctrl+g ({kind:?}) must close Audit report (is_doctor={is_doctor})"
        );
        assert_eq!(
            cg_app.notification, None,
            "decoded ctrl+g ({kind:?}) must clear notification (is_doctor={is_doctor})"
        );
        assert_eq!(
            cg_app.view_offsets.overlay_scroll, 0,
            "decoded ctrl+g ({kind:?}) must reset overlay_scroll to 0 (is_doctor={is_doctor})"
        );
        assert_eq!(
            snapshot(&cg_app),
            snapshot(&esc_app),
            "decoded ctrl+g ({kind:?}) state must match Esc twin (is_doctor={is_doctor})"
        );
        assert_eq!(
            frame_text(&cg_app.render_frame(viewport.0, viewport.1)),
            frame_text(&esc_app.render_frame(viewport.0, viewport.1)),
            "rendered frame after ctrl+g close must match Esc twin"
        );
    }
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M1 omitting "ctrl+g" in try_doctor_key, M2 omitting "ctrl+g" in try_audit_key, or M3 failing to reset overlay_scroll / falling through to Insert Image fails this test).
// traceability: untraced - R1077-253-ROCG-01, R1077-253-ROCG-02 (#253) closing Doctor or Audit on Ctrl+G preserves document bytes, revision, dirty state, caret, selection, and undo/redo history without inserting an image template.
#[test]
fn r1077_253_rocg_02_ctrl_g_close_preserves_document_dirty_caret_selection_and_history() {
    let initial = "first café 界\nsecond e\u{301} line\nthird 🚀 line\n";
    let (mut app, _dir) = create_test_app(initial);
    seed_dirty_state_with_history_and_selection(&mut app);

    // 1. Scrolled Doctor report with active notification.
    app.doctor_report = Some(sample_unicode_report("Doctor:", 22));
    app.notification = Some("Doctor notice before Ctrl+G".to_owned());
    app.view_offsets.overlay_scroll = 5;
    let before_doctor = snapshot(&app);
    assert!(before_doctor.dirty);
    assert!(before_doctor.history.can_undo());
    assert!(before_doctor.history.can_redo());
    assert!(before_doctor.doctor_open);
    assert_eq!(before_doctor.overlay_scroll, 5);

    let ctrl_g_press = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g_press);

    let after_doctor = snapshot(&app);
    assert!(
        !after_doctor.doctor_open,
        "Ctrl+G Press must close open Doctor report"
    );
    assert!(!after_doctor.audit_open);
    assert_eq!(after_doctor.notification, None);
    assert_eq!(after_doctor.overlay_scroll, 0);
    assert_eq!(after_doctor.bytes, before_doctor.bytes);
    assert!(
        !String::from_utf8_lossy(&after_doctor.bytes).contains("![image]("),
        "closing Doctor on Ctrl+G must never insert an image template"
    );
    assert_eq!(after_doctor.revision, before_doctor.revision);
    assert_eq!(after_doctor.saved_revision, before_doctor.saved_revision);
    assert!(after_doctor.dirty);
    assert_eq!(after_doctor.caret, before_doctor.caret);
    assert_eq!(after_doctor.byte_offset, before_doctor.byte_offset);
    assert_eq!(after_doctor.selection, before_doctor.selection);
    assert_eq!(after_doctor.doc_scroll, before_doctor.doc_scroll);
    assert_eq!(after_doctor.hscroll, before_doctor.hscroll);
    assert_eq!(after_doctor.history, before_doctor.history);

    // 2. Scrolled Audit report with active notification.
    app.audit_report = Some(sample_unicode_report("[Approved]", 22));
    app.notification = Some("Audit notice before Ctrl+G".to_owned());
    app.view_offsets.overlay_scroll = 4;
    let before_audit = snapshot(&app);
    assert!(before_audit.audit_open);
    assert_eq!(before_audit.overlay_scroll, 4);

    let ctrl_g_repeat = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+g",
    );
    app.handle_key(&ctrl_g_repeat);

    let after_audit = snapshot(&app);
    assert!(
        !after_audit.audit_open,
        "Ctrl+G Repeat must close open Audit report"
    );
    assert!(!after_audit.doctor_open);
    assert_eq!(after_audit.notification, None);
    assert_eq!(after_audit.overlay_scroll, 0);
    assert_eq!(after_audit.bytes, before_audit.bytes);
    assert!(
        !String::from_utf8_lossy(&after_audit.bytes).contains("![image]("),
        "closing Audit on Ctrl+G must never insert an image template"
    );
    assert_eq!(after_audit.revision, before_audit.revision);
    assert_eq!(after_audit.saved_revision, before_audit.saved_revision);
    assert!(after_audit.dirty);
    assert_eq!(after_audit.caret, before_audit.caret);
    assert_eq!(after_audit.byte_offset, before_audit.byte_offset);
    assert_eq!(after_audit.selection, before_audit.selection);
    assert_eq!(after_audit.doc_scroll, before_audit.doc_scroll);
    assert_eq!(after_audit.hscroll, before_audit.hscroll);
    assert_eq!(after_audit.history, before_audit.history);
}

// mutant: crates/editxr-app/src/editor.rs::try_doctor_key and try_audit_key (M3 closing Doctor or Audit on printable "g", or M1/M2 omitting "ctrl+g" after higher-priority Command Palette/Find closes fails this test).
// traceability: untraced - R1077-253-ROCG-03 (#253) printable g remains a non-closing no-op in Doctor and Audit reports, higher-priority Command Palette and Find shield open reports on Ctrl+G, and closed-report Ctrl+G preserves Insert Image routing.
#[test]
fn r1077_253_rocg_03_printable_g_noop_higher_owners_shield_and_closed_insert_image_preserved() {
    let plain_g_press = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );
    let plain_g_repeat = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "g",
    );
    let ctrl_g = decoded_key(
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+g",
    );

    // 1. Printable "g" in open Doctor report is a non-closing no-op; Command Palette shields Doctor on Ctrl+G.
    let (mut doc_app, _dir_doc) = create_test_app("alpha\nbeta\ngamma\n");
    seed_dirty_state_with_history_and_selection(&mut doc_app);
    doc_app.doctor_report = Some(sample_unicode_report("Doctor:", 20));
    doc_app.notification = Some("Doctor active".to_owned());
    doc_app.view_offsets.overlay_scroll = 2;
    let before_doc_g = snapshot(&doc_app);

    doc_app.handle_key(&plain_g_press);
    doc_app.handle_key(&plain_g_repeat);
    assert_eq!(
        snapshot(&doc_app),
        before_doc_g,
        "printable g (Press and Repeat) must keep Doctor report open and state unchanged"
    );

    // Command Palette opened above Doctor owns input and shields Doctor from Ctrl+G.
    doc_app.open_command_palette();
    doc_app.command_palette.set_query("doctor");
    assert!(doc_app.command_palette.is_open());
    doc_app.handle_key(&ctrl_g);
    assert!(
        !doc_app.command_palette.is_open(),
        "Ctrl+G must cancel the higher-priority Command Palette first"
    );
    assert!(
        doc_app.doctor_report.is_some(),
        "Command Palette must shield the underlying Doctor report from closing on Ctrl+G"
    );
    assert_eq!(
        doc_app.view_offsets.overlay_scroll, 2,
        "Command Palette shield must preserve underlying Doctor overlay_scroll"
    );

    // Now that Command Palette is closed, Doctor owns input again and closes on Ctrl+G.
    doc_app.handle_key(&ctrl_g);
    assert!(
        doc_app.doctor_report.is_none(),
        "uncovered Doctor report must close on subsequent Ctrl+G"
    );
    assert_eq!(doc_app.view_offsets.overlay_scroll, 0);
    assert_eq!(doc_app.notification, None);

    // 2. Printable "g" in open Audit report is a non-closing no-op; Find shields Audit on Ctrl+G.
    let (mut aud_app, _dir_aud) = create_test_app("alpha\nbeta\ngamma\n");
    seed_dirty_state_with_history_and_selection(&mut aud_app);
    aud_app.audit_report = Some(sample_unicode_report("[Approved]", 20));
    aud_app.notification = Some("Audit active".to_owned());
    aud_app.view_offsets.overlay_scroll = 3;
    let before_aud_g = snapshot(&aud_app);

    aud_app.handle_key(&plain_g_press);
    aud_app.handle_key(&plain_g_repeat);
    assert_eq!(
        snapshot(&aud_app),
        before_aud_g,
        "printable g (Press and Repeat) must keep Audit report open and state unchanged"
    );

    // Find opened above Audit owns input and shields Audit from Ctrl+G.
    aud_app.find_query = Some("alpha".to_owned());
    assert!(aud_app.find_query.is_some());
    aud_app.handle_key(&ctrl_g);
    assert!(
        aud_app.find_query.is_none(),
        "Ctrl+G must cancel the higher-priority Find prompt first"
    );
    assert!(
        aud_app.audit_report.is_some(),
        "Find prompt must shield the underlying Audit report from closing on Ctrl+G"
    );
    assert_eq!(
        aud_app.view_offsets.overlay_scroll, 3,
        "Find shield must preserve underlying Audit overlay_scroll"
    );

    // Now that Find is closed, Audit owns input again and closes on Ctrl+G.
    aud_app.handle_key(&ctrl_g);
    assert!(
        aud_app.audit_report.is_none(),
        "uncovered Audit report must close on subsequent Ctrl+G"
    );
    assert_eq!(aud_app.view_offsets.overlay_scroll, 0);
    assert_eq!(aud_app.notification, None);

    // 3. Closed reports return false from try_doctor_key/try_audit_key and preserve Ctrl+G Insert Image routing.
    assert_closed_reports_preserve_insert_image(&ctrl_g);
}

fn assert_closed_reports_preserve_insert_image(ctrl_g: &str) {
    let (mut cg_closed, _dir_c1) = create_test_app("hello\n");
    let (mut ref_closed, _dir_c2) = create_test_app("hello\n");
    assert!(!cg_closed.try_doctor_key(ctrl_g));
    assert!(!cg_closed.try_audit_key(ctrl_g));
    cg_closed.handle_key(ctrl_g);
    ref_closed.handle_key("ctrl+shift+i");
    assert!(cg_closed.doctor_report.is_none() && cg_closed.audit_report.is_none());
    assert_eq!(cg_closed.document_bytes(), ref_closed.document_bytes());
    assert!(
        String::from_utf8_lossy(&cg_closed.document_bytes()).contains("![image]("),
        "closed-report Ctrl+G must preserve Insert Image routing"
    );
    assert_eq!(
        cg_closed.editor_state.document.revision(),
        ref_closed.editor_state.document.revision()
    );
    assert_eq!(cg_closed.notification, ref_closed.notification);
}
