//! R1073-663-MCBN-01..03: Ctrl+[ follows the existing Escape branch into Normal mode
//! while modal editing owns the editor, without altering disabled/prompt routing or
//! document state.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::super::*;
use super::Mode;

type Snapshot = (
    String,
    (usize, usize),
    (Option<usize>, Option<usize>),
    u64,
    usize,
    usize,
    bool,
);

fn doc_text(app: &EditorApp) -> String {
    String::from_utf8(app.document_bytes()).expect("UTF-8 fixture")
}

fn enable_modal(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
}

fn snapshot(app: &EditorApp) -> Snapshot {
    (
        doc_text(app),
        (app.cursor_row, app.cursor_col),
        (app.selection_anchor_row, app.selection_anchor_col),
        app.editor_state.document.revision().get(),
        app.editor_state.document.history().applied().len(),
        app.secondary_cursors().len(),
        app.readonly,
    )
}

fn send_event_via_loop_step(app: &mut EditorApp, event: &Event) -> String {
    let decoded = decode_event(event).expect("expected terminal event to decode");
    let expected_name = match &decoded {
        InputEvent::Key(name) => name.clone(),
        other => panic!("expected InputEvent::Key, got {other:?}"),
    };
    let mut screen = Screen::default();
    let mut pending_event = Some(decoded);
    loop_step(
        app,
        &mut screen,
        (80, 24),
        &mut |_: &Frame| Ok(()),
        &mut |_| Ok(pending_event.take()),
    )
    .expect("loop_step succeeds");
    expected_name
}

fn send_ctrl_bracket(app: &mut EditorApp) {
    let key = send_event_via_loop_step(
        app,
        &Event::Key(KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL)),
    );
    assert_eq!(key, "ctrl+[");
}

fn send_esc(app: &mut EditorApp) {
    let key = send_event_via_loop_step(
        app,
        &Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    );
    assert_eq!(key, "esc");
}

