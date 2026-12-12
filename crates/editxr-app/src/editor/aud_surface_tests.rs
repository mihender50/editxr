//! Surface audit fixes (issue 253, AUD-SURFACE-01 to -04): modal key order equals draw
//! order, the palette and the definition picker keep the selection drawn, and an overlay
//! that cannot be drawn does not own the keyboard.
use super::tests::create_test_app;
use super::*;
use editxr_document::BufferRevision;

fn screen(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for r in 0..height {
        for c in 0..width {
            if let Some(cell) = frame.cell(CellPosition { row: r, col: c }) {
                if cell.width > 0 {
                    out.push_str(&cell.glyph);
                }
            }
        }
        out.push('\n');
    }
    out
}

fn targets(n: usize) -> lsp_client::LspDefinitionResult {
    lsp_client::LspDefinitionResult {
        revision: BufferRevision::INITIAL,
        workspace_root: std::path::PathBuf::from("/nonexistent-root"),
        doc_path: std::path::PathBuf::from("/nonexistent-root/doc.md"),
        targets: (0..n)
            .map(|i| lsp_client::LspDefinitionTarget {
                uri: format!("file:///nonexistent-root/target{i}.rs"),
                start_line: u32::try_from(i).unwrap(),
                start_char: 0,
                end_line: u32::try_from(i).unwrap(),
                end_char: 1,
            })
            .collect(),
    }
}

fn palette_title(app: &EditorApp, index: usize) -> String {
    app.command_palette.filtered_commands()[index].title.clone()
}

fn drawn(text: &str, title: &str) -> bool {
    text.lines().any(|l| l.contains(title))
}

// AUD-SURFACE-02 (1): the selected row is drawn after many Downs.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn palette_selection_stays_drawn_after_many_downs() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    let total = app.command_palette.filtered_commands().len();
    assert!(total > 20, "catalogue has {total} rows");
    for _ in 0..20 {
        app.handle_key("down");
    }
    let selected = palette_title(&app, 20);
    let text = screen(&mut app, 80, 24);
    assert!(
        text.lines()
            .any(|l| l.contains("> ") && l.contains(&selected)),
        "selected row {selected:?} is not drawn:\n{text}"
    );
}

// AUD-SURFACE-02 (2)(3): least scroll, and the first window is unchanged.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn palette_window_scrolls_by_the_least_amount() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    let first = screen(&mut app, 80, 24);
    assert!(drawn(&first, &palette_title(&app, 0)));
    assert!(drawn(&first, &palette_title(&app, 17)));
    assert!(!drawn(&first, &palette_title(&app, 18)));
    for _ in 0..17 {
        app.handle_key("down");
    }
    let edge = screen(&mut app, 80, 24);
    assert!(
        drawn(&edge, &palette_title(&app, 0)),
        "no scroll yet:\n{edge}"
    );
    app.handle_key("down"); // index 18: one row of scroll
    let one = screen(&mut app, 80, 24);
    assert!(!drawn(&one, &palette_title(&app, 0)), "{one}");
    assert!(drawn(&one, &palette_title(&app, 1)), "{one}");
    assert!(drawn(&one, &palette_title(&app, 18)), "{one}");
    app.handle_key("up"); // back to 17: the window stays put
    let back = screen(&mut app, 80, 24);
    assert!(drawn(&back, &palette_title(&app, 1)), "{back}");
    assert!(!drawn(&back, &palette_title(&app, 0)), "{back}");
}

// AUD-SURFACE-02 (4): small frames still draw the selection.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn palette_selection_is_drawn_at_heights_5_and_10() {
    for height in [5u16, 10] {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(80, height);
        app.handle_key("ctrl+p");
        for _ in 0..25 {
            app.handle_key("down");
        }
        let selected = palette_title(&app, 25);
        let text = screen(&mut app, 80, height);
        assert!(
            text.lines()
                .any(|l| l.contains("> ") && l.contains(&selected)),
            "height {height}: {selected:?} not drawn:\n{text}"
        );
    }
}

// AUD-SURFACE-02: wrapping Up from the first row lands on the last row, drawn.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn palette_wrap_to_last_row_scrolls_to_it() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    app.handle_key("up");
    let total = app.command_palette.filtered_commands().len();
    let last = palette_title(&app, total - 1);
    let text = screen(&mut app, 80, 24);
    assert!(drawn(&text, &last), "{text}");
}

#[derive(Debug, PartialEq)]
struct PheDocumentSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved: BufferRevision,
    caret: (usize, usize),
    anchor: (Option<usize>, Option<usize>),
    history: editxr_document::History,
}

fn phe_document_snapshot(app: &EditorApp) -> PheDocumentSnapshot {
    PheDocumentSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved: app.editor_state.document.saved_revision(),
        caret: (app.cursor_row, app.cursor_col),
        anchor: (app.selection_anchor_row, app.selection_anchor_col),
        history: app.editor_state.document.history().clone(),
    }
}

