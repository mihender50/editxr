//! R1168-662-DHP-01..04: while the HEAD diff overlay owns input, decoded Left and Right pan its text
//! horizontally by a clamped eight-cell step, keep whole grapheme clusters and the fixed dialog box,
//! reset on open, close and a changed baseline identity, and leave document, blame and other owners alone.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::frame::CellPosition;
use editxr_core::git::{BlameTooltip, HeadBaseline, HeadBaselineOutcome, HeadBaselineProvider};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::{blame_overlay_lines, BlameOverlay, EditorApp};

const OID_A: &str = "1111111111111111111111111111111111111111";
const OID_B: &str = "2222222222222222222222222222222222222222";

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

/// `[000][001]...`: every five-cell token is unique, so a frame says exactly which cells it shows.
fn token_line(count: usize) -> String {
    let mut out = String::with_capacity(count * 5);
    for n in 0..count {
        write!(out, "[{n:03}]").expect("format token");
    }
    out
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

fn decoded(code: KeyCode, kind: KeyEventKind) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind));
    match decode_event(&event) {
        Some(InputEvent::Key(name)) => Some(name),
        None => None,
        other => panic!("unexpected decoded input for {code:?}: {other:?}"),
    }
}

/// Feeds a decoded Press or Repeat Left/Right to the editor, exactly as the event loop would.
fn press(app: &mut EditorApp, code: KeyCode) {
    let name = decoded(code, KeyEventKind::Press).expect("Press decodes to a key");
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

/// Document text whose long line is the third row, with the document viewport scrolled past it by
/// [`scroll_past_long_line`], so a token seen in a frame can only come from the diff overlay.
fn long_line_documents() -> (String, String) {
    let tail = "keep\n".repeat(40);
    (
        format!("keep\nkeep\nshort\n{tail}"),
        format!("keep\nkeep\n{}\n{tail}", token_line(60)),
    )
}

fn scroll_past_long_line(app: &mut EditorApp) {
    app.scroll_offset = 10;
}

fn open_long_line_diff(width: u16, height: u16) -> (EditorApp, crate::testutil::ScratchDir) {
    let (baseline, current) = long_line_documents();
    let (mut app, dir) = bound_app(&baseline, &current, OID_A);
    app.viewport = (width, height);
    scroll_past_long_line(&mut app);
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open(), "precondition: diff open");
    (app, dir)
}

// traceability: untraced - R1168-662-DHP-01 decoded Left/Right reveal the suffix of a clipped HEAD diff line by a clamped eight-cell step.
// mutant: leave Right routed to vertical scroll_overlay, or step by a width other than eight cells.
#[test]
fn dhp_01_decoded_keys_reveal_long_line_suffix() {
    let (mut app, _dir) = open_long_line_diff(80, 24);
    let initial = frame_text(&mut app, 80, 24);
    assert!(
        initial.contains("[000]"),
        "precondition: the line start is visible"
    );
    assert!(
        !initial.contains("[059]"),
        "precondition: the suffix is clipped"
    );

    // Left at zero is a no-op.
    press(&mut app, KeyCode::Left);
    assert_eq!(frame_text(&mut app, 80, 24), initial, "Left at zero");

    // One Right moves the text by exactly eight cells: [000] (cells 0..5) is gone, [001] is cut.
    press(&mut app, KeyCode::Right);
    let one = frame_text(&mut app, 80, 24);
    assert!(!one.contains("[000]"), "first token scrolled away");
    assert!(
        !one.contains("[001]"),
        "the token straddling cell 8 is only partly visible"
    );
    assert!(one.contains("[002]"), "the token after it is whole");

    // Left returns to the exact starting frame (reversible).
    press(&mut app, KeyCode::Left);
    assert_eq!(frame_text(&mut app, 80, 24), initial, "Right then Left");

    // Repeat acts like Press.
    let repeat = decoded(KeyCode::Right, KeyEventKind::Repeat).expect("Repeat decodes");
    app.handle_key(&repeat);
    assert_eq!(frame_text(&mut app, 80, 24), one, "Repeat pans like Press");
    assert_eq!(
        decoded(KeyCode::Right, KeyEventKind::Release),
        None,
        "Release never reaches the editor"
    );

    // Panning to the end reveals the suffix, and further Right is clamped (no change).
    for _ in 0..60 {
        press(&mut app, KeyCode::Right);
    }
    let end = frame_text(&mut app, 80, 24);
    assert!(end.contains("[059]"), "the suffix is reachable");
    press(&mut app, KeyCode::Right);
    assert_eq!(
        frame_text(&mut app, 80, 24),
        end,
        "Right cannot move beyond the largest row end"
    );
    // One Left from the clamped end moves the view back, so the clamp never stored a larger offset.
    press(&mut app, KeyCode::Left);
    assert_ne!(frame_text(&mut app, 80, 24), end, "Left from the end");
}

