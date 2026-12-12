//! R1076-253-ROJK-01..04: Read-only report overlays (Doctor, Audit, Proposal
//! Review) scroll by one line on lowercase `j`/`k` identically to `Down`/`Up`,
//! preserving short/empty/tiny-height bounds, document/decision invariants,
//! closed-report and higher-owner routes, and single-step HEAD-diff scrolling.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};
use editxr_core::state::PendingAgentProposal;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;

#[derive(Debug, PartialEq, Eq)]
struct ReportStateSnapshot {
    bytes: Vec<u8>,
    revision: u64,
    saved_revision: u64,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    hscroll: usize,
    undo_depth: usize,
    redo_depth: usize,
    notification: Option<String>,
    doctor_open: bool,
    audit_open: bool,
    proposal_review: Option<u64>,
    proposal_ids: Vec<u64>,
    approval_decisions: Vec<String>,
}

fn state_snapshot(app: &EditorApp) -> ReportStateSnapshot {
    let rev = app.editor_state.document.revision().get();
    let saved = app.editor_state.document.saved_revision().get();
    ReportStateSnapshot {
        bytes: app.document_bytes(),
        revision: rev,
        saved_revision: saved,
        dirty: rev != saved,
        caret: (app.cursor_row, app.cursor_col),
        byte_offset: app.current_byte_offset(),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        hscroll: app.view_offsets.hscroll,
        undo_depth: app.editor_state.document.history().applied().len(),
        redo_depth: app.editor_state.document.history().redoable().len(),
        notification: app.notification.clone(),
        doctor_open: app.doctor_report.is_some(),
        audit_open: app.audit_report.is_some(),
        proposal_review: app.proposal_review,
        proposal_ids: app
            .editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect(),
        approval_decisions: app
            .audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.clone())
            .collect(),
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let ev = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&ev) {
        Some(InputEvent::Key(k)) => Some(k),
        _ => None,
    }
}

fn dispatch_decoded(app: &mut EditorApp, code: KeyCode, kind: KeyEventKind) {
    let key = decode_key(code, KeyModifiers::NONE, kind)
        .unwrap_or_else(|| panic!("expected key decode for {code:?} ({kind:?})"));
    app.handle_key(&key);
}

