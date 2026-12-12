//! R1074-418-PRCG-01..03: Ctrl+G closes open proposal review like Escape without deciding a proposal.

use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::history::HistoryIntent;
use editxr_core::state::{DocumentKey, PathKey, PendingAgentProposal};
use editxr_document::{
    Affinity, AnchorId, AnchorRef, BufferRevision, ClientId, EditOp, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};
use editxr_ipc::AuditCategory;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::EditorApp;
use crate::testutil::ScratchDir;

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?} {modifiers:?}: {other:?}"),
    }
}

fn press_decoded_kind(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> String {
    let key = decode_key(code, modifiers, kind)
        .unwrap_or_else(|| panic!("expected key for {code:?} {modifiers:?} {kind:?}"));
    app.handle_key(&key);
    key
}

fn press_decoded(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers) -> String {
    press_decoded_kind(app, code, modifiers, KeyEventKind::Press)
}

fn press_ctrl_g(app: &mut EditorApp) {
    let key = press_decoded(app, KeyCode::Char('g'), KeyModifiers::CONTROL);
    assert_eq!(key, "ctrl+g");
}

fn press_esc(app: &mut EditorApp) {
    let key = press_decoded(app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(key, "esc");
}

fn make_proposal(app: &EditorApp, id: u64, text: &str) -> PendingAgentProposal {
    PendingAgentProposal {
        id,
        author: ClientId("reviewer".into()),
        workspace_id: app.editor_state.workspace_id().unwrap_or("default").into(),
        document_key: app.editor_state.document_key.unwrap(),
        path_key: app.editor_state.path_key.clone(),
        transaction: Transaction {
            id: TransactionId(format!("prcg-{id}")),
            origin: MutationOrigin::Agent {
                client_id: ClientId("reviewer".into()),
            },
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("preview".into()),
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
            metadata: TransactionMetadata::default(),
        },
    }
}

fn app_with_proposal_ids(text: &str, ids: &[u64]) -> (EditorApp, ScratchDir) {
    let (mut app, dir) = create_test_app(text);
    app.editor_state.anchors.insert_byte_offset("preview", 0);
    for &id in ids {
        let mut proposal = make_proposal(&app, id, &format!("P{id}:"));
        if id == 22 {
            proposal.transaction.ops = vec![proposal.transaction.ops[0].clone(); 10];
        }
        app.editor_state.agent_proposals.push(proposal);
    }
    (app, dir)
}

#[derive(Debug, PartialEq, Eq)]
struct DocSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    path: PathBuf,
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    undo_len: usize,
    redo_len: usize,
    proposal_ids: Vec<u64>,
    proposal_tx_ids: Vec<String>,
    approval_audit_actions: Vec<String>,
    security_audit_count: usize,
    notification: Option<String>,
    image_modal: bool,
}

fn capture_snapshot(app: &EditorApp) -> DocSnapshot {
    let hist = app.editor_state.document.history();
    DocSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        clean: app.editor_state.document.is_clean(),
        path: app.session.resolved_path().to_path_buf(),
        document_key: app.editor_state.document_key,
        path_key: app.editor_state.path_key.clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        undo_len: hist.applied().len(),
        redo_len: hist.redoable().len(),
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
        image_modal: app.image_generation.modal(),
    }
}

