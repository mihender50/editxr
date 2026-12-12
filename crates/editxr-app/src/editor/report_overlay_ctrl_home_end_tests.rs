//! R1073-253-ROCE-01..03: Ctrl+Home and Ctrl+End select scroll edges in shared
//! report overlays (System Doctor and Audit Trail) like Home and End while keeping
//! reports open, clamping on short/empty reports and zero/tiny viewports, and
//! preserving document state, higher-priority owner routing, and closed-overlay routing.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::{CellPosition, EditorApp, Frame, InputEvent};

fn decode_key_kind(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    let Some(InputEvent::Key(name)) = decode_event(&event) else {
        panic!(
            "expected decode_event to produce InputEvent::Key for {code:?} {modifiers:?} {kind:?}"
        );
    };
    name
}

fn decoded_ctrl_home(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::Home, KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+home");
    key
}

fn decoded_ctrl_end(kind: KeyEventKind) -> String {
    let key = decode_key_kind(KeyCode::End, KeyModifiers::CONTROL, kind);
    assert_eq!(key, "ctrl+end");
    key
}

fn decoded_home() -> String {
    let key = decode_key_kind(KeyCode::Home, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "home");
    key
}

fn decoded_end() -> String {
    let key = decode_key_kind(KeyCode::End, KeyModifiers::NONE, KeyEventKind::Press);
    assert_eq!(key, "end");
    key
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

fn sample_lines(prefix: &str, count: usize) -> String {
    (0..count)
        .map(|idx| format!("{prefix} line {idx:02}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, PartialEq, Eq)]
struct DocViewSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    undo_depth: usize,
    redo_depth: usize,
}

fn snapshot_doc(app: &EditorApp) -> DocViewSnapshot {
    DocViewSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved_revision: app.editor_state.document.saved_revision().get(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
    }
}

fn seed_editor_state(app: &mut EditorApp) {
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_redo());
    app.cursor_row = 1;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.scroll_offset = 1;
    let _ = app.render_frame(60, 12);
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (ignoring or swapping ctrl+home/ctrl+end or moving only one row instead of to 0/last fails this test).
// traceability: untraced - R1073-253-ROCE-01 R1073-253-ROCE-03 (#253) Ctrl+Home and Ctrl+End jump open doctor and audit reports to 0 and last-page offset matching Home and End while keeping reports open and preserving document state.
#[test]
fn r1073_253_roce_01_doctor_and_audit_ctrl_home_end_select_scroll_edges_like_home_end() {
    for code in [KeyCode::Home, KeyCode::End] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ));
        assert!(
            decode_event(&release).is_none(),
            "terminal decoder must ignore KeyEventKind::Release for {code:?}"
        );
    }

    for (is_doctor, kind) in [
        (true, KeyEventKind::Press),
        (true, KeyEventKind::Repeat),
        (false, KeyEventKind::Press),
        (false, KeyEventKind::Repeat),
    ] {
        let initial = "alpha\nbeta\ngamma\ndelta\n";
        let (mut ctrl_app, _dir_c) = create_test_app(initial);
        let (mut home_end_app, _dir_h) = create_test_app(initial);
        seed_editor_state(&mut ctrl_app);
        seed_editor_state(&mut home_end_app);

        let report_body = sample_lines(if is_doctor { "Doctor:" } else { "[Approved]" }, 24);
        if is_doctor {
            ctrl_app.doctor_report = Some(report_body.clone());
            home_end_app.doctor_report = Some(report_body);
        } else {
            ctrl_app.audit_report = Some(report_body.clone());
            home_end_app.audit_report = Some(report_body);
        }

        let doc_before = snapshot_doc(&ctrl_app);
        let total = if is_doctor {
            ctrl_app.doctor_report_lines().len()
        } else {
            ctrl_app.audit_report_lines().len()
        };
        let capacity = 12usize - 2;
        let rows = capacity - 1;
        let expected_last = total - rows;

        // Start scrolled in the middle of the report (offset 5).
        for _ in 0..5 {
            ctrl_app.handle_key("down");
            home_end_app.handle_key("down");
        }
        assert_eq!(ctrl_app.view_offsets.overlay_scroll, 5);
        assert_eq!(home_end_app.view_offsets.overlay_scroll, 5);

        // 1. Ctrl+End jumps from middle (5) to last-page offset (15), matching End.
        let ctrl_end = decoded_ctrl_end(kind);
        let end = decoded_end();
        ctrl_app.handle_key(&ctrl_end);
        home_end_app.handle_key(&end);

        assert_eq!(
            ctrl_app.view_offsets.overlay_scroll, expected_last,
            "Ctrl+End must jump to last-page offset ({expected_last}), not stay at 5 or step by 1"
        );
        assert_eq!(
            ctrl_app.view_offsets.overlay_scroll,
            home_end_app.view_offsets.overlay_scroll
        );
        assert_eq!(
            frame_text(&ctrl_app.render_frame(60, 12)),
            frame_text(&home_end_app.render_frame(60, 12))
        );
        assert_eq!(ctrl_app.doctor_report.is_some(), is_doctor);
        assert_eq!(ctrl_app.audit_report.is_some(), !is_doctor);
        assert_eq!(snapshot_doc(&ctrl_app), doc_before);

        // 2. Ctrl+Home jumps from last-page offset (15) to 0, matching Home.
        let ctrl_home = decoded_ctrl_home(kind);
        let home = decoded_home();
        ctrl_app.handle_key(&ctrl_home);
        home_end_app.handle_key(&home);

        assert_eq!(
            ctrl_app.view_offsets.overlay_scroll, 0,
            "Ctrl+Home must jump to top (0), not stay at {expected_last} or step by 1"
        );
        assert_eq!(
            ctrl_app.view_offsets.overlay_scroll,
            home_end_app.view_offsets.overlay_scroll
        );
        assert_eq!(
            frame_text(&ctrl_app.render_frame(60, 12)),
            frame_text(&home_end_app.render_frame(60, 12))
        );
        assert_eq!(ctrl_app.doctor_report.is_some(), is_doctor);
        assert_eq!(ctrl_app.audit_report.is_some(), !is_doctor);
        assert_eq!(snapshot_doc(&ctrl_app), doc_before);
    }
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (bypassing total <= capacity clamping on ctrl+end/ctrl+home, ignoring ctrl+home/ctrl+end, or stepping by 1 row fails this test).
// traceability: untraced - R1073-253-ROCE-01 R1073-253-ROCE-02 (#253) Ctrl+Home and Ctrl+End remain bounded and clamped like Home and End across empty, short, boundary, and long reports and viewport heights 0, 1, 2, 3, 4, and normal.
#[test]
fn r1073_253_roce_02_short_empty_and_tiny_viewport_reports_clamp_and_stay_open() {
    let (mut app, _dir) = create_test_app("alpha\nbeta\n");
    seed_editor_state(&mut app);
    let doc_before = snapshot_doc(&app);

    let ctrl_home = decoded_ctrl_home(KeyEventKind::Press);
    let ctrl_end = decoded_ctrl_end(KeyEventKind::Press);
    let home = decoded_home();
    let end = decoded_end();

    // First verify a multi-page doctor report at viewport height 10 (capacity 8, rows 7, total 20 -> last 13).
    app.viewport = (60, 10);
    app.doctor_report = Some(sample_lines("Doctor:", 20));
    app.view_offsets.overlay_scroll = 4;
    app.handle_key(&ctrl_end);
    assert_eq!(app.view_offsets.overlay_scroll, 13);
    app.handle_key(&ctrl_home);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(app.doctor_report.is_some());

    // Now test empty (0), single-line (1), short (3), exact-fit, and overflow reports across
    // viewport heights 0, 1, 2, 3, 4, and 24, pairing Ctrl+Home/Ctrl+End against Home/End.
    for height in [0u16, 1, 2, 3, 4, 24] {
        for total in [0usize, 1, 2, 3, 22, 23, 30] {
            for initial_scroll in [0usize, 3, 50] {
                let report = if total == 0 {
                    String::new()
                } else {
                    sample_lines("Report", total)
                };

                // Doctor overlay via handle_key
                app.viewport = (60, height);
                app.doctor_report = Some(report.clone());
                app.view_offsets.overlay_scroll = initial_scroll;
                app.handle_key(&ctrl_end);
                let got_ctrl_end = app.view_offsets.overlay_scroll;
                assert!(app.doctor_report.is_some());

                app.view_offsets.overlay_scroll = initial_scroll;
                app.handle_key(&end);
                let got_end = app.view_offsets.overlay_scroll;
                assert_eq!(
                    got_ctrl_end, got_end,
                    "Ctrl+End must clamp identically to End at height={height} total={total} initial={initial_scroll}"
                );

                app.handle_key(&ctrl_home);
                let got_ctrl_home = app.view_offsets.overlay_scroll;
                app.view_offsets.overlay_scroll = got_end;
                app.handle_key(&home);
                let got_home = app.view_offsets.overlay_scroll;
                assert_eq!(
                    got_ctrl_home, got_home,
                    "Ctrl+Home must clamp identically to Home at height={height} total={total} initial={initial_scroll}"
                );
                assert_eq!(got_ctrl_home, 0);

                // Direct scroll_overlay helper check for total == 0 (since empty string lines().len() is 0)
                app.view_offsets.overlay_scroll = initial_scroll;
                app.scroll_overlay(&ctrl_end, 0);
                assert_eq!(app.view_offsets.overlay_scroll, 0);
                app.view_offsets.overlay_scroll = initial_scroll;
                app.scroll_overlay(&ctrl_home, 0);
                assert_eq!(app.view_offsets.overlay_scroll, 0);
            }
        }
    }

    assert_eq!(snapshot_doc(&app), doc_before);
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (ignoring or swapping ctrl+home/ctrl+end or mutating document/closing report on ctrl+home/ctrl+end fails this test).
// traceability: untraced - R1073-253-ROCE-01 R1073-253-ROCE-03 (#253) Report edge navigation preserves document bytes, revision, caret, selection, and history, executes no report action, respects higher-priority owners, and preserves closed-report Ctrl+Home/Ctrl+End document motion.
#[test]
fn r1073_253_roce_03_preserves_document_state_and_closed_report_ctrl_home_end_routes() {
    let initial = "alpha\nbeta\ngamma\ndelta";
    let (mut app, _dir) = create_test_app(initial);
    seed_editor_state(&mut app);
    app.viewport = (60, 10);

    // 1. Open Audit report (22 lines at viewport height 10 -> capacity 8, rows 7, last 15).
    app.audit_report = Some(sample_lines("[Approved]", 22));
    app.view_offsets.overlay_scroll = 6;
    let doc_before = snapshot_doc(&app);

    let ctrl_end = decoded_ctrl_end(KeyEventKind::Press);
    let ctrl_home = decoded_ctrl_home(KeyEventKind::Press);

    // Higher-priority Command Palette open above the report overlay owns input first:
    // Ctrl+End and Ctrl+Home do not scroll the underlying report overlay while covered.
    app.open_command_palette();
    assert!(app.command_palette.is_open());
    app.handle_key(&ctrl_end);
    assert_eq!(app.view_offsets.overlay_scroll, 6);
    app.handle_key(&ctrl_home);
    assert_eq!(app.view_offsets.overlay_scroll, 6);
    app.command_palette.close();

    app.handle_key(&ctrl_end);
    assert_eq!(app.view_offsets.overlay_scroll, 15);
    assert!(app.audit_report.is_some());
    assert_eq!(snapshot_doc(&app), doc_before);

    app.handle_key(&ctrl_home);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(app.audit_report.is_some());
    assert_eq!(snapshot_doc(&app), doc_before);

    // 2. Close the Audit report with Esc; now no report overlay owns input.
    let esc = decode_key_kind(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press);
    app.handle_key(&esc);
    assert!(app.audit_report.is_none());
    assert!(app.doctor_report.is_none());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Closed-report Ctrl+End moves the document caret to the end of the document,
    // and Ctrl+Home moves it back to (0, 0), without opening a report or changing overlay_scroll.
    app.handle_key(&ctrl_end);
    assert_eq!((app.cursor_row, app.cursor_col), (3, 5));
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(app.doctor_report.is_none() && app.audit_report.is_none());

    app.handle_key(&ctrl_home);
    assert_eq!((app.cursor_row, app.cursor_col), (0, 0));
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert!(app.doctor_report.is_none() && app.audit_report.is_none());
    assert_eq!(app.document_bytes(), doc_before.bytes);
    assert_eq!(
        app.editor_state.document.revision().get(),
        doc_before.revision
    );
}