fn assert_whole_clusters(text_cells: &[(u8, String)], context: &str) {
    for (index, (width, glyph)) in text_cells.iter().enumerate() {
        assert!(
            !glyph.starts_with(['\u{301}', '\u{200d}']),
            "{context}: a cell starts with a stray combining mark or joiner: {glyph:?}"
        );
        assert!(!glyph.contains('\u{fffd}'), "{context}: replacement char");
        if *width == 2 {
            assert_eq!(
                text_cells.get(index + 1).map(|(w, _)| *w),
                Some(0),
                "{context}: a wide cluster is followed by its continuation cell"
            );
        }
    }
}

fn cells(app: &mut EditorApp, width: u16, height: u16) -> Vec<(u8, String)> {
    let composed = app.render_frame(width, height).composed().into_owned();
    let mut out = Vec::new();
    for row in 0..composed.height() {
        for col in 0..composed.width() {
            if let Some(cell) = composed.cell(CellPosition { row, col }) {
                out.push((cell.width, cell.glyph.clone()));
            }
        }
    }
    out
}

fn edge_columns(app: &mut EditorApp, width: u16, height: u16) -> Vec<Vec<(u8, String)>> {
    let composed = app.render_frame(width, height).composed().into_owned();
    (0..composed.height())
        .map(|row| {
            [0, 1, width - 2, width - 1]
                .into_iter()
                .filter_map(|col| composed.cell(CellPosition { row, col }))
                .map(|cell| (cell.width, cell.glyph.clone()))
                .collect()
        })
        .collect()
}