// traceability: untraced - post-v1 R1063-253-PHE-01/02/04 (#253): Command Palette Home/End change only the highlighted command.
// mutant: handle_command_palette_key: Home selects the second row, End selects the first row, or either key executes or closes the palette.
#[test]
fn r1063_253_phe_01_04_home_and_end_select_first_and_last_palette_command() {
    let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
    app.handle_key("x");
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    let before = phe_document_snapshot(&app);
    assert!(before.history.can_undo());
    let commands = app.command_palette.filtered_commands();
    assert!(commands.len() > 3);
    let first = commands[0].id.clone();
    let last = commands.last().unwrap().id.clone();
    app.handle_key("down");
    app.handle_key("down");
    assert_ne!(app.command_palette.selected_command().unwrap().id, first);

    // Exercise Home independently, so an ignored Home fails before testing End.
    app.handle_key("home");
    assert_eq!(app.command_palette.selected_command().unwrap().id, first);
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "");
    assert_eq!(phe_document_snapshot(&app), before);

    app.handle_key("down");
    app.handle_key("down");
    app.handle_key("end");
    assert_eq!(app.command_palette.selected_command().unwrap().id, last);
    assert!(app.command_palette.is_open());
    assert_eq!(app.command_palette.query(), "");
    assert_eq!(phe_document_snapshot(&app), before);
    app.handle_key("home");
    assert_eq!(app.command_palette.selected_command().unwrap().id, first);
    assert!(app.command_palette.is_open());
    assert_eq!(phe_document_snapshot(&app), before);
}

// traceability: untraced - post-v1 R1063-253-PHE-01/02/04 (#253): first/last selection respects and preserves a typed filter, including one match.
// mutant: handle_command_palette_key: End selects the first match or clears the query before selecting.
#[test]
fn r1063_253_phe_02_end_respects_filter_and_single_match() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    for key in ["e", "x", "p", "o", "r", "t"] {
        app.handle_key(key);
    }
    let before = phe_document_snapshot(&app);
    let matches = app.command_palette.filtered_commands();
    assert!(matches.len() >= 2);
    let first = matches[0].id.clone();
    let last = matches.last().unwrap().id.clone();
    app.handle_key("end");
    assert_eq!(app.command_palette.selected_command().unwrap().id, last);
    assert_eq!(app.command_palette.query(), "export");
    assert!(app.command_palette.is_open());
    assert_eq!(phe_document_snapshot(&app), before);
    app.handle_key("home");
    assert_eq!(app.command_palette.selected_command().unwrap().id, first);
    assert_eq!(app.command_palette.query(), "export");
    assert!(app.command_palette.is_open());

    // An exact title gives one match without adding a command to the catalog.
    let unique_title = app
        .command_palette
        .filtered_commands()
        .iter()
        .map(|command| command.title.clone())
        .find(|title| {
            app.command_palette
                .filtered_commands()
                .iter()
                .filter(|command| command.title.to_lowercase().contains(&title.to_lowercase()))
                .count()
                == 1
        })
        .expect("an export command has a unique title");
    app.command_palette.set_query(&unique_title);
    assert_eq!(app.command_palette.filtered_commands().len(), 1);
    let only = app.command_palette.selected_command().unwrap().id.clone();
    for key in ["end", "home", "end", "home"] {
        app.handle_key(key);
        assert_eq!(app.command_palette.selected_command().unwrap().id, only);
        assert_eq!(app.command_palette.query(), unique_title);
        assert!(app.command_palette.is_open());
        assert_eq!(phe_document_snapshot(&app), before);
    }
}

// traceability: untraced - post-v1 R1063-253-PHE-03/04 (#253): zero matches remain empty and Enter executes nothing after Home/End.
// mutant: handle_command_palette_key: End clears a query with no matching command.
#[test]
fn r1063_253_phe_03_no_match_home_end_and_enter_run_nothing() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    for key in ["z", "z", "z", "z", "q", "q"] {
        app.handle_key(key);
    }
    assert!(app.command_palette.filtered_commands().is_empty());
    let before = phe_document_snapshot(&app);
    for key in ["end", "home", "enter"] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), "zzzzqq");
        assert!(app.command_palette.selected_command().is_none());
        assert_eq!(phe_document_snapshot(&app), before);
    }
    assert_eq!(app.notification.as_deref(), Some("No command selected"));
}

// traceability: untraced - post-v1 R1063-253-PHE-02/04 (#253): Home/End keep the selected row drawn in short viewports without document changes.
// mutant: handle_command_palette_key: End selects the first row instead of the last.
#[test]
fn r1063_253_phe_04_short_viewport_draws_last_and_first_command() {
    for (width, height) in [(40, 10), (80, 5)] {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = screen(&mut app, width, height);
        app.handle_key("ctrl+p");
        let before = phe_document_snapshot(&app);
        let total = app.command_palette.filtered_commands().len();
        let last = palette_title(&app, total - 1);
        let first = palette_title(&app, 0);
        app.handle_key("end");
        assert_eq!(app.command_palette.selected_command().unwrap().title, last);
        let shown = screen(&mut app, width, height);
        assert!(drawn(&shown, &last), "{width}x{height}: {shown}");
        assert!(
            shown
                .lines()
                .any(|line| line.contains("> ") && line.contains(&last)),
            "{shown}"
        );
        app.handle_key("home");
        let shown = screen(&mut app, width, height);
        assert!(drawn(&shown, &first), "{width}x{height}: {shown}");
        assert!(
            shown
                .lines()
                .any(|line| line.contains("> ") && line.contains(&first)),
            "{shown}"
        );
        assert!(app.command_palette.is_open());
        assert_eq!(phe_document_snapshot(&app), before);
    }
}

