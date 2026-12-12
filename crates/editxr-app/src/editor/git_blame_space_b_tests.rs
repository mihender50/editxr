//! Tests for `#667` (`r1170-667-blame-overlay-space-b-page`):
//! Page the owned single-line blame card with `Space` and `b` (`BPG-01..03`).

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, GutterDiffMarker, HeadBaseline,
    HeadBaselineOutcome, HeadBaselineProvider,
};
use editxr_core::state::{DirtyExit, ExitPhase, FileGitStatus};
use editxr_document::{BufferRevision, History};
use editxr_terminal::decode_event;

use super::super::tests::create_test_app;
use super::{blame_overlay_lines, BlameOverlay, EditorApp};
use crate::cli::OpenOptions;
use crate::session::Session;
use crate::testutil::ScratchDir;

const OID_FIXTURE: &str = "1111111111111111111111111111111111111111";

fn open_twin_apps(initial_text: &str) -> (EditorApp, EditorApp, ScratchDir) {
    let dir = ScratchDir::new("blame-space-b-twins");
    let file_path = dir.write("test.md", initial_text.as_bytes());
    let opts = OpenOptions {
        path: file_path.clone(),
        readonly: false,
        line: None,
        workspace_root: None,
    };
    let (s1, d1) = Session::open(&file_path).expect("open alias session");
    let (s2, d2) = Session::open(&file_path).expect("open twin session");
    (
        EditorApp::new(s1, &d1, &opts),
        EditorApp::new(s2, &d2, &opts),
        dir,
    )
}

struct CountingHeadProvider {
    calls: Arc<AtomicUsize>,
    baseline: HeadBaseline,
}

impl HeadBaselineProvider for CountingHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HeadBaselineOutcome::Bound(self.baseline.clone())
    }
}

struct CountingBlameProvider {
    calls: Arc<AtomicUsize>,
}

impl BlameProvider for CountingBlameProvider {
    fn blame_line(&self, _request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(BlameUnavailable::Failed)
    }
}

fn sample_blame_tooltip() -> BlameTooltip {
    BlameTooltip {
        line_number: 2,
        commit_hash: OID_FIXTURE.to_owned(),
        author: "Alice Example".to_owned(),
        author_mail: Some("alice@example.com".to_owned()),
        timestamp: 1_700_000_000,
        summary: "feat: single-line blame Space/b paging fixture".to_owned(),
    }
}

fn decode_key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => key,
        other => panic!("expected decoded InputEvent::Key for {code:?}/{kind:?}, got {other:?}"),
    }
}

fn send_real_key(app: &mut EditorApp, code: KeyCode, kind: KeyEventKind) -> String {
    let key = decode_key(code, KeyModifiers::NONE, kind);
    app.handle_key(&key);
    key
}

fn install_mock_git_providers(
    app: &mut EditorApp,
    head_content: &str,
) -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let resolved = app.session.resolved_path().to_path_buf();
    let head_calls = Arc::new(AtomicUsize::new(0));
    let blame_calls = Arc::new(AtomicUsize::new(0));
    let baseline = HeadBaseline {
        resolved_path: resolved,
        relative_path: "doc.md".to_owned(),
        head_oid: OID_FIXTURE.to_owned(),
        content: head_content.to_owned(),
    };
    app.set_head_baseline_provider(Box::new(CountingHeadProvider {
        calls: Arc::clone(&head_calls),
        baseline,
    }));
    app.set_blame_provider(Arc::new(CountingBlameProvider {
        calls: Arc::clone(&blame_calls),
    }));
    app.bind_git_baseline();
    head_calls.store(0, Ordering::SeqCst);
    blame_calls.store(0, Ordering::SeqCst);
    (head_calls, blame_calls)
}

fn open_blame_card(app: &mut EditorApp, lines: Vec<String>, height: u16, scroll: usize) {
    app.viewport = (80, height);
    let context = app
        .current_blame_context()
        .expect("bound baseline must produce a blame context");
    app.git_view.diff_open = false;
    app.git_view.blame_overlay = Some(BlameOverlay { context, lines });
    app.view_offsets.overlay_scroll = scroll;
}