fn run_esc_vs_ctrl_bracket_parity(setup: fn(&mut EditorApp)) -> Snapshot {
    let mut results = Vec::new();
    for use_ctrl_bracket in [false, true] {
        let (mut app, _dir) = create_test_app("first line\nsecond line\n");
        enable_modal(&mut app);
        setup(&mut app);
        let before_doc = (
            doc_text(&app),
            app.editor_state.document.revision().get(),
            app.editor_state.document.history().applied().len(),
            app.readonly,
        );
        if use_ctrl_bracket {
            send_ctrl_bracket(&mut app);
        } else {
            send_esc(&mut app);
        }
        assert_eq!(app.modal_editing.mode, Mode::Normal);
        assert!(app.modal_editing.pending.is_none());
        assert_eq!(
            (
                doc_text(&app),
                app.editor_state.document.revision().get(),
                app.editor_state.document.history().applied().len(),
                app.readonly,
            ),
            before_doc
        );
        results.push(snapshot(&app));
    }
    assert_eq!(results[0], results[1], "Esc vs Ctrl+[ parity mismatch");
    results.pop().unwrap()
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (ignoring `ctrl+[` or selecting Mode::Insert instead of Mode::Normal fails this test).
// traceability: untraced - R1073-663-MCBN-01 R1073-663-MCBN-02 (#663) Ctrl+[ transitions Insert, Visual, and Normal (including read-only and secondary cursors) to Normal equivalently to Esc without editing.
#[test]
fn r1073_663_mcbn_01_ctrl_bracket_matches_esc_across_modes_and_clears_selection_cursors() {
    // 1. Insert -> Normal (writable fixture): Esc vs Ctrl+[ produce identical state & Mode::Normal.
    for (use_ctrl_bracket, label) in [(false, "esc"), (true, "ctrl+[")] {
        let (mut app, _dir) = create_test_app("alpha beta\ngamma delta\n");
        enable_modal(&mut app);
        app.handle_key("l");
        app.handle_key("i");
        assert_eq!(app.modal_editing.mode, Mode::Insert, "{label}");
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(0);
        assert!(app.add_secondary_cursor_at(1, 2));
        let before = snapshot(&app);

        if use_ctrl_bracket {
            send_ctrl_bracket(&mut app);
        } else {
            send_esc(&mut app);
        }

        assert_eq!(app.modal_editing.mode, Mode::Normal, "{label}");
        assert!(app.modal_editing.pending.is_none(), "{label}");
        let after = snapshot(&app);
        assert_eq!(after.0, before.0, "{label}");
        assert_eq!(after.1, before.1, "{label}");
        assert_eq!(after.2, (None, None), "{label}");
        assert_eq!(after.3, before.3, "{label}");
        assert_eq!(after.4, before.4, "{label}");
        assert_eq!(after.5, 0, "{label}");
    }

    // 2. Direct parity comparison across Insert (read-only), Visual, and Normal with selection/cursors.
    let ro_cb = run_esc_vs_ctrl_bracket_parity(|app| {
        app.readonly = true;
        app.handle_key("i");
        assert_eq!(app.modal_editing.mode, Mode::Insert);
    });
    assert!(ro_cb.6);

    let vis_cb = run_esc_vs_ctrl_bracket_parity(|app| {
        app.handle_key("v");
        app.handle_key("l");
        app.handle_key("l");
        assert_eq!(app.modal_editing.mode, Mode::Visual);
        assert!(app.selection_anchor_col.is_some());
    });
    assert_eq!(vis_cb.2, (None, None));

    let norm_cb = run_esc_vs_ctrl_bracket_parity(|app| {
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(2);
        assert!(app.add_secondary_cursor_at(1, 1));
    });
    assert_eq!(norm_cb.2, (None, None));
    assert_eq!(norm_cb.5, 0);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (ignoring `ctrl+[` or selecting Mode::Insert fails pending cancellation parity).
// traceability: untraced - R1073-663-MCBN-01 R1073-663-MCBN-02 (#663) Ctrl+[ clears pending counts and pending r/f/t/d/g operators cleanly without mutating or interpreting following keys as operands.
#[test]
fn r1073_663_mcbn_02_ctrl_bracket_cancels_pending_counts_and_operators_without_edit() {
    for pending_seq in ["2", "d", "f", "t", "r", "g"] {
        let mut results = Vec::new();
        for use_ctrl_bracket in [false, true] {
            let (mut app, _dir) = create_test_app("abcd lmn\nsecond\nthird\n");
            enable_modal(&mut app);
            app.handle_key(pending_seq);
            assert!(
                app.modal_editing.pending.is_some(),
                "expected pending after {pending_seq:?}"
            );
            let before = snapshot(&app);

            if use_ctrl_bracket {
                send_ctrl_bracket(&mut app);
            } else {
                send_esc(&mut app);
            }

            assert_eq!(app.modal_editing.mode, Mode::Normal, "{pending_seq}");
            assert!(app.modal_editing.pending.is_none(), "{pending_seq}");
            assert_eq!(snapshot(&app), before, "{pending_seq}");

            // Next Normal key acts freshly (not as operand/count of cancelled operator).
            app.handle_key("l");
            assert_eq!(
                (app.cursor_row, app.cursor_col),
                (0, 1),
                "{pending_seq}: following `l` must advance by 1 cell only"
            );
            assert_eq!(doc_text(&app), before.0, "{pending_seq}");
            assert_eq!(
                app.editor_state.document.revision().get(),
                before.3,
                "{pending_seq}"
            );
            assert_eq!(
                app.editor_state.document.history().applied().len(),
                before.4,
                "{pending_seq}"
            );
            results.push(snapshot(&app));
        }
        assert_eq!(
            results[0], results[1],
            "Esc vs Ctrl+[ mismatch for {pending_seq}"
        );
    }

    // Verify Ctrl+[ is consumed by handle_modal_subset_key identically to Esc (returns true) when cancelling pending.
    let (mut esc_direct, _ed) = create_test_app("abcd\n");
    enable_modal(&mut esc_direct);
    esc_direct.handle_key("d");
    let (mut cb_direct, _cd) = create_test_app("abcd\n");
    enable_modal(&mut cb_direct);
    cb_direct.handle_key("d");
    assert!(esc_direct.handle_modal_subset_key("esc"));
    assert!(
        cb_direct.handle_modal_subset_key("ctrl+["),
        "Ctrl+[ must follow the Esc branch and be consumed (true) when cancelling pending"
    );
    assert!(cb_direct.modal_editing.pending.is_none());
    assert_eq!(cb_direct.modal_editing.mode, Mode::Normal);
}

// mutant: crates/editxr-app/src/editor/modal_editing.rs::handle_modal_subset_key (handling `ctrl+[` when modal editing is disabled or intercepting prompt owners fails this test).
// traceability: untraced - R1073-663-MCBN-03 (#663) Disabled modal editing returns false on Ctrl+[ and higher-priority prompt owners retain focus without enabling/toggling modal mode.
#[test]
fn r1073_663_mcbn_03_disabled_modal_and_higher_priority_owners_preserve_routing() {
    // 1. Disabled modal mode: direct handler returns false, and loop_step keeps Mode::Disabled.
    let (mut disabled_app, _d_dir) = create_test_app("alpha\nbeta\n");
    if !disabled_app.raw_view {
        disabled_app.handle_key("ctrl+r");
    }
    assert_eq!(disabled_app.modal_editing.mode, Mode::Disabled);
    disabled_app.selection_anchor_row = Some(0);
    disabled_app.selection_anchor_col = Some(2);
    let before_disabled = snapshot(&disabled_app);

    assert!(!disabled_app.handle_modal_subset_key("ctrl+["));
    assert_eq!(disabled_app.modal_editing.mode, Mode::Disabled);
    assert_eq!(snapshot(&disabled_app), before_disabled);

    send_ctrl_bracket(&mut disabled_app);
    assert_eq!(disabled_app.modal_editing.mode, Mode::Disabled);
    assert_eq!(snapshot(&disabled_app), before_disabled);

    // 2. Higher-priority owner active (Intent prompt open over modal Insert mode):
    //    decoded Ctrl+[ cancels the Intent prompt before modal editing without flipping modal Insert -> Normal.
    let (mut prompt_app, _p_dir) = create_test_app("alpha\nbeta\n");
    enable_modal(&mut prompt_app);
    prompt_app.handle_key("i");
    assert_eq!(prompt_app.modal_editing.mode, Mode::Insert);
    prompt_app.handle_key("ctrl+i");
    assert!(prompt_app.intent_input_active);
    let before_prompt = snapshot(&prompt_app);

    send_ctrl_bracket(&mut prompt_app);
    assert!(
        !prompt_app.intent_input_active,
        "Intent prompt handles Ctrl+[ cancellation before modal editing"
    );
    assert_eq!(
        prompt_app.modal_editing.mode,
        Mode::Insert,
        "modal Insert mode must remain unchanged while prompt owns input"
    );
    assert_eq!(snapshot(&prompt_app), before_prompt);
}
