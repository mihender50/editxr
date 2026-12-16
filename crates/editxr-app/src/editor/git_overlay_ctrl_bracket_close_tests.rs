//! GCB-01..03 (#662): decoded `Ctrl+[` closes the owning read-only Git diff or
//! blame overlay with exact `Esc` parity, preserving canonical document state,
//! clipboard, history, providers, printable `[`, closed-overlay modal routing,
//! and higher-priority modal ownership.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use editxr_core::command::InputEvent;
use editxr_core::command_palette::PaletteContext;
use editxr_core::git::{
    BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable, HeadBaseline, HeadBaselineOutcome,
    HeadBaselineProvider,
};
use editxr_document::History;
use editxr_terminal::decode_event;

use super::super::modal_editing::Mode;
use super::super::tests::create_test_app;
use super::{blame_overlay_lines, BlameOverlay, EditorApp};

const OID_FIXTURE: &str = "1111111111111111111111111111111111111111";

struct CountingHead {
    content: String,
    calls: Arc<AtomicUsize>,
}

impl HeadBaselineProvider for CountingHead {
    fn load_head_baseline(&self, path: &Path) -> HeadBaselineOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: path.to_path_buf(),
            relative_path: "doc.md".into(),
            head_oid: OID_FIXTURE.into(),
            content: self.content.clone(),
        })
    }
}

struct CountingBlame(Arc<AtomicUsize>);

