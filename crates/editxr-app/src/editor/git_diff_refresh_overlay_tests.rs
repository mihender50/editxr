//! R1071-662-GDRO-01..03: changed HEAD refresh resets open diff overlay scroll to top,
//! while same `(resolved_path, head_oid)` refresh and closed overlay preserve `overlay_scroll`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::EditorApp;
use crate::cli::OpenOptions;
use crate::session::Session;
use editxr_core::frame::CellPosition;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-r1071-git-diff-refresh-{}-{nanos}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create private test directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "EditXR test")
        .env("GIT_AUTHOR_EMAIL", "editxr-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "EditXR test")
        .env("GIT_COMMITTER_EMAIL", "editxr-test@example.invalid")
        .output()
        .expect("start fixture git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn numbered_lines(prefix: &str, count: usize) -> String {
    let mut lines = String::new();
    for line in 0..count {
        writeln!(lines, "{prefix}{line}").expect("append fixture line");
    }
    lines
}

fn rendered_overlay_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let composed = app.render_frame(width, height).composed().into_owned();
    (0..composed.height())
        .map(|row| {
            (0..composed.width())
                .filter_map(|col| composed.cell(CellPosition { row, col }))
                .map(|cell| cell.glyph.as_str())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn app_with_tracked_modified_document() -> (EditorApp, TempDir, PathBuf) {
    let dir = TempDir::new();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("create fixture repository");
    run_git(&repo, &["init", "-b", "main"]);
    let path = repo.join("notes.md");
    fs::write(&path, numbered_lines("head-a line ", 40)).expect("write HEAD A fixture");
    run_git(&repo, &["add", "notes.md"]);
    run_git(&repo, &["commit", "-m", "head A"]);
    fs::write(&path, numbered_lines("buffer line ", 40)).expect("write modified buffer");

    let (session, document) = Session::open(&path).expect("open fixture document");
    let options = OpenOptions {
        path: path.clone(),
        line: None,
        readonly: false,
        workspace_root: None,
    };
    let mut app = EditorApp::new(session, &document, &options);
    app.viewport = (80, 14);
    app.settle_git_baseline();
    (app, dir, path)
}

// mutant: crates/editxr-app/src/editor/git_view.rs::apply_git_baseline_outcome (retaining previous overlay_scroll when head_oid changes fails this test).
// traceability: untraced - R1071-662-GDRO-01 R1071-662-GDRO-03 (#662) changed HEAD baseline refresh resets open diff overlay scroll to zero without editing the document.
#[test]
fn r1071_662_gdro_01_changed_head_refresh_resets_overlay_to_top() {
    let (mut app, dir, path) = app_with_tracked_modified_document();
    let repo = dir.path().join("repo");

    // Mutate buffer slightly and establish a non-trivial selection and history before opening diff.
    app.handle_key("!");
    app.handle_key("shift+right");
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let saved_rev_before = app.editor_state.document.saved_revision();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_depth_before = app.editor_state.document.history().applied().len();
    let redo_depth_before = app.editor_state.document.history().redoable().len();

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Gherkin: scroll HEAD A diff to its final page.
    app.handle_key("G");
    assert!(
        app.view_offsets.overlay_scroll > 0,
        "precondition: HEAD A diff is scrolled past top"
    );
    let scrolled_frame = rendered_overlay_text(&mut app, 80, 14);
    assert!(
        !scrolled_frame.contains("-head-a line 0"),
        "final page must not display line 0 of HEAD A diff"
    );

    // Advance HEAD to B for the same file and refresh through the background baseline path.
    fs::write(&path, numbered_lines("head-b line ", 40)).expect("write HEAD B fixture");
    run_git(&repo, &["add", "notes.md"]);
    run_git(&repo, &["commit", "-m", "head B"]);
    let head_b_short = run_git(&repo, &["rev-parse", "--short", "HEAD"]);

    app.start_git_baseline_reload();
    app.settle_git_baseline();

    assert!(app.is_git_diff_view_open(), "diff overlay remains open");
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "changed HEAD oid refresh must reset open diff overlay scroll to zero"
    );
    let overlay_lines = app.git_diff_overlay_lines().join("\n");
    assert!(overlay_lines.contains(&head_b_short));
    assert!(overlay_lines.contains("-head-b line 0"));
    assert!(!overlay_lines.contains("-head-a line 0"));

    let top_frame = rendered_overlay_text(&mut app, 80, 14);
    assert!(
        top_frame.contains("-head-b line 0") && top_frame.contains(&head_b_short),
        "open overlay must render HEAD B diff from its top:\n{top_frame}"
    );

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.editor_state.document.saved_revision(), saved_rev_before);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_before);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection_before
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_depth_before
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redo_depth_before
    );
}

// mutant: crates/editxr-app/src/editor/git_view.rs::apply_git_baseline_outcome (unconditionally resetting overlay_scroll on every poll or when diff overlay is closed fails this test).
// traceability: untraced - R1071-662-GDRO-02 R1071-662-GDRO-03 (#662) same `(resolved_path, head_oid)` refresh and closed diff overlay preserve `overlay_scroll` and document state.
#[test]
fn r1071_662_gdro_02_same_head_and_closed_overlay_preserve_scroll_and_doc() {
    let (mut app, dir, path) = app_with_tracked_modified_document();
    let repo = dir.path().join("repo");

    app.handle_key("!");
    app.handle_key("shift+right");
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let saved_rev_before = app.editor_state.document.saved_revision();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_depth_before = app.editor_state.document.history().applied().len();

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    app.handle_key("page-down");
    let saved_scroll = app.view_offsets.overlay_scroll;
    assert!(saved_scroll > 0, "precondition: diff overlay is scrolled");

    // Refresh with the exact same (resolved_path, head_oid): scroll position must stay intact.
    app.start_git_baseline_reload();
    app.settle_git_baseline();
    assert!(app.is_git_diff_view_open());
    assert_eq!(
        app.view_offsets.overlay_scroll, saved_scroll,
        "same (resolved_path, head_oid) refresh must preserve overlay_scroll"
    );

    // Polling when no reload is pending also keeps overlay_scroll intact.
    app.poll_git_baseline_reload();
    assert_eq!(app.view_offsets.overlay_scroll, saved_scroll);

    // Close the diff overlay and confirm a HEAD change while closed does not clobber overlay_scroll.
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    app.view_offsets.overlay_scroll = 5;

    fs::write(&path, numbered_lines("head-b line ", 40)).expect("write HEAD B fixture");
    run_git(&repo, &["add", "notes.md"]);
    run_git(&repo, &["commit", "-m", "head B"]);

    app.start_git_baseline_reload();
    app.settle_git_baseline();
    assert!(!app.is_git_diff_view_open());
    assert_eq!(
        app.view_offsets.overlay_scroll, 5,
        "closed diff overlay must keep existing overlay_scroll behavior"
    );

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.editor_state.document.saved_revision(), saved_rev_before);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_before);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection_before
    );
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        undo_depth_before
    );
}
