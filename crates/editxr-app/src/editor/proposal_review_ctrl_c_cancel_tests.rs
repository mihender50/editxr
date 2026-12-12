//! R1085-418-PRCC-01..03: Decoded `Ctrl+C` (`Press` and `Repeat`) cancels the
//! open Proposal Review overlay identically to `Esc` and `Ctrl+G`, setting
//! `proposal_review` to `None` and resetting `view_offsets.overlay_scroll` to
//! `0` without accepting or rejecting any proposal or emitting an accept/reject
//! notification, while preserving pending `agent_proposals` count/ids/order,
//! document bytes, revision, saved revision, dirty flag, caret, selection,
//! seeded clipboard (`Some(...)` even with an active selection), and full
//! `editxr_document::History`, keeping printable `"c"` swallowed in Proposal
//! Review, preserving closed-overlay `Ctrl+C` selection copy, and keeping
//! higher-priority owners (`CommandPalette`, `DirtyExit`) shielded.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::state::{DocumentKey, PathKey, PendingAgentProposal};
use editxr_document::{
    Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp, History, MutationOrigin,
    Transaction, TransactionId, TransactionMetadata,
};
use editxr_ipc::AuditCategory;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::{CellPosition, DirtyExit, EditorApp, ExitPhase, Frame};
use crate::testutil::ScratchDir;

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

fn make_proposal(app: &EditorApp, id: u64, op_count: usize) -> PendingAgentProposal {
    let single_op = EditOp::InsertText {
        at: AnchorRef {
            anchor_id: AnchorId("preview".into()),
            affinity: Affinity::After,
        },
        text: format!("P{id}-café-漢字:"),
    };
    PendingAgentProposal {
        id,
        author: ClientId("reviewer".into()),
        workspace_id: app.editor_state.workspace_id().unwrap_or("default").into(),
        document_key: app
            .editor_state
            .document_key
            .expect("test app must have document_key"),
        path_key: app.editor_state.path_key.clone(),
        transaction: Transaction {
            id: TransactionId(format!("prcc-{id}")),
            origin: MutationOrigin::Agent {
                client_id: ClientId("reviewer".into()),
            },
            base_revision: app.editor_state.document.revision(),
            ops: vec![single_op; op_count],
            metadata: TransactionMetadata::default(),
        },
    }
}

fn seed_dirty_unicode_app_with_proposals(
    initial: &str,
    ids: &[u64],
    clip: &str,
) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(initial);
    let _ = app.render_frame(60, 12);
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());
    assert!(!app.editor_state.document.is_clean());

    app.cursor_row = 0;
    app.cursor_col = 0;
    for _ in 0..6 {
        app.handle_key("shift+right");
    }
    assert!(app.selection_anchor_row.is_some());
    app.clipboard.set_internal_buffer(clip);
    app.scroll_offset = 1;
    let _ = app.render_frame(60, 12);

    app.editor_state.anchors.insert_byte_offset("preview", 0);
    for &id in ids {
        let op_count = if id == 22 || ids.len() == 1 { 20 } else { 3 };
        let proposal = make_proposal(&app, id, op_count);
        app.editor_state.agent_proposals.push(proposal);
    }
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct IdentitySnapshot {
    path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
}

fn identity_snapshot(app: &EditorApp) -> IdentitySnapshot {
    IdentitySnapshot {
        path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ProposalReviewSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    dirty: bool,
    caret: (usize, usize),
    byte_offset: usize,
    selection: (Option<usize>, Option<usize>),
    doc_scroll: usize,
    hscroll: usize,
    overlay_scroll: usize,
    clipboard: Option<String>,
    history: History,
    proposal_review: Option<u64>,
    proposal_ids: Vec<u64>,
    proposal_tx_ids: Vec<String>,
    approval_audit_actions: Vec<String>,
    security_audit_count: usize,
    notification: Option<String>,
    palette_query: Option<String>,
    exit_phase: ExitPhase,
}

fn snapshot(app: &EditorApp) -> ProposalReviewSnapshot {
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    ProposalReviewSnapshot {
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
        proposal_review: app.proposal_review,
        proposal_ids: app
            .editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect(),
        proposal_tx_ids: app
            .editor_state
            .agent_proposals
            .iter()
            .map(|p| p.transaction.id.0.clone())
            .collect(),
        approval_audit_actions: app
            .audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.clone())
            .collect(),
        security_audit_count: app
            .audit_manager
            .get_records(AuditCategory::SecurityAudit)
            .len(),
        notification: app.notification.clone(),
        palette_query: app
            .command_palette
            .is_open()
            .then(|| app.command_palette.query().to_owned()),
        exit_phase: app.exit_phase,
    }
}