impl BlameProvider for CountingBlame {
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
            writeln!(baseline, "original line {i}").unwrap();
            writeln!(current, "modified line {i}").unwrap();
        }
        let (mut app, dir) = create_test_app(&current);
        let head = Arc::new(AtomicUsize::new(0));
        let blame = Arc::new(AtomicUsize::new(0));
        app.set_head_baseline_provider(Box::new(CountingHead {
            content: baseline,
            calls: Arc::clone(&head),
        }));
        app.set_blame_provider(Arc::new(CountingBlame(Arc::clone(&blame))));
        app.bind_git_baseline();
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
        app.clipboard.set_internal_buffer("seeded clipboard");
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

    fn open_scrolled_diff(&mut self) {
        self.app.viewport = (80, 12);
        self.app.open_git_diff_view();
        assert!(self.app.is_git_diff_view_open());
        self.app.handle_key("j");
        self.app.handle_key("j");
        assert!(
            self.app.view_offsets.overlay_scroll > 0,
            "precondition: diff overlay must have nonzero scroll offset"
        );
        self.app.notification = Some("seed diff notice".into());
        self.head.store(0, Ordering::SeqCst);
        self.blame.store(0, Ordering::SeqCst);
    }

    fn open_scrolled_blame(&mut self) {
        self.app.viewport = (80, 5);
        let context = self
            .app
            .current_blame_context()
            .expect("bound baseline produces blame context");
        let tooltip = BlameTooltip {
            line_number: context.line,
            commit_hash: OID_FIXTURE.into(),
            author: "Fixture Author".into(),
            author_mail: None,
            timestamp: 1_700_000_000,
            summary: "fixture blame summary".into(),
        };
        self.app.git_view.blame_overlay = Some(BlameOverlay {
            context,
            lines: blame_overlay_lines(&tooltip),
        });
        self.app.view_offsets.overlay_scroll = 0;
        self.app.handle_key("down");
        self.app.handle_key("down");
        assert!(self.app.is_git_blame_overlay_open());
        assert!(
            self.app.view_offsets.overlay_scroll > 0,
            "precondition: blame overlay must have nonzero scroll offset"
        );
        self.app.notification = Some("seed blame notice".into());
        self.head.store(0, Ordering::SeqCst);
        self.blame.store(0, Ordering::SeqCst);
    }

    fn assert_no_queries(&self) {
        assert_eq!(self.head.load(Ordering::SeqCst), 0);
        assert_eq!(self.blame.load(Ordering::SeqCst), 0);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CanonicalState {
    bytes: Vec<u8>,
    revision: u64,
    saved: u64,
    clean: bool,
    history: History,
    caret: (usize, usize),
    selection: (Option<usize>, Option<usize>),
    scroll: usize,
    clipboard: Option<String>,
    path: PathBuf,
    workspace: Option<String>,
    has_baseline: bool,
}

fn canonical(app: &EditorApp) -> CanonicalState {
    CanonicalState {
        bytes: app.document_bytes(),
        revision: app.editor_state.document.revision().get(),
        saved: app.editor_state.document.saved_revision().get(),
        clean: app.editor_state.document.is_clean(),
        history: app.editor_state.document.history().clone(),
        caret: (app.cursor_row, app.cursor_col),
        selection: (app.selection_anchor_row, app.selection_anchor_col),
        scroll: app.scroll_offset,
        clipboard: app.clipboard.internal_buffer().map(str::to_owned),
        path: app.session.resolved_path().to_path_buf(),
        workspace: app.editor_state.workspace_id.clone(),
        has_baseline: app.has_bound_git_baseline(),
    }
}

fn send_key(
    app: &mut EditorApp,
    code: KeyCode,
    modifiers: KeyModifiers,
    kind: KeyEventKind,
) -> Option<String> {
    let event = Event::Key(KeyEvent::new_with_kind(code, modifiers, kind));
    match decode_event(&event) {
        Some(InputEvent::Key(key)) => {
            app.handle_key(&key);
            Some(key)
        }
        None => None,
        other => panic!("unexpected decoded event: {other:?}"),
    }
}

fn overlay_state(app: &EditorApp) -> (bool, bool, usize, Option<String>) {
    (
        app.is_git_diff_view_open(),
        app.is_git_blame_overlay_open(),
        app.view_offsets.overlay_scroll,
        app.notification.clone(),
    )
}

// mutant: M1 remove "ctrl+[" from either close arm in git_view.rs::try_git_diff_key; M3 return false for "ctrl+[" instead of closing.
// traceability: untraced - GCB-01 (#662) decoded Ctrl+[ Press/Repeat closes both Git diff and blame overlays with exact Esc parity; Release decodes to None.
#[test]
fn gcb_01_alias_closes_both() {
    assert_eq!(
        decode_event(&Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ))),
        None,
        "decoded Ctrl+[ Release must produce None"
    );

    for kind in [KeyEventKind::Press, KeyEventKind::Repeat] {
        // Diff overlay: Ctrl+[ matches Esc exactly.
        let mut diff_alias = Fixture::new();
        let mut diff_esc = Fixture::new();
        diff_alias.open_scrolled_diff();
        diff_esc.open_scrolled_diff();

        assert_eq!(
            send_key(
                &mut diff_alias.app,
                KeyCode::Char('['),
                KeyModifiers::CONTROL,
                kind
            ),
            Some("ctrl+[".into())
        );
        assert_eq!(
            send_key(&mut diff_esc.app, KeyCode::Esc, KeyModifiers::NONE, kind),
            Some("esc".into())
        );
        assert!(
            !diff_alias.app.is_git_diff_view_open(),
            "GCB-01: decoded Ctrl+[ ({kind:?}) must close the owning Git diff overlay"
        );
        assert_eq!(overlay_state(&diff_alias.app), (false, false, 0, None));
        assert_eq!(overlay_state(&diff_alias.app), overlay_state(&diff_esc.app));
        diff_alias.assert_no_queries();
        diff_esc.assert_no_queries();

        // Blame overlay: Ctrl+[ matches Esc exactly.
        let mut blame_alias = Fixture::new();
        let mut blame_esc = Fixture::new();
        blame_alias.open_scrolled_blame();
        blame_esc.open_scrolled_blame();

        assert_eq!(
            send_key(
                &mut blame_alias.app,
                KeyCode::Char('['),
                KeyModifiers::CONTROL,
                kind
            ),
            Some("ctrl+[".into())
        );
        assert_eq!(
            send_key(&mut blame_esc.app, KeyCode::Esc, KeyModifiers::NONE, kind),
            Some("esc".into())
        );
        assert!(
            !blame_alias.app.is_git_blame_overlay_open(),
            "GCB-01: decoded Ctrl+[ ({kind:?}) must close the owning Git blame overlay"
        );
        assert_eq!(overlay_state(&blame_alias.app), (false, false, 0, None));
        assert_eq!(
            overlay_state(&blame_alias.app),
            overlay_state(&blame_esc.app)
        );
        blame_alias.assert_no_queries();
        blame_esc.assert_no_queries();
    }
}