fn assert_card_fixture_matches_twins(
    alias_app: &mut EditorApp,
    twin_app: &mut EditorApp,
    label: &str,
    lines: &[String],
    height: u16,
    kind: KeyEventKind,
) {
    let capacity = usize::from(height).saturating_sub(2);
    let rows = capacity.saturating_sub(1).max(1);
    let last = if lines.len() <= capacity {
        0
    } else {
        lines.len() - rows
    };

    open_blame_card(alias_app, lines.to_vec(), height, 0);
    open_blame_card(twin_app, lines.to_vec(), height, 0);

    for step in 0..3 {
        let space_key = send_real_key(alias_app, KeyCode::Char(' '), kind);
        let pgdn_key = send_real_key(twin_app, KeyCode::PageDown, kind);
        assert_eq!(space_key, "space");
        assert_eq!(pgdn_key, "page-down");
        assert_eq!(
            alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} forward step {step}: Space scroll must equal PageDown"
        );
        assert!(alias_app.is_git_blame_overlay_open());
    }
    assert_eq!(
        alias_app.view_offsets.overlay_scroll,
        (3 * rows).min(last),
        "{label} h={height} {kind:?}: 3 forward pages must reach min(3*rows, last)"
    );

    alias_app.view_offsets.overlay_scroll = last.saturating_sub(rows);
    twin_app.view_offsets.overlay_scroll = last.saturating_sub(rows);
    for step in 0..2 {
        send_real_key(alias_app, KeyCode::Char(' '), kind);
        send_real_key(twin_app, KeyCode::PageDown, kind);
        assert_eq!(
            alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} endpoint forward step {step}: Space scroll must equal PageDown"
        );
    }
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, last,
        "{label} h={height} {kind:?}: forward paging must reach/clamp at last={last}"
    );
    assert_eq!(
        alias_app.render_frame(80, height).composed(),
        twin_app.render_frame(80, height).composed(),
        "{label} h={height} {kind:?}: rendered frame after Space paging must match PageDown"
    );

    for start in [
        0usize,
        1,
        rows / 2 + 1,
        last.saturating_sub(rows),
        last.saturating_sub(1),
        last,
        last + 5,
    ] {
        alias_app.view_offsets.overlay_scroll = start;
        twin_app.view_offsets.overlay_scroll = start;
        send_real_key(alias_app, KeyCode::Char(' '), kind);
        send_real_key(twin_app, KeyCode::PageDown, kind);
        assert_eq!(
            alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} start={start}: Space must match PageDown"
        );

        alias_app.view_offsets.overlay_scroll = start;
        twin_app.view_offsets.overlay_scroll = start;
        let b_key = send_real_key(alias_app, KeyCode::Char('b'), kind);
        let pgup_key = send_real_key(twin_app, KeyCode::PageUp, kind);
        assert_eq!(b_key, "b");
        assert_eq!(pgup_key, "page-up");
        assert_eq!(
            alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} start={start}: b must match PageUp"
        );
    }

    alias_app.view_offsets.overlay_scroll = rows.min(last);
    twin_app.view_offsets.overlay_scroll = rows.min(last);
    for step in 0..2 {
        send_real_key(alias_app, KeyCode::Char('b'), kind);
        send_real_key(twin_app, KeyCode::PageUp, kind);
        assert_eq!(
            alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} backward step {step}: b scroll must equal PageUp"
        );
    }
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, 0,
        "{label} h={height} {kind:?}: backward paging must reach/clamp at 0"
    );
    assert_eq!(
        alias_app.render_frame(80, height).composed(),
        twin_app.render_frame(80, height).composed(),
        "{label} h={height} {kind:?}: rendered frame after b paging must match PageUp"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AppStateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    history: History,
    clipboard: Option<String>,
    doc_viewport: (usize, usize),
    notification: Option<String>,
    has_baseline: bool,
    file_status: FileGitStatus,
    markers: Vec<GutterDiffMarker>,
}

impl AppStateSnapshot {
    fn capture(app: &EditorApp) -> Self {
        Self {
            bytes: app.document_bytes(),
            revision: app.editor_state.document.revision(),
            saved_revision: app.editor_state.document.saved_revision(),
            clean: app.editor_state.document.is_clean(),
            caret: (app.cursor_row, app.cursor_col),
            selection: (app.selection_anchor_row, app.selection_anchor_col),
            history: app.editor_state.document.history().clone(),
            clipboard: app.clipboard.internal_buffer().map(str::to_owned),
            doc_viewport: (app.scroll_offset, app.view_offsets.hscroll),
            notification: app.notification.clone(),
            has_baseline: app.has_bound_git_baseline(),
            file_status: app.git_file_status(),
            markers: app.git_diff_markers().to_vec(),
        }
    }
}

fn setup_dirty_seeded_app() -> (EditorApp, ScratchDir, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let base_text = "alpha 漢字\nbeta 🚀\ngamma\ndelta\n";
    let (mut app, dir) = create_test_app(base_text);

    // Create dirty state with both undoable and redoable transactions.
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    assert!(!app.editor_state.document.is_clean());
    assert!(app.editor_state.document.history().can_undo());
    assert!(app.editor_state.document.history().can_redo());

    let current_text = String::from_utf8(app.document_bytes()).expect("UTF-8 fixture");
    let (head_calls, blame_calls) = install_mock_git_providers(&mut app, &current_text);

    app.cursor_row = 1;
    app.cursor_col = 5;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(2);
    app.scroll_offset = 1;
    app.view_offsets.hscroll = 2;
    app.clipboard
        .set_internal_buffer("seeded-blame-space-b-clipboard");
    app.notification = Some("pinned-blame-notice".to_owned());

    (app, dir, head_calls, blame_calls)
}