fn setup_twin_review(
    initial: &str,
    ids: &[u64],
    select_second: bool,
    scroll: usize,
    viewport: (u16, u16),
) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = seed_dirty_unicode_app_with_proposals(initial, ids, "sentinel-clip-漢字");
    let _ = app.render_frame(viewport.0, viewport.1);
    app.open_proposal_review();
    if select_second {
        app.handle_key("right");
        assert_eq!(app.proposal_review, Some(ids[1]));
    }
    if scroll > 0 {
        for _ in 0..scroll {
            app.handle_key("down");
        }
        assert_eq!(app.view_offsets.overlay_scroll, scroll);
    }
    (app, dir)
}

fn verify_overlay_scroll_and_select_controls(app: &mut EditorApp) {
    let _ = app.render_frame(60, 10);
    app.handle_key("l");
    assert_eq!(app.proposal_review, Some(22));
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
    app.handle_key("h");
    assert_eq!(app.proposal_review, Some(11));
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
}

fn assert_boundary_fixtures_cancel_cleanly(cancel_key: &str, escape_key: &str) {
    // Stale/missing proposal id over non-empty pending list.
    let (mut stale_candidate, _dir_sc) =
        seed_dirty_unicode_app_with_proposals("# Heading\n", &[11, 22], "stale-clip");
    let (mut stale_escape, _dir_se) =
        seed_dirty_unicode_app_with_proposals("# Heading\n", &[11, 22], "stale-clip");
    stale_candidate.proposal_review = Some(999);
    stale_candidate.view_offsets.overlay_scroll = 4;
    stale_escape.proposal_review = Some(999);
    stale_escape.view_offsets.overlay_scroll = 4;
    stale_candidate.handle_key(cancel_key);
    stale_escape.handle_key(escape_key);
    assert!(stale_candidate.proposal_review.is_none());
    assert_eq!(stale_candidate.view_offsets.overlay_scroll, 0);
    assert_eq!(snapshot(&stale_candidate), snapshot(&stale_escape));

    // Empty pending list with stale open review id.
    let (mut empty_candidate, _dir_ec) =
        seed_dirty_unicode_app_with_proposals("# Heading\n", &[], "empty-clip");
    empty_candidate.proposal_review = Some(777);
    empty_candidate.view_offsets.overlay_scroll = 2;
    empty_candidate.handle_key(cancel_key);
    assert!(empty_candidate.proposal_review.is_none());
    assert_eq!(empty_candidate.view_offsets.overlay_scroll, 0);
    assert!(empty_candidate.editor_state.agent_proposals.is_empty());

    // Read-only document with open scrolled proposal review.
    let (mut readonly_app, _dir_ro) =
        seed_dirty_unicode_app_with_proposals("# Heading\n", &[11, 22], "ro-clip");
    readonly_app.readonly = true;
    readonly_app.open_proposal_review();
    readonly_app.handle_key("right");
    readonly_app.view_offsets.overlay_scroll = 3;
    let before_ro = snapshot(&readonly_app);
    readonly_app.handle_key(cancel_key);
    assert!(readonly_app.proposal_review.is_none());
    assert_eq!(readonly_app.view_offsets.overlay_scroll, 0);
    assert_eq!(readonly_app.notification, before_ro.notification);
    assert_eq!(
        readonly_app
            .editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
}

// mutant: M1 omit "ctrl+c" from EditorApp::try_proposal_review_key cancel arm (overlay stays open on Ctrl+C) or M2 decide proposal on "ctrl+c".
// traceability: untraced - R1085-418-PRCC-01 (#418) decoded Ctrl+C (Press and Repeat) closes scrolled/unscrolled single/multiple Proposal Review identically to Esc and Ctrl+G while Release yields None; F-026 manifest mapping is protected.
#[test]
fn r1085_418_prcc_01_ctrl_c_cancels_open_proposal_review_like_esc_and_ctrl_g() {
    let initial = "alpha café 界\nbeta e\u{301} 🚀\ngamma\ndelta\n";
    let (mut release_app, _dir_rel) =
        setup_twin_review(initial, &[11, 22], true, 3, (60u16, 12u16));
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "terminal decoder must ignore KeyEventKind::Release for Ctrl+C"
    );
    assert_eq!(release_app.proposal_review, Some(22));
    assert_eq!(release_app.view_offsets.overlay_scroll, 3);
    let _ = &mut release_app;

    let escape_key = decoded_key(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press, "esc");

    for (ids, select_second, scroll, kind, viewport) in [
        (
            &[11u64, 22u64][..],
            true,
            3usize,
            KeyEventKind::Press,
            (60u16, 12u16),
        ),
        (
            &[11u64, 22u64][..],
            true,
            2usize,
            KeyEventKind::Repeat,
            (28u16, 9u16),
        ),
        (
            &[11u64][..],
            false,
            0usize,
            KeyEventKind::Press,
            (60u16, 12u16),
        ),
        (
            &[11u64][..],
            false,
            2usize,
            KeyEventKind::Repeat,
            (60u16, 12u16),
        ),
    ] {
        let cancel_key = decoded_key(KeyCode::Char('c'), KeyModifiers::CONTROL, kind, "ctrl+c");
        let abort_key = decoded_key(KeyCode::Char('g'), KeyModifiers::CONTROL, kind, "ctrl+g");

        let (mut candidate_app, _dir_cand) =
            setup_twin_review(initial, ids, select_second, scroll, viewport);
        let (mut escape_twin, _dir_esc) =
            setup_twin_review(initial, ids, select_second, scroll, viewport);
        let (mut abort_twin, _dir_abt) =
            setup_twin_review(initial, ids, select_second, scroll, viewport);

        candidate_app.notification = Some("prior notice".to_owned());
        escape_twin.notification = Some("prior notice".to_owned());
        abort_twin.notification = Some("prior notice".to_owned());

        candidate_app.handle_key(&cancel_key);
        escape_twin.handle_key(&escape_key);
        abort_twin.handle_key(&abort_key);

        assert!(
            candidate_app.proposal_review.is_none(),
            "decoded ctrl+c ({kind:?}) must close open proposal_review (ids={ids:?}, scroll={scroll})"
        );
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

    let press_cancel = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    assert_boundary_fixtures_cancel_cleanly(&press_cancel, &escape_key);
}

// mutant: M2 accept or reject the selected proposal on "ctrl+c" in EditorApp::try_proposal_review_key, or M1 omit "ctrl+c" from line 56.
// traceability: untraced - R1085-418-PRCC-02 (#418) cancelling Proposal Review on Ctrl+C does not accept/reject any proposal or emit an accept/reject notification and preserves proposals, document, clipboard, selection, and History; F-026 manifest mapping is protected.
#[test]
fn r1085_418_prcc_02_ctrl_c_cancel_preserves_proposals_document_clipboard_selection_and_history() {
    let initial = "first café 界\nsecond e\u{301} line\nthird 🚀 line\n";
    let (mut app, _dir) =
        seed_dirty_unicode_app_with_proposals(initial, &[11, 22, 33], "sentinel-clipboard-日本語");

    app.open_proposal_review();
    verify_overlay_scroll_and_select_controls(&mut app);
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 4;
    assert_eq!(app.notification, None);

    let identity_before = identity_snapshot(&app);
    let mut expected_after = snapshot(&app);
    assert!(expected_after.dirty);
    assert_eq!(expected_after.proposal_ids, vec![11, 22, 33]);
    assert!(expected_after.approval_audit_actions.is_empty());
    expected_after.proposal_review = None;
    expected_after.overlay_scroll = 0;

    let cancel_press = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );
    app.handle_key(&cancel_press);
    assert!(app.proposal_review.is_none());
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(
        app.notification, None,
        "Ctrl+C cancel must not emit an accept or reject notification"
    );
    assert_eq!(identity_snapshot(&app), identity_before);
    assert_eq!(
        snapshot(&app),
        expected_after,
        "Ctrl+C Press must preserve pending proposals, bytes, revision, saved revision, dirty flag, caret, selection, seeded clipboard, History, and audit records"
    );

    // Re-open, select third proposal, scroll, and cancel via Repeat.
    app.open_proposal_review();
    app.handle_key("right");
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(33));
    app.view_offsets.overlay_scroll = 2;

    let cancel_repeat = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
        "ctrl+c",
    );
    app.handle_key(&cancel_repeat);
    assert_eq!(snapshot(&app), expected_after);

    // Explicit r reject and a accept still function normally when reopened.
    app.open_proposal_review();
    assert_eq!(app.proposal_review, Some(11));
    app.handle_key("r");
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [22, 33]
    );
    assert_eq!(app.notification.as_deref(), Some("Rejected #11"));
    app.handle_key("a");
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [33]
    );
    assert_eq!(app.notification.as_deref(), Some("Accepted #22"));
    assert_eq!(
        app.audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.as_str())
            .collect::<Vec<_>>(),
        ["APPROVAL_REJECTED", "APPROVAL_GRANTED"]
    );
}