// traceability: untraced - post-v1 R1063-253-PHE-04 (#253): an undrawable Command Palette keeps Home/End behind its existing input guard.
// mutant: handle_command_palette_key: let Home/End bypass palette_fits.
#[test]
fn r1063_253_phe_04_undrawable_palette_does_not_move_selection() {
    // The existing palette_fits guard is height-based; preserve that contract.
    for (width, height) in [(1, 3), (2, 3), (3, 3), (80, 3), (80, 4)] {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = screen(&mut app, 80, 24);
        app.handle_key("ctrl+p");
        app.handle_key("down");
        app.handle_key("down");
        let selected = app.command_palette.selected_command().unwrap().id.clone();
        let before = phe_document_snapshot(&app);
        let _ = screen(&mut app, width, height);
        for key in ["home", "end"] {
            app.handle_key(key);
            assert_eq!(app.command_palette.selected_command().unwrap().id, selected);
            assert!(app.command_palette.is_open());
            assert_eq!(phe_document_snapshot(&app), before);
            assert_eq!(
                app.notification.as_deref(),
                Some("Enlarge the terminal to use the palette (Esc closes)")
            );
        }
    }
}

// AUD-SURFACE-01: the picker does not take keys from the visible palette.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_does_not_steal_keys_from_visible_palette() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(2)));
    let text = screen(&mut app, 80, 24);
    assert!(text.contains("> _"), "palette is the drawn modal:\n{text}");
    assert!(!text.contains("LSP: Preview Definition ("), "{text}");
    app.handle_key("f");
    assert_eq!(app.command_palette.query(), "f");
}

// AUD-SURFACE-01: the dirty-exit prompt receives its keys.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_does_not_block_the_dirty_exit_prompt() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("x");
    app.handle_key("ctrl+q");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(1)));
    app.handle_key("c");
    assert!(!matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
}

// AUD-SURFACE-01: with nothing above it the picker still owns the keyboard, and it
// comes back to the top when the palette closes.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_owns_keys_when_topmost_and_returns_after_the_palette() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(3)));
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
    app.handle_key("x");
    assert_eq!(
        app.editor_state.document.revision(),
        BufferRevision::INITIAL
    );
    app.lsp_definition_overlay = None;
    app.handle_key("ctrl+p");
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(3)));
    // Palette is open: the picker is covered and idle.
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 0);
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
    app.handle_key("down");
    assert_eq!(app.lsp_definition_overlay.as_ref().unwrap().selected(), 1);
}

// AUD-SURFACE-03 (1): the selected target is drawn at 40x10.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_selected_row_is_drawn_at_40x10() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(40, 10);
    let mut ov = lsp_client::LspDefinitionOverlay::new(targets(10));
    for _ in 0..9 {
        ov.move_selection(true);
    }
    app.lsp_definition_overlay = Some(ov);
    let text = screen(&mut app, 40, 10);
    assert!(
        text.lines().any(|l| l.contains("> L10:C1")),
        "selected target 10 not drawn:\n{text}"
    );
}

// AUD-SURFACE-03 (1): the window never exceeds its capacity and always holds the selection.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_window_holds_the_selection_at_every_capacity() {
    for n in [1usize, 2, 10, 32] {
        for capacity in 1usize..=12 {
            let mut ov = lsp_client::LspDefinitionOverlay::new(targets(n));
            for step in 0..n {
                let (lines, selected_line) = ov.render_window(capacity);
                assert!(lines.len() <= capacity, "n={n} cap={capacity}: {lines:?}");
                assert!(
                    lines[selected_line].starts_with("> "),
                    "n={n} cap={capacity} step={step}: {lines:?}"
                );
                ov.move_selection(true);
            }
        }
    }
}

// AUD-SURFACE-03 (2): a preview or notice takes rows from the unselected targets.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_picker_tail_replaces_unselected_rows() {
    let mut ov = lsp_client::LspDefinitionOverlay::new(targets(10));
    for _ in 0..9 {
        ov.move_selection(true);
    }
    let _ = ov.select(Vec::new); // the target file does not exist: a notice row
    let (lines, selected_line) = ov.render_window(8);
    assert_eq!(lines.len(), 8, "{lines:?}");
    assert!(lines[selected_line].contains("L10:C1"), "{lines:?}");
    assert!(
        lines.last().unwrap().contains("unavailable"),
        "notice dropped: {lines:?}"
    );
}

// AUD-SURFACE-04: an overlay that cannot draw does not own the keyboard; Ctrl+Q reaches quit.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn undrawable_picker_does_not_own_input_and_ctrl_q_quits() {
    for (w, h) in [(9u16, 24u16), (80, 2), (1, 1)] {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(w, h);
        app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(2)));
        assert!(
            !app.modal_owns_input(),
            "{w}x{h}: invisible picker owns input"
        );
        app.handle_key("ctrl+q");
        assert!(app.should_quit(), "{w}x{h}: ctrl+q was swallowed");
    }
}

// AUD-SURFACE-04 (3): back at a drawable size the picker owns keys again.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn picker_owns_keys_again_after_resize_to_a_drawable_size() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(9, 24);
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(2)));
    assert!(!app.modal_owns_input());
    let _ = app.render_frame(80, 24);
    assert!(app.modal_owns_input());
}

// AUD-SURFACE-04: Ctrl+Q passes through a drawable picker too.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn ctrl_q_passes_through_a_visible_picker() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.lsp_definition_overlay = Some(lsp_client::LspDefinitionOverlay::new(targets(2)));
    app.handle_key("ctrl+q");
    assert!(app.should_quit());
}

// Drives a matching definition result through poll_lsp, as the LSP client would deliver it.
fn deliver_definition(app: &mut EditorApp) {
    // Same key poll_lsp derives, so the document is not seen as switched (which would retire the result).
    app.lsp_active_path = app
        .editor_state
        .path_key
        .as_ref()
        .map(|pk| pk.canonical_path.clone())
        .or_else(|| {
            app.session
                .resolved_path_opt()
                .map(std::path::Path::to_path_buf)
        });
    assert!(
        app.lsp_active_path.is_some(),
        "test app has a document path"
    );
    app.lsp_synced_revision = app.editor_state.document.revision();
    app.lsp_client
        .install_definition_result_for_test(lsp_client::LspDefinitionResult {
            revision: app.editor_state.document.revision(),
            ..targets(2)
        });
    app.poll_lsp();
}