// mutant: M1 ignore "ctrl+g" in EditorApp::try_proposal_review_key (overlay stays open on Ctrl+G).
// traceability: untraced - R1074-418-PRCG-01 (#418) decoded Ctrl+G closes open proposal review identically to Escape across normal, empty, and stale/missing-id fixtures; F-026 manifest mapping is protected.
#[test]
fn r1074_418_prcg_01_cancel() {
    // KeyEventKind::Release for Ctrl+G must not emit a key or close the overlay.
    let (mut app_rel, _dir_rel) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    app_rel.open_proposal_review();
    app_rel.handle_key("right");
    app_rel.view_offsets.overlay_scroll = 4;
    assert_eq!(
        decode_key(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(app_rel.proposal_review, Some(22));
    assert_eq!(app_rel.view_offsets.overlay_scroll, 4);

    // Gherkin Scenario 1: Escape baseline vs decoded Ctrl+G Press (selected proposal 22, overlay_scroll = 4).
    let (mut app_esc, _dir_esc) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    app_esc.open_proposal_review();
    app_esc.handle_key("right");
    assert_eq!(app_esc.proposal_review, Some(22));
    app_esc.view_offsets.overlay_scroll = 4;
    app_esc.notification = Some("prior notice".to_owned());
    press_esc(&mut app_esc);
    assert!(app_esc.proposal_review.is_none());
    assert_eq!(app_esc.view_offsets.overlay_scroll, 0);

    let (mut app, _dir) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    app.open_proposal_review();
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 4;
    app.notification = Some("prior notice".to_owned());
    press_ctrl_g(&mut app);
    assert!(
        app.proposal_review.is_none(),
        "Ctrl+G must close proposal review"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "Ctrl+G must reset overlay_scroll to 0 like Escape"
    );
    assert_eq!(app.notification, app_esc.notification);

    // Decoded Ctrl+G Repeat also cancels identically.
    app.open_proposal_review();
    app.handle_key("right");
    app.view_offsets.overlay_scroll = 3;
    let rep = press_decoded_kind(
        &mut app,
        KeyCode::Char('g'),
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat,
    );
    assert_eq!(rep, "ctrl+g");
    assert!(app.proposal_review.is_none());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Gherkin Scenario 2 (boundary): displayed proposal id missing from non-empty pending list.
    let (mut stale_esc, _dir_se) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    stale_esc.proposal_review = Some(999);
    stale_esc.view_offsets.overlay_scroll = 4;
    press_esc(&mut stale_esc);

    let (mut stale_cg, _dir_sc) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    stale_cg.proposal_review = Some(999);
    stale_cg.view_offsets.overlay_scroll = 4;
    let before_stale = capture_snapshot(&stale_cg);
    press_ctrl_g(&mut stale_cg);
    assert!(stale_cg.proposal_review.is_none());
    assert_eq!(stale_cg.view_offsets.overlay_scroll, 0);
    assert_eq!(capture_snapshot(&stale_cg), before_stale);
    assert_eq!(stale_cg.proposal_review, stale_esc.proposal_review);
    assert_eq!(
        stale_cg.view_offsets.overlay_scroll,
        stale_esc.view_offsets.overlay_scroll
    );

    // Empty pending list with stale open review id also closes identically to Escape.
    let (mut empty_cg, _dir_empty) = app_with_proposal_ids("# Heading\n", &[]);
    empty_cg.proposal_review = Some(777);
    empty_cg.view_offsets.overlay_scroll = 2;
    press_ctrl_g(&mut empty_cg);
    assert!(empty_cg.proposal_review.is_none());
    assert_eq!(empty_cg.view_offsets.overlay_scroll, 0);
    assert!(empty_cg.editor_state.agent_proposals.is_empty());

    // Read-only document with open proposal review closes cleanly on Ctrl+G.
    let (mut ro_app, _dir_ro) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    ro_app.readonly = true;
    ro_app.open_proposal_review();
    ro_app.handle_key("right");
    ro_app.view_offsets.overlay_scroll = 4;
    let ro_before = capture_snapshot(&ro_app);
    press_ctrl_g(&mut ro_app);
    assert!(ro_app.proposal_review.is_none());
    assert_eq!(ro_app.view_offsets.overlay_scroll, 0);
    assert_eq!(capture_snapshot(&ro_app), ro_before);
}

// mutant: M2 accept or reject the selected proposal on "ctrl+g" in try_proposal_review_key.
// traceability: untraced - R1074-418-PRCG-02 (#418) Ctrl+G closes proposal review without deciding a proposal or mutating document, caret, selection, identity, dirty, or history state while retaining explicit a/r/Left/Right controls; F-026 manifest mapping is protected.
#[test]
fn r1074_418_prcg_02_no_action() {
    let (mut app, _dir) = create_test_app("# Heading\nsecond line\n");
    // Seed non-empty undo and redo history, dirty buffer, non-origin caret, and active selection.
    app.handle_key("x");
    app.handle_key("y");
    app.apply_history(HistoryIntent::Undo);
    app.cursor_row = 1;
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.editor_state.anchors.insert_byte_offset("preview", 0);
    let p11 = make_proposal(&app, 11, "P11:");
    let mut p22 = make_proposal(&app, 22, "P22:");
    p22.transaction.ops = vec![p22.transaction.ops[0].clone(); 3];
    app.editor_state.agent_proposals.push(p11);
    app.editor_state.agent_proposals.push(p22);

    // Gherkin Scenario 1: select proposal 22, scroll to 4, press decoded Ctrl+G.
    app.open_proposal_review();
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 4;
    let snap_before = capture_snapshot(&app);
    assert!(snap_before.undo_len > 0 && snap_before.redo_len > 0);
    assert!(!snap_before.clean);

    press_ctrl_g(&mut app);

    assert!(app.proposal_review.is_none());
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(
        capture_snapshot(&app),
        snap_before,
        "Ctrl+G must preserve bytes, revision, saved identity, dirty flag, caret, selection, history, proposals, and audit trail"
    );

    // Explicit Left/Right navigation and r/a decisions continue to work after cancellation.
    app.open_proposal_review();
    assert_eq!(app.proposal_review, Some(11));
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.handle_key("left");
    assert_eq!(app.proposal_review, Some(11));
    app.handle_key("r");
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [22]
    );
    assert_eq!(
        app.audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.as_str())
            .collect::<Vec<_>>(),
        ["APPROVAL_REJECTED"]
    );
    app.handle_key("a");
    assert!(app.editor_state.agent_proposals.is_empty());
    assert!(app.proposal_review.is_none());
    assert!(app.document_bytes().starts_with(b"P22:P22:P22:"));
    assert_eq!(
        app.audit_manager
            .get_records(AuditCategory::ApprovalDecision)
            .iter()
            .map(|r| r.action.as_str())
            .collect::<Vec<_>>(),
        ["APPROVAL_REJECTED", "APPROVAL_GRANTED"]
    );
}

