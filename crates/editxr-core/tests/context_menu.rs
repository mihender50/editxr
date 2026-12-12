//! Integration tests for F-010 Context Menu (P5 UX).
//!
//! Enforces:
//! - F-010-UBI-01: Canonical source, revision monotonicity, and single-writer invariants.
//! - F-010-UBI-02: Consistent user-visible state with current buffer revision and workspace identity.
//! - F-010-EVT-01: When right click occurs, resolve cell and construct contextual action list.
//! - F-010-STA-01: While modal with higher priority is active, context menu shall not open.
//! - F-010-UNW-01: If click maps to stale projection, re-resolve after bounded projection refresh.
//! - Scenarios:
//!   - Right click table cell
//!   - Right click task item
//!   - Right click code fence
//!   - Keyboard select context action
//!   - Menu at bottom-right viewport edge

use editxr_core::command::{AppCommand, InputEvent, MouseInput};
use editxr_core::context_menu::{
    build_semantic_transaction, resolve_semantic_context_at, ContextActionId, ContextMenu,
    ContextMenuError, SemanticContext,
};
use editxr_core::frame::CellTarget;
use editxr_core::reducer::reduce;
use editxr_core::state::{DirtyExit, EditorState, ExitPhase};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorTable, BufferRevision, DocumentRope, DocumentState,
    LogicalPosition,
};

/// F-010-EVT-01 & Scenario: Right click table cell
///
/// Right click on a table cell constructs a contextual action list of table operations.
#[test]
fn right_click_table_cell() {
    let source = "| Col A | Col B |\n| --- | --- |\n| 1 | 2 |\n";
    let context = resolve_semantic_context_at(source, 2);
    assert_eq!(context, SemanticContext::TableCell { row: 2, col: 0 });

    let menu = ContextMenu::open(
        (2, 5),
        context,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");

    let action_ids: Vec<ContextActionId> = menu.actions.iter().map(|a| a.id.clone()).collect();
    assert!(action_ids.contains(&ContextActionId::TableInsertRowAbove));
    assert!(action_ids.contains(&ContextActionId::TableInsertRowBelow));
    assert!(action_ids.contains(&ContextActionId::TableInsertColumnLeft));
    assert!(action_ids.contains(&ContextActionId::TableInsertColumnRight));
    assert!(action_ids.contains(&ContextActionId::TableDeleteRow));
    assert!(action_ids.contains(&ContextActionId::TableDeleteColumn));
}

/// Scenario: Right click task item
///
/// Right click on a task item constructs task list operations.
#[test]
fn right_click_task_item() {
    let source = "# Tasks\n- [ ] Unfinished task\n- [x] Completed task\n";
    let context = resolve_semantic_context_at(source, 1);
    assert_eq!(
        context,
        SemanticContext::TaskItem {
            line: 1,
            checked: false
        }
    );

    let menu = ContextMenu::open(
        (1, 3),
        context,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");

    assert_eq!(menu.actions[0].id, ContextActionId::TaskToggleComplete);
    assert_eq!(menu.actions[0].label, "Mark Complete");
    assert_eq!(menu.actions[1].id, ContextActionId::TaskConvertToBullet);
    assert_eq!(menu.actions[2].id, ContextActionId::TaskDelete);

    // Clicking completed task
    let context_checked = resolve_semantic_context_at(source, 2);
    let menu_checked = ContextMenu::open(
        (2, 3),
        context_checked,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");
    assert_eq!(menu_checked.actions[0].label, "Mark Incomplete");
}

/// Scenario: Right click code fence
///
/// Right click on a code fence constructs code block operations.
#[test]
fn right_click_code_fence() {
    let source = "```rust\nfn main() {}\n```\n";
    let context = resolve_semantic_context_at(source, 1);
    assert_eq!(
        context,
        SemanticContext::CodeFence {
            language: Some("rust".to_string()),
            line: 1
        }
    );

    let menu = ContextMenu::open(
        (1, 4),
        context,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");

    let action_ids: Vec<ContextActionId> = menu.actions.iter().map(|a| a.id.clone()).collect();
    assert!(action_ids.contains(&ContextActionId::CodeCopy));
    assert!(action_ids.contains(&ContextActionId::CodeChangeLanguage("rust".to_string())));
    assert!(action_ids.contains(&ContextActionId::CodeFormatFence));
}

/// Scenario: Keyboard select context action
///
/// Keyboard navigation (Up/Down) cycles through options, Enter executes, Escape dismisses.
#[test]
fn keyboard_select_context_action() {
    let text = "- [ ] Implement feature\n";
    let mut state = EditorState {
        document: DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).unwrap()),
        terminal: editxr_core::state::TerminalState {
            columns: 80,
            rows: 24,
            ..Default::default()
        },
        ..Default::default()
    };

    // Right click opens menu
    let effects = reduce(
        &mut state,
        AppCommand::Input(InputEvent::Mouse(MouseInput::RightClick { row: 0, col: 2 })),
    );
    assert_eq!(effects, [] as [editxr_core::effect::Effect; 0]);
    assert!(state.context_menu.is_some());
    assert_eq!(state.context_menu.as_ref().unwrap().selected_index, 0);

    // Down arrow navigates to next action
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("down".to_string())),
    );
    assert_eq!(state.context_menu.as_ref().unwrap().selected_index, 1);

    // Up arrow navigates back
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("up".to_string())),
    );
    assert_eq!(state.context_menu.as_ref().unwrap().selected_index, 0);

    // Enter executes the action (Toggle task complete)
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("enter".to_string())),
    );
    assert!(
        state.context_menu.is_none(),
        "Menu must close after selection"
    );
    assert_eq!(
        state.document.rope().to_bytes(),
        b"- [x] Implement feature\n",
        "Task item must be toggled"
    );
    assert_eq!(
        state.document.revision(),
        BufferRevision::INITIAL.next(),
        "Revision must advance monotonically"
    );

    // Reopen and Escape dismisses without effect
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Mouse(MouseInput::RightClick { row: 0, col: 2 })),
    );
    assert!(state.context_menu.is_some());
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Key("esc".to_string())),
    );
    assert!(state.context_menu.is_none());
    assert_eq!(
        state.document.rope().to_bytes(),
        b"- [x] Implement feature\n"
    );
}

