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
    build_semantic_transaction, resolve_semantic_context_at, ContextAction, ContextActionId,
    ContextMenu, ContextMenuError, SemanticContext,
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

struct NominalMenu {
    context: SemanticContext,
    size: (usize, usize),
    actions: Vec<ContextAction>,
}

fn open_for_fitting(
    click: (usize, usize),
    context: SemanticContext,
    viewport: (u16, u16),
) -> ContextMenu {
    ContextMenu::open(
        click,
        context,
        CellTarget::Source,
        viewport,
        BufferRevision::INITIAL,
        BufferRevision::INITIAL,
        false,
    )
    .expect("context menu opens")
}

/// Validates a `ContextMenu` opened in a fitting viewport `(columns, rows)` at `(row, column)`.
fn verify_fitting_menu(
    menu: &ContextMenu,
    viewport: (u16, u16),
    click: (usize, usize),
    nominal: &NominalMenu,
) -> Result<(), String> {
    let (viewport_cols, viewport_rows) = (usize::from(viewport.0), usize::from(viewport.1));
    let (click_row, click_col) = click;
    let (width, height) = nominal.size;
    if width == 0 || height == 0 {
        return Err(format!(
            "nominal menu dimensions must be nonzero: {:?}",
            nominal.size
        ));
    }
    if width > viewport_cols || height > viewport_rows {
        return Err(format!(
            "viewport ({viewport_cols}, {viewport_rows}) does not fit nominal menu ({width}, {height})"
        ));
    }
    if menu.size != nominal.size {
        return Err(format!(
            "size mismatch: got {:?}, want {:?}",
            menu.size, nominal.size
        ));
    }
    if menu.actions != nominal.actions {
        return Err(format!(
            "actions mismatch: got {} items, want {} items",
            menu.actions.len(),
            nominal.actions.len()
        ));
    }
    if menu.context != nominal.context {
        return Err(format!(
            "context mismatch: got {:?}, want {:?}",
            menu.context, nominal.context
        ));
    }
    if menu.selected_index != 0 {
        return Err(format!(
            "selected_index mismatch: got {}, want 0",
            menu.selected_index
        ));
    }
    if menu.click_position != click {
        return Err(format!(
            "click_position mismatch: got {:?}, want {:?}",
            menu.click_position, click
        ));
    }

    let (display_row, display_col) = menu.display_position;
    if display_row + height > viewport_rows {
        return Err(format!(
            "vertical overflow: display_row ({display_row}) + height ({height}) > rows ({viewport_rows})"
        ));
    }
    if display_col + width > viewport_cols {
        return Err(format!(
            "horizontal overflow: display_col ({display_col}) + width ({width}) > columns ({viewport_cols})"
        ));
    }

    let max_row = viewport_rows - height;
    let max_col = viewport_cols - width;
    let expected_row = if click_row <= max_row {
        click_row
    } else {
        max_row
    };
    let expected_col = if click_col <= max_col {
        click_col
    } else {
        max_col
    };
    if display_row != expected_row {
        return Err(format!(
            "display_row mismatch for click ({click_row}, {click_col}) in ({viewport_cols}, {viewport_rows}): got {display_row}, want {expected_row}"
        ));
    }
    if display_col != expected_col {
        return Err(format!(
            "display_col mismatch for click ({click_row}, {click_col}) in ({viewport_cols}, {viewport_rows}): got {display_col}, want {expected_col}"
        ));
    }
    Ok(())
}

fn check_viewport_clicks(
    nominal: &NominalMenu,
    viewport_cols: usize,
    viewport_rows: usize,
    clicks: &[(usize, usize)],
) {
    let viewport = (
        u16::try_from(viewport_cols).expect("bounded columns fit u16"),
        u16::try_from(viewport_rows).expect("bounded rows fit u16"),
    );
    for &(click_row, click_col) in clicks {
        assert!(
            click_row < viewport_rows && click_col < viewport_cols,
            "click ({click_row}, {click_col}) must remain inside viewport ({viewport_cols}, {viewport_rows})"
        );
        let menu = open_for_fitting((click_row, click_col), nominal.context.clone(), viewport);
        assert_eq!(
            verify_fitting_menu(&menu, viewport, (click_row, click_col), nominal),
            Ok(()),
            "context={:?} viewport=({viewport_cols}, {viewport_rows}) click=({click_row}, {click_col})",
            nominal.context
        );
    }
}