fn frame_text(frame: &Frame) -> String {
    (0..frame.height())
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

fn open_doctor_via_palette(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    for ch in "doctor".chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    assert!(app.doctor_report.is_some(), "doctor report should open");
}

fn make_dirty_with_history_and_selection(app: &mut EditorApp) {
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    app.handle_key("shift+left");
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    assert!(!app.editor_state.document.history().applied().is_empty());
    assert!(!app.editor_state.document.history().redoable().is_empty());
    assert!(app.selection_anchor_row.is_some());
}

fn long_audit_report_text() -> String {
    (0..22)
        .map(|i| format!("[Approved] café 界 🚀 audit line {i:02}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn multi_op_proposal(app: &EditorApp, id: u64, op_count: usize) -> PendingAgentProposal {
    let ops = (0..op_count)
        .map(|i| EditOp::InsertText {
            at: AnchorRef {
                anchor_id: AnchorId("preview".into()),
                affinity: Affinity::After,
            },
            text: format!("P{id}-café-界-op-{i:02}\n"),
        })
        .collect();
    PendingAgentProposal {
        id,
        author: ClientId("reviewer".into()),
        workspace_id: app.editor_state.workspace_id().unwrap_or("default").into(),
        document_key: app.editor_state.document_key.unwrap(),
        path_key: app.editor_state.path_key.clone(),
        transaction: Transaction {
            id: TransactionId(format!("rojk-preview-{id}")),
            origin: MutationOrigin::Agent {
                client_id: ClientId("reviewer".into()),
            },
            base_revision: app.editor_state.document.revision(),
            ops,
            metadata: TransactionMetadata::default(),
        },
    }
}

fn attach_long_proposals(app: &mut EditorApp) {
    app.editor_state.anchors.insert_byte_offset("preview", 0);
    let p1 = multi_op_proposal(app, 101, 14);
    let p2 = multi_op_proposal(app, 102, 2);
    app.editor_state.agent_proposals.push(p1);
    app.editor_state.agent_proposals.push(p2);
    app.open_proposal_review();
    assert_eq!(app.proposal_review, Some(101));
}

fn verify_owner_top_and_steps(
    jk_app: &mut EditorApp,
    arrow_app: &mut EditorApp,
    label: &str,
    probe_line_prefix: Option<&str>,
) {
    // Clamp at top (0): k and Up must stay at 0 without wrapping.
    dispatch_decoded(jk_app, KeyCode::Char('k'), KeyEventKind::Press);
    dispatch_decoded(arrow_app, KeyCode::Up, KeyEventKind::Press);
    assert_eq!(jk_app.view_offsets.overlay_scroll, 0, "{label}: top clamp");
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        arrow_app.view_offsets.overlay_scroll
    );

    // Step down one visible line at a time (Press + Repeat), verifying no page jump.
    for (step, kind) in [
        (1usize, KeyEventKind::Press),
        (2, KeyEventKind::Repeat),
        (3, KeyEventKind::Press),
    ] {
        dispatch_decoded(jk_app, KeyCode::Char('j'), kind);
        dispatch_decoded(arrow_app, KeyCode::Down, kind);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, step,
            "{label}: j step {step} ({kind:?})"
        );
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, arrow_app.view_offsets.overlay_scroll,
            "{label}: twin parity on down step {step}"
        );
    }

    if let Some(line0) = probe_line_prefix {
        let scrolled_frame = frame_text(&jk_app.render_frame(60, 12));
        assert!(
            !scrolled_frame.contains(line0),
            "{label}: scrolled frame should advance past first line {line0:?}"
        );
    }

    // Step back up one line at a time from nonzero scroll.
    for expected in [2usize, 1, 0] {
        dispatch_decoded(jk_app, KeyCode::Char('k'), KeyEventKind::Press);
        dispatch_decoded(arrow_app, KeyCode::Up, KeyEventKind::Press);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, expected,
            "{label}: k step to {expected}"
        );
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, arrow_app.view_offsets.overlay_scroll,
            "{label}: twin parity on up step {expected}"
        );
    }
}

fn verify_owner_bottom_and_controls(
    jk_app: &mut EditorApp,
    arrow_app: &mut EditorApp,
    rows: usize,
    last: usize,
    label: &str,
    snap_before: &ReportStateSnapshot,
) {
    // Jump to end, verify j clamps at last (no wrap to 0) and k steps back by 1 (not a page).
    jk_app.handle_key("end");
    arrow_app.handle_key("end");
    assert_eq!(jk_app.view_offsets.overlay_scroll, last);
    dispatch_decoded(jk_app, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(arrow_app, KeyCode::Down, KeyEventKind::Press);
    assert_eq!(
        jk_app.view_offsets.overlay_scroll, last,
        "{label}: bottom clamp at {last}"
    );
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        arrow_app.view_offsets.overlay_scroll
    );

    dispatch_decoded(jk_app, KeyCode::Char('k'), KeyEventKind::Repeat);
    dispatch_decoded(arrow_app, KeyCode::Up, KeyEventKind::Repeat);
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        last - 1,
        "{label}: single-line k from bottom"
    );
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        arrow_app.view_offsets.overlay_scroll
    );

    // Uppercase J/K must not scroll.
    let before_upper = jk_app.view_offsets.overlay_scroll;
    jk_app.handle_key("J");
    jk_app.handle_key("K");
    assert_eq!(
        jk_app.view_offsets.overlay_scroll, before_upper,
        "{label}: uppercase J/K must not scroll"
    );

    // Existing page/Home/End keys remain unchanged.
    jk_app.handle_key("home");
    assert_eq!(jk_app.view_offsets.overlay_scroll, 0);
    jk_app.handle_key("pagedown");
    assert_eq!(jk_app.view_offsets.overlay_scroll, rows.min(last));
    jk_app.handle_key("pageup");
    assert_eq!(jk_app.view_offsets.overlay_scroll, 0);
    jk_app.handle_key("page-down");
    assert_eq!(jk_app.view_offsets.overlay_scroll, rows.min(last));
    jk_app.handle_key("page-up");
    assert_eq!(jk_app.view_offsets.overlay_scroll, 0);

    // Non-scroll state is completely untouched.
    assert_eq!(
        state_snapshot(jk_app),
        *snap_before,
        "{label}: only presentation scroll may change"
    );

    // Esc still closes the report and resets overlay_scroll.
    jk_app.handle_key("j");
    assert_eq!(jk_app.view_offsets.overlay_scroll, 1);
    jk_app.handle_key("esc");
    assert_eq!(jk_app.view_offsets.overlay_scroll, 0);
    assert!(jk_app.doctor_report.is_none());
    assert!(jk_app.audit_report.is_none());
    assert!(jk_app.proposal_review.is_none());
}