// AUD-SURFACE-01 (arrival) and S5: a result that arrives under a modal is not opened, says so,
// and the modal keeps its keys; the same result with nothing open is opened.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn definition_result_arriving_under_a_modal_is_dropped_with_a_notice() {
    type Open = fn(&mut EditorApp);
    let blockers: [(&str, Open); 3] = [
        ("palette", |app| app.handle_key("ctrl+p")),
        ("dirty-exit prompt", |app| {
            app.handle_key("x");
            app.handle_key("ctrl+q");
            assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
        }),
        ("context menu", |app| app.open_context_menu(0, 0)),
    ];
    for (name, open) in blockers {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(80, 24);
        open(&mut app);
        assert!(app.modal_owns_input(), "{name}: precondition");
        deliver_definition(&mut app);
        assert!(
            app.lsp_definition_overlay.is_none(),
            "{name}: picker opened"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Definition result discarded: another dialog is open"),
            "{name}"
        );
    }
    // The palette still receives its keys after the drop.
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    deliver_definition(&mut app);
    app.handle_key("f");
    assert_eq!(app.command_palette.query(), "f");
    // Control: nothing open, the result opens the picker.
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    deliver_definition(&mut app);
    assert!(app.lsp_definition_overlay.is_some());
}

// traceability: untraced - test-only coverage of #253 reviewer residual R1; no new product feature contract (EX-253)
// Keep every explicit reviewer matrix row in one function for readable table-driven evidence.
#[allow(clippy::too_many_lines)]
#[test]
fn definition_result_is_dropped_under_every_reviewed_modal_blocker() {
    type Open = fn(&mut EditorApp);
    type IsOpen = fn(&EditorApp) -> bool;
    let blockers: [(&str, Open, IsOpen); 14] = [
        (
            "image-generation prompt",
            |app| {
                super::image_generation::enable_generation_for_test(app);
                app.start_image_generation();
            },
            |app| app.image_generation.modal(),
        ),
        (
            "recovery diagnostic",
            |app| app.recovery_diagnostic = Some("recovery diagnostic fixture".into()),
            |app| app.recovery_diagnostic.is_some(),
        ),
        (
            "link confirmation",
            |app| {
                app.link_confirmation = Some((
                    "https://example.com/".into(),
                    app.editor_state.document.revision(),
                ));
            },
            |app| app.link_confirmation.is_some(),
        ),
        (
            "intent input",
            |app| app.intent_input_active = true,
            |app| app.intent_input_active,
        ),
        (
            "open-document prompt",
            |app| app.begin_open_document(),
            |app| app.tabs.open_prompt.is_some(),
        ),
        (
            "Save As",
            |app| app.save_as_destination = Some(String::new()),
            |app| app.save_as_destination.is_some(),
        ),
        (
            "export prompt",
            |app| {
                app.export_prompt = Some((editxr_core::export::ExportFormat::Pdf, String::new()));
            },
            |app| app.export_prompt.is_some(),
        ),
        (
            "find prompt",
            |app| app.find_query = Some(String::new()),
            |app| app.find_query.is_some(),
        ),
        (
            "doctor report",
            |app| app.doctor_report = Some("doctor fixture".into()),
            |app| app.doctor_report.is_some(),
        ),
        (
            "audit report",
            |app| app.audit_report = Some("audit fixture".into()),
            |app| app.audit_report.is_some(),
        ),
        (
            "proposal review",
            |app| app.proposal_review = Some(42),
            |app| app.proposal_review.is_some(),
        ),
        (
            "git diff view",
            |app| app.open_git_diff_view(),
            |app| app.is_git_diff_view_open(),
        ),
        (
            "command palette",
            |app| app.handle_key("ctrl+p"),
            |app| app.command_palette.is_open(),
        ),
        (
            "context menu",
            |app| app.open_context_menu(0, 0),
            |app| app.context_menu.is_some(),
        ),
    ];
    for (name, open, is_open) in blockers {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(80, 24);
        open(&mut app);
        assert!(is_open(&app), "{name}: blocker fixture did not open");
        assert!(app.modal_owns_input(), "{name}: blocker does not own keys");
        deliver_definition(&mut app);
        assert!(
            app.lsp_definition_overlay.is_none(),
            "{name}: hidden definition picker opened"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Definition result discarded: another dialog is open"),
            "{name}: missing discard notice"
        );
        assert!(is_open(&app), "{name}: blocker closed when result arrived");
        app.handle_key("esc");
        assert!(
            !is_open(&app),
            "{name}: Escape did not reach visible blocker"
        );
    }
}