fn assert_command_palette_shields_proposal_review(app: &mut EditorApp, cancel_key: &str) {
    app.open_command_palette();
    app.command_palette.set_query("proposal");
    assert!(app.command_palette.is_open());

    app.handle_key(cancel_key);
    assert!(
        !app.command_palette.is_open(),
        "first Ctrl+C must close higher-priority CommandPalette"
    );
    assert_eq!(
        app.proposal_review,
        Some(22),
        "CommandPalette must shield underlying Proposal Review on first Ctrl+C"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 3);
    assert_eq!(app.clipboard.internal_buffer(), Some("shield-clip"));
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );

    app.handle_key(cancel_key);
    assert!(
        app.proposal_review.is_none(),
        "uncovered Proposal Review must cancel on subsequent Ctrl+C"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.clipboard.internal_buffer(), Some("shield-clip"));
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
}

fn assert_dirty_exit_shields_proposal_review(app: &mut EditorApp, cancel_key: &str) {
    let _ = app.render_frame(80, 24);
    app.open_proposal_review();
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 2;
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);

    app.handle_key(cancel_key);
    assert_eq!(
        app.exit_phase,
        ExitPhase::Editing,
        "first Ctrl+C must cancel higher-priority DirtyExit prompt"
    );
    assert_eq!(
        app.proposal_review,
        Some(22),
        "DirtyExit must shield underlying Proposal Review on first Ctrl+C"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    assert_eq!(app.clipboard.internal_buffer(), Some("shield-clip"));
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );

    app.handle_key(cancel_key);
    assert!(
        app.proposal_review.is_none(),
        "uncovered Proposal Review must cancel on subsequent Ctrl+C after DirtyExit"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.clipboard.internal_buffer(), Some("shield-clip"));
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
}