fn assert_printable_bracket_swallowed(open_blame: bool) {
    let mut fx = Fixture::new();
    if open_blame {
        fx.open_scrolled_blame();
    } else {
        fx.open_scrolled_diff();
    }
    let before = canonical(&fx.app);
    let before_overlay = overlay_state(&fx.app);
    assert_eq!(
        send_key(
            &mut fx.app,
            KeyCode::Char('['),
            KeyModifiers::NONE,
            KeyEventKind::Press
        ),
        Some("[".into())
    );
    assert_eq!(
        overlay_state(&fx.app),
        before_overlay,
        "GCB-01: printable '[' must be swallowed without closing the overlay"
    );
    assert_eq!(canonical(&fx.app), before);
    fx.assert_no_queries();
}

fn enable_modal_insert(app: &mut EditorApp) {
    if !app.raw_view {
        app.handle_key("ctrl+r");
    }
    app.handle_key("ctrl+p");
    app.command_palette
        .set_query("Edit: Toggle modal editing subset");
    app.handle_key("enter");
    assert_eq!(app.modal_editing.mode, Mode::Normal);
    app.handle_key("i");
    assert_eq!(app.modal_editing.mode, Mode::Insert);
}

fn assert_no_modal_leak_when_overlay_owns_ctrl_bracket(open_blame: bool) {
    let mut fx = Fixture::new();
    enable_modal_insert(&mut fx.app);
    if open_blame {
        fx.open_scrolled_blame();
    } else {
        fx.open_scrolled_diff();
    }
    let before = canonical(&fx.app);
    assert_eq!(
        send_key(
            &mut fx.app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press
        ),
        Some("ctrl+[".into())
    );
    assert_eq!(overlay_state(&fx.app), (false, false, 0, None));
    assert_eq!(
        fx.app.modal_editing.mode,
        Mode::Insert,
        "GCB-02: overlay-owned Ctrl+[ must not leak to underlying modal editing"
    );
    assert_eq!(canonical(&fx.app), before);
    fx.assert_no_queries();
}

fn assert_higher_priority_palette_shields_overlay(open_blame: bool) {
    let mut fx = Fixture::new();
    if open_blame {
        fx.open_scrolled_blame();
    } else {
        fx.open_scrolled_diff();
    }
    fx.app.command_palette.open(PaletteContext::default());
    let before = canonical(&fx.app);
    let scroll_before = fx.app.view_offsets.overlay_scroll;
    assert_eq!(
        send_key(
            &mut fx.app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press
        ),
        Some("ctrl+[".into())
    );
    assert_eq!(
        fx.app.is_git_diff_view_open(),
        !open_blame,
        "GCB-02: higher-priority command palette must shield underlying Git diff overlay"
    );
    assert_eq!(
        fx.app.is_git_blame_overlay_open(),
        open_blame,
        "GCB-02: higher-priority command palette must shield underlying Git blame overlay"
    );
    assert_eq!(
        fx.app.view_offsets.overlay_scroll, scroll_before,
        "GCB-02: higher-priority command palette must preserve underlying overlay scroll"
    );
    assert_eq!(canonical(&fx.app), before);
    fx.assert_no_queries();
}

fn assert_closed_modal_route_and_existing_aliases() {
    // Closed-overlay modal routing: Ctrl+[ leaves modal Insert -> Normal cleanly.
    let mut modal_fx = Fixture::new();
    enable_modal_insert(&mut modal_fx.app);
    let before_modal = canonical(&modal_fx.app);
    assert_eq!(
        send_key(
            &mut modal_fx.app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press
        ),
        Some("ctrl+[".into())
    );
    assert_eq!(modal_fx.app.modal_editing.mode, Mode::Normal);
    assert_eq!(modal_fx.app.document_bytes(), before_modal.bytes);
    assert_eq!(
        modal_fx.app.editor_state.document.revision().get(),
        before_modal.revision
    );
    modal_fx.assert_no_queries();

    // Existing close aliases and navigation stay intact on both overlays.
    for key in ["esc", "q", "ctrl+g", "ctrl+c"] {
        let mut d = Fixture::new();
        d.open_scrolled_diff();
        let before = canonical(&d.app);
        d.app.handle_key(key);
        assert_eq!(overlay_state(&d.app), (false, false, 0, None));
        assert_eq!(canonical(&d.app), before);
        d.assert_no_queries();

        let mut b = Fixture::new();
        b.open_scrolled_blame();
        let before = canonical(&b.app);
        b.app.handle_key(key);
        assert_eq!(overlay_state(&b.app), (false, false, 0, None));
        assert_eq!(canonical(&b.app), before);
        b.assert_no_queries();
    }
    let mut nav = Fixture::new();
    nav.open_scrolled_diff();
    let scroll_before = nav.app.view_offsets.overlay_scroll;
    nav.app.handle_key("j");
    assert!(nav.app.is_git_diff_view_open());
    assert!(nav.app.view_offsets.overlay_scroll > scroll_before);
    nav.app.handle_key("k");
    assert_eq!(nav.app.view_offsets.overlay_scroll, scroll_before);
}