fn assert_higher_priority_owners_keep_proposal_review(app: &mut EditorApp) {
    app.open_command_palette();
    assert_eq!(
        press_decoded(app, KeyCode::Char('g'), KeyModifiers::NONE),
        "g"
    );
    assert_eq!(app.command_palette.query(), "g");
    assert_eq!(
        app.proposal_review,
        Some(22),
        "higher-priority CommandPalette keeps ownership over proposal_review"
    );
    press_ctrl_g(app);
    assert!(
        !app.command_palette.is_open(),
        "r1074-253-palette-ctrl-g-cancel closes the command palette on Ctrl+G"
    );
    assert_eq!(app.proposal_review, Some(22));

    app.find_query = Some(String::new());
    assert_eq!(
        press_decoded(app, KeyCode::Char('g'), KeyModifiers::NONE),
        "g"
    );
    assert_eq!(app.find_query.as_deref(), Some("g"));
    assert_eq!(app.proposal_review, Some(22));
    press_esc(app);
    assert!(app.find_query.is_none());

    app.recovery_diagnostic = Some("recovery warning".to_owned());
    press_ctrl_g(app);
    assert!(app.recovery_diagnostic.is_none());
    assert_eq!(app.proposal_review, Some(22));
    assert_eq!(app.view_offsets.overlay_scroll, 4);

    app.audit_report = Some("audit overlay fixture".to_owned());
    assert_eq!(
        press_decoded(app, KeyCode::Char('g'), KeyModifiers::NONE),
        "g"
    );
    assert!(app.audit_report.is_some());
    assert_eq!(app.proposal_review, Some(22));
    press_ctrl_g(app);
    assert!(
        app.audit_report.is_none(),
        "r1077-253-report-overlay-ctrl-g-close (#939) closes the audit overlay on Ctrl+G"
    );
    assert_eq!(
        app.proposal_review,
        Some(22),
        "higher-priority audit overlay blocks Ctrl+G from reaching proposal_review"
    );

    app.doctor_report = Some("doctor overlay fixture".to_owned());
    assert_eq!(
        press_decoded(app, KeyCode::Char('g'), KeyModifiers::NONE),
        "g"
    );
    assert!(app.doctor_report.is_some());
    assert_eq!(app.proposal_review, Some(22));
    press_ctrl_g(app);
    assert!(
        app.doctor_report.is_none(),
        "r1077-253-report-overlay-ctrl-g-close (#939) closes the doctor overlay on Ctrl+G"
    );
    assert_eq!(app.proposal_review, Some(22));
}

// mutant: M3 cancel proposal review on ordinary printable "g" in try_proposal_review_key.
// traceability: untraced - R1074-418-PRCG-03 (#418) closed handler and higher-priority owners preserve prior routes, and printable g keeps its existing swallowed/typing behavior across proposal review, read-only pickers, and text prompts; F-026 manifest mapping is protected.
#[test]
fn r1074_418_prcg_03_owner_route() {
    // 1. Closed handler returns false and leaves ordinary Ctrl+G Insert Image route intact.
    let (mut app, _dir) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    assert!(!app.try_proposal_review_key("ctrl+g"));
    let rev_before = app.editor_state.document.revision();
    let bytes_before = app.document_bytes();
    press_ctrl_g(&mut app);
    assert!(app.proposal_review.is_none());
    assert!(
        app.editor_state.document.revision() > rev_before && app.document_bytes() != bytes_before,
        "closed proposal review must preserve ordinary Ctrl+G Insert Image behavior"
    );
    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
    app.handle_key("ctrl+z");
    assert_eq!(app.document_bytes(), bytes_before);

    // 2. While proposal review owns input, ordinary printable g/G stays swallowed and does not close or edit.
    app.open_proposal_review();
    app.handle_key("right");
    assert_eq!(app.proposal_review, Some(22));
    app.view_offsets.overlay_scroll = 4;
    let open_snap = capture_snapshot(&app);
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('g'), KeyModifiers::NONE),
        "g"
    );
    assert_eq!(
        app.proposal_review,
        Some(22),
        "printable g must not close open proposal review"
    );
    assert_eq!(app.view_offsets.overlay_scroll, 4);
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('G'), KeyModifiers::SHIFT),
        "G"
    );
    assert_eq!(app.proposal_review, Some(22));
    assert_eq!(app.view_offsets.overlay_scroll, 4);
    assert_eq!(capture_snapshot(&app), open_snap);

    // 3. Higher-priority prompts/palettes/read-only overlays keep ownership and existing g/Ctrl+G behavior.
    assert_higher_priority_owners_keep_proposal_review(&mut app);

    assert_eq!(
        app.editor_state
            .agent_proposals
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        [11, 22]
    );
}