// traceability: untraced - test-only coverage of #253 reviewer residual R1; no new product feature contract (EX-253)
// Keep every explicit reviewer matrix row in one function for readable table-driven evidence.
#[allow(clippy::too_many_lines)]
#[test]
fn outline_result_is_dropped_under_every_reviewed_modal_blocker() {
    type Open = fn(&mut EditorApp);
    type IsOpen = fn(&EditorApp) -> bool;
    let blockers: [(&str, Open, IsOpen); 14] = [
        (
            "image-generation prompt",
            |app| {
                super::image_generation::enable_generation_for_test(app);
                app.start_image_generation();
            },
            |app| app.image_generation.modal(),
        ),
        (
            "recovery diagnostic",
            |app| app.recovery_diagnostic = Some("recovery diagnostic fixture".into()),
            |app| app.recovery_diagnostic.is_some(),
        ),
        (
            "link confirmation",
            |app| {
                app.link_confirmation = Some((
                    "https://example.com/".into(),
                    app.editor_state.document.revision(),
                ));
            },
            |app| app.link_confirmation.is_some(),
        ),
        (
            "intent input",
            |app| app.intent_input_active = true,
            |app| app.intent_input_active,
        ),
        (
            "open-document prompt",
            |app| app.begin_open_document(),
            |app| app.tabs.open_prompt.is_some(),
        ),
        (
            "Save As",
            |app| app.save_as_destination = Some(String::new()),
            |app| app.save_as_destination.is_some(),
        ),
        (
            "export prompt",
            |app| {
                app.export_prompt = Some((editxr_core::export::ExportFormat::Pdf, String::new()));
            },
            |app| app.export_prompt.is_some(),
        ),
        (
            "find prompt",
            |app| app.find_query = Some(String::new()),
            |app| app.find_query.is_some(),
        ),
        (
            "doctor report",
            |app| app.doctor_report = Some("doctor fixture".into()),
            |app| app.doctor_report.is_some(),
        ),
        (
            "audit report",
            |app| app.audit_report = Some("audit fixture".into()),
            |app| app.audit_report.is_some(),
        ),
        (
            "proposal review",
            |app| app.proposal_review = Some(42),
            |app| app.proposal_review.is_some(),
        ),
        (
            "git diff view",
            |app| app.open_git_diff_view(),
            |app| app.is_git_diff_view_open(),
        ),
        (
            "command palette",
            |app| app.handle_key("ctrl+p"),
            |app| app.command_palette.is_open(),
        ),
        (
            "context menu",
            |app| app.open_context_menu(0, 0),
            |app| app.context_menu.is_some(),
        ),
    ];
    for (name, open, is_open) in blockers {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(80, 24);
        open(&mut app);
        assert!(is_open(&app), "{name}: blocker fixture did not open");
        assert!(app.modal_owns_input(), "{name}: blocker does not own keys");
        app.lsp_synced_revision = app.editor_state.document.revision();
        app.lsp_active_path = app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone())
            .or_else(|| {
                app.session
                    .resolved_path_opt()
                    .map(std::path::Path::to_path_buf)
            });
        app.lsp_client
            .install_symbols_result_for_test(lsp_client::LspSymbolsResult {
                revision: app.editor_state.document.revision(),
                symbols: Vec::new(),
                truncated: false,
            });
        app.poll_lsp();
        assert!(
            app.lsp_symbols_overlay.is_none(),
            "{name}: hidden outline picker opened"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Outline result discarded: another dialog is open"),
            "{name}: missing discard notice"
        );
        assert!(is_open(&app), "{name}: blocker closed when result arrived");
        app.handle_key("esc");
        assert!(
            !is_open(&app),
            "{name}: Escape did not reach visible blocker"
        );
    }
}

// S3: the dirty-exit prompt at a size where it cannot be drawn takes no destructive key.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn undrawable_dirty_exit_prompt_refuses_discard_and_save() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("x");
    app.handle_key("ctrl+q");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    let _ = app.render_frame(9, 24);
    for key in ["d", "y", "s", "enter"] {
        app.handle_key(key);
        assert!(
            matches!(app.exit_phase, ExitPhase::DirtyExit(_)),
            "key {key:?} acted on an invisible prompt"
        );
        assert!(!app.should_quit(), "key {key:?}");
    }
    assert_eq!(
        app.notification.as_deref(),
        Some("Enlarge the terminal to answer the quit prompt (Esc cancels)")
    );
    assert!(!app.editor_state.document.is_clean());
    app.handle_key("esc");
    assert!(!matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    assert!(!app.should_quit());
    assert!(!app.editor_state.document.is_clean(), "nothing discarded");
}

// S3: at a drawable size the same keys still work (Discard asks for confirmation).
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn drawable_dirty_exit_prompt_still_discards() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("x");
    app.handle_key("ctrl+q");
    app.handle_key("d");
    app.handle_key("y");
    assert!(app.should_quit());
}

// S4: a palette that shows no command row runs nothing and Esc still closes it.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn palette_with_no_visible_row_runs_nothing() {
    for height in [3u16, 4] {
        let (mut app, _dir) = create_test_app("hello\n");
        let _ = app.render_frame(80, height);
        app.handle_key("ctrl+p");
        app.handle_key("down");
        app.handle_key("down");
        app.handle_key("enter");
        assert!(
            app.command_palette.is_open(),
            "height {height}: Enter ran a command"
        );
        app.handle_key("esc");
        assert!(!app.command_palette.is_open(), "height {height}");
    }
}

// The outline picker is a late overlay too: under the palette it is dropped with a notice,
// with nothing open it opens, and a blame card never opens over it.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn outline_result_arriving_under_the_palette_is_dropped_with_a_notice() {
    let deliver = |app: &mut EditorApp| {
        app.lsp_synced_revision = app.editor_state.document.revision();
        app.lsp_client
            .install_symbols_result_for_test(lsp_client::LspSymbolsResult {
                revision: app.editor_state.document.revision(),
                symbols: Vec::new(),
                truncated: false,
            });
        app.lsp_active_path = app
            .editor_state
            .path_key
            .as_ref()
            .map(|pk| pk.canonical_path.clone())
            .or_else(|| {
                app.session
                    .resolved_path_opt()
                    .map(std::path::Path::to_path_buf)
            });
        app.poll_lsp();
    };
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    deliver(&mut app);
    assert!(app.lsp_symbols_overlay.is_none());
    assert_eq!(
        app.notification.as_deref(),
        Some("Outline result discarded: another dialog is open")
    );
    app.handle_key("f");
    assert_eq!(app.command_palette.query(), "f");
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    deliver(&mut app);
    assert!(app.lsp_symbols_overlay.is_some());
}

