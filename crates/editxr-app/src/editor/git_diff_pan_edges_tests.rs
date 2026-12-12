//! R1212-662-DHPE-01..03: while the HEAD diff overlay owns input, decoded `$` and `0` jump
//! horizontal pan to `max_pan` and `0` without changing vertical `overlay_scroll`, document bytes,
//! history, other owners, `home`/`end` vertical scrolling, or closed-diff/modal routing.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::CellPosition;
use editxr_core::git::{BlameTooltip, HeadBaseline, HeadBaselineOutcome, HeadBaselineProvider};
use editxr_terminal::decode_event;

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::{blame_overlay_lines, diff_pan_geometry, BlameOverlay, EditorApp, DIFF_PAN_STEP};

const OID_A: &str = "1111111111111111111111111111111111111111";

struct StubHeadProvider {
    outcome: HeadBaselineOutcome,
    calls: Arc<AtomicUsize>,
}

impl HeadBaselineProvider for StubHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcome.clone()
    }
}

fn token_line(count: usize) -> String {
    let mut out = String::with_capacity(count * 5);
    for n in 0..count {
        write!(out, "[{n:03}]").expect("format token");
    }
    out
}

fn wide_unicode_line() -> String {
    let unit = ["漢", "e\u{301}", "👨\u{200d}👩\u{200d}👧", "x"];
    let middle: String = (0..60).map(|n| unit[n % unit.len()]).collect();
    format!("UPREFIX-{middle}-UEND漢")
}

fn bound_app(baseline: &str, current: &str, oid: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(current);
    let resolved = app.session.resolved_path().to_path_buf();
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved,
            relative_path: "notes.md".to_owned(),
            head_oid: oid.to_owned(),
            content: baseline.to_owned(),
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    app.bind_git_baseline();
    (app, dir)
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?}: {other:?}"),
    }
}

fn send_key(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) {
    let name = decode_key(code, modifiers, kind).expect("Press/Repeat must decode to key");
    app.handle_key(&name);
}