// traceability: untraced - R1168-662-DHP-02 panning and resizing keep whole grapheme clusters and the fixed box at every width.
// mutant: slice by UTF-8 byte offset instead of display clusters, or let a cut cluster overwrite the box edge.
#[test]
fn dhp_02_unicode_and_tiny_widths() {
    let unit = ["漢", "e\u{301}", "👨\u{200d}👩\u{200d}👧", "x"];
    let line: String = (0..80).map(|n| unit[n % unit.len()]).collect();
    let current = format!("{line}\nsecond row\nthird row\n");
    for width in [20u16, 80] {
        let (mut app, _dir) = bound_app("short\n", &current, OID_A);
        app.viewport = (width, 24);
        app.handle_key("ctrl+d");
        assert!(app.is_git_diff_view_open());
        let edges = edge_columns(&mut app, width, 24);
        for step in 0..40 {
            assert_whole_clusters(&cells(&mut app, width, 24), &format!("w{width} step{step}"));
            if width == 80 {
                // At width 20 the box fills the frame; at 80 columns 0,1,78,79 are outside it.
                assert_eq!(
                    edge_columns(&mut app, width, 24),
                    edges,
                    "w{width} step{step}: cells outside the dialog box are untouched"
                );
            }
            press(&mut app, KeyCode::Right);
        }
        for step in 0..40 {
            press(&mut app, KeyCode::Left);
            assert_whole_clusters(&cells(&mut app, width, 24), &format!("w{width} back{step}"));
        }
    }

    // Tiny widths: no panic, no stored offset beyond what a later wide frame can use.
    let (mut app, _dir) = bound_app("short\n", &current, OID_A);
    app.viewport = (80, 24);
    app.handle_key("ctrl+d");
    for _ in 0..60 {
        press(&mut app, KeyCode::Right);
    }
    let wide_end = frame_text(&mut app, 80, 24);
    for width in [3u16, 2, 1] {
        app.viewport = (width, 24);
        assert_whole_clusters(
            &cells(&mut app, width, 24),
            &format!("tiny w{width} before"),
        );
        press(&mut app, KeyCode::Right);
        assert_whole_clusters(&cells(&mut app, width, 24), &format!("tiny w{width} right"));
        press(&mut app, KeyCode::Left);
        assert_whole_clusters(&cells(&mut app, width, 24), &format!("tiny w{width} left"));
    }
    // Pan to the far end at a narrow width, then widen: the view is re-clamped to the wide frame.
    app.viewport = (20, 24);
    for _ in 0..80 {
        press(&mut app, KeyCode::Right);
    }
    app.viewport = (80, 24);
    let widened = frame_text(&mut app, 80, 24);
    assert_eq!(
        widened, wide_end,
        "the far-end offset at width 20 re-clamps to the width-80 end view"
    );
    press(&mut app, KeyCode::Left);
    assert_ne!(
        frame_text(&mut app, 80, 24),
        widened,
        "Left after a resize moves from the clamped offset"
    );

    // Vertical offset is independent of panning.
    let (mut app, _dir) = bound_app(
        &"base\n".repeat(60),
        &format!("{line}\n{}", "other\n".repeat(60)),
        OID_A,
    );
    app.viewport = (80, 10);
    app.handle_key("ctrl+d");
    app.handle_key("j");
    app.handle_key("j");
    let vertical = app.view_offsets.overlay_scroll;
    assert!(vertical > 0, "precondition: scrolled down");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.view_offsets.overlay_scroll, vertical, "vertical offset");
}

// traceability: untraced - R1168-662-DHP-03, R1168-662-DHP-04 the pan resets on open, close and a changed baseline identity, never touches the document or blame, and other owners keep Left/Right.
// mutant: reuse the document horizontal scroll or omit the open/close/identity reset; apply the pan to the blame overlay.
#[test]
fn dhp_03_lifecycle_and_owners() {
    // Closed diff: Left/Right are not consumed by the diff and keep moving the caret.
    let (baseline, current) = long_line_documents();
    let (mut app, _dir) = bound_app(&baseline, &current, OID_A);
    app.viewport = (80, 24);
    scroll_past_long_line(&mut app);
    assert!(!app.try_git_diff_key("right"), "closed diff owns no keys");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.cursor_col, 1, "closed Right still moves the caret");

    // Open, pan, snapshot document state (bytes, revision, saved revision, selection, caret, history, clipboard, document viewport).
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(0);
    app.view_offsets.hscroll = 5;
    app.clipboard.set_internal_buffer("seed clipboard");
    app.handle_key("ctrl+d");
    let initial = frame_text(&mut app, 80, 24);
    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let caret = (app.cursor_row, app.cursor_col);
    let doc_viewport = (app.scroll_offset, app.view_offsets.hscroll);
    let history = app.editor_state.document.history().applied().len();
    let clipboard = app.clipboard.internal_buffer().map(str::to_owned);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_ne!(frame_text(&mut app, 80, 24), initial, "panned");
    assert_eq!(app.document_bytes(), bytes, "bytes");
    assert_eq!(app.editor_state.document.revision(), revision, "revision");
    assert_eq!(
        app.editor_state.document.saved_revision(),
        saved_revision,
        "saved revision"
    );
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection,
        "selection"
    );
    assert_eq!((app.cursor_row, app.cursor_col), caret, "caret");
    assert_eq!(
        (app.scroll_offset, app.view_offsets.hscroll),
        doc_viewport,
        "document viewport"
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        history,
        "history"
    );
    assert_eq!(
        app.clipboard.internal_buffer().map(str::to_owned),
        clipboard,
        "clipboard"
    );

    // DirtyExit owns input: Left/Right do not pan the open diff while DirtyExit is active.
    let pan_before_dirty_exit = app.git_view.diff_pan;
    app.exit_phase =
        editxr_core::state::ExitPhase::DirtyExit(editxr_core::state::DirtyExit::Prompt);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Left);
    assert_eq!(
        app.git_view.diff_pan, pan_before_dirty_exit,
        "DirtyExit shields the diff pan from Left/Right"
    );
    app.exit_phase = editxr_core::state::ExitPhase::Editing;

    // Existing n/p/j/k/page/Home/End/close routes remain intact while the diff is open.
    for key in ["n", "p", "j", "k", "pagedown", "pageup", "home", "end"] {
        app.handle_key(key);
        assert!(app.is_git_diff_view_open(), "route {key} keeps diff open");
    }
    app.view_offsets.overlay_scroll = 0;

    // Same-identity refresh keeps a valid pan.
    let panned = frame_text(&mut app, 80, 24);
    app.bind_git_baseline();
    assert_eq!(
        frame_text(&mut app, 80, 24),
        panned,
        "same identity refresh"
    );

    // Close resets; reopen starts at the left edge.
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    app.handle_key("ctrl+d");
    assert_eq!(frame_text(&mut app, 80, 24), initial, "reopened at zero");

    assert_identity_resets_and_blame_isolation(&mut app, &initial);
}

