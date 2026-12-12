//! HDCC-01..03: decoded `Ctrl+C` closes only the owning read-only `HEAD` diff.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::super::tests::create_test_app;
use super::{BlameOverlay, EditorApp};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::command_palette::PaletteContext;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};
use editxr_document::History;

struct Head {
    content: String,
    calls: Arc<AtomicUsize>,
}
impl HeadBaselineProvider for Head {
    fn load_head_baseline(&self, path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: path.to_path_buf(),
            relative_path: "test.md".into(),
            head_oid: "1111111111111111111111111111111111111111".into(),
            content: self.content.clone(),
        })
    }
}
struct Blame(Arc<AtomicUsize>);
impl BlameProvider for Blame {
    fn blame_line(&self, _: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(BlameUnavailable::Failed)
    }
}
struct Fixture {
    app: EditorApp,
    _dir: crate::testutil::ScratchDir,
    head: Arc<AtomicUsize>,
    blame: Arc<AtomicUsize>,
}
impl Fixture {
    fn new() -> Self {
        let mut baseline = String::new();
        let mut current = String::new();
        for i in 0..40 {
            writeln!(baseline, "original界 line {i}").unwrap();
            writeln!(current, "modified界 line {i}").unwrap();
        }
        let (mut app, dir) = create_test_app(&current);
        let head = Arc::new(AtomicUsize::new(0));
        let blame = Arc::new(AtomicUsize::new(0));
        app.set_head_baseline_provider(Box::new(Head {
            content: baseline,
            calls: Arc::clone(&head),
        }));
        app.set_blame_provider(Arc::new(Blame(Arc::clone(&blame))));
        app.bind_git_baseline();
        app.handle_key("down");
        app.handle_key("down");
        app.handle_key("right");
        app.handle_key("!");
        app.handle_key("x");
        app.handle_key("ctrl+z");
        app.selection_anchor_row = Some(1);
        app.selection_anchor_col = Some(0);
        app.cursor_row = 1;
        app.cursor_col = 2;
        app.scroll_offset = 3;
        app.clipboard.set_internal_buffer("seed clipboard");
        assert!(app.editor_state.document.history().can_undo());
        assert!(app.editor_state.document.history().can_redo());
        assert!(!app.editor_state.document.is_clean());
        head.store(0, Ordering::SeqCst);
        blame.store(0, Ordering::SeqCst);
        Self {
            app,
            _dir: dir,
            head,
            blame,
        }
    }
    fn open(&mut self, lines: Option<usize>, viewport: (u16, u16)) {
        self.app.viewport = viewport;
        self.app.open_git_diff_view();
        assert!(self.app.is_git_diff_view_open());
        if let Some(count) = lines {
            self.app.git_view.diff_lines.truncate(count);
        }
        if lines.is_none() {
            self.app.handle_key("j");
            self.app.handle_key("j");
            assert!(self.app.view_offsets.overlay_scroll > 0);
        }
        self.app.notification = Some("seed overlay notice".into());
        self.head.store(0, Ordering::SeqCst);
        self.blame.store(0, Ordering::SeqCst);
    }
    fn no_queries(&self) {
        assert_eq!(self.head.load(Ordering::SeqCst), 0);
        assert_eq!(self.blame.load(Ordering::SeqCst), 0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Canonical {
    bytes: Vec<u8>,
    revision: u64,
    saved: u64,
    clean: bool,
    history: History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    path: PathBuf,
    workspace: Option<String>,
    authority: String,
}
fn canonical(a: &EditorApp) -> Canonical {
    Canonical {
        bytes: a.document_bytes(),
        revision: a.editor_state.document.revision().get(),
        saved: a.editor_state.document.saved_revision().get(),
        clean: a.editor_state.document.is_clean(),
        history: a.editor_state.document.history().clone(),
        caret: (a.cursor_row, a.cursor_col),
        selection: (a.selection_anchor_row, a.selection_anchor_col),
        scroll: a.scroll_offset,
        path: a.session.resolved_path().to_path_buf(),
        workspace: a.editor_state.workspace_id.clone(),
        authority: format!(
            "{:?}",
            (
                &a.editor_state.document_key,
                &a.editor_state.path_key,
                a.editor_state.effect_sequence,
                &a.editor_state.identity_check,
                &a.editor_state.save_flight,
                a.editor_state.pending_save,
                a.editor_state.source_admission_sequence
            )
        ),
    }
}
fn send(
    a: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match editxr_terminal::decode_event(&event) {
        Some(InputEvent::Key(key)) => {
            a.handle_key(&key);
            Some(key)
        }
        None => None,
        other => panic!("unexpected decoded event: {other:?}"),
    }
}
fn overlay(a: &EditorApp) -> (bool, usize, Option<String>) {
    (
        a.is_git_diff_view_open(),
        a.view_offsets.overlay_scroll,
        a.notification.clone(),
    )
}

// traceability: untraced - HDCC-01/02 decoded Press/Repeat close exactly like Esc with full canonical/history/clipboard preservation (EX-662).
// mutant: M1 omit ctrl+c; M2 dispatch ctrl+c to scrolling or omit close cleanup.
#[test]
fn hdcc_01_alias_matches_existing_action() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        for (lines, viewport) in [(None, (80, 12)), (Some(1), (1, 2)), (Some(0), (3, 1))] {
            let mut alias = Fixture::new();
            let mut esc = Fixture::new();
            alias.open(lines, viewport);
            esc.open(lines, viewport);
            let before = canonical(&alias.app);
            let before_esc = canonical(&esc.app);
            let clipboard = alias.app.clipboard.internal_buffer().map(str::to_owned);
            let graphics = alias.app.pending_graphics.clone();
            let diff = alias.app.git_view.diff_lines.clone();
            assert_eq!(
                send(
                    &mut alias.app,
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                    kind
                ),
                Some("ctrl+c".into())
            );
            assert_eq!(
                send(&mut esc.app, KeyCode::Esc, KeyModifiers::NONE, kind),
                Some("esc".into())
            );
            assert!(
                !alias.app.is_git_diff_view_open(),
                "HDCC-01: decoded Ctrl+C must close the owning HEAD diff"
            );
            assert_eq!(overlay(&alias.app), (false, 0, None));
            assert_eq!(overlay(&alias.app), overlay(&esc.app));
            assert_eq!(canonical(&alias.app), before);
            assert_eq!(canonical(&esc.app), before_esc);
            assert_eq!(
                alias.app.clipboard.internal_buffer().map(str::to_owned),
                clipboard
            );
            assert_eq!(alias.app.pending_graphics, graphics);
            assert_eq!(alias.app.git_view.diff_lines, diff);
            alias.no_queries();
            esc.no_queries();
        }
    }
}

fn assert_closed_copy(kind: KeyEventKind) {
    let mut closed = Fixture::new();
    let before = canonical(&closed.app);
    assert!(!closed.app.is_git_diff_view_open());
    assert_eq!(
        send(
            &mut closed.app,
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            kind
        ),
        Some("ctrl+c".into())
    );
    assert_eq!(
        closed.app.clipboard.internal_buffer(),
        Some("mo"),
        "closed Ctrl+C retains ordinary selection copy"
    );
    assert_eq!(canonical(&closed.app), before);
    assert!(!closed.app.is_git_diff_view_open());
    closed.no_queries();
}

fn assert_blame_guard(kind: KeyEventKind) {
    let mut shield = Fixture::new();
    shield.open(None, (80, 12));
    let context = shield
        .app
        .current_blame_context()
        .expect("bound blame context");
    shield.app.git_view.blame_overlay = Some(BlameOverlay {
        context,
        lines: vec!["frontmost blame".into(); 30],
    });
    let before = canonical(&shield.app);
    let clip = shield.app.clipboard.internal_buffer().map(str::to_owned);
    send(
        &mut shield.app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        kind,
    );
    assert!(
        shield.app.is_git_diff_view_open(),
        "frontmost blame must shield the underlying diff action"
    );
    assert_eq!(canonical(&shield.app), before);
    assert_eq!(
        shield.app.clipboard.internal_buffer().map(str::to_owned),
        clip
    );
    shield.no_queries();
    // Deliberately do not pin whether blame itself closes on Ctrl+C: that belongs to the queued r1085-667 row, whose branch is unchanged here.
}

fn assert_palette_guard(kind: KeyEventKind) {
    let mut palette = Fixture::new();
    palette.open(None, (80, 12));
    palette.app.command_palette.open(PaletteContext::default());
    let before = canonical(&palette.app);
    let clip = palette.app.clipboard.internal_buffer().map(str::to_owned);
    send(
        &mut palette.app,
        KeyCode::Char('c'),
        KeyModifiers::CONTROL,
        kind,
    );
    assert!(
        palette.app.is_git_diff_view_open(),
        "higher-priority palette owns this key"
    );
    assert_eq!(canonical(&palette.app), before);
    assert_eq!(
        palette.app.clipboard.internal_buffer().map(str::to_owned),
        clip
    );
    palette.no_queries();
}

// traceability: untraced - HDCC-02/03 closed copy, modal/blame ownership, Release and unchanged key controls (EX-662).
// mutant: M3 intercept ctrl+c outside diff_open, swallowing closed-editor copy or closing the shielded diff.
#[test]
fn hdcc_02_controls_preserve_state_and_routing() {
    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        assert_closed_copy(kind);

        assert_blame_guard(kind);

        assert_palette_guard(kind);

        for key in ["esc", "ctrl+d", "ctrl+g", "q"] {
            let mut old = Fixture::new();
            old.open(None, (80, 12));
            let before = canonical(&old.app);
            old.app.handle_key(key);
            assert_eq!(overlay(&old.app), (false, 0, None));
            assert_eq!(canonical(&old.app), before);
            assert_eq!(old.app.clipboard.internal_buffer(), Some("seed clipboard"));
            old.no_queries();
        }
        for (code, mods) in [
            (KeyCode::Char('c'), KeyModifiers::NONE),
            (KeyCode::Char('C'), KeyModifiers::SHIFT),
            (
                KeyCode::Char('c'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
        ] {
            let mut other = Fixture::new();
            other.open(None, (80, 12));
            let before = canonical(&other.app);
            let before_overlay = overlay(&other.app);
            send(&mut other.app, code, mods, kind);
            assert_eq!(overlay(&other.app), before_overlay);
            assert_eq!(canonical(&other.app), before);
            assert_eq!(
                other.app.clipboard.internal_buffer(),
                Some("seed clipboard")
            );
            other.no_queries();
        }
        for key in ["n", "p", "j", "k", "g", "G"] {
            let mut nav = Fixture::new();
            nav.open(None, (80, 12));
            let before = canonical(&nav.app);
            nav.app.handle_key(key);
            assert!(nav.app.is_git_diff_view_open());
            assert_eq!(canonical(&nav.app), before);
            assert_eq!(nav.app.clipboard.internal_buffer(), Some("seed clipboard"));
            nav.no_queries();
        }
    }
    for open in [false, true] {
        let mut release = Fixture::new();
        if open {
            release.open(None, (80, 12));
        }
        let before = canonical(&release.app);
        let before_overlay = overlay(&release.app);
        let clip = release.app.clipboard.internal_buffer().map(str::to_owned);
        assert_eq!(
            send(
                &mut release.app,
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Release
            ),
            None
        );
        assert_eq!(canonical(&release.app), before);
        assert_eq!(overlay(&release.app), before_overlay);
        assert_eq!(
            release.app.clipboard.internal_buffer().map(str::to_owned),
            clip
        );
        release.no_queries();
    }
}