fn frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let composed = app.render_frame(width, height).composed().into_owned();
    (0..composed.height())
        .map(|row| {
            (0..composed.width())
                .filter_map(|col| composed.cell(CellPosition { row, col }))
                .filter(|cell| cell.width != 0)
                .map(|cell| cell.glyph.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_whole_clusters(app: &mut EditorApp, width: u16, height: u16, context: &str) {
    let composed = app.render_frame(width, height).composed().into_owned();
    let mut cells = Vec::new();
    for row in 0..composed.height() {
        for col in 0..composed.width() {
            if let Some(cell) = composed.cell(CellPosition { row, col }) {
                cells.push((cell.width, cell.glyph.clone()));
            }
        }
    }
    for (index, (w, glyph)) in cells.iter().enumerate() {
        assert!(
            !glyph.starts_with(['\u{301}', '\u{200d}']),
            "{context}: stray combining mark/joiner in cell: {glyph:?}"
        );
        assert!(!glyph.contains('\u{fffd}'), "{context}: replacement char");
        if *w == 2 {
            assert_eq!(
                cells.get(index + 1).map(|(cw, _)| *cw),
                Some(0),
                "{context}: wide cluster must be followed by continuation cell"
            );
        }
    }
}

fn assert_unicode_only_pan_edges(unicode_wide: &str, tail: &str) {
    let (mut app, _dir) = bound_app(
        &format!("keep\nshort\n{tail}"),
        &format!("keep\n{unicode_wide}\n{tail}"),
        OID_A,
    );
    app.viewport = (80, 24);
    app.scroll_offset = 10;
    app.handle_key("ctrl+d");
    let (_, max_pan) = diff_pan_geometry(&app.git_view.diff_lines, 80);
    assert!(max_pan > DIFF_PAN_STEP);
    let start = frame_text(&mut app, 80, 24);
    assert!(start.contains("UPREFIX-"));
    assert!(!start.contains("-UEND漢"));

    send_key(
        &mut app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, max_pan);
    let end = frame_text(&mut app, 80, 24);
    assert!(end.contains("-UEND漢"), "'$' reveals wide Unicode suffix");
    assert!(!end.contains("UPREFIX-"));
    assert_whole_clusters(&mut app, 80, 24, "after $ on Unicode diff");

    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, 0);
    assert_eq!(frame_text(&mut app, 80, 24), start);
}

// traceability: untraced - R1212-662-DHPE-01/DHPE-02: decoded $ and 0 (Press and Repeat) jump HEAD diff horizontal pan directly to max_pan and 0 and render rightmost suffix / leftmost prefix for wide ASCII and Unicode lines; slice forbids manifest edits (r1212-662).
#[test]
fn dhpe_01_dollar_and_zero_jump_to_pan_edges_and_render_suffix_prefix() {
    let ascii_wide = token_line(60);
    let unicode_wide = wide_unicode_line();
    let tail = "keep\n".repeat(40);
    let baseline = format!("keep\nkeep\nshort-a\nshort-u\n{tail}");
    let current = format!("keep\nkeep\n{ascii_wide}\n{unicode_wide}\n{tail}");

    let (mut app, _dir) = bound_app(&baseline, &current, OID_A);
    app.viewport = (80, 24);
    app.scroll_offset = 10;
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open(), "precondition: diff open");

    let (_, max_pan) = diff_pan_geometry(&app.git_view.diff_lines, 80);
    assert!(max_pan > DIFF_PAN_STEP * 10);
    assert_eq!(app.git_view.diff_pan, 0);

    let initial = frame_text(&mut app, 80, 24);
    assert!(initial.contains("[000]") && !initial.contains("[059]"));
    assert!(initial.contains("UPREFIX-"));

    send_key(
        &mut app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(
        app.git_view.diff_pan, max_pan,
        "single '$' must jump straight to max_pan (not one DIFF_PAN_STEP)"
    );
    let at_end = frame_text(&mut app, 80, 24);
    assert!(at_end.contains("[059]") && !at_end.contains("[000]"));
    assert_whole_clusters(&mut app, 80, 24, "after $ on mixed ASCII+Unicode diff");

    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, 0, "'0' must jump straight to 0");
    assert_eq!(frame_text(&mut app, 80, 24), initial);

    send_key(
        &mut app,
        KeyCode::Char('$'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(app.git_view.diff_pan, max_pan);
    assert_eq!(frame_text(&mut app, 80, 24), at_end);

    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(app.git_view.diff_pan, 0);
    assert_eq!(frame_text(&mut app, 80, 24), initial);

    assert_unicode_only_pan_edges(&unicode_wide, &tail);
}

struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: editxr_document::BufferRevision,
    saved_revision: editxr_document::BufferRevision,
    applied: String,
    redoable: String,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_viewport: (usize, usize),
    clipboard: Option<String>,
    path: std::path::PathBuf,
    tab_counts: (usize, usize),
    baseline: HeadBaselineOutcome,
}

impl EditorSnapshot {
    fn capture(app: &EditorApp) -> Self {
        Self {
            bytes: app.document_bytes(),
            revision: app.editor_state.document.revision(),
            saved_revision: app.editor_state.document.saved_revision(),
            applied: format!("{:?}", app.editor_state.document.history().applied()),
            redoable: format!("{:?}", app.editor_state.document.history().redoable()),
            caret: (app.cursor_row, app.cursor_col),
            selection: (app.selection_anchor_row, app.selection_anchor_col),
            doc_viewport: (app.scroll_offset, app.view_offsets.hscroll),
            clipboard: app.clipboard.internal_buffer().map(str::to_owned),
            path: app.session.resolved_path().to_path_buf(),
            tab_counts: (app.tabs.parked.len(), app.tabs.closed.len()),
            baseline: app.git_baseline_outcome().clone(),
        }
    }

    fn assert_unchanged(&self, app: &EditorApp, expected_scroll: usize, step: &str) {
        assert_eq!(
            app.view_offsets.overlay_scroll, expected_scroll,
            "{step}: overlay_scroll"
        );
        assert_eq!(app.document_bytes(), self.bytes, "{step}: document bytes");
        assert_eq!(
            app.editor_state.document.revision(),
            self.revision,
            "{step}: revision"
        );
        assert_eq!(
            app.editor_state.document.saved_revision(),
            self.saved_revision,
            "{step}: saved_revision"
        );
        assert_eq!(
            format!("{:?}", app.editor_state.document.history().applied()),
            self.applied,
            "{step}: full applied history"
        );
        assert_eq!(
            format!("{:?}", app.editor_state.document.history().redoable()),
            self.redoable,
            "{step}: full redoable history"
        );
        assert_eq!(
            (app.cursor_row, app.cursor_col),
            self.caret,
            "{step}: caret"
        );
        assert_eq!(
            (app.selection_anchor_row, app.selection_anchor_col),
            self.selection,
            "{step}: selection"
        );
        assert_eq!(
            (app.scroll_offset, app.view_offsets.hscroll),
            self.doc_viewport,
            "{step}: document viewport"
        );
        assert_eq!(
            app.clipboard.internal_buffer().map(str::to_owned),
            self.clipboard,
            "{step}: clipboard"
        );
        assert_eq!(
            app.session.resolved_path(),
            self.path.as_path(),
            "{step}: path"
        );
        assert_eq!(
            (app.tabs.parked.len(), app.tabs.closed.len()),
            self.tab_counts,
            "{step}: tab counts"
        );
        assert_eq!(
            app.git_baseline_outcome(),
            &self.baseline,
            "{step}: Git baseline"
        );
    }
}

// traceability: untraced - R1212-662-DHPE-02: $ and 0 preserve vertical overlay_scroll, dirty Unicode bytes, revision, saved state, full undo/redo history, caret, selection, clipboard, tabs/path, and Git baseline; slice forbids manifest edits (r1212-662).
#[test]
fn dhpe_02_pan_edges_preserve_vertical_scroll_document_and_history() {
    let tail = "line\n".repeat(40);
    let baseline = format!("base-0\nbase-1\nshort\n{tail}");
    let current = format!("base-0\nbase-1\n{}\n{tail}", wide_unicode_line());

    let (mut app, _dir) = bound_app(&baseline, &current, OID_A);
    app.viewport = (80, 12);
    app.handle_key("a");
    app.handle_key("b");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.history().applied().is_empty());
    assert!(!app.editor_state.document.history().redoable().is_empty());
    assert_ne!(
        app.editor_state.document.saved_revision(),
        app.editor_state.document.revision()
    );

    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    app.view_offsets.hscroll = 4;
    app.clipboard.set_internal_buffer("keep-clipboard-漢");

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    app.handle_key("j");
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 2);

    let (_, max_pan) = diff_pan_geometry(&app.git_view.diff_lines, 80);
    assert!(max_pan > DIFF_PAN_STEP);
    let snap = EditorSnapshot::capture(&app);

    send_key(
        &mut app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, max_pan);
    snap.assert_unchanged(&app, 2, "after $");

    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, 0);
    snap.assert_unchanged(&app, 2, "after 0");
}