fn verify_owner_twins(
    mut jk_app: EditorApp,
    mut arrow_app: EditorApp,
    total: usize,
    label: &str,
    probe_line_prefix: Option<&str>,
) {
    jk_app.render_frame(60, 12);
    arrow_app.render_frame(60, 12);
    let capacity = 12usize - 2;
    let rows = capacity - 1;
    assert!(
        total > capacity,
        "{label}: precondition report must overflow 60x12 (total={total}, capacity={capacity})"
    );
    let last = total - rows;
    assert!(
        last >= 3,
        "{label}: precondition need at least 3 scroll stops (last={last})"
    );
    let snap_before = state_snapshot(&jk_app);
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        arrow_app.view_offsets.overlay_scroll
    );

    verify_owner_top_and_steps(&mut jk_app, &mut arrow_app, label, probe_line_prefix);
    verify_owner_bottom_and_controls(&mut jk_app, &mut arrow_app, rows, last, label, &snap_before);
}

fn verify_tiny_heights_for_owner(owner: &str) {
    let (mut jk, _d1) = create_test_app("hello\nworld\n");
    let (mut ar, _d2) = create_test_app("hello\nworld\n");
    match owner {
        "doctor" => {
            open_doctor_via_palette(&mut jk);
            open_doctor_via_palette(&mut ar);
        }
        "audit" => {
            jk.audit_report = Some(long_audit_report_text());
            ar.audit_report = Some(long_audit_report_text());
        }
        "proposal" => {
            attach_long_proposals(&mut jk);
            attach_long_proposals(&mut ar);
        }
        _ => unreachable!(),
    }
    let snap_before = state_snapshot(&jk);

    for height in [1u16, 2, 3, 12, 2, 1, 3, 40] {
        jk.render_frame(60, height);
        ar.render_frame(60, height);

        jk.handle_key("home");
        ar.handle_key("home");
        dispatch_decoded(&mut jk, KeyCode::Char('k'), KeyEventKind::Press);
        dispatch_decoded(&mut ar, KeyCode::Up, KeyEventKind::Press);
        assert_eq!(
            jk.view_offsets.overlay_scroll, ar.view_offsets.overlay_scroll,
            "{owner} h={height}: top k vs Up"
        );

        dispatch_decoded(&mut jk, KeyCode::Char('j'), KeyEventKind::Press);
        dispatch_decoded(&mut ar, KeyCode::Down, KeyEventKind::Press);
        assert_eq!(
            jk.view_offsets.overlay_scroll, ar.view_offsets.overlay_scroll,
            "{owner} h={height}: first j vs Down"
        );

        jk.handle_key("end");
        ar.handle_key("end");
        let at_end = jk.view_offsets.overlay_scroll;
        assert_eq!(
            at_end, ar.view_offsets.overlay_scroll,
            "{owner} h={height}: end parity"
        );
        dispatch_decoded(&mut jk, KeyCode::Char('j'), KeyEventKind::Press);
        dispatch_decoded(&mut ar, KeyCode::Down, KeyEventKind::Press);
        assert_eq!(
            jk.view_offsets.overlay_scroll, at_end,
            "{owner} h={height}: end clamp no wrap"
        );
        assert_eq!(
            jk.view_offsets.overlay_scroll, ar.view_offsets.overlay_scroll,
            "{owner} h={height}: end j vs Down"
        );

        dispatch_decoded(&mut jk, KeyCode::Char('k'), KeyEventKind::Press);
        dispatch_decoded(&mut ar, KeyCode::Up, KeyEventKind::Press);
        assert_eq!(
            jk.view_offsets.overlay_scroll, ar.view_offsets.overlay_scroll,
            "{owner} h={height}: end-1 k vs Up"
        );
    }

    assert_eq!(
        state_snapshot(&jk),
        snap_before,
        "{owner}: tiny heights and resizes must not mutate document or ownership"
    );
}