fn assert_fitting_boundaries_for_context(context: SemanticContext) {
    let control = open_for_fitting((0, 0), context.clone(), (200, 200));
    let (width, height) = control.size;
    assert!(width > 0 && height > 0, "nominal size must be nonzero");
    assert!(
        !control.actions.is_empty(),
        "nominal menu must have actions"
    );

    let nominal = NominalMenu {
        context,
        size: control.size,
        actions: control.actions.clone(),
    };
    assert_eq!(
        verify_fitting_menu(&control, (200, 200), (0, 0), &nominal),
        Ok(()),
        "200x200 top-left control must satisfy oracle"
    );

    // 1. Exact-fit viewport: (width, height), max_row = 0, max_col = 0.
    let mut exact_clicks = vec![
        (0, 0),
        (0, width - 1),
        (height - 1, 0),
        (height - 1, width - 1),
    ];
    if width > 1 {
        exact_clicks.push((0, 1));
    }
    if height > 1 {
        exact_clicks.push((1, 0));
    }
    check_viewport_clicks(&nominal, width, height, &exact_clicks);

    // 2. One-cell-slack viewports: horizontal-only, vertical-only, and both axes.
    check_viewport_clicks(
        &nominal,
        width + 1,
        height,
        &[
            (0, 0),
            (0, 1),
            (0, 2),
            (0, width),
            (height - 1, 0),
            (height - 1, 1),
            (height - 1, width),
        ],
    );
    check_viewport_clicks(
        &nominal,
        width,
        height + 1,
        &[
            (0, 0),
            (1, 0),
            (2, 0),
            (height, 0),
            (0, width - 1),
            (1, width - 1),
            (height, width - 1),
        ],
    );
    check_viewport_clicks(
        &nominal,
        width + 1,
        height + 1,
        &[
            (0, 0),
            (0, 1),
            (0, 2),
            (1, 0),
            (2, 0),
            (1, 1),
            (1, 2),
            (2, 1),
            (2, 2),
            (0, width),
            (height, 0),
            (height, width),
        ],
    );

    // 3. Comfortably larger fitting viewport with asymmetric slack (cols + 12, rows + 9):
    // max_col = 12, max_row = 9 (distinct so swapped row/column limits cannot pass).
    let (large_cols, large_rows) = (width + 12, height + 9);
    let (max_row, max_col) = (large_rows - height, large_cols - width);
    check_viewport_clicks(
        &nominal,
        large_cols,
        large_rows,
        &[
            // All four corners
            (0, 0),
            (0, large_cols - 1),
            (large_rows - 1, 0),
            (large_rows - 1, large_cols - 1),
            // Horizontal threshold: max_col - 1, max_col, max_col + 1 with fitting row
            (2, max_col - 1),
            (2, max_col),
            (2, max_col + 1),
            // Vertical threshold: max_row - 1, max_row, max_row + 1 with fitting column
            (max_row - 1, 3),
            (max_row, 3),
            (max_row + 1, 3),
            // Simultaneous threshold and +1 overflow on both axes
            (max_row, max_col),
            (max_row + 1, max_col + 1),
        ],
    );
}

fn assert_fitting_oracle_rejects_corrupted_menus() {
    let context = SemanticContext::TableCell { row: 2, col: 0 };
    let control = open_for_fitting((0, 0), context.clone(), (200, 200));
    let (width, height) = control.size;
    let nominal = NominalMenu {
        context: context.clone(),
        size: control.size,
        actions: control.actions,
    };

    let (cols, rows) = (width + 12, height + 9);
    let viewport = (
        u16::try_from(cols).expect("bounded columns fit u16"),
        u16::try_from(rows).expect("bounded rows fit u16"),
    );
    let (max_row, max_col) = (rows - height, cols - width);
    let click = (max_row + 1, max_col + 1);
    let valid = open_for_fitting(click, context, viewport);
    assert_eq!(
        verify_fitting_menu(&valid, viewport, click, &nominal),
        Ok(())
    );

    // One cell past bottom edge (vertical overflow).
    let mut past_bottom = valid.clone();
    past_bottom.display_position.0 = max_row + 1;
    assert!(
        verify_fitting_menu(&past_bottom, viewport, click, &nominal).is_err(),
        "oracle must reject display_row one cell past bottom edge"
    );

    // One cell past right edge (horizontal overflow).
    let mut past_right = valid.clone();
    past_right.display_position.1 = max_col + 1;
    assert!(
        verify_fitting_menu(&past_right, viewport, click, &nominal).is_err(),
        "oracle must reject display_col one cell past right edge"
    );

    // Swapped row/column limits: (max_col, max_row) = (12, 9) crosses bottom edge and mismatches axes.
    let mut swapped_limits = valid.clone();
    swapped_limits.display_position = (max_col, max_row);
    assert!(
        verify_fitting_menu(&swapped_limits, viewport, click, &nominal).is_err(),
        "oracle must reject swapped row/column clamp limits"
    );

    // Over-clamped by one cell on a fitting/clamped axis.
    let mut over_clamped = valid.clone();
    over_clamped.display_position.0 = max_row - 1;
    assert!(
        verify_fitting_menu(&over_clamped, viewport, click, &nominal).is_err(),
        "oracle must reject over-clamping past the last fitting coordinate"
    );

    // Corrupted non-geometry invariants (selected_index and actions).
    let mut bad_selection = valid.clone();
    bad_selection.selected_index = 1;
    assert!(
        verify_fitting_menu(&bad_selection, viewport, click, &nominal).is_err(),
        "oracle must reject non-zero selected_index on open"
    );

    let mut truncated_actions = valid;
    truncated_actions.actions.pop();
    assert!(
        verify_fitting_menu(&truncated_actions, viewport, click, &nominal).is_err(),
        "oracle must reject mutated action list"
    );
}

/// Scenario: Menu at bottom-right viewport edge
///
/// Right clicking near bottom-right edge of viewport clamps display coordinates
/// so the menu remains strictly within viewport boundaries.
// traceability: F-010-EVT-01 - fitting context menus preserve contents/size and clamp only overflowing axes to exact last fitting coordinates (AC-MENU-FITTING-BOUNDARIES-01)
// mutant: feed a corrupted menu with display_row one cell past bottom edge or swapped row/column limits into verify_fitting_menu (rejected by the same oracle used on production output)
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

    // AC-MENU-FITTING-BOUNDARIES-01: deterministic context table covering distinct menu sizes.
    let contexts = [
        SemanticContext::PlainText,
        SemanticContext::TaskItem {
            line: 1,
            checked: false,
        },
        SemanticContext::TableCell { row: 2, col: 0 },
        SemanticContext::CodeFence {
            language: Some("rust".to_string()),
            line: 1,
        },
    ];
    for context in contexts {
        assert_fitting_boundaries_for_context(context);
    }

    // Negative controls: same geometry oracle rejects overflow, swapped limits, and mutated state.
    assert_fitting_oracle_rejects_corrupted_menus();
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