fn assert_identity_resets_and_blame_isolation(app: &mut EditorApp, initial: &str) {
    // A changed HEAD identity resets the pan while the diff stays open.
    press(app, KeyCode::Right);
    press(app, KeyCode::Right);
    assert_ne!(frame_text(app, 80, 24), initial);
    let resolved = app.session.resolved_path().to_path_buf();
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "notes.md".to_owned(),
            head_oid: OID_B.to_owned(),
            content: "short\n".to_owned(),
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    app.bind_git_baseline();
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.git_view.diff_pan, 0, "changed HEAD resets the pan");
    assert!(
        frame_text(app, 80, 24).contains("[000]"),
        "changed HEAD shows the line start again"
    );

    // A changed path identity also resets the pan while the diff stays open.
    press(app, KeyCode::Right);
    press(app, KeyCode::Right);
    assert!(app.git_view.diff_pan > 0);
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.with_file_name("renamed.md"),
            relative_path: "renamed.md".to_owned(),
            head_oid: OID_B.to_owned(),
            content: "short\n".to_owned(),
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    app.bind_git_baseline();
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.git_view.diff_pan, 0, "changed path resets the pan");

    // Re-bind the session's resolved path before testing blame overlay rendering.
    app.set_head_baseline_provider(Box::new(StubHeadProvider {
        outcome: HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved,
            relative_path: "notes.md".to_owned(),
            head_oid: OID_B.to_owned(),
            content: "short\n".to_owned(),
        }),
        calls: Arc::new(AtomicUsize::new(0)),
    }));
    app.bind_git_baseline();

    // Blame owns input: Left/Right do not pan it, and a stale diff pan never reaches its rendering.
    app.handle_key("esc");
    app.handle_key("ctrl+d");
    press(app, KeyCode::Right);
    press(app, KeyCode::Right);
    let blame_line = format!("blame {}", token_line(40));
    let context = app
        .current_blame_context()
        .expect("bound baseline gives a blame context");
    let tooltip = BlameTooltip {
        line_number: context.line,
        commit_hash: OID_A.to_owned(),
        author: "Alice".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "fixture blame summary".to_owned(),
    };
    let mut lines = blame_overlay_lines(&tooltip);
    lines.push(blame_line.clone());
    app.git_view.blame_overlay = Some(BlameOverlay { context, lines });
    let before = frame_text(app, 80, 24);
    assert!(
        before.contains("blame [000]"),
        "blame text is not shifted by the diff pan: {before}"
    );
    press(app, KeyCode::Right);
    assert_eq!(
        frame_text(app, 80, 24),
        before,
        "Right does not pan the blame overlay"
    );
}