fn assert_no_overflow_and_tiny_viewports() {
    let (mut app, _dir) = bound_app("alpha\n", "beta\n", OID_A);
    app.viewport = (80, 24);
    app.handle_key("ctrl+d");
    assert_eq!(diff_pan_geometry(&app.git_view.diff_lines, 80).1, 0);
    let initial = frame_text(&mut app, 80, 24);
    for (ch, mods) in [('$', KeyModifiers::SHIFT), ('0', KeyModifiers::NONE)] {
        send_key(&mut app, KeyCode::Char(ch), mods, KeyEventKind::Press);
        assert_eq!(app.git_view.diff_pan, 0);
        assert_eq!(frame_text(&mut app, 80, 24), initial);
    }
    for width in [3u16, 2, 1] {
        app.viewport = (width, 10);
        let expected_max = diff_pan_geometry(&app.git_view.diff_lines, width).1;
        send_key(
            &mut app,
            KeyCode::Char('$'),
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        );
        assert_eq!(app.git_view.diff_pan, expected_max);
        assert_whole_clusters(&mut app, width, 10, &format!("tiny w{width} $"));
        send_key(
            &mut app,
            KeyCode::Char('0'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        assert_eq!(app.git_view.diff_pan, 0);
        assert_whole_clusters(&mut app, width, 10, &format!("tiny w{width} 0"));
    }
}

fn assert_closed_diff_and_modal_routing() {
    let (mut edit_app, _edit_dir) = create_test_app("abcdef\n");
    send_key(
        &mut edit_app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    send_key(
        &mut edit_app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(
        String::from_utf8(edit_app.document_bytes()).unwrap(),
        "0$abcdef\n"
    );

    let (mut modal_app, _modal_dir) = create_test_app("abcdef\n");
    if !modal_app.raw_view {
        modal_app.handle_key("ctrl+r");
    }
    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    modal_app.cursor_row = 0;
    modal_app.cursor_col = 2;
    send_key(
        &mut modal_app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(modal_app.cursor_col, 6, "modal Normal $ moves to line end");
    send_key(
        &mut modal_app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(modal_app.cursor_col, 0, "modal Normal 0 moves to col 0");
}

// traceability: untraced - R1212-662-DHPE-03: no-overflow lines and tiny viewports stay safe/clamped, home/end keep vertical scroll, Release and higher-priority owners do not pan, and closed-diff/modal 0 and $ routing remains unchanged; slice forbids manifest edits (r1212-662).
#[test]
fn dhpe_03_no_overflow_tiny_viewport_home_end_and_closed_diff_controls() {
    assert_no_overflow_and_tiny_viewports();
    assert_eq!(
        decode_key(
            KeyCode::Char('$'),
            KeyModifiers::SHIFT,
            KeyEventKind::Release
        ),
        None
    );
    assert_eq!(
        decode_key(
            KeyCode::Char('0'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None
    );

    let tail = "row\n".repeat(40);
    let (mut app, _dir) = bound_app(
        &format!("short\n{tail}"),
        &format!("{}\n{tail}", token_line(40)),
        OID_A,
    );
    app.viewport = (80, 12);
    app.handle_key("ctrl+d");
    let (_, max_pan) = diff_pan_geometry(&app.git_view.diff_lines, 80);
    assert!(max_pan > DIFF_PAN_STEP);

    send_key(
        &mut app,
        KeyCode::End,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    let end_scroll = app.view_offsets.overlay_scroll;
    assert!(end_scroll > 0 && app.git_view.diff_pan == 0);
    send_key(
        &mut app,
        KeyCode::Char('$'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(
        (app.git_view.diff_pan, app.view_offsets.overlay_scroll),
        (max_pan, end_scroll)
    );
    send_key(
        &mut app,
        KeyCode::Home,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(
        (app.view_offsets.overlay_scroll, app.git_view.diff_pan),
        (0, max_pan)
    );

    app.exit_phase =
        editxr_core::state::ExitPhase::DirtyExit(editxr_core::state::DirtyExit::Prompt);
    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, max_pan, "DirtyExit shields diff_pan");
    app.exit_phase = editxr_core::state::ExitPhase::Editing;

    let context = app.current_blame_context().expect("bound baseline");
    let tooltip = BlameTooltip {
        line_number: context.line,
        commit_hash: OID_A.to_owned(),
        author: "Bob".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "blame summary".to_owned(),
    };
    app.git_view.blame_overlay = Some(BlameOverlay {
        context,
        lines: blame_overlay_lines(&tooltip),
    });
    let blame_before = frame_text(&mut app, 80, 12);
    send_key(
        &mut app,
        KeyCode::Char('0'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, max_pan);
    assert_eq!(frame_text(&mut app, 80, 12), blame_before);
    app.git_view.blame_overlay = None;

    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("0") && !app.try_git_diff_key("$"));
    assert_closed_diff_and_modal_routing();
}