// The outline picker also yields the keyboard to the dirty-exit prompt drawn above it.
// traceability: untraced - #253 AUD-SURFACE audit fix: key order equals draw order, selection stays drawn, undrawable overlays own no destructive keys
#[test]
fn outline_picker_does_not_block_the_dirty_exit_prompt() {
    let (mut app, _dir) = create_test_app("hello\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("x");
    app.handle_key("ctrl+q");
    assert!(matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
    app.lsp_symbols_overlay = Some(lsp_client::LspSymbolsOverlay::new(
        lsp_client::LspSymbolsResult {
            revision: app.editor_state.document.revision(),
            symbols: Vec::new(),
            truncated: false,
        },
    ));
    app.handle_key("c");
    assert!(!matches!(app.exit_phase, ExitPhase::DirtyExit(_)));
}

fn type_palette_query(app: &mut EditorApp, query: &str) {
    for ch in query.chars() {
        let key = if ch == ' ' {
            "space".to_owned()
        } else {
            ch.to_string()
        };
        app.handle_key(&key);
    }
}

// mutant: Ctrl+U pops one character, closes the palette, or selects a later row after clearing.
// traceability: untraced - post-v1 #253 R1063-253-PCU-01/03: clearing a nonempty Command Palette filter restores the full list and first selection without closing or running a command.
#[test]
fn r1063_253_pcu_01_03_ctrl_u_clears_palette_query() {
    for query in ["save as", "save", "e", "no such command"] {
        let (mut app, _dir) = create_test_app("alpha\n");
        let _ = app.render_frame(80, 24);
        app.handle_key("ctrl+p");
        let full: Vec<_> = app
            .command_palette
            .filtered_commands()
            .iter()
            .map(|command| command.id.clone())
            .collect();
        assert!(!full.is_empty());
        type_palette_query(&mut app, query);
        assert_eq!(app.command_palette.query(), query);
        let count = app.command_palette.filtered_commands().len();
        for _ in 0..count.saturating_sub(1).min(20) {
            app.handle_key("down");
        }
        let _ = app.render_frame(80, 24);

        app.handle_key("ctrl+u");
        assert_eq!(app.command_palette.query(), "", "query {query:?}");
        assert!(app.command_palette.is_open(), "query {query:?}");
        assert_eq!(
            app.command_palette
                .selected_command()
                .map(|command| &command.id),
            full.first(),
            "query {query:?} must select the first unfiltered command"
        );
        let restored: Vec<_> = app
            .command_palette
            .filtered_commands()
            .iter()
            .map(|command| command.id.clone())
            .collect();
        assert_eq!(restored, full);
        let first_title = palette_title(&app, 0);
        let text = screen(&mut app, 80, 24);
        assert!(text
            .lines()
            .any(|line| line.contains("> ") && line.contains(&first_title)));
    }
}

// mutant: Ctrl+U on an empty query cancels or executes the highlighted command.
// traceability: untraced - post-v1 #253 R1063-253-PCU-02: repeated Ctrl+U with an empty Command Palette query keeps it open, then typing Find and Enter still runs Find.
#[test]
fn r1063_253_pcu_02_empty_query_stays_open_and_find_still_runs() {
    let (mut app, _dir) = create_test_app("alpha\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    for _ in 0..2 {
        app.handle_key("ctrl+u");
        assert_eq!(app.command_palette.query(), "");
        assert!(app.command_palette.is_open());
        assert!(app.find_query.is_none());
    }
    type_palette_query(&mut app, "find");
    assert_eq!(
        app.command_palette
            .selected_command()
            .map(|command| command.id.as_str()),
        Some("find.open")
    );
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
    assert_eq!(app.find_query.as_deref(), Some(""));
}

// mutant: Ctrl+U executes the highlighted Undo command or changes the document/caret/history.
// traceability: untraced - post-v1 #253 R1063-253-PCU-03: Ctrl+U and Esc preserve document bytes, caret, revision and complete undo/redo history, including existing edits.
#[test]
fn r1063_253_pcu_03_document_caret_revision_and_history_stay_unchanged() {
    for redo in [false, true] {
        let (mut app, _dir) = create_test_app("alpha\n");
        let _ = app.render_frame(80, 24);
        app.handle_key("x");
        assert!(app.editor_state.document.history().can_undo());
        if redo {
            app.handle_key("ctrl+z");
            assert!(app.editor_state.document.history().can_redo());
        }
        app.cursor_row = 0;
        app.cursor_col = 2;
        let bytes = app.document_bytes();
        let revision = app.editor_state.document.revision();
        let history = app.editor_state.document.history().clone();
        app.handle_key("ctrl+p");
        type_palette_query(&mut app, "undo");
        assert_eq!(
            app.command_palette
                .selected_command()
                .map(|command| command.id.as_str()),
            Some("history.undo")
        );
        app.handle_key("ctrl+u");
        assert_eq!(app.command_palette.query(), "");
        assert!(app.command_palette.is_open());
        assert_eq!(app.document_bytes(), bytes);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.editor_state.document.history(), &history);
        app.handle_key("esc");
        assert!(!app.command_palette.is_open());
        assert_eq!(app.document_bytes(), bytes);
        assert_eq!((app.cursor_row, app.cursor_col), (0, 2));
        assert_eq!(app.editor_state.document.revision(), revision);
        assert_eq!(app.editor_state.document.history(), &history);
    }
}

// mutant: Ctrl+U bypasses the existing palette_fits guard.
// traceability: untraced - post-v1 #253 R1063-253-PCU-01 scope: an undrawable Command Palette retains its existing key guard, so Ctrl+U cannot clear an unseen query.
#[test]
fn r1063_253_pcu_palette_fits_guard_still_precedes_ctrl_u() {
    let (mut app, _dir) = create_test_app("alpha\n");
    let _ = app.render_frame(80, 24);
    app.handle_key("ctrl+p");
    type_palette_query(&mut app, "save");
    let _ = app.render_frame(80, 3);
    app.handle_key("ctrl+u");
    assert_eq!(app.command_palette.query(), "save");
    assert!(app.command_palette.is_open());
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());
}