// mutant: M2 close overlay on printable "[" as well; M3 return false for owned "ctrl+[" leaking to modal editing; M7 drop "ctrl+[" from the blame overlay close arm.
// traceability: untraced - GCB-02/03 (#662) state preservation, Esc parity, printable '[' swallowed, closed modal route, higher-priority palette ownership, and existing nav/close aliases. The closed-overlay Ctrl+D open check and the stacked blame-over-diff check live in their own tests below (GCB-P3-01 #662).
#[test]
fn gcb_02_state_and_controls() {
    // Canonical state preservation and Esc parity for both overlays.
    for open_blame in [false, true] {
        let mut alias = Fixture::new();
        let mut esc = Fixture::new();
        if open_blame {
            alias.open_scrolled_blame();
            esc.open_scrolled_blame();
        } else {
            alias.open_scrolled_diff();
            esc.open_scrolled_diff();
        }
        let before_alias = canonical(&alias.app);
        let before_esc = canonical(&esc.app);
        send_key(
            &mut alias.app,
            KeyCode::Char('['),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        );
        send_key(
            &mut esc.app,
            KeyCode::Esc,
            KeyModifiers::NONE,
            KeyEventKind::Press,
        );
        assert_eq!(canonical(&alias.app), before_alias);
        assert_eq!(canonical(&esc.app), before_esc);
        assert_eq!(overlay_state(&alias.app), overlay_state(&esc.app));
        alias.assert_no_queries();

        assert_printable_bracket_swallowed(open_blame);
        assert_no_modal_leak_when_overlay_owns_ctrl_bracket(open_blame);
        assert_higher_priority_palette_shields_overlay(open_blame);
    }

    assert_closed_modal_route_and_existing_aliases();
}

// mutant: M4 make `try_git_diff_key` match "ctrl+x" instead of "ctrl+d" for the closed-overlay open, so Ctrl+D no longer opens the diff; M5 make the closed-overlay fall-through return true for "ctrl+[" instead of false.
// traceability: untraced - GCB-03 (#662) with both Git overlays closed, decoded Ctrl+[ falls through (try_git_diff_key returns false and canonical state is unchanged) and Ctrl+D still opens the diff overlay.
#[test]
fn gcb_03_closed_overlay_ctrl_bracket_falls_through_and_ctrl_d_opens_diff() {
    let mut closed = Fixture::new();
    let before_closed = canonical(&closed.app);
    assert!(!closed.app.try_git_diff_key("ctrl+["));
    assert_eq!(canonical(&closed.app), before_closed);
    assert_eq!(
        send_key(
            &mut closed.app,
            KeyCode::Char('d'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press
        ),
        Some("ctrl+d".into())
    );
    assert!(closed.app.is_git_diff_view_open());
}

// mutant: M6 make the frontmost blame close arm in `try_git_diff_key` also clear `diff_open`, so Ctrl+[ on the stacked blame overlay closes the diff beneath it.
// traceability: untraced - GCB-02 (#662) Ctrl+[ on the frontmost blame overlay closes only the blame overlay and leaves the underlying diff overlay open.
#[test]
fn gcb_02_stacked_blame_ctrl_bracket_close_leaves_the_diff_overlay_open() {
    let mut stacked = Fixture::new();
    stacked.open_scrolled_diff();
    stacked.open_scrolled_blame();
    send_key(
        &mut stacked.app,
        KeyCode::Char('['),
        KeyModifiers::CONTROL,
        KeyEventKind::Press,
    );
    assert!(!stacked.app.is_git_blame_overlay_open());
    assert!(
        stacked.app.is_git_diff_view_open(),
        "closing frontmost blame on Ctrl+[ must leave underlying diff overlay open"
    );
}
