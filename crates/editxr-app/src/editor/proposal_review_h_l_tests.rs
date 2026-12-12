//! R1076-418-PRHL-01..03: Proposal review `h` and `l` select previous and next proposal.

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

fn make_proposal(app: &EditorApp, id: u64, text: &str) -> PendingAgentProposal {
    PendingAgentProposal {
        id,
        author: ClientId("reviewer".into()),
        workspace_id: app.editor_state.workspace_id().unwrap_or("default").into(),
        document_key: app.editor_state.document_key.unwrap(),
        path_key: app.editor_state.path_key.clone(),
        transaction: Transaction {
            id: TransactionId(format!("prhl-{id}")),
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
    }
}

// mutant: M1 ignore "h" or "l" in EditorApp::try_proposal_review_key (selection assertions fail).
// traceability: untraced - R1076-418-PRHL-01 (#418) lowercase h and l select previous and next proposal identically to Left and Right including wrap, one-proposal, and vanished-selection fallback; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_418_prhl_01_h_l_match_left_right_selection_and_wrap() {
    // 1. Gherkin scenario: three proposals, non-first selected id, nonzero scroll, full forward/back wrap via decoded keys.
    let source = "a\u{301}\u{1f469}\u{200d}\u{1f4bb}\u{754c}\n";
    let (mut app_hl, _dir_hl) = app_with_proposal_ids(source, &[10, 20, 30]);
    let (mut app_lr, _dir_lr) = app_with_proposal_ids(source, &[10, 20, 30]);
    app_hl.open_proposal_review();
    app_lr.open_proposal_review();
    app_hl.proposal_review = Some(20);
    app_lr.proposal_review = Some(20);
    let base_hl = capture_snapshot(&app_hl);
    let base_lr = capture_snapshot(&app_lr);

    for (hl_code, lr_code, expected_id) in [
        (KeyCode::Char('l'), KeyCode::Right, 30),
        (KeyCode::Char('l'), KeyCode::Right, 10),
        (KeyCode::Char('l'), KeyCode::Right, 20),
        (KeyCode::Char('h'), KeyCode::Left, 10),
        (KeyCode::Char('h'), KeyCode::Left, 30),
        (KeyCode::Char('h'), KeyCode::Left, 20),
    ] {
        app_hl.view_offsets.overlay_scroll = 5;
        app_lr.view_offsets.overlay_scroll = 5;
        let k_hl = press_decoded(&mut app_hl, hl_code, KeyModifiers::NONE);
        let k_lr = press_decoded(&mut app_lr, lr_code, KeyModifiers::NONE);
        assert_eq!(app_hl.proposal_review, Some(expected_id), "key {k_hl}");
        assert_eq!(app_lr.proposal_review, Some(expected_id), "key {k_lr}");
        assert_eq!(app_hl.proposal_review, app_lr.proposal_review);
        assert_eq!(app_hl.view_offsets.overlay_scroll, 0);
        assert_eq!(app_lr.view_offsets.overlay_scroll, 0);
        assert_eq!(capture_snapshot(&app_hl), base_hl);
        assert_eq!(capture_snapshot(&app_lr), base_lr);
    }

    // KeyEventKind::Repeat is decoded and selects cleanly; Release does not decode or move.
    app_hl.view_offsets.overlay_scroll = 3;
    let rep = press_decoded_kind(
        &mut app_hl,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(rep, "l");
    assert_eq!(app_hl.proposal_review, Some(30));
    assert_eq!(app_hl.view_offsets.overlay_scroll, 0);
    assert_eq!(
        decode_key(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(app_hl.proposal_review, Some(30));

    // 2. Single-proposal fixture: both l and h keep the sole id and reset scroll like Right/Left.
    let (mut one_hl, _d1) = app_with_proposal_ids(source, &[42]);
    let (mut one_lr, _d2) = app_with_proposal_ids(source, &[42]);
    one_hl.open_proposal_review();
    one_lr.open_proposal_review();
    for (hl, lr) in [(KeyCode::Char('h'), "left"), (KeyCode::Char('l'), "right")] {
        one_hl.view_offsets.overlay_scroll = 4;
        one_lr.view_offsets.overlay_scroll = 4;
        press_decoded(&mut one_hl, hl, KeyModifiers::NONE);
        one_lr.handle_key(lr);
        assert_eq!(one_hl.proposal_review, Some(42));
        assert_eq!(one_hl.proposal_review, one_lr.proposal_review);
        assert_eq!(one_hl.view_offsets.overlay_scroll, 0);
        assert_eq!(one_lr.view_offsets.overlay_scroll, 0);
    }

    // 3. Vanished-selection fallback: l restarts at first (10, like Right) and h restarts at last (30, like Left).
    for (hl_key, lr_key, expected) in [("l", "right", 10), ("h", "left", 30)] {
        let (mut van_hl, _vh) = app_with_proposal_ids(source, &[10, 20, 30]);
        let (mut van_lr, _vl) = app_with_proposal_ids(source, &[10, 20, 30]);
        van_hl.open_proposal_review();
        van_lr.open_proposal_review();
        van_hl.proposal_review = Some(999);
        van_lr.proposal_review = Some(999);
        van_hl.view_offsets.overlay_scroll = 7;
        van_lr.view_offsets.overlay_scroll = 7;
        van_hl.handle_key(hl_key);
        van_lr.handle_key(lr_key);
        assert_eq!(van_hl.proposal_review, Some(expected), "vanished {hl_key}");
        assert_eq!(van_hl.proposal_review, van_lr.proposal_review);
        assert_eq!(van_hl.view_offsets.overlay_scroll, 0);
        assert_eq!(van_lr.view_offsets.overlay_scroll, 0);
    }
}

// mutant: M2 treat "l" as "left" or fail to reset overlay_scroll; M3 decide a proposal on "h" or "l" (twin/scroll/state snapshots fail).
// traceability: untraced - R1076-418-PRHL-02 (#418) h and l preserve stable ids, reset overlay_scroll, distinguish h vs l, leave H/L/modifiers non-selecting, work in readonly/dirty states without deciding or mutating history, and avoid panics on empty proposals; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_418_prhl_02_stable_ids_scroll_reset_and_no_decision_or_mutation() {
    // Multi-line proposal (id 22 has 10 ops) with scroll > 0: h/l reset scroll and move in opposite directions.
    let (mut app_hl, _dir_hl) = app_with_proposal_ids("# Heading\n", &[11, 22, 33]);
    let (mut app_lr, _dir_lr) = app_with_proposal_ids("# Heading\n", &[11, 22, 33]);
    app_hl.open_proposal_review();
    app_lr.open_proposal_review();
    app_hl.handle_key("l");
    app_lr.handle_key("right");
    assert_eq!(app_hl.proposal_review, Some(22));
    assert_eq!(app_lr.proposal_review, Some(22));

    app_hl.handle_key("down");
    app_lr.handle_key("down");
    assert_ne!(app_hl.view_offsets.overlay_scroll, 0);
    assert_eq!(
        app_hl.view_offsets.overlay_scroll,
        app_lr.view_offsets.overlay_scroll
    );

    // Non-matching uppercase H/L and modified ctrl+h / alt+l must NOT change selection.
    let scroll_before = app_hl.view_offsets.overlay_scroll;
    for key in ["H", "L", "ctrl+h", "alt+l"] {
        app_hl.handle_key(key);
        assert_eq!(app_hl.proposal_review, Some(22), "ignored key {key}");
        assert_eq!(app_hl.view_offsets.overlay_scroll, scroll_before);
    }

    // l moves forward (22 -> 33, distinct from h -> 11) and resets overlay_scroll to 0.
    app_hl.handle_key("l");
    app_lr.handle_key("right");
    assert_eq!(app_hl.proposal_review, Some(33));
    assert_eq!(app_lr.proposal_review, Some(33));
    assert_eq!(app_hl.view_offsets.overlay_scroll, 0);
    assert_eq!(app_lr.view_offsets.overlay_scroll, 0);

    // Dirty and readonly document state: typing + undo creates redo entry; h/l keep dirty/undo/redo/readonly untouched.
    let (mut ro_app, _rdir) = app_with_proposal_ids("# Heading\n", &[11, 22]);
    ro_app.handle_key("x");
    ro_app.handle_key("y");
    ro_app.apply_history(HistoryIntent::Undo);
    ro_app.readonly = true;
    ro_app.open_proposal_review();
    let snap = capture_snapshot(&ro_app);
    assert!(!snap.clean);
    assert_eq!(snap.redo_len, 1);

    press_decoded(&mut ro_app, KeyCode::Char('l'), KeyModifiers::NONE);
    assert_eq!(ro_app.proposal_review, Some(22));
    assert_eq!(capture_snapshot(&ro_app), snap);
    press_decoded(&mut ro_app, KeyCode::Char('h'), KeyModifiers::NONE);
    assert_eq!(ro_app.proposal_review, Some(11));
    assert_eq!(capture_snapshot(&ro_app), snap);
    assert!(ro_app.readonly);

    // Empty / evicted proposal list: h and l do not panic and decide nothing.
    let (mut empty_hl, _eh) = app_with_proposal_ids("# Heading\n", &[11]);
    let (mut empty_lr, _el) = app_with_proposal_ids("# Heading\n", &[11]);
    empty_hl.open_proposal_review();
    empty_lr.open_proposal_review();
    empty_hl.editor_state.agent_proposals.clear();
    empty_lr.editor_state.agent_proposals.clear();
    empty_hl.handle_key("h");
    empty_lr.handle_key("left");
    empty_hl.handle_key("l");
    empty_lr.handle_key("right");
    assert_eq!(empty_hl.proposal_review, empty_lr.proposal_review);
    assert!(empty_hl.editor_state.agent_proposals.is_empty());
    assert_eq!(empty_hl.document_bytes(), b"# Heading\n");
}

// mutant: M1/M3 sanity + owner-precedence control: closed typing, CommandPalette, Find, Doctor/Audit, and existing review controls.
// traceability: untraced - R1076-418-PRHL-03 (#418) outside proposal review h/l keep ordinary routes, higher-priority owners take precedence, and existing a/r/scroll/Esc/Ctrl+G controls stay intact; spec/traceability/features.yaml is protected and unedited.
#[test]
fn r1076_418_prhl_03_closed_higher_owners_and_existing_routes_preserved() {
    // 1. Closed review: decoded h and l type into the editor and never open proposal review.
    let (mut app, _dir) = app_with_proposal_ids("", &[10, 20]);
    assert!(app.proposal_review.is_none());
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('h'), KeyModifiers::NONE),
        "h"
    );
    assert_eq!(
        press_decoded(&mut app, KeyCode::Char('l'), KeyModifiers::NONE),
        "l"
    );
    assert_eq!(app.document_bytes(), b"hl");
    assert!(app.proposal_review.is_none());
    assert_eq!(app.editor_state.agent_proposals.len(), 2);

    // 2. Higher-priority owners: CommandPalette, Find, Doctor, and Audit keep ownership over open proposal review.
    let (mut pal_app, _pdir) = app_with_proposal_ids("alpha\n", &[10, 20]);
    pal_app.open_proposal_review();
    pal_app.view_offsets.overlay_scroll = 3;
    pal_app.open_command_palette();
    assert!(pal_app.command_palette.is_open());
    pal_app.handle_key("l");
    assert_eq!(pal_app.proposal_review, Some(10));
    assert_eq!(pal_app.view_offsets.overlay_scroll, 3);
    pal_app.handle_key("esc");
    assert!(!pal_app.command_palette.is_open());

    let (mut find_app, _fdir) = app_with_proposal_ids("alpha\n", &[10, 20]);
    find_app.open_proposal_review();
    find_app.view_offsets.overlay_scroll = 3;
    find_app.find_query = Some(String::new());
    find_app.handle_key("l");
    assert_eq!(find_app.find_query.as_deref(), Some("l"));
    assert_eq!(find_app.proposal_review, Some(10));
    assert_eq!(find_app.view_offsets.overlay_scroll, 3);
    find_app.handle_key("esc");

    for is_doctor in [true, false] {
        let (mut ov_app, _odir) = app_with_proposal_ids("alpha\n", &[10, 20, 30]);
        ov_app.viewport = (80, 10);
        ov_app.open_proposal_review();
        ov_app.view_offsets.overlay_scroll = 2;
        if is_doctor {
            ov_app.doctor_report = Some("doctor\n".repeat(40));
        } else {
            ov_app.audit_report = Some("audit\n".repeat(40));
        }
        ov_app.handle_key("l");
        assert_eq!(ov_app.proposal_review, Some(10));
        assert_eq!(ov_app.view_offsets.overlay_scroll, 2);
    }

    // 3. Existing proposal review controls remain intact while h/l never decide or edit.
    let (mut act_app, _adir) = app_with_proposal_ids("# Heading\n", &[11, 22, 33]);
    act_app.open_proposal_review();
    act_app.handle_key("h");
    assert_eq!(act_app.editor_state.agent_proposals.len(), 3);
    act_app.handle_key("l");
    assert_eq!(act_app.editor_state.agent_proposals.len(), 3);
    assert_eq!(act_app.document_bytes(), b"# Heading\n");
    act_app.proposal_review = Some(11);
    act_app.handle_key("right");
    assert_eq!(act_app.proposal_review, Some(22));
    act_app.handle_key("r");
    assert_eq!(act_app.proposal_review, Some(33));
    act_app.handle_key("left");
    assert_eq!(act_app.proposal_review, Some(11));
    act_app.handle_key("a");
    assert_eq!(act_app.document_bytes(), b"P11:# Heading\n");
    assert_eq!(act_app.proposal_review, Some(33));
    act_app.handle_key("esc");
    assert!(act_app.proposal_review.is_none());
    assert_eq!(act_app.editor_state.agent_proposals.len(), 1);
}
