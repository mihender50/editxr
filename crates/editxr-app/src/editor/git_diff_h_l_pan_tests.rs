//! R1211-662-DHLP-01..03: while the HEAD diff overlay owns input, decoded `h` and `l` pan left
//! and right by `DIFF_PAN_STEP` clamped to `0..=max_pan` matching `left` and `right`, preserve
//! vertical scroll and full editor/document/history state, reset on reopen, and leave release,
//! uppercase `H`/`L`, higher-priority owners, and closed-diff routing unchanged.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::CellPosition;
use editxr_core::git::{BlameTooltip, HeadBaseline, HeadBaselineOutcome, HeadBaselineProvider};
use editxr_core::state::{DirtyExit, ExitPhase};
use editxr_document::{BufferRevision, History};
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

fn bound_app(baseline: &str, current: &str) -> (EditorApp, crate::testutil::ScratchDir) {
    let (mut app, dir) = create_test_app(current);
    let resolved = app.session.resolved_path().to_path_buf();
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved,
            relative_path: "notes.md".to_owned(),
            head_oid: OID_A.to_owned(),
            content: baseline.to_owned(),
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    app.bind_git_baseline();
    (app, dir)
}

fn decoded(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?}: {other:?}"),
    }
}

fn press_key(app: &mut EditorApp, code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) {
    let name = decoded(code, modifiers, kind).expect("key event decodes");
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

/// All rendered rows above the bottom status bar (which contains the per-fixture temp path).
fn body_frame_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let composed = app.render_frame(width, height).composed().into_owned();
    let body_rows = composed.height().saturating_sub(1);
    (0..body_rows)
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
    for (index, (cell_width, glyph)) in cells.iter().enumerate() {
        assert!(
            !glyph.starts_with(['\u{301}', '\u{200d}']),
            "{context}: stray combining mark or joiner {glyph:?}"
        );
        assert!(!glyph.contains('\u{fffd}'), "{context}: replacement char");
        if *cell_width == 2 {
            assert_eq!(
                cells.get(index + 1).map(|(w, _)| *w),
                Some(0),
                "{context}: wide cluster missing continuation cell"
            );
        }
    }
}

fn long_line_documents() -> (String, String) {
    let tail = "keep\n".repeat(40);
    (
        format!("keep\nkeep\nshort\n{tail}"),
        format!("keep\nkeep\n{}\n{tail}", token_line(60)),
    )
}

fn open_wide_diff(width: u16, height: u16) -> (EditorApp, crate::testutil::ScratchDir) {
    let (baseline, current) = long_line_documents();
    let (mut app, dir) = bound_app(&baseline, &current);
    app.viewport = (width, height);
    app.scroll_offset = 10;
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open(), "precondition: diff open");
    (app, dir)
}

#[derive(Debug, PartialEq)]
struct EditorSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    history: History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_viewport: (usize, usize),
    overlay_scroll: usize,
    clipboard: Option<String>,
    tabs_parked_len: usize,
    tabs_active: usize,
    resolved_path: String,
    baseline_present: bool,
}