// traceability: untraced - post-v1 R1064-253-CPTK-01/02/04 (#253): Tab and Shift+Tab step by one and wrap without executing a command.
// mutant: Tab steps back, Shift+Tab steps forward, or Tab refuses to wrap.
#[test]
fn r1064_253_cptk_01_02_tab_and_shift_tab_step_with_wrap() {
    for (width, height) in [(80, 24), (40, 10), (80, 5)] {
        let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
        app.handle_key("x");
        app.cursor_col = 3;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
        let _ = screen(&mut app, width, height);
        app.handle_key("ctrl+p");
        let before = phe_document_snapshot(&app);
        assert!(before.history.can_undo());
        let ids: Vec<_> = app
            .command_palette
            .filtered_commands()
            .iter()
            .map(|command| command.id.clone())
            .collect();
        assert!(ids.len() > 3);
        let last = ids.len() - 1;
        for (key, index) in [
            ("tab", 1),
            ("shift+tab", 0),
            ("shift+tab", last),
            ("shift+tab", last - 1),
            ("tab", last),
            ("tab", 0),
        ] {
            app.handle_key(key);
            assert!(
                app.command_palette.is_open(),
                "{key}: command ran or palette closed"
            );
            assert_eq!(
                app.command_palette.selected_command().unwrap().id,
                ids[index],
                "{key}"
            );
            assert_eq!(app.command_palette.query(), "");
            assert_eq!(phe_document_snapshot(&app), before, "{key}");
            let title = palette_title(&app, index);
            let shown = screen(&mut app, width, height);
            assert!(drawn(&shown, &title), "{width}x{height}: {shown}");
            assert!(
                shown
                    .lines()
                    .any(|line| line.contains("> ") && line.contains(&title)),
                "{shown}"
            );
        }
    }
}