/// Scenario: Menu at bottom-right viewport edge
///
/// Right clicking near bottom-right edge of viewport clamps display coordinates
/// so the menu remains strictly within viewport boundaries.
#[test]
fn menu_at_bottom_right_viewport_edge() {
    let viewport = (80, 24);
    let click_pos = (23, 78); // Right at bottom-right corner

    let menu = ContextMenu::open(
        click_pos,
        SemanticContext::PlainText,
        CellTarget::Source,
        viewport,
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");

    let (disp_row, disp_col) = menu.display_position;
    let (width, height) = menu.size;

    // Viewport containment assertions
    assert!(
        disp_row + height <= viewport.1 as usize,
        "Menu bottom ({}) must not exceed viewport height ({})",
        disp_row + height,
        viewport.1
    );
    assert!(
        disp_col + width <= viewport.0 as usize,
        "Menu right edge ({}) must not exceed viewport width ({})",
        disp_col + width,
        viewport.0
    );
    assert!(disp_row <= click_pos.0);
    assert!(disp_col <= click_pos.1);
}

/// F-010-STA-01: Higher priority modal blocks context menu
///
/// While a higher-priority modal is active (e.g. `DirtyExit`), right clicks do not open the context menu.
#[test]
fn higher_priority_modal_blocks_menu() {
    let mut state = EditorState {
        exit_phase: ExitPhase::DirtyExit(DirtyExit::Prompt),
        ..Default::default()
    };

    let res = ContextMenu::open(
        (5, 5),
        SemanticContext::PlainText,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        true, // modal active
    );

    assert_eq!(res, Err(ContextMenuError::HigherPriorityModalActive));

    // Via reducer
    reduce(
        &mut state,
        AppCommand::Input(InputEvent::Mouse(MouseInput::RightClick { row: 5, col: 5 })),
    );
    assert!(
        state.context_menu.is_none(),
        "Context menu must not open while higher-priority modal is active"
    );
}

/// F-010-UNW-01: Stale projection refreshes before menu
///
/// If click maps to a stale projection revision, it is refreshed to the canonical revision.
#[test]
fn stale_projection_refreshes_before_menu() {
    let doc_rev = BufferRevision::INITIAL.next();
    let stale_proj_rev = BufferRevision::INITIAL;

    let menu = ContextMenu::open(
        (5, 5),
        SemanticContext::PlainText,
        CellTarget::Source,
        (80, 24),
        doc_rev,
        stale_proj_rev,
        false,
    )
    .expect("context menu opens");

    assert_eq!(
        menu.revision, doc_rev,
        "Menu must be bound to the latest document revision, refreshing stale projection"
    );
}

/// F-010-UBI-01 & F-010-UBI-02: Preserves single-writer invariants and revision monotonicity
#[test]
fn context_menu_preserves_single_writer_invariants() {
    let text = "```python\nprint('hello')\n```\n";
    let doc = DocumentState::new(DocumentRope::from_bytes(text.as_bytes()).unwrap());
    let mut anchors = AnchorTable::new();
    anchors.insert_anchor(Anchor {
        id: AnchorId("cursor".into()),
        affinity: Affinity::After,
        position: LogicalPosition::ByteOffset(0),
    });

    let context = SemanticContext::CodeFence {
        language: Some("python".to_string()),
        line: 0,
    };
    let action = ContextActionId::CodeChangeLanguage("rust".to_string());

    let tx = build_semantic_transaction(&doc, &mut anchors, &action, &context)
        .expect("transaction built");
    assert_eq!(tx.base_revision, doc.revision());

    let mut doc_mut = doc;
    let prepared = doc_mut
        .prepare_forward_publication(&tx, &anchors)
        .expect("prepare succeeds");
    let outcome = doc_mut
        .finalize_publication(prepared, &mut anchors)
        .expect("finalize succeeds");

    // Invariants verified:
    assert_eq!(
        outcome.commit.revision,
        BufferRevision::INITIAL.next(),
        "Revision must increment monotonically"
    );
    assert_eq!(doc_mut.revision(), BufferRevision::INITIAL.next());
    assert_eq!(
        doc_mut.rope().to_bytes(),
        b"```rust\nprint('hello')\n```\n",
        "Canonical source is accurately updated"
    );
}

// traceability: untraced - r1057-253-context-menu-home-end (R1057-CMHE-01, R1057-CMHE-02): select_first and select_last jump to index 0 and actions.len() - 1 without skipping disabled actions.
// mutant: setting selected_index = 1 in select_first or selected_index = 0 in select_last fails this test.
#[test]
fn r1057_cmhe_01_02_select_first_and_select_last_jump_to_ends() {
    let mut menu = ContextMenu::open(
        (2, 5),
        SemanticContext::TableCell { row: 2, col: 0 },
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");
    menu.actions.truncate(4);
    menu.actions[0].enabled = false;
    menu.actions[3].enabled = false;
    menu.selected_index = 1;

    menu.select_last();
    assert_eq!(menu.selected_index, 3);

    menu.select_first();
    assert_eq!(menu.selected_index, 0);
}

// traceability: untraced - r1057-253-context-menu-home-end (R1057-CMHE-03): select_first and select_last on an empty action list leave selected_index unchanged without panicking.
// mutant: removing the `!self.actions.is_empty()` guard in select_last panics with arithmetic underflow on an empty action list.
#[test]
fn r1057_cmhe_03_empty_menu_is_left_alone() {
    let mut menu = ContextMenu::open(
        (1, 1),
        SemanticContext::PlainText,
        CellTarget::Source,
        (80, 24),
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens");
    menu.actions.clear();
    menu.selected_index = 0;

    menu.select_first();
    assert_eq!(menu.selected_index, 0);

    menu.select_last();
    assert_eq!(menu.selected_index, 0);
}