fn capture_snapshot(app: &EditorApp) -> EditorSnapshot {
    EditorSnapshot {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision(),
        saved_revision: app.editor_state.document.saved_revision(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        doc_viewport: (app.scroll_offset, app.view_offsets.hscroll),
        overlay_scroll: app.view_offsets.overlay_scroll,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        tabs_parked_len: app.tabs.parked.len(),
        tabs_active: app.tabs.active,
        resolved_path: app.session.resolved_path().display().to_string(),
        baseline_present: app.has_bound_git_baseline(),
    }
}

// traceability: untraced - R1211-662-DHLP-01 decoded h and l pan open HEAD diff left/right matching left/right and revealing clipped Unicode suffixes.
// mutant: crates/editxr-app/src/editor/git_view.rs::EditorApp::try_git_diff_key (M1 omit "l", M2 omit "h", M3 swap "h"/"l" directions).
#[test]
fn dhlp_01_h_l_pan_matches_left_right_and_reveals_unicode_suffix() {
    let (mut hl_app, _dir1) = open_wide_diff(80, 24);
    let (mut arrow_app, _dir2) = open_wide_diff(80, 24);
    let (_, max_pan) = diff_pan_geometry(&hl_app.git_view.diff_lines, 80);
    assert!(max_pan > DIFF_PAN_STEP * 2, "precondition: wide diff line");
    let initial = frame_text(&mut hl_app, 80, 24);
    assert!(initial.contains("[000]") && !initial.contains("[059]"));

    // h at zero clamps to 0.
    press_key(
        &mut hl_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(hl_app.git_view.diff_pan, 0);
    assert_eq!(frame_text(&mut hl_app, 80, 24), initial);

    // One decoded l matches one decoded Right (DIFF_PAN_STEP = 8).
    press_key(
        &mut hl_app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    press_key(
        &mut arrow_app,
        KeyCode::Right,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(hl_app.git_view.diff_pan, DIFF_PAN_STEP);
    assert_eq!(hl_app.git_view.diff_pan, arrow_app.git_view.diff_pan);
    let one_step = frame_text(&mut hl_app, 80, 24);
    assert_eq!(
        body_frame_text(&mut hl_app, 80, 24),
        body_frame_text(&mut arrow_app, 80, 24)
    );
    assert!(!one_step.contains("[000]") && one_step.contains("[002]"));

    // Repeat l advances a second step; Repeat h returns to one_step; Press h returns to 0.
    press_key(
        &mut hl_app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(hl_app.git_view.diff_pan, DIFF_PAN_STEP * 2);
    press_key(
        &mut hl_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
    );
    assert_eq!(hl_app.git_view.diff_pan, DIFF_PAN_STEP);
    assert_eq!(frame_text(&mut hl_app, 80, 24), one_step);
    press_key(
        &mut hl_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(hl_app.git_view.diff_pan, 0);
    assert_eq!(frame_text(&mut hl_app, 80, 24), initial);

    // Pan to clamped right edge reveals suffix [059], then one h steps back immediately.
    for _ in 0..60 {
        press_key(
            &mut hl_app,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
    }
    assert_eq!(hl_app.git_view.diff_pan, max_pan);
    let end = frame_text(&mut hl_app, 80, 24);
    assert!(end.contains("[059]"), "l reveals clipped suffix");
    press_key(
        &mut hl_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(
        hl_app.git_view.diff_pan,
        max_pan.saturating_sub(DIFF_PAN_STEP)
    );
    assert_ne!(frame_text(&mut hl_app, 80, 24), end);

    assert_unicode_h_l_pan();
}

fn assert_unicode_h_l_pan() {
    // Multi-column Unicode diff line reveals end marker with whole grapheme clusters intact.
    let unit = ["漢", "e\u{301}", "👨\u{200d}👩\u{200d}👧", "x"];
    let body: String = (0..60).map(|n| unit[n % unit.len()]).collect();
    let unicode_current = format!("{body}END_UNI\nrow2\n");
    let (mut uni_app, _dir3) = bound_app("short\n", &unicode_current);
    uni_app.viewport = (40, 16);
    uni_app.scroll_offset = 1;
    uni_app.handle_key("ctrl+d");
    assert!(!frame_text(&mut uni_app, 40, 16).contains("END_UNI"));
    for step in 0..40 {
        assert_whole_clusters(&mut uni_app, 40, 16, &format!("unicode l step {step}"));
        press_key(
            &mut uni_app,
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
    }
    assert!(frame_text(&mut uni_app, 40, 16).contains("END_UNI"));
    press_key(
        &mut uni_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_whole_clusters(&mut uni_app, 40, 16, "unicode h return");
}

// traceability: untraced - R1211-662-DHLP-02 h/l panning preserves vertical scroll, dirty Unicode document, full undo/redo history, and resets on reopen.
// mutant: crates/editxr-app/src/editor/git_view.rs::EditorApp::try_git_diff_key (mutating vertical scroll, document, or history on h/l, or omitting reset on close/reopen).
#[test]
fn dhlp_02_pan_preserves_scroll_document_history_and_resets_on_reopen() {
    let tail = "keep\n".repeat(50);
    let baseline = format!("héllo\nshort\n{tail}");
    let current = format!("héllo\n{}\n{tail}", token_line(60));
    let (mut app, _dir) = bound_app(&baseline, &current);
    app.viewport = (80, 12);

    // Build real dirty Unicode state with both applied and undone history entries.
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    app.scroll_offset = 8;
    app.view_offsets.hscroll = 4;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(1);
    app.clipboard.set_internal_buffer("café clip");

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    let initial_frame = frame_text(&mut app, 80, 12);
    app.handle_key("j");
    app.handle_key("j");
    assert!(app.view_offsets.overlay_scroll > 0);
    let before = capture_snapshot(&app);

    press_key(
        &mut app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    press_key(
        &mut app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, DIFF_PAN_STEP * 2);
    assert_eq!(capture_snapshot(&app), before, "l preserves full snapshot");

    press_key(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, DIFF_PAN_STEP);
    assert_eq!(capture_snapshot(&app), before, "h preserves full snapshot");

    // Closing and reopening resets diff_pan to 0.
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert_eq!(app.git_view.diff_pan, 0);
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.git_view.diff_pan, 0);
    assert_eq!(frame_text(&mut app, 80, 12), initial_frame);
}

// traceability: untraced - R1211-662-DHLP-03 release events, uppercase H/L, higher-priority owners, and closed-diff h/l routing remain intact.
// mutant: crates/editxr-app/src/editor/git_view.rs::EditorApp::try_git_diff_key (M4 consuming "h"/"l" when diff_open is false).
#[test]
fn dhlp_03_release_uppercase_higher_owners_and_closed_diff_controls() {
    assert_eq!(
        decoded(
            KeyCode::Char('l'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None,
        "Release l never reaches EditorApp"
    );
    assert_eq!(
        decoded(
            KeyCode::Char('h'),
            KeyModifiers::NONE,
            KeyEventKind::Release
        ),
        None,
        "Release h never reaches EditorApp"
    );

    // Uppercase H and L do not pan the open HEAD diff overlay.
    let (mut app, _dir) = open_wide_diff(80, 24);
    press_key(
        &mut app,
        KeyCode::Char('L'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, 0, "uppercase L does not pan");
    assert!(app.is_git_diff_view_open());
    press_key(
        &mut app,
        KeyCode::Right,
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(app.git_view.diff_pan, DIFF_PAN_STEP);
    press_key(
        &mut app,
        KeyCode::Char('H'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
    );
    assert_eq!(
        app.git_view.diff_pan, DIFF_PAN_STEP,
        "uppercase H does not pan"
    );

    // Higher-priority owner: DirtyExit shields diff_pan from h/l.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    press_key(
        &mut app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    press_key(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(
        app.git_view.diff_pan, DIFF_PAN_STEP,
        "DirtyExit shields diff_pan"
    );
    app.exit_phase = ExitPhase::Editing;

    // Higher-priority owner: open BlameOverlay shields diff_pan from h/l.
    let context = app
        .current_blame_context()
        .expect("bound baseline yields blame context");
    let tooltip = BlameTooltip {
        line_number: context.line,
        commit_hash: OID_A.to_owned(),
        author: "Alice".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "fixture blame".to_owned(),
    };
    let lines = blame_overlay_lines(&tooltip);
    app.git_view.blame_overlay = Some(BlameOverlay { context, lines });
    let blame_before = frame_text(&mut app, 80, 24);
    press_key(
        &mut app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    press_key(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(
        app.git_view.diff_pan, DIFF_PAN_STEP,
        "blame overlay shields diff_pan"
    );
    assert_eq!(frame_text(&mut app, 80, 24), blame_before);
    app.git_view.blame_overlay = None;

    assert_closed_diff_h_l_routing(&mut app);
}

fn assert_closed_diff_h_l_routing(app: &mut EditorApp) {
    // Closed diff: try_git_diff_key returns false, ordinary editing inserts h/l, modal moves caret.
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("h"), "closed diff does not own h");
    assert!(!app.try_git_diff_key("l"), "closed diff does not own l");

    let (mut edit_app, _dir2) = bound_app("abc\n", "abc\n");
    press_key(
        &mut edit_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    press_key(
        &mut edit_app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(edit_app.document_bytes(), b"hlabc\n");

    let (mut modal_app, _dir3) = bound_app("abcd\n", "abcd\n");
    modal_app.handle_key("ctrl+r");
    modal_app.handle_key("ctrl+p");
    modal_app
        .command_palette
        .set_query("Edit: Toggle modal editing subset");
    assert_eq!(modal_app.command_palette.filtered_commands().len(), 1);
    modal_app.handle_key("enter");
    assert_eq!(modal_app.modal_editing.mode, Mode::Normal);
    assert_eq!(modal_app.cursor_col, 0);
    press_key(
        &mut modal_app,
        KeyCode::Char('l'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(modal_app.cursor_col, 1, "closed modal l moves right");
    press_key(
        &mut modal_app,
        KeyCode::Char('h'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
    );
    assert_eq!(modal_app.cursor_col, 0, "closed modal h moves left");
}
