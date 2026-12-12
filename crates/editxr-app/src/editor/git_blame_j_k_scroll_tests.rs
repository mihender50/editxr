//! Tests for `#662` (`r1213-662-git-blame-overlay-j-k-scroll`):
//! Git blame overlay `j` and `k` scroll down and up by one line (`BLJK-01..03`).

use std::path::{Path, PathBuf};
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

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::{blame_overlay_lines, BlameOverlay, EditorApp};
use crate::cli::OpenOptions;
use crate::session::Session;
use crate::testutil::ScratchDir;

const OID_FIXTURE: &str = "1111111111111111111111111111111111111111";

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

fn open_twin_apps(initial_text: &str) -> (EditorApp, EditorApp, ScratchDir) {
    let dir = ScratchDir::new("blame-j-k-twins");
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

fn sample_blame_tooltip() -> BlameTooltip {
    BlameTooltip {
        line_number: 2,
        commit_hash: OID_FIXTURE.to_owned(),
        author: "Ålice 界".to_owned(),
        author_mail: Some("alice@example.com".to_owned()),
        timestamp: 1_700_000_000,
        summary: "feat: single-line blame j/k scroll fixture café".to_owned(),
    }
}

fn decode_key(
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) -> String {
    match decode_event(&Event::Key(KeyEvent::new_with_kind(code, modifiers, kind))) {
        Some(InputEvent::Key(key)) => {
            assert_eq!(key, expected);
            key
        }
        other => panic!("expected InputEvent::Key({expected}), got {other:?}"),
    }
}

fn send_real_key(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
    expected: &str,
) {
    let key = decode_key(code, modifiers, kind, expected);
    app.handle_key(&key);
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

fn assert_line_scroll_matches_arrow_twins(
    jk_app: &mut EditorApp,
    arrow_app: &mut EditorApp,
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

    open_blame_card(jk_app, lines.to_vec(), height, 0);
    open_blame_card(arrow_app, lines.to_vec(), height, 0);

    // Step forward from 0 past `last` to verify +1 progression and clamping at `last`.
    for step in 0..=(last + 2) {
        send_real_key(jk_app, KeyCode::Char('j'), KeyModifiers::NONE, kind, "j");
        send_real_key(arrow_app, KeyCode::Down, KeyModifiers::NONE, kind, "down");
        let expected = (step + 1).min(last);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, expected,
            "{label} h={height} {kind:?} j step {step}: expected {expected}"
        );
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, arrow_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} j step {step}: j must match Down"
        );
        assert!(jk_app.is_git_blame_overlay_open());
    }
    assert_eq!(
        jk_app.render_frame(80, height).composed(),
        arrow_app.render_frame(80, height).composed(),
        "{label} h={height} {kind:?}: rendered frame at clamped max must match Down"
    );

    // Step backward from `last` past 0 to verify -1 progression and clamping at 0.
    for step in 0..=(last + 2) {
        send_real_key(jk_app, KeyCode::Char('k'), KeyModifiers::NONE, kind, "k");
        send_real_key(arrow_app, KeyCode::Up, KeyModifiers::NONE, kind, "up");
        let expected = last.saturating_sub(step + 1);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, expected,
            "{label} h={height} {kind:?} k step {step}: expected {expected}"
        );
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, arrow_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?} k step {step}: k must match Up"
        );
        assert!(jk_app.is_git_blame_overlay_open());
    }

    // Over-large seeded scroll clamps identically to Down/Up.
    for (ch, name, arrow, arrow_name) in [
        ('j', "j", KeyCode::Down, "down"),
        ('k', "k", KeyCode::Up, "up"),
    ] {
        jk_app.view_offsets.overlay_scroll = last + 5;
        arrow_app.view_offsets.overlay_scroll = last + 5;
        send_real_key(jk_app, KeyCode::Char(ch), KeyModifiers::NONE, kind, name);
        send_real_key(arrow_app, arrow, KeyModifiers::NONE, kind, arrow_name);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll, arrow_app.view_offsets.overlay_scroll,
            "{label} h={height} {kind:?}: over-large clamp on {name} must match {arrow_name}"
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BlameStateSnapshot {
    bytes: Vec<u8>,
    revision: BufferRevision,
    saved_revision: BufferRevision,
    clean: bool,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    doc_viewport: (usize, usize),
    clipboard: Option<String>,
    history: History,
    resolved_path: Option<PathBuf>,
    tab_meta: (usize, usize, u64, Vec<PathBuf>),
    notification: Option<String>,
    has_baseline: bool,
    file_status: FileGitStatus,
    markers: Vec<GutterDiffMarker>,
}

impl BlameStateSnapshot {
    fn capture(app: &EditorApp) -> Self {
        Self {
            bytes: app.document_bytes(),
            revision: app.editor_state.document.revision(),
            saved_revision: app.editor_state.document.saved_revision(),
            clean: app.editor_state.document.is_clean(),
            caret: (app.cursor_row, app.cursor_col),
            selection: (app.selection_anchor_row, app.selection_anchor_col),
            doc_viewport: (app.scroll_offset, app.view_offsets.hscroll),
            clipboard: app.clipboard.internal_buffer().map(str::to_owned),
            history: app.editor_state.document.history().clone(),
            resolved_path: app.session.resolved_path_opt().map(Path::to_path_buf),
            tab_meta: (
                app.tabs.parked.len(),
                app.tabs.active,
                app.tabs.generation,
                app.tabs.closed.clone(),
            ),
            notification: app.notification.clone(),
            has_baseline: app.has_bound_git_baseline(),
            file_status: app.git_file_status(),
            markers: app.git_diff_markers().to_vec(),
        }
    }
}

fn assert_open_blame_non_scroll_and_dismiss_controls(app: &mut EditorApp, card: &[String]) {
    open_blame_card(app, card.to_vec(), 5, 0);
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    let snap_at_one = BlameStateSnapshot::capture(app);

    // Printable g and G, plus uppercase J and K (NONE and SHIFT), remain non-dismissing no-ops.
    for (ch, mods, expected) in [
        ('g', KeyModifiers::NONE, "g"),
        ('G', KeyModifiers::NONE, "G"),
        ('G', KeyModifiers::SHIFT, "G"),
        ('J', KeyModifiers::NONE, "J"),
        ('J', KeyModifiers::SHIFT, "J"),
        ('K', KeyModifiers::NONE, "K"),
        ('K', KeyModifiers::SHIFT, "K"),
    ] {
        for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
            send_real_key(app, KeyCode::Char(ch), mods, kind, expected);
            assert!(app.is_git_blame_overlay_open());
            assert_eq!(
                app.view_offsets.overlay_scroll, 1,
                "{expected} ({mods:?}/{kind:?}) must not scroll blame overlay"
            );
            assert_eq!(BlameStateSnapshot::capture(app), snap_at_one);
        }
    }

    // Existing Space/b paging composes cleanly with j/k line scrolling.
    send_real_key(
        app,
        KeyCode::Char(' '),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "space",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 3);
    send_real_key(
        app,
        KeyCode::Char('b'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "b",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);

    // Dismiss keys esc, q, ctrl+g, ctrl+c retain existing close + scroll-reset behavior.
    for (code, mods, expected) in [
        (KeyCode::Esc, KeyModifiers::NONE, "esc"),
        (KeyCode::Char('q'), KeyModifiers::NONE, "q"),
        (KeyCode::Char('g'), KeyModifiers::CONTROL, "ctrl+g"),
        (KeyCode::Char('c'), KeyModifiers::CONTROL, "ctrl+c"),
    ] {
        open_blame_card(app, card.to_vec(), 5, 2);
        app.notification = Some("blame-notice".to_owned());
        send_real_key(app, code, mods, KeyEventKind::Press, expected);
        assert!(
            !app.is_git_blame_overlay_open(),
            "{expected} must close blame"
        );
        assert_eq!(app.view_offsets.overlay_scroll, 0);
        assert_eq!(app.notification, None);
    }
}

fn assert_higher_owners_and_head_diff(app: &mut EditorApp, card: &[String]) {
    // 1. CommandPalette shields an open blame overlay from j and k.
    open_blame_card(app, card.to_vec(), 5, 2);
    app.open_command_palette();
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    send_real_key(
        app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    assert_eq!(app.command_palette.query(), "jk");
    assert!(app.is_git_blame_overlay_open());
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.command_palette.close();

    // 2. DirtyExit prompt shields an open blame overlay from j and k.
    app.exit_phase = ExitPhase::DirtyExit(DirtyExit::Prompt);
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    send_real_key(
        app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    assert_eq!(app.exit_phase, ExitPhase::DirtyExit(DirtyExit::Prompt));
    assert!(app.is_git_blame_overlay_open());
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.exit_phase = ExitPhase::Editing;
    app.git_view.blame_overlay = None;
    app.view_offsets.overlay_scroll = 0;

    // 3. Open HEAD diff overlay retains j/k/g/G behavior when blame is closed.
    app.git_view.diff_open = true;
    app.git_view.diff_lines = (0..30).map(|i| format!("+diff-{i:02}")).collect();
    app.viewport = (80, 10);
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    send_real_key(
        app,
        KeyCode::Char('G'),
        KeyModifiers::SHIFT,
        KeyEventKind::Press,
        "G",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 23);
    send_real_key(
        app,
        KeyCode::Char('g'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "g",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    app.close_git_diff_view();
}

fn assert_closed_blame_routes(app: &mut EditorApp) {
    assert!(!app.try_git_diff_key("j"));
    assert!(!app.try_git_diff_key("k"));

    app.clear_selection();
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.raw_view = true;
    app.toggle_modal_subset();
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    let bytes_modal = app.document_bytes();
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    assert_eq!(app.cursor_row, 1, "Modal Normal j must move caret down");
    send_real_key(
        app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    assert_eq!(app.cursor_row, 0, "Modal Normal k must move caret up");
    assert_eq!(app.document_bytes(), bytes_modal);

    app.disable_modal_subset();
    send_real_key(
        app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    send_real_key(
        app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    assert!(
        String::from_utf8(app.document_bytes())
            .expect("UTF-8")
            .starts_with("jk"),
        "closed-blame ordinary editing must insert j and k"
    );
}

// traceability: untraced - BLJK-01 (#662) decoded j and k (Press/Repeat) scroll an open Git blame overlay down/up by 1 line clamped to [0, max_scroll] matching Down/Up.
// mutant: M1 omit "j" => "down"; M2 omit "k" => "up"; M3 swap "j"/"k" directions; M4 map "j" => "page-down" instead of "down".
#[test]
fn bljk_01_j_and_k_scroll_blame_overlay_by_one_line_with_clamping() {
    let (mut jk_app, mut arrow_app, _dir) = open_twin_apps("alpha\nbeta\ngamma\n");
    let _ = install_mock_git_providers(&mut jk_app, "alpha\nbeta\ngamma\n");
    let _ = install_mock_git_providers(&mut arrow_app, "alpha\nbeta\ngamma\n");

    let standard_6 = blame_overlay_lines(&sample_blame_tooltip());
    assert_eq!(standard_6.len(), 6);

    // Explicit Gherkin scenario at viewport (80, 5): rows = 2, last = 4 (distinguishes +1 from +2 page-down).
    open_blame_card(&mut jk_app, standard_6.clone(), 5, 0);
    open_blame_card(&mut arrow_app, standard_6.clone(), 5, 0);
    for expected in [1usize, 2] {
        send_real_key(
            &mut jk_app,
            KeyCode::Char('j'),
            KeyModifiers::NONE,
            KeyEventKind::Press,
            "j",
        );
        send_real_key(
            &mut arrow_app,
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Press,
            "down",
        );
        assert_eq!(jk_app.view_offsets.overlay_scroll, expected);
        assert_eq!(
            jk_app.view_offsets.overlay_scroll,
            arrow_app.view_offsets.overlay_scroll
        );
        assert!(jk_app.is_git_blame_overlay_open());
    }
    send_real_key(
        &mut jk_app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    send_real_key(
        &mut arrow_app,
        KeyCode::Up,
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "up",
    );
    assert_eq!(jk_app.view_offsets.overlay_scroll, 1);
    assert_eq!(
        jk_app.view_offsets.overlay_scroll,
        arrow_app.view_offsets.overlay_scroll
    );

    let tall_20: Vec<String> = (0..20).map(|i| format!("blame-line-{i:02}")).collect();
    let fitting_3: Vec<String> = (0..3).map(|i| format!("fit-line-{i}")).collect();
    let short_1 = vec!["single-blame-line".to_owned()];
    let empty_0: Vec<String> = Vec::new();

    for (label, lines) in [
        ("standard-6", standard_6.as_slice()),
        ("tall-20", tall_20.as_slice()),
        ("fitting-3", fitting_3.as_slice()),
        ("short-1", short_1.as_slice()),
        ("empty-0", empty_0.as_slice()),
    ] {
        for height in [1u16, 2, 3, 5, 8, 24] {
            for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
                assert_line_scroll_matches_arrow_twins(
                    &mut jk_app,
                    &mut arrow_app,
                    label,
                    lines,
                    height,
                    kind,
                );
            }
        }
    }
}

// traceability: untraced - BLJK-02 (#662) scrolling Git blame with j or k keeps the overlay open and preserves dirty Unicode text, revision, saved state, history, caret, selection, scroll_offset, clipboard, tabs/path, and Git baseline.
// mutant: M1 omit "j" => "down" or M2 omit "k" => "up" or leak j/k into document/caret/history state while blame is open.
#[test]
fn bljk_02_j_and_k_preserve_document_history_caret_and_keep_overlay_open() {
    let base_text = "alpha 漢字\nbeta 🚀\ngamma café\ndelta\n";
    let (mut app, dir) = create_test_app(base_text);
    let second_tab = dir.write("parked.md", b"parked tab content\n");
    app.tabs.closed.push(second_tab);

    // Seed dirty buffer with both undoable and redoable entries.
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
        .set_internal_buffer("seeded-bljk-clipboard-漢字");
    app.notification = Some("pinned-blame-notice".to_owned());

    let card = blame_overlay_lines(&sample_blame_tooltip());
    open_blame_card(&mut app, card, 5, 0);
    let before = BlameStateSnapshot::capture(&app);

    send_real_key(
        &mut app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "j",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    send_real_key(
        &mut app,
        KeyCode::Char('j'),
        KeyModifiers::NONE,
        KeyEventKind::Repeat,
        "j",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    send_real_key(
        &mut app,
        KeyCode::Char('k'),
        KeyModifiers::NONE,
        KeyEventKind::Press,
        "k",
    );
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    assert!(app.is_git_blame_overlay_open());
    assert!(!app.is_git_diff_view_open());
    assert_eq!(BlameStateSnapshot::capture(&app), before);
    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}

// traceability: untraced - BLJK-03 (#662) printable g no-op, uppercase J/K and Key Release non-scrolling, Space/b and esc/q/ctrl+g/ctrl+c preserved, higher-priority owners shield blame, and closed-blame j/k reach ordinary and modal editing unchanged.
// mutant: M1 omit "j" => "down" or map "g"/"J"/"K" to scroll/close or consume "j"/"k" when blame is closed.
#[test]
fn bljk_03_printable_g_release_uppercase_higher_owners_and_closed_blame_controls() {
    // Key Release events decode to None for j, k, J, K, g, G, Down, Up.
    for code in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Char('J'),
        KeyCode::Char('K'),
        KeyCode::Char('g'),
        KeyCode::Char('G'),
        KeyCode::Down,
        KeyCode::Up,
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

    let (mut app, _dir) = create_test_app("first line\nsecond line\nthird line\n");
    let (head_calls, blame_calls) =
        install_mock_git_providers(&mut app, "first line\nsecond line\nthird line\n");
    let card = blame_overlay_lines(&sample_blame_tooltip());

    assert_open_blame_non_scroll_and_dismiss_controls(&mut app, &card);
    assert_higher_owners_and_head_diff(&mut app, &card);
    assert_closed_blame_routes(&mut app);

    assert_eq!(head_calls.load(Ordering::SeqCst), 0);
    assert_eq!(blame_calls.load(Ordering::SeqCst), 0);
}