fn assert_closed_overlay_ctrl_c_copies_selection(cancel_key: &str) {
    let (mut copy_app, _dir_copy) = create_test_app("cobalt café\nsecond line\n");
    if !copy_app.raw_view {
        copy_app.handle_key("ctrl+r");
    }
    copy_app
        .editor_state
        .anchors
        .insert_byte_offset("preview", 0);
    let p11 = make_proposal(&copy_app, 11, 2);
    let p22 = make_proposal(&copy_app, 22, 2);
    copy_app.editor_state.agent_proposals.push(p11);
    copy_app.editor_state.agent_proposals.push(p22);
    copy_app.clipboard.set_internal_buffer("old-clip");
    for _ in 0..11 {
        copy_app.handle_key("shift+right");
    }
    let before_bytes = copy_app.document_bytes();
    let before_rev = copy_app.editor_state.document.revision();

    assert!(copy_app.proposal_review.is_none());
    assert!(!copy_app.try_proposal_review_key(cancel_key));

    copy_app.handle_key(cancel_key);
    assert!(copy_app.proposal_review.is_none());
    assert_eq!(
        copy_app.clipboard.internal_buffer(),
        Some("cobalt café"),
        "closed-overlay full-route Ctrl+C must copy active selection into clipboard"
    );
    assert_eq!(copy_app.document_bytes(), before_bytes);
    assert_eq!(copy_app.editor_state.document.revision(), before_rev);
    assert_eq!(
        copy_app
            .editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
}

// mutant: M3 close Proposal Review on ordinary printable "c" in try_proposal_review_key, or M1/M2 fail to cancel cleanly after CommandPalette/DirtyExit closes.
// traceability: untraced - R1085-418-PRCC-03 (#418) printable c stays swallowed in Proposal Review, closed-overlay try_proposal_review_key("ctrl+c") returns false and full-route Ctrl+C copies selection, and CommandPalette/DirtyExit shield open Proposal Review; F-026 manifest mapping is protected.
#[test]
fn r1085_418_prcc_03_printable_c_swallowed_closed_ctrl_c_copies_and_higher_owners_shield() {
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
    let plain_upper_c = decoded_key(
        KeyCode::Char('C'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "C",
    );
    let cancel_key = decoded_key(
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
        "ctrl+c",
    );

    let (mut app, _dir) =
        seed_dirty_unicode_app_with_proposals("alpha\nbeta\ngamma\n", &[11, 22], "shield-clip");
    app.open_proposal_review();
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 3;
    let before_plain_c = snapshot(&app);

    app.handle_key(&plain_c_press);
    app.handle_key(&plain_c_repeat);
    app.handle_key(&plain_upper_c);
    assert_eq!(
        snapshot(&app),
        before_plain_c,
        "ordinary printable c/C (Press and Repeat) must stay swallowed without closing Proposal Review or deciding any proposal"
    );

    assert_command_palette_shields_proposal_review(&mut app, &cancel_key);
    assert_dirty_exit_shields_proposal_review(&mut app, &cancel_key);
    assert_closed_overlay_ctrl_c_copies_selection(&cancel_key);
}