fn assert_higher_priority_owners_and_diff_isolation(app: &mut EditorApp) {
    let card = blame_overlay_lines(&sample_blame_tooltip());

    // 1. CommandPalette open above blame card owns Space and b.
    open_blame_card(app, card.clone(), 5, 2);
    app.open_command_palette();
    send_real_key(app, KeyCode::Char('b'), KeyEventKind::Press);
    send_real_key(app, KeyCode::Char(' '), KeyEventKind::Press);
    assert_eq!(app.command_palette.query(), "b ");
    assert!(app.is_git_blame_overlay_open());
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "CommandPalette must own b/Space without paging underlying blame card"
    );
    app.command_palette.close();

    // 2. Dirty-exit prompt above blame card owns Space and b.
    open_blame_card(app, card, 5, 2);
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    let snap_before_exit_prompt = AppStateSnapshot::capture(app);
    send_real_key(app, KeyCode::Char(' '), KeyEventKind::Press);
    send_real_key(app, KeyCode::Char('b'), KeyEventKind::Press);
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(app.is_git_blame_overlay_open());
    assert_eq!(
        app.view_offsets.overlay_scroll, 2,
        "DirtyExit prompt must intercept Space/b before blame overlay"
    );
    assert_eq!(AppStateSnapshot::capture(app), snap_before_exit_prompt);
    app.exit_phase = ExitPhase::Editing;

    // 3. Open HEAD diff (diff_open == true, blame_overlay == None) pages on Space and b since
    // R1067-662 (direct mode: decided by the integrator; the owner row added the arms).
    app.git_view.blame_overlay = None;
    app.git_view.diff_open = true;
    app.git_view.diff_lines = (0..40).map(|i| format!("+head-diff-line-{i:02}")).collect();
    app.viewport = (80, 12);
    app.view_offsets.overlay_scroll = 5;
    send_real_key(app, KeyCode::Char(' '), KeyEventKind::Press);
    assert_eq!(
        app.view_offsets.overlay_scroll, 14,
        "HEAD diff pages down on Space"
    );
    send_real_key(app, KeyCode::Char('b'), KeyEventKind::Press);
    assert_eq!(
        app.view_offsets.overlay_scroll, 5,
        "HEAD diff pages up on b"
    );
    assert!(app.is_git_diff_view_open());

    // Existing HEAD diff PageDown/PageUp and j/k remain intact.
    send_real_key(app, KeyCode::PageDown, KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 14);
    send_real_key(app, KeyCode::PageUp, KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 5);
    send_real_key(app, KeyCode::Char('j'), KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 6);
    send_real_key(app, KeyCode::Char('k'), KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 5);
    app.close_git_diff_view();
}

// mutant: drop `"space" | " "` -> `"page-down"` or map `"b"` -> `"page-down"` in `EditorApp::try_git_diff_key`
// traceability: untraced - BPG-01, BPG-02 (#667) decoded Space/b Press+Repeat match PageDown/PageUp across tall/short/empty blame cards and heights 1,2,3,5,24
#[test]
fn bpg_01_real_keys_match_page_twins() {
    let (mut alias_app, mut twin_app, _dir) = open_twin_apps("one\ntwo\nthree\n");
    let _ = install_mock_git_providers(&mut alias_app, "one\ntwo\nthree\n");
    let _ = install_mock_git_providers(&mut twin_app, "one\ntwo\nthree\n");

    // Key-release events decode to None for Space, b, PageDown, PageUp.
    for code in [
        KeyCode::Char(' '),
        KeyCode::Char('b'),
        KeyCode::PageDown,
        KeyCode::PageUp,
    ] {
        let release = Event::Key(KeyEvent::new_with_kind(
            code,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));
        assert_eq!(
            decode_event(&release),
            None,
            "Release event for {code:?} must decode to None"
        );
    }

    let standard_6 = blame_overlay_lines(&sample_blame_tooltip());
    assert_eq!(standard_6.len(), 6);
    let tall_60: Vec<String> = (0..60).map(|i| format!("blame-tall-line-{i:02}")).collect();
    let short_1 = vec!["Blame: single fitting line".to_owned()];
    let empty_0: Vec<String> = Vec::new();

    let fixtures: [(&str, &[String]); 4] = [
        ("standard-6-line-card", &standard_6),
        ("tall-60-line-card", &tall_60),
        ("short-1-line-card", &short_1),
        ("empty-0-line-card", &empty_0),
    ];
    for (label, lines) in fixtures {
        for height in [5u16, 24, 3, 2, 1] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                assert_card_fixture_matches_twins(
                    &mut alias_app,
                    &mut twin_app,
                    label,
                    lines,
                    height,
                    kind,
                );
            }
        }
    }

    // Verify literal printable `" "` reaches the exact same `"space"` page-down route as decoded `"space"`.
    open_blame_card(&mut alias_app, standard_6.clone(), 5, 0);
    open_blame_card(&mut twin_app, standard_6, 5, 0);
    alias_app.handle_key(" ");
    twin_app.handle_key("space");
    assert_eq!(alias_app.view_offsets.overlay_scroll, 2);
    assert_eq!(
        alias_app.view_offsets.overlay_scroll, twin_app.view_offsets.overlay_scroll,
        "literal printable space must reach the same page-down route as named space"
    );
    assert!(alias_app.try_git_diff_key(" "));
    assert!(twin_app.try_git_diff_key("space"));
    assert_eq!(alias_app.view_offsets.overlay_scroll, 4);
    assert_eq!(
        alias_app.view_offsets.overlay_scroll,
        twin_app.view_offsets.overlay_scroll
    );
}