struct StaticHeadProvider {
    content: String,
    rel: String,
}

impl HeadBaselineProvider for StaticHeadProvider {
    fn load_head_baseline(&self, resolved_path: &Path) -> HeadBaselineOutcome {
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved_path.to_path_buf(),
            relative_path: self.rel.clone(),
            head_oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            content: self.content.clone(),
        })
    }
}

fn verify_head_diff_single_step() {
    let mut base_text = String::new();
    let mut curr_text = String::new();
    for i in 0..40 {
        let _ = writeln!(base_text, "base line {i:02}");
        if i == 5 || i == 35 {
            let _ = writeln!(curr_text, "changed line {i:02}");
        } else {
            let _ = writeln!(curr_text, "base line {i:02}");
        }
    }
    let (mut diff_jk, _g1) = create_test_app(&curr_text);
    let (mut diff_ar, _g2) = create_test_app(&curr_text);
    for app in [&mut diff_jk, &mut diff_ar] {
        app.set_head_baseline_provider(Box::new(StaticHeadProvider {
            content: base_text.clone(),
            rel: "sample.md".to_owned(),
        }));
        app.bind_git_baseline();
        app.viewport = (80, 12);
        app.handle_key("ctrl+d");
        assert!(app.is_git_diff_view_open(), "HEAD diff should open");
    }
    let diff_snap = state_snapshot(&diff_jk);
    let diff_total = diff_jk.git_diff_overlay_lines().len();
    assert!(diff_total > 12, "precondition: tall HEAD diff");

    dispatch_decoded(&mut diff_jk, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(&mut diff_ar, KeyCode::Down, KeyEventKind::Press);
    assert_eq!(
        diff_jk.view_offsets.overlay_scroll, 1,
        "HEAD diff j must scroll by 1 line, not 2"
    );
    assert_eq!(
        diff_jk.view_offsets.overlay_scroll,
        diff_ar.view_offsets.overlay_scroll
    );

    dispatch_decoded(&mut diff_jk, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(&mut diff_ar, KeyCode::Down, KeyEventKind::Press);
    assert_eq!(diff_jk.view_offsets.overlay_scroll, 2);
    assert_eq!(
        diff_jk.view_offsets.overlay_scroll,
        diff_ar.view_offsets.overlay_scroll
    );

    dispatch_decoded(&mut diff_jk, KeyCode::Char('k'), KeyEventKind::Press);
    dispatch_decoded(&mut diff_ar, KeyCode::Up, KeyEventKind::Press);
    assert_eq!(diff_jk.view_offsets.overlay_scroll, 1);
    assert_eq!(
        diff_jk.view_offsets.overlay_scroll,
        diff_ar.view_offsets.overlay_scroll
    );
    assert_eq!(state_snapshot(&diff_jk), diff_snap);
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (M1 ignore "j" or "k", M2 move by page or wrap at edges, or M3 move document caret / decide proposal fails r1076_253_rojk_01_j_k_match_down_up_across_doctor_audit_and_proposal_reports).
// traceability: untraced - R1076-253-ROJK-01, R1076-253-ROJK-03 (#253) lowercase j/k match Down/Up across Doctor, Audit, and Proposal Review without mutating editor or decision state
#[test]
fn r1076_253_rojk_01_j_k_match_down_up_across_doctor_audit_and_proposal_reports() {
    // Verify real terminal key decoding: Press/Repeat decode to "j"/"k", Release decodes to None.
    assert_eq!(
        decode_key(KeyCode::Char('j'), KeyModifiers::NONE, KeyEventKind::Press).as_deref(),
        Some("j")
    );
    assert_eq!(
        decode_key(KeyCode::Char('k'), KeyModifiers::NONE, KeyEventKind::Repeat).as_deref(),
        Some("k")
    );
    assert_eq!(
        decode_key(
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(
        decode_key(
            KeyCode::Char('k'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None
    );

    // 1. Doctor report twins.
    let (mut doc_jk, _d1) = create_test_app("alpha\nbeta\ngamma\n");
    let (mut doc_ar, _d2) = create_test_app("alpha\nbeta\ngamma\n");
    make_dirty_with_history_and_selection(&mut doc_jk);
    make_dirty_with_history_and_selection(&mut doc_ar);
    open_doctor_via_palette(&mut doc_jk);
    open_doctor_via_palette(&mut doc_ar);
    let doctor_total = doc_jk.doctor_report_lines().len();
    verify_owner_twins(doc_jk, doc_ar, doctor_total, "doctor", None);

    // 2. Audit report twins (Unicode lines).
    let (mut aud_jk, _a1) = create_test_app("alpha\nbeta\ngamma\n");
    let (mut aud_ar, _a2) = create_test_app("alpha\nbeta\ngamma\n");
    make_dirty_with_history_and_selection(&mut aud_jk);
    make_dirty_with_history_and_selection(&mut aud_ar);
    aud_jk.audit_report = Some(long_audit_report_text());
    aud_ar.audit_report = Some(long_audit_report_text());
    let audit_total = aud_jk.audit_report_lines().len();
    verify_owner_twins(aud_jk, aud_ar, audit_total, "audit", Some("audit line 00"));

    // 3. Proposal preview report twins (multi-op Unicode proposal + second pending proposal).
    let (mut pr_jk, _p1) = create_test_app("alpha\nbeta\ngamma\n");
    let (mut pr_ar, _p2) = create_test_app("alpha\nbeta\ngamma\n");
    make_dirty_with_history_and_selection(&mut pr_jk);
    make_dirty_with_history_and_selection(&mut pr_ar);
    attach_long_proposals(&mut pr_jk);
    attach_long_proposals(&mut pr_ar);
    let proposal_total = pr_jk.proposal_review_lines().len();
    verify_owner_twins(
        pr_jk,
        pr_ar,
        proposal_total,
        "proposal_review",
        Some("Proposal review 1/2"),
    );
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (M1 ignore "j"/"k" at adjacent overflow boundary, M2 bypass short-report guard / wrap on tiny heights, or M3 move document caret fails r1076_253_rojk_02_short_empty_and_tiny_height_reports_keep_arrow_bounds).
// traceability: untraced - R1076-253-ROJK-02, R1076-253-ROJK-03 (#253) empty/short reports stay at 0 and tiny terminal heights 1/2/3 + resizes keep exact arrow bounds
#[test]
fn r1076_253_rojk_02_short_empty_and_tiny_height_reports_keep_arrow_bounds() {
    // Empty (0-line) and single-line Audit reports stay at scroll 0.
    for (label, text) in [("empty_audit", ""), ("one_line_audit", "only-line café 界")] {
        let (mut app, _dir) = create_test_app("line1\nline2\n");
        app.render_frame(80, 24);
        app.audit_report = Some(text.to_owned());
        let snap = state_snapshot(&app);
        dispatch_decoded(&mut app, KeyCode::Char('j'), KeyEventKind::Press);
        assert_eq!(app.view_offsets.overlay_scroll, 0, "{label}: j stays 0");
        dispatch_decoded(&mut app, KeyCode::Char('k'), KeyEventKind::Press);
        assert_eq!(app.view_offsets.overlay_scroll, 0, "{label}: k stays 0");
        assert_eq!(state_snapshot(&app), snap, "{label}: state unchanged");
    }

    // Short fitting Doctor report: exact capacity == total stays 0; adjacent capacity == total - 1 scrolls by 1.
    let (mut doc, _ddir) = create_test_app("hello\nworld\n");
    doc.render_frame(80, 24);
    open_doctor_via_palette(&mut doc);
    let total = doc.doctor_report_lines().len();
    let doc_snap = state_snapshot(&doc);

    doc.render_frame(80, u16::try_from(total + 2).unwrap());
    dispatch_decoded(&mut doc, KeyCode::Char('j'), KeyEventKind::Press);
    assert_eq!(
        doc.view_offsets.overlay_scroll, 0,
        "exact fit capacity == total must remain 0"
    );
    dispatch_decoded(&mut doc, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(doc.view_offsets.overlay_scroll, 0);

    doc.render_frame(80, u16::try_from(total + 1).unwrap());
    dispatch_decoded(&mut doc, KeyCode::Char('j'), KeyEventKind::Press);
    assert_eq!(
        doc.view_offsets.overlay_scroll, 1,
        "adjacent overflow capacity == total - 1 must step to 1 on j"
    );
    dispatch_decoded(&mut doc, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(doc.view_offsets.overlay_scroll, 0);
    assert_eq!(state_snapshot(&doc), doc_snap);

    // Tiny terminal heights 1, 2, 3 and view resizes across Doctor, Audit, and Proposal Review twins.
    for owner in ["doctor", "audit", "proposal"] {
        verify_tiny_heights_for_owner(owner);
    }
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (M1 ignore "j"/"k" after higher owner closes, M3 move document caret on "j", or double-scrolling HEAD diff fails r1076_253_rojk_03_closed_reports_higher_owners_and_head_diff_preserved).
// traceability: untraced - R1076-253-ROJK-03, R1076-253-ROJK-04 (#253) closed reports keep typing, higher-priority owners shield reports, and HEAD-diff j/k stays single-step
#[test]
fn r1076_253_rojk_03_closed_reports_higher_owners_and_head_diff_preserved() {
    // 1. Closed reports: ordinary j/k document typing is preserved.
    let (mut closed, _cdir) = create_test_app("abc\n");
    closed.render_frame(60, 12);
    let rev0 = closed.editor_state.document.revision().get();
    dispatch_decoded(&mut closed, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(&mut closed, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(closed.document_bytes(), b"jkabc\n");
    assert!(closed.editor_state.document.revision().get() > rev0);
    assert_eq!(closed.view_offsets.overlay_scroll, 0);

    // 2. Higher-priority owners (CommandPalette, Find) shield an underlying open report.
    let (mut shielded, _sdir) = create_test_app("one\ntwo\nthree\n");
    shielded.render_frame(60, 12);
    shielded.audit_report = Some(long_audit_report_text());
    shielded.view_offsets.overlay_scroll = 2;

    shielded.open_command_palette();
    dispatch_decoded(&mut shielded, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(&mut shielded, KeyCode::Char('k'), KeyEventKind::Press);
    assert!(shielded.command_palette.is_open());
    assert_eq!(shielded.command_palette.query(), "jk");
    assert_eq!(
        shielded.view_offsets.overlay_scroll, 2,
        "command palette must shield open audit report from j/k"
    );
    shielded.handle_key("esc");
    assert!(!shielded.command_palette.is_open());

    shielded.find_query = Some("a".to_owned());
    dispatch_decoded(&mut shielded, KeyCode::Char('j'), KeyEventKind::Press);
    dispatch_decoded(&mut shielded, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(shielded.find_query.as_deref(), Some("ajk"));
    assert_eq!(
        shielded.view_offsets.overlay_scroll, 2,
        "Find prompt must shield open audit report from j/k"
    );
    // Close Find; now Audit owns input again and j/k scrolls by 1 without moving caret.
    shielded.handle_key("esc");
    assert!(shielded.find_query.is_none());
    let snap_audit = state_snapshot(&shielded);
    dispatch_decoded(&mut shielded, KeyCode::Char('j'), KeyEventKind::Press);
    assert_eq!(shielded.view_offsets.overlay_scroll, 3);
    dispatch_decoded(&mut shielded, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(shielded.view_offsets.overlay_scroll, 2);
    assert_eq!(state_snapshot(&shielded), snap_audit);

    // 3. HEAD-diff j/k stays equivalent to Down/Up and does NOT scroll twice.
    verify_head_diff_single_step();
}

struct StaticBlameProvider;

impl BlameProvider for StaticBlameProvider {
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        Ok(BlameTooltip {
            line_number: request.line,
            commit_hash: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            author: "Alice".to_owned(),
            author_mail: None,
            timestamp: 1_700_000_000,
            summary: "scripted blame summary".to_owned(),
        })
    }
}

fn open_and_settle_git_blame(app: &mut EditorApp) {
    let rel = app
        .session
        .resolved_path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    app.set_head_baseline_provider(Box::new(StaticHeadProvider {
        content: "a\nb\nc\n".to_owned(),
        rel,
    }));
    app.bind_git_baseline();
    app.set_blame_provider(Arc::new(StaticBlameProvider));
    app.handle_key("ctrl+p");
    app.command_palette.set_query("Git: Blame Line");
    let commands = app.command_palette.filtered_commands();
    assert_eq!(commands.len(), 1, "one palette row for Git: Blame Line");
    assert_eq!(commands[0].id, "git.blame_line");
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    for _ in 0..500 {
        app.poll_git_blame();
        if !app.is_git_blame_pending() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("fixture git blame query did not settle");
}

// mutant: crates/editxr-app/src/editor/overlay_text.rs::scroll_overlay (M4 dropping the report_owner guard on "j"/"k" scrolls Git Blame and fails r1076_253_rojk_04_git_blame_overlay_preserves_j_k_noop).
// traceability: untraced - R1076-253-ROJK-04 (#253) unrelated Git Blame overlay preserves existing j/k no-op while arrows and Esc keep working
#[test]
fn r1076_253_rojk_04_git_blame_overlay_preserves_j_k_noop() {
    let (mut app, _dir) = create_test_app("a\nb\nc\n");
    open_and_settle_git_blame(&mut app);
    assert!(app.is_git_blame_overlay_open());
    app.render_frame(80, 3);
    assert!(
        app.git_blame_overlay_lines().unwrap().len() > 3,
        "precondition: tall Git Blame overlay"
    );
    assert!(
        app.doctor_report.is_none() && app.audit_report.is_none() && app.proposal_review.is_none(),
        "precondition: all three report overlays are closed"
    );

    // Arrow scrolling still works on Git Blame.
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    let snap = state_snapshot(&app);

    // Decoded j/k (Press and Repeat) scroll Git Blame by 1 line (r1213 SBR-07 pin flip).
    dispatch_decoded(&mut app, KeyCode::Char('j'), KeyEventKind::Press);
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "Git Blame j press must scroll down 1 line"
    );
    dispatch_decoded(&mut app, KeyCode::Char('j'), KeyEventKind::Repeat);
    assert_eq!(
        app.view_offsets.overlay_scroll, 3,
        "Git Blame j repeat must scroll down 1 line"
    );
    dispatch_decoded(&mut app, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "Git Blame k press must scroll up 1 line"
    );
    dispatch_decoded(&mut app, KeyCode::Char('k'), KeyEventKind::Repeat);
    assert_eq!(
        app.view_offsets.overlay_scroll, 1,
        "Git Blame k repeat must scroll up 1 line"
    );
    assert_eq!(state_snapshot(&app), snap);
    assert!(app.is_git_blame_overlay_open());

    // Up and Esc continue working as before.
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.handle_key("esc");
    assert!(!app.is_git_blame_overlay_open());
}