// traceability: untraced - post-v1 R1064-253-CPTK-03/04 (#253): filtered, single and empty matches preserve query/document and only Enter can execute.
// mutant: Tab clears the query or executes the selected command.
#[test]
fn r1064_253_cptk_03_04_tab_keeps_query_and_document() {
    let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
    app.handle_key("x");
    app.cursor_col = 3;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    for key in ["e", "x", "p", "o", "r", "t"] {
        app.handle_key(key);
    }
    let before = phe_document_snapshot(&app);
    let ids: Vec<_> = app
        .command_palette
        .filtered_commands()
        .iter()
        .map(|command| command.id.clone())
        .collect();
    assert!(ids.len() > 1);
    for (key, index) in [
        ("tab", 1),
        ("shift+tab", 0),
        ("shift+tab", ids.len() - 1),
        ("tab", 0),
    ] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), "export");
        assert_eq!(
            app.command_palette.selected_command().unwrap().id,
            ids[index]
        );
        assert_eq!(phe_document_snapshot(&app), before);
    }
    let unique = app
        .command_palette
        .filtered_commands()
        .iter()
        .map(|command| command.title.clone())
        .find(|title| {
            app.command_palette
                .filtered_commands()
                .iter()
                .filter(|command| command.title.to_lowercase().contains(&title.to_lowercase()))
                .count()
                == 1
        })
        .unwrap();
    app.command_palette.set_query(&unique);
    assert_eq!(app.command_palette.filtered_commands().len(), 1);
    let only = app.command_palette.selected_command().unwrap().id.clone();
    for key in ["tab", "shift+tab"] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), unique);
        assert_eq!(app.command_palette.selected_command().unwrap().id, only);
        assert_eq!(phe_document_snapshot(&app), before);
    }
    app.command_palette.set_query("zzzzqq");
    assert!(app.command_palette.filtered_commands().is_empty());
    for key in ["tab", "shift+tab", "enter"] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), "zzzzqq");
        assert!(app.command_palette.selected_command().is_none());
        assert_eq!(phe_document_snapshot(&app), before);
    }
    assert_eq!(app.notification.as_deref(), Some("No command selected"));
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-01/02: real Page keys move the visible highlight by eight without wrapping or executing.
// mutant: page size seven, Page Up moves down, page wraps, or last-row clamp is off by one.
#[test]
fn r1064_253_cppg_app_page_keys_move_by_eight_and_clamp() {
    for (down, up) in [("pagedown", "pageup"), ("page-down", "page-up")] {
        let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
        let _ = screen(&mut app, 80, 24);
        app.handle_key("ctrl+p");
        let before = phe_document_snapshot(&app);
        let count = app.command_palette.filtered_commands().len();
        assert!(count > 17);
        app.handle_key(down);
        assert_eq!(
            app.command_palette.selected_command().unwrap().title,
            palette_title(&app, 8)
        );
        app.handle_key(down);
        assert_eq!(
            app.command_palette.selected_command().unwrap().title,
            palette_title(&app, 16)
        );
        for _ in 0..=count.div_ceil(8) {
            app.handle_key(down);
        }
        let last = palette_title(&app, count - 1);
        assert_eq!(app.command_palette.selected_command().unwrap().title, last);
        let text = screen(&mut app, 80, 10);
        assert!(drawn(&text, &last), "last highlight must remain visible");
        app.handle_key(up);
        assert_eq!(
            app.command_palette.selected_command().unwrap().title,
            palette_title(&app, count - 9)
        );
        for _ in 0..=count.div_ceil(8) {
            app.handle_key(up);
        }
        app.handle_key("down");
        app.handle_key("down");
        app.handle_key(up);
        assert_eq!(
            app.command_palette.selected_command().unwrap().title,
            palette_title(&app, 0)
        );
        let first = palette_title(&app, 0);
        assert!(drawn(&screen(&mut app, 80, 5), &first));
        assert!(app.command_palette.is_open());
        assert_eq!(phe_document_snapshot(&app), before);
    }
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-03/04: typed filter, document bytes, caret, revisions and complete undo/redo state survive paging.
// mutant: Page Down clears the query or runs the selected command.
#[test]
fn r1064_253_cppg_03_04_page_keys_keep_query_and_document() {
    for redo in [false, true] {
        let (mut app, _dir) = create_test_app("alpha beta\nsecond\n");
        app.handle_key("x");
        if redo {
            app.handle_key("ctrl+z");
            assert!(app.editor_state.document.history().can_redo());
        } else {
            assert!(app.editor_state.document.history().can_undo());
        }
        app.cursor_col = 3;
        app.selection_anchor_row = Some(0);
        app.selection_anchor_col = Some(1);
        let _ = screen(&mut app, 80, 24);
        app.handle_key("ctrl+p");
        for ch in "export".chars() {
            app.handle_key(&ch.to_string());
        }
        let before = phe_document_snapshot(&app);
        let count = app.command_palette.filtered_commands().len();
        assert!((2..8).contains(&count));
        for (key, index) in [("page-down", count - 1), ("page-up", 0)] {
            app.handle_key(key);
            assert_eq!(
                app.command_palette.selected_command().unwrap().title,
                palette_title(&app, index)
            );
            assert_eq!(app.command_palette.query(), "export");
            assert!(app.command_palette.is_open());
            assert_eq!(phe_document_snapshot(&app), before);
            let selected = palette_title(&app, index);
            assert!(drawn(&screen(&mut app, 80, 24), &selected));
        }
        app.handle_key("esc");
        assert!(!app.command_palette.is_open());
        assert_eq!(phe_document_snapshot(&app), before);
    }
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-03/04: zero matches keep the palette open and Enter reports no selected command.
// mutant: Page Down clears an unmatched query, admitting and executing a command.
#[test]
fn r1064_253_cppg_03_no_match_page_keys_and_enter_run_nothing() {
    let (mut app, _dir) = create_test_app("alpha\n");
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    for ch in "zzzzqq".chars() {
        app.handle_key(&ch.to_string());
    }
    let before = phe_document_snapshot(&app);
    for key in ["page-down", "page-up", "enter"] {
        app.handle_key(key);
        assert!(app.command_palette.is_open());
        assert_eq!(app.command_palette.query(), "zzzzqq");
        assert!(app.command_palette.selected_command().is_none());
        assert_eq!(phe_document_snapshot(&app), before);
    }
    assert_eq!(app.notification.as_deref(), Some("No command selected"));
}

// traceability: untraced - post-v1 #253 R1064-253-CPPG-01..04: undrawable palette retains its existing key guard across narrow widths and resize.
// mutant: Page keys bypass the palette-fits guard.
#[test]
fn r1064_253_cppg_page_keys_respect_small_viewport_guard() {
    let (mut app, _dir) = create_test_app("界🙂\n");
    let _ = screen(&mut app, 80, 24);
    app.handle_key("ctrl+p");
    app.handle_key("down");
    app.handle_key("down");
    let selected = app.command_palette.selected_command().unwrap().id.clone();
    let before = phe_document_snapshot(&app);
    for (width, height) in [(1, 3), (2, 3), (3, 3), (80, 3), (80, 4)] {
        assert!(
            !palette_fits(width, height),
            "fixture must trigger the guard"
        );
        let _ = screen(&mut app, width, height);
        for key in ["page-down", "page-up"] {
            app.handle_key(key);
            assert_eq!(app.command_palette.selected_command().unwrap().id, selected);
            assert!(app.command_palette.is_open());
            assert_eq!(phe_document_snapshot(&app), before);
        }
    }
    for width in [1, 2, 3] {
        assert!(palette_fits(width, 5), "the existing guard is height-based");
        let _ = screen(&mut app, width, 5);
        app.handle_key("page-down");
        assert_eq!(
            app.command_palette.selected_command().unwrap().title,
            palette_title(&app, 10)
        );
        app.handle_key("page-up");
        assert_eq!(app.command_palette.selected_command().unwrap().id, selected);
        assert_eq!(phe_document_snapshot(&app), before);
    }
    let _ = screen(&mut app, 80, 24);
    app.handle_key("page-down");
    assert_eq!(
        app.command_palette.selected_command().unwrap().title,
        palette_title(&app, 10)
    );
}