// mutant: route `"space" | " " | "b"` in `EditorApp::try_git_diff_key` when `blame_overlay` is `None`
// traceability: untraced - BPG-02, BPG-03 (#667) blame Space/b preserve document/history/clipboard/baseline with zero Git calls, uppercase B and j/k no-op, and yield to higher-priority owners, HEAD diff, and closed-blame typing
#[test]
fn bpg_02_owner_and_immutability() {
    let (mut app, _dir, head_calls, blame_calls) = setup_dirty_seeded_app();
    let card = blame_overlay_lines(&sample_blame_tooltip());
    open_blame_card(&mut app, card, 5, 0);
    let before = AppStateSnapshot::capture(&app);

    // Space (Press, Repeat, and literal " ") and b (Press, Repeat) page only overlay_scroll.
    send_real_key(&mut app, KeyCode::Char(' '), KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    send_real_key(&mut app, KeyCode::Char(' '), KeyEventKind::Repeat);
    assert_eq!(app.view_offsets.overlay_scroll, 4);
    app.handle_key(" ");
    assert_eq!(app.view_offsets.overlay_scroll, 4);

    // Uppercase B (plain and Shift+B, Press and Repeat) is consumed as a no-op while blame owns input.
    for modifiers in [KeyModifiers::NONE, KeyModifiers::SHIFT] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            let key = decode_key(KeyCode::Char('B'), modifiers, kind);
            assert_eq!(key, "B");
            app.handle_key(&key);
            assert!(app.is_git_blame_overlay_open());
            assert_eq!(
                app.view_offsets.overlay_scroll, 4,
                "uppercase B ({modifiers:?}/{kind:?}) must not page blame overlay"
            );
        }
    }

    // Step back one page to offset 2, then verify blame j/k line scroll (r1213) holds.
    send_real_key(&mut app, KeyCode::Char('b'), KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    for (code, kind, expected) in [
        (KeyCode::Char('j'), KeyEventKind::Press, 3usize),
        (KeyCode::Char('j'), KeyEventKind::Repeat, 4),
        (KeyCode::Char('k'), KeyEventKind::Press, 3),
        (KeyCode::Char('k'), KeyEventKind::Repeat, 2),
    ] {
        send_real_key(&mut app, code, kind);
        assert!(app.is_git_blame_overlay_open());
        assert_eq!(
            app.view_offsets.overlay_scroll, expected,
            "blame overlay j/k scroll ({code:?}/{kind:?})"
        );
    }

    // Page back to 0 and clamp at 0 on repeat.
    send_real_key(&mut app, KeyCode::Char('b'), KeyEventKind::Repeat);
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    send_real_key(&mut app, KeyCode::Char('b'), KeyEventKind::Press);
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    assert!(app.is_git_blame_overlay_open());
    assert_eq!(AppStateSnapshot::capture(&app), before);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);

    assert_higher_priority_owners_and_diff_isolation(&mut app);

    // Closed blame (blame_overlay == None, diff_open == false): try_git_diff_key returns false and b/Space type into document.
    assert!(!app.is_git_blame_overlay_open());
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("space"));
    assert!(!app.try_git_diff_key(" "));
    assert!(!app.try_git_diff_key("b"));

    app.clear_selection();
    app.cursor_row = 0;
    app.cursor_col = 0;
    let rev_before_typing = app.editor_state.document.revision();
    send_real_key(&mut app, KeyCode::Char('b'), KeyEventKind::Press);
    send_real_key(&mut app, KeyCode::Char(' '), KeyEventKind::Press);
    assert!(
        String::from_utf8(app.document_bytes())
            .expect("utf8 document")
            .starts_with("b !alpha 漢字\n"),
        "closed blame must allow b and Space to insert into the document"
    );
    assert_ne!(app.editor_state.document.revision(), rev_before_typing);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}
