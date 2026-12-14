//! Unit and golden-frame tests for read-only Git status gutter and `HEAD` diff view (`#662`, `R935-GIT-01..07`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cli::OpenOptions;
use crate::session::Session;
use editxr_core::command::MouseInput;
use editxr_core::git::{
    GutterDiffMarker, HeadBaseline, HeadBaselineOutcome, HeadBaselineProvider, LineDiffState,
    MAX_DIFF_LINES_PER_SIDE, MAX_HEAD_BLOB_BYTES,
};
use editxr_core::state::FileGitStatus;
use editxr_core::{CellPosition, Frame};

use super::{EditorApp, HunkDirection};

#[cfg(unix)]
mod stub_writer {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test-support/stub_writer.rs"
    ));
}

static GIT_VIEW_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = GIT_VIEW_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-r935-git-view-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Default)]
struct MockHeadBaselineProvider {
    outcomes: Arc<Mutex<HashMap<PathBuf, HeadBaselineOutcome>>>,
}

impl MockHeadBaselineProvider {
    fn new() -> Self {
        Self::default()
    }

    fn insert(&self, path: &Path, outcome: HeadBaselineOutcome) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut guard = self
            .outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(path.to_path_buf(), outcome.clone());
        guard.insert(canonical, outcome);
    }
}

impl HeadBaselineProvider for MockHeadBaselineProvider {
    fn load_head_baseline(&self, resolved_path: &Path) -> HeadBaselineOutcome {
        let guard = self
            .outcomes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(found) = guard.get(resolved_path) {
            return found.clone();
        }
        let canonical = resolved_path
            .canonicalize()
            .unwrap_or_else(|_| resolved_path.to_path_buf());
        guard
            .get(&canonical)
            .cloned()
            .unwrap_or(HeadBaselineOutcome::NoRepository)
    }
}

fn open_test_app(path: &Path) -> EditorApp {
    let options = OpenOptions {
        path: path.to_path_buf(),
        line: None,
        readonly: false,
        workspace_root: None,
    };
    let (session, document) = Session::open(path).expect("open session");
    let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
    app.settle_git_baseline();
    app
}

/// Opens the app for a test that asserts the startup status-bar context. `git_context_on_open` gives the
/// read 100 ms and leaves the context empty when a loaded host loses that race (advisory by design), which
/// says nothing about the formatting these tests pin. When it is empty, fill it from the same inspection
/// without the timer, so the assertion no longer depends on host speed.
fn open_test_app_with_git_context(path: &Path) -> EditorApp {
    let mut app = open_test_app(path);
    if app.git_status.is_none() {
        app.git_status = EditorApp::query_git_context(path).ok().flatten();
    }
    app
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(base, &path, out);
            } else if let Ok(bytes) = fs::read(&path) {
                if let Ok(rel) = path.strip_prefix(base) {
                    out.insert(rel.to_path_buf(), bytes);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn git_tree_drift(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
) -> Vec<String> {
    let mut drift = Vec::new();
    for key in before.keys().chain(after.keys()) {
        if before.get(key) != after.get(key) {
            let msg = format!("{}", key.display());
            if !drift.contains(&msg) {
                drift.push(msg);
            }
        }
    }
    drift
}

/// Fixture git runner. `extra_env` lets a test observe the child (for example
/// `GIT_TRACE2_EVENT`) without changing how the fixture invokes git.
fn run_git_with_env(repo: &Path, args: &[&str], extra_env: &[(&str, &Path)]) {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    for (key, value) in extra_env {
        command.env(key, value);
    }
    // `git commit` otherwise spawns `git maintenance run --auto --detach` (Git
    // 2.56 on CI), which takes objects/maintenance.lock after the test's .git
    // snapshot and makes the byte-identical comparison race.
    let status = command
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

fn run_git(repo: &Path, args: &[&str]) {
    run_git_with_env(repo, args, &[]);
}

fn frame_row_text(frame: &Frame, row: u16) -> String {
    (0..frame.width())
        .map(|col| {
            frame
                .cell(CellPosition { row, col })
                .map_or(" ", |c| c.glyph.as_str())
        })
        .collect()
}

fn numbered_lines(prefix: &str, range: std::ops::Range<usize>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for i in range {
        let _ = writeln!(out, "{prefix}{i}");
    }
    out
}

// traceability: untraced - R935-GIT-07 fixture commits must not spawn background maintenance that writes .git (objects/maintenance.lock) after the byte-identical snapshot
#[test]
fn fixture_commit_spawns_no_background_maintenance() {
    let tmp = TempDirGuard::new("no-maintenance");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("doc.md"), "alpha\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    let trace = tmp.path.join("trace2.json");
    run_git_with_env(
        &repo,
        &["commit", "-m", "initial"],
        &[("GIT_TRACE2_EVENT", trace.as_path())],
    );
    let events = fs::read_to_string(&trace).expect("trace2 output");
    assert!(
        !events.contains("\"maintenance\""),
        "git commit spawned auto maintenance, which locks .git after the snapshot: {events}"
    );
}

// traceability: untraced - R935-GIT-07 the .git drift report names exactly the changed, added and removed files
#[test]
fn git_tree_drift_names_changed_added_and_removed_files() {
    let mut before = BTreeMap::new();
    before.insert(PathBuf::from("index"), b"a".to_vec());
    before.insert(PathBuf::from("gone"), b"x".to_vec());
    before.insert(PathBuf::from("same"), b"s".to_vec());
    let mut after = before.clone();
    after.insert(PathBuf::from("index"), b"b".to_vec());
    after.remove(&PathBuf::from("gone"));
    after.insert(PathBuf::from("objects/maintenance.lock"), Vec::new());
    let mut drift = git_tree_drift(&before, &after);
    drift.sort();
    assert_eq!(drift, ["gone", "index", "objects/maintenance.lock"]);
    assert!(git_tree_drift(&before, &before).is_empty());
}

// traceability: untraced - R935-GIT-01, R935-GIT-02, R935-GIT-03, R935-GIT-04 live buffer edits, gutter glyphs (+, ~, _, ' '), HEAD diff view, and undo in a real local Git worktree
#[test]
#[allow(clippy::too_many_lines)]
fn red_green_status_gutter_and_head_diff_view_reflect_live_buffer_edits_and_undo() {
    let tmp = TempDirGuard::new("live-edits-undo");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let file_path = repo.join("doc.md");
    fs::write(&file_path, "alpha\nbeta\ngamma\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    run_git(&repo, &["commit", "-m", "initial"]);

    let git_before = snapshot_tree(&repo.join(".git"));
    let mut app = open_test_app(&file_path);

    // R935-GIT-01 / R935-GIT-04: initially bound to HEAD and Clean
    assert!(app.has_bound_git_baseline());
    assert_eq!(app.git_file_status(), FileGitStatus::Clean);
    assert!(app
        .git_diff_markers()
        .iter()
        .all(|m| m.state == LineDiffState::Unchanged));

    // Enable the line-number + diff gutter (`ctrl+t`)
    app.handle_key("ctrl+t");

    // Modify line 2 ("beta" -> "beta2") and insert a new line ("delta") after line 3
    app.handle_key("down");
    app.handle_key("end");
    app.handle_key("2");
    app.handle_key("down");
    app.handle_key("end");
    app.handle_key("enter");
    for ch in ["d", "e", "l", "t", "a"] {
        app.handle_key(ch);
    }

    assert_eq!(app.git_file_status(), FileGitStatus::Modified);
    let markers = app.git_diff_markers();
    assert_eq!(
        markers,
        &[
            GutterDiffMarker {
                line_number: 1,
                state: LineDiffState::Unchanged,
            },
            GutterDiffMarker {
                line_number: 2,
                state: LineDiffState::Modified,
            },
            GutterDiffMarker {
                line_number: 3,
                state: LineDiffState::Unchanged,
            },
            GutterDiffMarker {
                line_number: 4,
                state: LineDiffState::Added,
            },
        ]
    );

    // Render composed frame and check gutter glyphs (' ', '~', ' ', '+') and document shift
    let raw_frame = app.render_frame(40, 8);
    let composed = raw_frame.composed();
    assert_eq!(
        composed
            .cell(CellPosition { row: 0, col: 0 })
            .unwrap()
            .glyph,
        "1"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 0, col: 1 })
            .unwrap()
            .glyph,
        " "
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 0, col: 2 })
            .unwrap()
            .glyph,
        "a"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 1, col: 0 })
            .unwrap()
            .glyph,
        "2"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 1, col: 1 })
            .unwrap()
            .glyph,
        "~"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 1, col: 2 })
            .unwrap()
            .glyph,
        "b"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 3, col: 0 })
            .unwrap()
            .glyph,
        "4"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 3, col: 1 })
            .unwrap()
            .glyph,
        "+"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 3, col: 2 })
            .unwrap()
            .glyph,
        "d"
    );

    // Open the read-only HEAD diff view (`ctrl+d`)
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    let diff_lines = app.git_diff_overlay_lines().to_vec();
    assert!(
        diff_lines.iter().any(|l| l.contains("-beta")),
        "expected -beta in diff lines: {diff_lines:?}"
    );
    assert!(
        diff_lines.iter().any(|l| l.contains("+beta2")),
        "expected +beta2 in diff lines: {diff_lines:?}"
    );
    assert!(
        diff_lines.iter().any(|l| l.contains("+delta")),
        "expected +delta in diff lines: {diff_lines:?}"
    );
    let overlay_frame = app.render_frame(60, 14).composed().into_owned();
    let rendered_text: String = (0..overlay_frame.height())
        .map(|r| frame_row_text(&overlay_frame, r))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered_text.contains("-beta") && rendered_text.contains("+beta2"),
        "rendered overlay must show unified diff against HEAD:\n{rendered_text}"
    );

    // Press "esc" to close the diff view, then undo all 7 edits to restore Clean status and blank markers
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    for _ in 0..7 {
        app.handle_key("ctrl+z");
    }
    assert_eq!(app.git_file_status(), FileGitStatus::Clean);
    assert!(app
        .git_diff_markers()
        .iter()
        .all(|m| m.state == LineDiffState::Unchanged));
    let clean_composed = app.render_frame(40, 8).composed().into_owned();
    for row in 0..3 {
        assert_eq!(
            clean_composed
                .cell(CellPosition { row, col: 1 })
                .unwrap()
                .glyph,
            " "
        );
    }

    let git_after = snapshot_tree(&repo.join(".git"));
    let drift = git_tree_drift(&git_before, &git_after);
    assert!(
        drift.is_empty(),
        ".git must remain byte-identical: {drift:?}"
    );
}

// traceability: untraced - R935-GIT-02 deletion boundary '_', modified '~', added '+', mouse hit-testing, and cursor shift with injected HeadBaselineProvider
#[test]
fn gutter_composes_deletion_boundary_and_shifts_cursor_and_mouse_hit_test() {
    let tmp = TempDirGuard::new("deletion-boundary");
    let file_path = tmp.path.join("tracked.md");
    fs::write(&file_path, "beta2\ngamma\ndelta\n").unwrap();

    let mut app = open_test_app(&file_path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "tracked.md".to_owned(),
            head_oid: "1111111111111111111111111111111111111111".to_owned(),
            content: "alpha\nbeta\ngamma\n".to_owned(),
        }),
    );
    app.set_head_baseline_provider(Box::new(provider));
    app.bind_git_baseline();

    // Turn on line-number gutter
    app.handle_key("ctrl+t");
    let frame = app.render_frame(30, 6);
    let composed = frame.composed();
    // Row 0 ("beta2"): Modified ('~')
    // Row 1 ("gamma"): DeletedAbove ('_') because "alpha" was deleted before surviving "gamma"
    // Row 2 ("delta"): Added ('+')
    assert_eq!(
        composed
            .cell(CellPosition { row: 0, col: 1 })
            .unwrap()
            .glyph,
        "~"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 1, col: 1 })
            .unwrap()
            .glyph,
        "_"
    );
    assert_eq!(
        composed
            .cell(CellPosition { row: 2, col: 1 })
            .unwrap()
            .glyph,
        "+"
    );
    // Cursor at source (0, 0) is shifted by gutter width (2) to col 2
    assert_eq!(composed.cursor(), Some(CellPosition { row: 0, col: 2 }));

    // Mouse click at screen col 4 (2 gutter cols + 2 source cols) places cursor_col at byte 2
    app.handle_mouse(&MouseInput::CursorPosition { row: 1, col: 4 });
    assert_eq!(app.cursor_row, 1);
    assert_eq!(app.cursor_col, 2);
}

// traceability: untraced - R935-GIT-03 diff view is strictly read-only, scrolls on up/down, and swallows mutating keys while open
#[test]
fn diff_view_is_strictly_read_only_and_swallows_mutating_keys_while_open() {
    let tmp = TempDirGuard::new("readonly-diff-view");
    let file_path = tmp.path.join("notes.md");
    let initial_lines = numbered_lines("line ", 1..26);
    fs::write(&file_path, &initial_lines).unwrap();

    let mut app = open_test_app(&file_path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    let base_lines = numbered_lines("base ", 1..26);
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "notes.md".to_owned(),
            head_oid: "2222222222222222222222222222222222222222".to_owned(),
            content: base_lines,
        }),
    );
    app.set_head_baseline_provider(Box::new(provider));
    app.bind_git_baseline();

    // Perform an edit and create a selection before opening the HEAD diff view
    app.handle_key("!");
    app.handle_key("shift+right");
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let saved_rev_before = app.editor_state.document.saved_revision();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_depth_before = app.editor_state.document.history().applied().len();
    let redo_depth_before = app.editor_state.document.history().redoable().len();

    // Open HEAD diff view
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert!(app.modal_owns_input());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // Press mutating keys, undo, redo, and scroll keys while diff view is open
    for key in [
        "x",
        "enter",
        "backspace",
        "delete",
        "ctrl+z",
        "ctrl+y",
        "ctrl+shift+z",
    ] {
        app.handle_key(key);
    }
    app.handle_key("down");
    app.handle_key("down");
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    app.handle_key("up");
    assert_eq!(app.view_offsets.overlay_scroll, 1);

    // Mouse clicks are also ignored while the diff view modal owns input
    app.handle_mouse(&MouseInput::CursorPosition { row: 3, col: 3 });

    // Close with "esc"
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());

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

// traceability: untraced - R935-GIT-05 Save As and HEAD refresh rebind or clear the HEAD baseline by canonical path and OID
#[test]
fn save_as_and_refresh_rebind_head_baseline_by_canonical_path() {
    let tmp = TempDirGuard::new("save-as-rebind");
    let tracked_path = tmp.path.join("tracked.md");
    let untracked_dest = tmp.path.join("untracked_copy.md");
    fs::write(&tracked_path, "one\ntwo\n").unwrap();

    let mut app = open_test_app(&tracked_path);
    let resolved_tracked = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(
        &resolved_tracked,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved_tracked.clone(),
            relative_path: "tracked.md".to_owned(),
            head_oid: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111".to_owned(),
            content: "one\nold_two\n".to_owned(),
        }),
    );
    provider.insert(
        &untracked_dest,
        HeadBaselineOutcome::Untracked {
            resolved_path: untracked_dest.clone(),
            head_oid: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111".to_owned(),
        },
    );
    app.set_head_baseline_provider(Box::new(provider.clone()));
    app.bind_git_baseline();

    assert!(app.has_bound_git_baseline());
    assert_eq!(app.git_file_status(), FileGitStatus::Modified);
    assert_eq!(app.git_diff_markers()[1].state, LineDiffState::Modified);

    // Save As to untracked_dest via Save As prompt + worker completion
    app.handle_key("ctrl+shift+s");
    for ch in untracked_dest.to_string_lossy().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    while app.has_pending_work() {
        app.drain_file_completions();
    }
    // Re-register canonicalized destination in case it didn't exist before Save As wrote it
    if let Some(new_resolved) = app.session.resolved_path_opt() {
        provider.insert(
            new_resolved,
            HeadBaselineOutcome::Untracked {
                resolved_path: new_resolved.to_path_buf(),
                head_oid: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111".to_owned(),
            },
        );
    }
    app.refresh_git_status();
    app.settle_git_baseline();

    assert!(
        !app.has_bound_git_baseline(),
        "prior file's HEAD baseline must be cleared after Save As to untracked path"
    );
    assert_eq!(app.git_file_status(), FileGitStatus::UntrackedOrNoRepo);
    assert!(
        app.git_diff_markers().is_empty(),
        "no stale diff markers from old path may survive Save As"
    );
}

// traceability: untraced - R935-GIT-06 boundary pairs (4_194_304 vs 4_194_305 bytes, 2_000 vs 2_001 lines) degrade without unbounded allocation
#[test]
fn oversized_head_blob_or_line_count_degrades_without_unbounded_allocation() {
    let tmp = TempDirGuard::new("oversized-bounds");
    let file_path = tmp.path.join("large.md");
    let two_thousand_lines = numbered_lines("line-", 0..MAX_DIFF_LINES_PER_SIDE);
    fs::write(&file_path, &two_thousand_lines).unwrap();

    let mut app = open_test_app(&file_path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();

    // 1. Exact 2_000-line boundary: accepted and produces 2_000 diff markers
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "large.md".to_owned(),
            head_oid: "3333333333333333333333333333333333333333".to_owned(),
            content: two_thousand_lines.clone(),
        }),
    );
    app.set_head_baseline_provider(Box::new(provider.clone()));
    app.bind_git_baseline();
    assert_eq!(app.git_diff_markers().len(), MAX_DIFF_LINES_PER_SIDE);

    // 2. 2_001-line boundary: exceeds MAX_DIFF_LINES_PER_SIDE, omits markers and shows bounded notice
    let two_thousand_one_lines = format!("{two_thousand_lines}extra-line\n");
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "large.md".to_owned(),
            head_oid: "3333333333333333333333333333333333333333".to_owned(),
            content: two_thousand_one_lines,
        }),
    );
    app.bind_git_baseline();
    assert!(
        app.git_diff_markers().is_empty(),
        "2001-line input must omit line-diff markers without allocating LCS table"
    );
    app.open_git_diff_view();
    let line_limit_notice = app.git_diff_overlay_lines().join("\n");
    assert!(
        line_limit_notice.contains("2000") || line_limit_notice.contains("limit"),
        "expected line-limit notice in diff view, got: {line_limit_notice}"
    );
    app.close_git_diff_view();

    // 3. Oversized HEAD blob (4_194_305 bytes = MAX_HEAD_BLOB_BYTES + 1): refused with bounded notice
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Oversized {
            resolved_path: resolved.clone(),
            head_oid: "3333333333333333333333333333333333333333".to_owned(),
            blob_bytes: MAX_HEAD_BLOB_BYTES + 1,
        },
    );
    app.bind_git_baseline();
    assert!(app.git_diff_markers().is_empty());
    app.open_git_diff_view();
    let blob_limit_notice = app.git_diff_overlay_lines().join("\n");
    assert!(
        blob_limit_notice.contains("4194304") || blob_limit_notice.contains("4 MiB"),
        "expected 4 MiB size-limit notice in diff view, got: {blob_limit_notice}"
    );
    app.close_git_diff_view();

    // Editing and status bar remain responsive
    app.handle_key("a");
    let _frame = app.render_frame(40, 6);
}

// traceability: untraced - R935-GIT-07 non-repo, untracked, unborn HEAD, and corrupt metadata degrade non-fatally with zero Git mutation
#[test]
fn untracked_or_non_repo_or_unborn_degrades_non_fatally_with_zero_git_mutation() {
    let tmp = TempDirGuard::new("non-repo-fallback");
    let plain_file = tmp.path.join("outside_repo.md");
    fs::write(&plain_file, "hello\nworld\n").unwrap();

    let mut app = open_test_app(&plain_file);
    app.handle_key("ctrl+t");
    app.handle_key("!");
    assert!(!app.has_bound_git_baseline());
    assert_eq!(app.git_file_status(), FileGitStatus::UntrackedOrNoRepo);
    assert!(app.git_diff_markers().is_empty());

    // Gutter markers are blank (' ')
    let composed = app.render_frame(30, 5).composed().into_owned();
    assert_eq!(
        composed
            .cell(CellPosition { row: 0, col: 1 })
            .unwrap()
            .glyph,
        " "
    );

    // Opening HEAD diff view shows deterministic read-only no-HEAD-baseline message
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    let msg = app.git_diff_overlay_lines().join("\n");
    assert!(
        msg.contains("No HEAD baseline"),
        "expected deterministic no-HEAD-baseline message, got: {msg}"
    );
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
}

// traceability: untraced - R935-GIT-02 narrow widths 1..=3 and 20 with soft-wrap and wide CJK/emoji graphemes
#[test]
fn soft_wrap_and_narrow_widths_1_to_3_and_20_preserve_wide_graphemes_with_git_gutter() {
    let tmp = TempDirGuard::new("wide-graphemes");
    let file_path = tmp.path.join("wide.md");
    fs::write(&file_path, "漢🙂漢🙂\nsecond\n").unwrap();

    let mut app = open_test_app(&file_path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "wide.md".to_owned(),
            head_oid: "4444444444444444444444444444444444444444".to_owned(),
            content: "old\nsecond\n".to_owned(),
        }),
    );
    app.set_head_baseline_provider(Box::new(provider));
    app.bind_git_baseline();
    app.soft_wrap = true;
    app.handle_key("ctrl+t");

    for width in [1u16, 2, 3, 20] {
        let composed = app.render_frame(width, 6).composed().into_owned();
        assert_eq!(composed.width(), width);
        if width >= 3 {
            assert_eq!(
                composed
                    .cell(CellPosition { row: 0, col: 1 })
                    .unwrap()
                    .glyph,
                "~",
                "width={width} must render '~' on first visual row of modified source line"
            );
        }
    }
}

// traceability: untraced - R935-GIT-04 and 37c GS6/GS3 regression: core inspect_repository stays FileGitStatus::Modified while status-bar format_git_context omits '*' from git:<branch> on Synced and NoUpstream
#[test]
fn status_bar_git_context_omits_branch_dirty_star_on_saved_uncommitted_file_gs6_gs3() {
    let tmp = TempDirGuard::new("gs6-gs3-status-bar");
    let repo = tmp.path.join("repo");
    let linked = tmp.path.join("linked");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let primary_file = repo.join("a.md");
    fs::write(&primary_file, "alpha\nbeta\n").unwrap();
    run_git(&repo, &["add", "a.md"]);
    run_git(&repo, &["commit", "-m", "initial"]);
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "topic",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );

    let head_out = Command::new("git")
        .current_dir(&linked)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("rev-parse HEAD");
    assert!(head_out.status.success());
    let commit = String::from_utf8(head_out.stdout)
        .unwrap()
        .trim()
        .to_owned();

    // Configure synced upstream tracking ref (`GS6` precondition)
    run_git(
        &linked,
        &["update-ref", "refs/remotes/origin/topic", &commit],
    );
    run_git(&linked, &["config", "branch.topic.remote", "origin"]);
    run_git(
        &linked,
        &["config", "branch.topic.merge", "refs/heads/topic"],
    );

    // Modify linked/a.md on disk without committing (simulating saved uncommitted edit from GS2)
    let linked_file = linked.join("a.md");
    fs::write(&linked_file, "xalpha\nbeta\n").unwrap();

    // Core FileGitStatus truth in editxr_core::git::inspect_repository must remain Modified
    let gs6_state = editxr_core::git::inspect_repository(&linked_file);
    assert_eq!(
        gs6_state.file_status,
        FileGitStatus::Modified,
        "core inspect_repository must keep FileGitStatus::Modified when disk differs from HEAD"
    );
    assert_eq!(
        EditorApp::format_git_context(&gs6_state).as_deref(),
        Some("topic \u{2713} [wt:linked:linked]"),
        "GS6: status-bar branch presentation on Synced upstream must not append '*' when file_status is Modified"
    );
    let gs6_app = open_test_app_with_git_context(&linked_file);
    assert_eq!(gs6_app.git_file_status(), FileGitStatus::Modified);
    assert_eq!(gs6_app.git_diff_markers()[0].state, LineDiffState::Modified);
    assert_eq!(
        gs6_app.git_status.as_deref(),
        Some("topic \u{2713} [wt:linked:linked]")
    );
    let (gs6_status_line, _, _) = gs6_app.status_line(240);
    assert!(
        gs6_status_line.contains("git:topic \u{2713} [wt:linked:linked]"),
        "GS6 status line must render 'git:topic \u{2713} [wt:linked:linked]', got: {gs6_status_line:?}"
    );

    // Remove upstream tracking configuration (`GS3` precondition)
    run_git(&linked, &["config", "--remove-section", "branch.topic"]);
    let gs3_state = editxr_core::git::inspect_repository(&linked_file);
    assert_eq!(
        gs3_state.file_status,
        FileGitStatus::Modified,
        "core inspect_repository must keep FileGitStatus::Modified under NoUpstream"
    );
    assert_eq!(
        EditorApp::format_git_context(&gs3_state).as_deref(),
        Some("topic [no upstream] [wt:linked:linked]"),
        "GS3: status-bar branch presentation on NoUpstream must not append '*' when file_status is Modified"
    );
    let gs3_app = open_test_app_with_git_context(&linked_file);
    assert_eq!(gs3_app.git_file_status(), FileGitStatus::Modified);
    assert_eq!(
        gs3_app.git_status.as_deref(),
        Some("topic [no upstream] [wt:linked:linked]")
    );
    let (gs3_status_line, _, _) = gs3_app.status_line(240);
    assert!(
        gs3_status_line.contains("git:topic [no upstream] [wt:linked:linked]"),
        "GS3 status line must render 'git:topic [no upstream] [wt:linked:linked]', got: {gs3_status_line:?}"
    );
}

// ---------------------------------------------------------------------------
// R935-GIT2: next / previous changed hunk navigation (#662, slice 2)
// ---------------------------------------------------------------------------

const HUNK_OID: &str = "5555555555555555555555555555555555555555";
const HUNK_BASE: &str = "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
/// Hunks start at lines 2 (Modified), 6 (Modified) and 11 (Added).
const HUNK_THREE: &str = "l1\nX2\nl3\nl4\nl5\nX6\nl7\nl8\nl9\nl10\nl11\n";

fn bound_outcome(path: &Path, rel: &str, base: &str) -> HeadBaselineOutcome {
    HeadBaselineOutcome::Bound(HeadBaseline {
        resolved_path: path.to_path_buf(),
        relative_path: rel.to_owned(),
        head_oid: HUNK_OID.to_owned(),
        content: base.to_owned(),
    })
}

/// An app on raw source whose HEAD baseline is `base` and whose buffer is `current`.
fn hunk_app(tmp: &TempDirGuard, name: &str, base: &str, current: &str) -> (EditorApp, PathBuf) {
    let path = tmp.path.join(name);
    fs::write(&path, current).unwrap();
    let mut app = open_test_app(&path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(&resolved, bound_outcome(&resolved, name, base));
    app.set_head_baseline_provider(Box::new(provider));
    app.bind_git_baseline();
    app.raw_view = true;
    (app, resolved)
}

/// Runs a palette command through the real palette route; closes the palette if the
/// command was refused by the palette itself.
fn hunk_cmd(app: &mut EditorApp, title: &str) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(title);
    assert_eq!(app.command_palette.filtered_commands().len(), 1, "{title}");
    app.handle_key("enter");
    if app.command_palette.is_open() {
        app.handle_key("esc");
    }
}

const NEXT: &str = "Next Changed Hunk";
const PREV: &str = "Previous Changed Hunk";

fn caret(app: &EditorApp) -> (usize, usize) {
    (app.cursor_row, app.cursor_col)
}

// traceability: untraced - R935-GIT2-01 R935-GIT2-03 next visits hunk starts in order and never wraps
// mutant: wrap around to the first hunk after the last
#[test]
fn git_hunk_next_visits_hunk_starts_in_order_without_wrap() {
    let tmp = TempDirGuard::new("hunk-next");
    let (mut app, _) = hunk_app(&tmp, "d.md", HUNK_BASE, HUNK_THREE);
    for row in [1usize, 5, 10] {
        hunk_cmd(&mut app, NEXT);
        assert_eq!(caret(&app), (row, 0));
    }
    app.cursor_col = 1;
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (10, 1), "no wrap, caret unchanged");
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));
    let status = app.status_notification().expect("notice");
    assert_eq!(status.severity, super::NotificationSeverity::Error);
    // Previous at the first hunk does not wrap either.
    app.cursor_row = 1;
    app.cursor_col = 0;
    hunk_cmd(&mut app, PREV);
    assert_eq!(caret(&app), (1, 0));
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );
}

// traceability: untraced - R935-GIT2-02 previous goes to the earlier hunk from the start of a hunk
// mutant: previous returns the start of the hunk the caret is on
#[test]
fn git_hunk_prev_from_inside_hunk_goes_to_earlier_hunk() {
    let tmp = TempDirGuard::new("hunk-prev");
    // Hunks at lines 2, 6 and 9-10.
    let current = "l1\nX2\nl3\nl4\nl5\nX6\nl7\nl8\nX9\nX10\n";
    let (mut app, _) = hunk_app(&tmp, "d.md", HUNK_BASE, current);
    app.cursor_row = 8;
    hunk_cmd(&mut app, PREV);
    assert_eq!(caret(&app), (5, 0), "from the start of the last hunk");
    hunk_cmd(&mut app, PREV);
    assert_eq!(caret(&app), (1, 0));
    // From the second line of a multi-line hunk the largest start below the caret is its own start.
    app.cursor_row = 9;
    app.cursor_col = 1;
    hunk_cmd(&mut app, PREV);
    assert_eq!(caret(&app), (8, 0));
}

// traceability: untraced - R935-GIT2-01 a DeletedAbove marker is its own navigable hunk
// mutant: ignore DeletedAbove markers when collecting hunk starts
#[test]
fn git_hunk_deleted_above_marker_is_navigable() {
    let tmp = TempDirGuard::new("hunk-deleted");
    let base = "l1\nl2\nl3\nl4\nl5\nl6\n";
    let (mut app, _) = hunk_app(&tmp, "d.md", base, "l1\nl2\nl3\nl5\nl6\n");
    assert_eq!(app.git_diff_markers()[3].state, LineDiffState::DeletedAbove);
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (3, 0));
    hunk_cmd(&mut app, PREV);
    assert_eq!(caret(&app), (3, 0), "no earlier hunk");
}

// traceability: untraced - R935-GIT2-04 navigation never mutates document, history, clipboard or markers
// mutant: navigation edits the buffer (bumps revision and history)
#[test]
fn git_hunk_navigation_keeps_bytes_revision_history_and_clipboard() {
    let tmp = TempDirGuard::new("hunk-nomut");
    let (mut app, _) = hunk_app(&tmp, "d.md", HUNK_BASE, HUNK_THREE);
    app.handle_key("end");
    app.handle_key("z");
    app.clipboard.set_internal_buffer("clip");
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    let snap = |app: &EditorApp| {
        (
            app.editor_state.document.rope().to_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            app.editor_state.document.history().clone(),
            app.clipboard.internal_buffer().map(str::to_owned),
            app.git_diff_markers().to_vec(),
            app.has_bound_git_baseline(),
        )
    };
    let before = snap(&app);
    hunk_cmd(&mut app, NEXT);
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(snap(&app), before);
    hunk_cmd(&mut app, PREV);
    assert_eq!(snap(&app), before);
    // Refused (no further hunk) and the flow still leaves state identical.
    app.cursor_row = 10;
    hunk_cmd(&mut app, NEXT);
    assert_eq!(snap(&app), before);
}

// traceability: untraced - R935-GIT2-05 refusals without baseline, with overlay, multi-cursor or rendered view
// mutant: allow navigation while the HEAD diff overlay is open
#[test]
fn git_hunk_navigation_refused_without_baseline_overlay_multicursor_or_rendered_view() {
    let tmp = TempDirGuard::new("hunk-refuse");
    // Direct dispatch: overlay open.
    let (mut app, _) = hunk_app(&tmp, "a.md", HUNK_BASE, HUNK_THREE);
    app.open_git_diff_view();
    app.navigate_git_hunk(HunkDirection::Next);
    assert_eq!(caret(&app), (0, 0));
    assert!(app.notification.as_deref().unwrap().starts_with("Cannot"));
    app.close_git_diff_view();
    // Rendered (non-raw) view.
    app.raw_view = false;
    app.navigate_git_hunk(HunkDirection::Next);
    assert_eq!(caret(&app), (0, 0));
    assert!(app.notification.as_deref().unwrap().starts_with("Cannot"));
    app.raw_view = true;
    // Secondary cursors.
    assert!(app.add_cursor_below());
    app.navigate_git_hunk(HunkDirection::Next);
    assert_eq!(caret(&app), (0, 0));
    assert!(app.notification.as_deref().unwrap().starts_with("Cannot"));
    app.clear_secondary_cursors();
    // Sanity: now allowed.
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (1, 0));

    // Untracked, oversized and clean buffers: palette row disabled, dispatch refuses.
    for (label, outcome_for) in [("untracked", 0u8), ("oversized", 1), ("clean", 2)] {
        let name = format!("{label}.md");
        let path = tmp.path.join(&name);
        fs::write(&path, HUNK_THREE).unwrap();
        let mut app = open_test_app(&path);
        let resolved = app.session.resolved_path().to_path_buf();
        let provider = MockHeadBaselineProvider::new();
        let outcome = match outcome_for {
            0 => HeadBaselineOutcome::Untracked {
                resolved_path: resolved.clone(),
                head_oid: HUNK_OID.to_owned(),
            },
            1 => HeadBaselineOutcome::Oversized {
                resolved_path: resolved.clone(),
                head_oid: HUNK_OID.to_owned(),
                blob_bytes: MAX_HEAD_BLOB_BYTES + 1,
            },
            _ => bound_outcome(&resolved, &name, HUNK_THREE),
        };
        provider.insert(&resolved, outcome);
        app.set_head_baseline_provider(Box::new(provider));
        app.bind_git_baseline();
        app.raw_view = true;
        app.handle_key("ctrl+p");
        app.command_palette.set_query(NEXT);
        let cmd = app.command_palette.filtered_commands()[0].clone();
        assert!(!cmd.is_enabled, "{label}");
        let reason = if outcome_for == 2 {
            "No changed hunks against HEAD"
        } else {
            "No HEAD baseline"
        };
        assert_eq!(cmd.disabled_reason.as_deref(), Some(reason), "{label}");
        app.handle_key("enter");
        assert_eq!(caret(&app), (0, 0), "{label}");
        app.handle_key("esc");
        app.navigate_git_hunk(HunkDirection::Next);
        assert_eq!(caret(&app), (0, 0), "{label}");
        assert!(app.notification.as_deref().unwrap().starts_with("Cannot"));
    }
}

// traceability: untraced - R935-GIT2-06 markers recomputed after edit, undo and Save As, never stale
// mutant: navigate the markers cached from the previous path after Save As
#[test]
fn git_hunk_navigation_uses_recomputed_markers_after_edit_undo_and_save_as() {
    let tmp = TempDirGuard::new("hunk-recompute");
    let (mut app, resolved) = hunk_app(&tmp, "d.md", HUNK_BASE, HUNK_THREE);
    // Edit: a new change on line 8 appears as a hunk between 6 and 11.
    app.cursor_row = 7;
    app.cursor_col = 0;
    app.handle_key("Q");
    app.cursor_row = 5;
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (7, 0));
    // Undo removes it again.
    app.handle_key("ctrl+z");
    app.cursor_row = 5;
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (10, 0));

    // Save As to a path whose baseline differs: only its single hunk (line 3) may be navigated.
    let dest = tmp.path.join("copy.md");
    let provider = MockHeadBaselineProvider::new();
    provider.insert(&resolved, bound_outcome(&resolved, "d.md", HUNK_BASE));
    app.set_head_baseline_provider(Box::new(provider.clone()));
    let other_base = HUNK_THREE.replace("l3", "Y3");
    app.handle_key("ctrl+shift+s");
    for ch in dest.to_string_lossy().chars() {
        app.handle_key(&ch.to_string());
    }
    app.handle_key("enter");
    while app.has_pending_work() {
        app.drain_file_completions();
    }
    if let Some(new_resolved) = app.session.resolved_path_opt().map(Path::to_path_buf) {
        provider.insert(
            &new_resolved,
            bound_outcome(&new_resolved, "copy.md", &other_base),
        );
    }
    app.refresh_git_status();
    app.settle_git_baseline();
    app.cursor_row = 0;
    hunk_cmd(&mut app, NEXT);
    assert_eq!(
        caret(&app),
        (2, 0),
        "hunk at line 3 only from the new baseline"
    );
    hunk_cmd(&mut app, NEXT);
    assert_eq!(caret(&app), (2, 0), "the old path's later hunks are gone");
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));
}

// traceability: untraced - R935-GIT2-07 notices stay bounded at widths 1, 2, 3 and after resize
// mutant: hunk notices lose error severity
#[test]
fn git_hunk_navigation_notices_bounded_at_widths_1_2_3() {
    let tmp = TempDirGuard::new("hunk-narrow");
    let (mut app, _) = hunk_app(&tmp, "d.md", HUNK_BASE, HUNK_THREE);
    app.cursor_row = 10;
    hunk_cmd(&mut app, NEXT);
    let status = app.status_notification().expect("notice");
    assert_eq!(status.severity, super::NotificationSeverity::Error);
    assert!(status.message.chars().count() <= 80);
    for (w, h) in [(1u16, 4u16), (2, 4), (3, 4), (40, 6), (2, 3), (3, 5)] {
        let composed = app.render_frame(w, h).composed().into_owned();
        assert_eq!(composed.width(), w);
        for row in 0..h {
            assert!(frame_row_text(&composed, row).chars().count() <= usize::from(w).max(1) * 4);
        }
    }
    app.navigate_git_hunk(HunkDirection::Prev);
    app.cursor_row = 0;
    app.open_git_diff_view();
    app.navigate_git_hunk(HunkDirection::Next);
    let status = app.status_notification().expect("refusal");
    assert_eq!(status.severity, super::NotificationSeverity::Error);
    assert!(status.message.chars().count() <= 80);
    for w in [1u16, 2, 3] {
        assert_eq!(app.render_frame(w, 4).composed().width(), w);
    }
}

// traceability: untraced - R935-GIT2-05 palette rows carry the real admission state
// mutant: palette rows always enabled
#[test]
fn palette_catalog_lists_hunk_commands_with_real_admission_state() {
    let tmp = TempDirGuard::new("hunk-palette");
    let (mut app, _) = hunk_app(&tmp, "d.md", HUNK_BASE, HUNK_THREE);
    app.handle_key("ctrl+p");
    for (query, id, title) in [
        (NEXT, "git.next_hunk", "Git: Next Changed Hunk"),
        (PREV, "git.prev_hunk", "Git: Previous Changed Hunk"),
    ] {
        app.command_palette.set_query(query);
        let cmds = app.command_palette.filtered_commands();
        assert_eq!((cmds[0].id.as_str(), cmds[0].title.as_str()), (id, title));
        assert!(cmds[0].is_enabled);
        assert_eq!(cmds[0].keybinding, None);
    }
    app.handle_key("esc");
    // Revalidated at dispatch time: the overlay opens while the palette is open.
    app.handle_key("ctrl+p");
    app.command_palette.set_query(NEXT);
    app.open_git_diff_view();
    app.handle_key("enter");
    assert_eq!(caret(&app), (0, 0));
    assert!(app.notification.as_deref().unwrap().starts_with("Cannot"));
}

// ---------------------------------------------------------------------------
// `#667` read-only single-line blame (`R935-GIT2-01..06`).
// ---------------------------------------------------------------------------

use editxr_core::git::{BlameProvider, BlameRequest, BlameTooltip, BlameUnavailable};
use editxr_core::git::{LocalGitBlameProvider, BLAME_OUTPUT_CAP};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const BLAME_PALETTE_TITLE: &str = "Git: Blame Current Line";
const OID_A: &str = "1111111111111111111111111111111111111111";
const OID_B: &str = "2222222222222222222222222222222222222222";
/// Shared load-safe ceiling for waiting on the blame overlay to appear (`FB2-01`).
const BLAME_OVERLAY_APPEAR_DEADLINE: Duration = Duration::from_secs(30);
const BLAME_OVERLAY_POLL: Duration = Duration::from_millis(10);

/// Deterministic provider: records every request, optionally waits for a release signal,
/// and may sleep before returning so a short fixed wait fails while a appear-wait passes.
struct ScriptedBlame {
    calls: Arc<Mutex<Vec<BlameRequest>>>,
    reply: Mutex<Result<BlameTooltip, BlameUnavailable>>,
    gate: Mutex<Option<Receiver<()>>>,
    delay: Duration,
}

impl BlameProvider for ScriptedBlame {
    fn blame_line(&self, request: &BlameRequest) -> Result<BlameTooltip, BlameUnavailable> {
        self.calls.lock().unwrap().push(request.clone());
        if let Some(gate) = self.gate.lock().unwrap().as_ref() {
            let _ = gate.recv_timeout(Duration::from_secs(10));
        }
        if !self.delay.is_zero() {
            std::thread::sleep(self.delay);
        }
        self.reply.lock().unwrap().clone()
    }
}

fn tooltip(line: usize) -> BlameTooltip {
    BlameTooltip {
        line_number: line,
        commit_hash: OID_A.to_owned(),
        author: "Alice".to_owned(),
        author_mail: None,
        timestamp: 1_700_000_000,
        summary: "scripted summary".to_owned(),
    }
}

#[allow(clippy::type_complexity)]
fn scripted(
    reply: Result<BlameTooltip, BlameUnavailable>,
    gated: bool,
) -> (
    Arc<ScriptedBlame>,
    Arc<Mutex<Vec<BlameRequest>>>,
    Option<Sender<()>>,
) {
    scripted_with_delay(reply, gated, Duration::ZERO)
}

#[allow(clippy::type_complexity)]
fn scripted_with_delay(
    reply: Result<BlameTooltip, BlameUnavailable>,
    gated: bool,
    delay: Duration,
) -> (
    Arc<ScriptedBlame>,
    Arc<Mutex<Vec<BlameRequest>>>,
    Option<Sender<()>>,
) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = channel();
    let provider = Arc::new(ScriptedBlame {
        calls: Arc::clone(&calls),
        reply: Mutex::new(reply),
        gate: Mutex::new(gated.then_some(rx)),
        delay,
    });
    (provider, calls, gated.then_some(tx))
}

fn mock_bound_app(
    tmp: &TempDirGuard,
    content: &str,
    oid: &str,
) -> (EditorApp, MockHeadBaselineProvider, PathBuf) {
    let file_path = tmp.path.join("notes.md");
    fs::write(&file_path, content).unwrap();
    let mut app = open_test_app(&file_path);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(
        &resolved,
        HeadBaselineOutcome::Bound(HeadBaseline {
            resolved_path: resolved.clone(),
            relative_path: "notes.md".to_owned(),
            head_oid: oid.to_owned(),
            content: content.to_owned(),
        }),
    );
    app.set_head_baseline_provider(Box::new(provider.clone()));
    app.bind_git_baseline();
    (app, provider, resolved)
}

fn palette_blame(app: &mut EditorApp) {
    app.handle_key("ctrl+p");
    app.command_palette.set_query(BLAME_PALETTE_TITLE);
    let commands = app.command_palette.filtered_commands();
    assert_eq!(
        commands.len(),
        1,
        "one palette row for {BLAME_PALETTE_TITLE}"
    );
    assert_eq!(commands[0].id, "git.blame_line");
    app.handle_key("enter");
    assert!(!app.command_palette.is_open());
}

/// Polls until the query finished (pending cleared) or the appear deadline passes.
fn settle_blame(app: &mut EditorApp) {
    let deadline = Instant::now() + BLAME_OVERLAY_APPEAR_DEADLINE;
    while Instant::now() < deadline {
        app.poll_git_blame();
        if !app.is_git_blame_pending() {
            return;
        }
        std::thread::sleep(BLAME_OVERLAY_POLL);
    }
    panic!("blame query did not settle");
}

/// Waits for the blame overlay to appear by polling app state (`FB2-01`/`FB2-02`).
///
/// mutant: M1 return immediately without polling (delayed fixture fails `overlay_text`).
/// mutant: M2 omit the deadline check (never-arrives control hangs until outer timeout).
fn wait_for_blame_overlay_within(app: &mut EditorApp, test: &str, ceiling: Duration) {
    let started = Instant::now();
    let deadline = started + ceiling;
    loop {
        app.poll_git_blame();
        if app.is_git_blame_overlay_open() {
            return;
        }
        let elapsed = started.elapsed();
        assert!(
            Instant::now() < deadline,
            "{test}: blame overlay did not appear within {ceiling:?} (elapsed {elapsed:?})"
        );
        std::thread::sleep(BLAME_OVERLAY_POLL);
    }
}

fn wait_for_blame_overlay(app: &mut EditorApp, test: &str) {
    wait_for_blame_overlay_within(app, test, BLAME_OVERLAY_APPEAR_DEADLINE);
}

fn repo_state(repo: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    snapshot_tree(repo)
}

fn rev_parse(repo: &Path, rev: &str) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", rev])
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Two commits by different authors: line 2 changed by Bob in the second commit.
fn blame_repo(tmp: &TempDirGuard) -> (PathBuf, PathBuf, String, String) {
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let file = repo.join("doc.md");
    fs::write(&file, "one\ntwo\nthree\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    run_git_with_env(
        &repo,
        &[
            "commit",
            "--author=Alice <alice@example.com>",
            "-m",
            "first: add three lines",
        ],
        &[("GIT_AUTHOR_DATE", Path::new("1700000000 +0000"))],
    );
    let first = rev_parse(&repo, "HEAD");
    fs::write(&file, "one\nTWO\nthree\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    run_git_with_env(
        &repo,
        &[
            "commit",
            "--author=Bob <bob@example.com>",
            "-m",
            "second: change line two",
        ],
        &[("GIT_AUTHOR_DATE", Path::new("1700100000 +0000"))],
    );
    let second = rev_parse(&repo, "HEAD");
    (repo, file, first, second)
}

fn overlay_text(app: &mut EditorApp, test: &str) -> String {
    wait_for_blame_overlay(app, test);
    app.git_blame_overlay_lines()
        .expect("blame overlay open")
        .join("\n")
}

// traceability: untraced - R935-GIT2-01 R935-GIT2-06 palette route to real pinned local blame names the right commit, author and summary per line with zero repository change
#[test]
fn palette_blame_attributes_each_committed_line_in_a_real_repository() {
    let tmp = TempDirGuard::new("blame-two-commits");
    let (repo, file, first, second) = blame_repo(&tmp);
    let mut app = open_test_app(&file);
    app.bind_git_baseline();
    let before_repo = repo_state(&repo);
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();

    let expected = [
        (
            &first,
            "Alice",
            "first: add three lines",
            "2023-11-14 22:13:20 UTC",
        ),
        (
            &second,
            "Bob",
            "second: change line two",
            "2023-11-16 02:00:00 UTC",
        ),
        (
            &first,
            "Alice",
            "first: add three lines",
            "2023-11-14 22:13:20 UTC",
        ),
    ];
    for (row, (oid, author, summary, when)) in expected.iter().enumerate() {
        app.cursor_row = row;
        palette_blame(&mut app);
        let text = overlay_text(
            &mut app,
            "palette_blame_attributes_each_committed_line_in_a_real_repository",
        );
        assert!(app.is_git_blame_overlay_open(), "line {} overlay", row + 1);
        assert!(app.modal_owns_input());
        assert!(text.contains(&format!("line {}", row + 1)), "{text}");
        assert!(text.contains(&format!("Commit: {oid}")), "{text}");
        assert!(text.contains(&format!("Author: {author}")), "{text}");
        assert!(text.contains(&format!("Summary: {summary}")), "{text}");
        assert!(text.contains(when), "{text}");
        app.handle_key("esc");
        assert!(!app.is_git_blame_overlay_open());
    }
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    let after_repo = repo_state(&repo);
    assert!(
        git_tree_drift(&before_repo, &after_repo).is_empty(),
        "blame changed the repository: {:?}",
        git_tree_drift(&before_repo, &after_repo)
    );
}

// traceability: untraced - R935-GIT2-06 the query is pinned to the bound OID, never a moving HEAD
// mutant: replace the bound head_oid in the request with the literal HEAD
#[test]
fn blame_is_pinned_to_the_bound_oid_not_the_moving_head() {
    let tmp = TempDirGuard::new("blame-pinned");
    let (repo, file, first, second) = blame_repo(&tmp);
    let mut app = open_test_app(&file);
    app.bind_git_baseline();
    // HEAD moves after the baseline was bound: line 1 is rewritten in a third commit
    // while the open buffer (and the bound baseline) still hold the second commit.
    fs::write(&file, "ONE\nTWO\nthree\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    run_git(&repo, &["commit", "-m", "third: rewrite line one"]);
    assert_ne!(rev_parse(&repo, "HEAD"), second);
    // Bound oid is still the second commit; line 1 must still blame to the first commit.
    app.cursor_row = 0;
    palette_blame(&mut app);
    let text = overlay_text(
        &mut app,
        "blame_is_pinned_to_the_bound_oid_not_the_moving_head",
    );
    assert!(text.contains(&format!("Commit: {first}")), "{text}");
}

// traceability: untraced - R935-GIT2-01 request fields: full bound oid, worktree-relative path, 1-based cursor line
#[test]
fn request_carries_bound_oid_relative_path_and_one_based_line() {
    let tmp = TempDirGuard::new("blame-request");
    let (mut app, _p, resolved) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (provider, calls, _) = scripted(Ok(tooltip(2)), false);
    app.set_blame_provider(provider);
    app.cursor_row = 1;
    palette_blame(&mut app);
    wait_for_blame_overlay(
        &mut app,
        "request_carries_bound_oid_relative_path_and_one_based_line",
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].head_oid, OID_A);
    assert_eq!(calls[0].relative_path, "notes.md");
    assert_eq!(calls[0].line, 2);
    assert_eq!(calls[0].worktree_root, resolved.parent().unwrap());
    assert!(app.is_git_blame_overlay_open());
}

// traceability: untraced - R935-GIT2-02 unavailable cases never launch a query and never invent attribution
// mutant: drop the clean-buffer guard so a modified buffer still queries
#[test]
fn unavailable_cases_show_a_deterministic_notice_and_run_no_query() {
    // Modified buffer.
    let tmp = TempDirGuard::new("blame-unavailable");
    let (mut app, provider, resolved) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, calls, _) = scripted(Ok(tooltip(1)), false);
    app.set_blame_provider(blame);
    app.handle_key("!");
    let rev = app.editor_state.document.revision();
    palette_blame(&mut app);
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: buffer differs from HEAD")
    );
    assert_eq!(app.editor_state.document.revision(), rev);
    assert!(!app.is_git_blame_overlay_open());
    // Undo back to clean, then move past the last committed line.
    app.handle_key("ctrl+z");
    app.cursor_row = 3;
    palette_blame(&mut app);
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: cursor line is not a committed line")
    );
    // Untracked, unborn, outside a repository.
    for (outcome, notice) in [
        (
            HeadBaselineOutcome::Untracked {
                resolved_path: resolved.clone(),
                head_oid: OID_A.to_owned(),
            },
            "Blame unavailable: file is untracked in HEAD",
        ),
        (
            HeadBaselineOutcome::UnbornHead {
                resolved_path: resolved.clone(),
            },
            "Blame unavailable: repository HEAD is unborn",
        ),
        (
            HeadBaselineOutcome::NoRepository,
            "Blame unavailable: file is outside a Git repository",
        ),
    ] {
        provider.insert(&resolved, outcome);
        app.bind_git_baseline();
        app.cursor_row = 0;
        palette_blame(&mut app);
        assert_eq!(app.notification.as_deref(), Some(notice));
    }
    assert!(calls.lock().unwrap().is_empty(), "no blame query may run");
    assert!(!app.is_git_blame_overlay_open());
}

// traceability: untraced - R935-GIT2-03 a delayed result cannot follow another revision, line, document or HEAD
// mutant: ignore the returned context and show whatever result arrives
#[test]
fn delayed_results_are_discarded_when_context_changes() {
    for variant in ["edit", "cursor", "head", "document"] {
        let tmp = TempDirGuard::new("blame-stale");
        let (mut app, provider, resolved) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
        let (blame, calls, release) = scripted(Ok(tooltip(1)), true);
        app.set_blame_provider(blame);
        app.cursor_row = 0;
        palette_blame(&mut app);
        assert!(app.is_git_blame_pending());
        match variant {
            "edit" => app.handle_key("!"),
            "cursor" => app.handle_key("down"),
            "head" => {
                provider.insert(
                    &resolved,
                    HeadBaselineOutcome::Bound(HeadBaseline {
                        resolved_path: resolved.clone(),
                        relative_path: "notes.md".to_owned(),
                        head_oid: OID_B.to_owned(),
                        content: "a\nb\nc\n".to_owned(),
                    }),
                );
                app.bind_git_baseline();
            }
            _ => {
                let key = app.editor_state.document_key.as_mut().unwrap();
                key.open_generation += 1;
            }
        }
        release.unwrap().send(()).unwrap();
        settle_blame(&mut app);
        assert!(
            !app.is_git_blame_overlay_open(),
            "{variant}: stale overlay shown"
        );
        assert_eq!(
            app.notification.as_deref(),
            Some("Stale blame discarded"),
            "{variant}"
        );
        assert_eq!(calls.lock().unwrap().len(), 1, "{variant}");
    }
}

// traceability: untraced - R935-GIT2-03 a result whose line differs from the request is never attributed to the cursor line
#[test]
fn provider_result_for_another_line_is_refused() {
    let tmp = TempDirGuard::new("blame-wrong-line");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, _) = scripted(Ok(tooltip(3)), false);
    app.set_blame_provider(blame);
    app.cursor_row = 0;
    palette_blame(&mut app);
    settle_blame(&mut app);
    assert!(!app.is_git_blame_overlay_open());
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: malformed Git output")
    );
}

// traceability: untraced - R935-GIT2-05 overlay keys scroll or dismiss only the overlay and swallow every document-mutating key
#[test]
fn blame_overlay_is_not_an_editing_surface() {
    let tmp = TempDirGuard::new("blame-overlay-keys");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, _) = scripted(Ok(tooltip(1)), false);
    app.set_blame_provider(blame);
    app.cursor_row = 0;
    palette_blame(&mut app);
    wait_for_blame_overlay(&mut app, "blame_overlay_is_not_an_editing_surface");
    assert!(app.is_git_blame_overlay_open());
    let bytes = app.document_bytes();
    let rev = app.editor_state.document.revision();
    let saved = app.editor_state.document.saved_revision();
    let cursor = (app.cursor_row, app.cursor_col);
    let undo = app.editor_state.document.history().applied().len();
    let redo = app.editor_state.document.history().redoable().len();
    for key in [
        "x",
        "space",
        "enter",
        "backspace",
        "delete",
        "ctrl+z",
        "ctrl+y",
        "ctrl+shift+z",
        "down",
        "ctrl+d",
        "ctrl+s",
    ] {
        app.handle_key(key);
        assert!(
            app.is_git_blame_overlay_open(),
            "{key} must not close the overlay"
        );
        assert!(
            !app.is_git_diff_view_open(),
            "{key} must not open the diff view"
        );
    }
    assert_eq!(app.document_bytes(), bytes);
    app.handle_key("esc");
    assert!(!app.is_git_blame_overlay_open());
    assert_eq!(app.document_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.saved_revision(), saved);
    assert_eq!((app.cursor_row, app.cursor_col), cursor);
    assert_eq!(app.editor_state.document.history().applied().len(), undo);
    assert_eq!(app.editor_state.document.history().redoable().len(), redo);
}

// traceability: untraced - R935-GIT2-05 cancellation, failure, overflow and timeout leave the document untouched and editing responsive
#[test]
fn failed_queries_leave_document_unchanged_and_editing_responsive() {
    for (failure, notice) in [
        (
            BlameUnavailable::Timeout,
            "Blame unavailable: query timed out",
        ),
        (
            BlameUnavailable::Overflow,
            "Blame unavailable: query output too large",
        ),
        (
            BlameUnavailable::Malformed,
            "Blame unavailable: malformed Git output",
        ),
        (
            BlameUnavailable::Failed,
            "Blame unavailable: Git query failed",
        ),
    ] {
        let tmp = TempDirGuard::new("blame-failure");
        let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
        let (blame, _calls, _) = scripted(Err(failure), false);
        app.set_blame_provider(blame);
        let bytes = app.document_bytes();
        let rev = app.editor_state.document.revision();
        palette_blame(&mut app);
        settle_blame(&mut app);
        assert_eq!(app.notification.as_deref(), Some(notice));
        assert!(!app.is_git_blame_overlay_open());
        assert_eq!(app.document_bytes(), bytes);
        assert_eq!(app.editor_state.document.revision(), rev);
        app.handle_key("z");
        assert_ne!(app.document_bytes(), bytes, "editing stays responsive");
    }
}

// traceability: untraced - R935-GIT2-01 R935-GIT2-06 only one outstanding query; a second invocation never spawns another
#[test]
fn only_one_blame_query_is_outstanding() {
    let tmp = TempDirGuard::new("blame-one-outstanding");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, calls, release) = scripted(Ok(tooltip(1)), true);
    app.set_blame_provider(blame);
    palette_blame(&mut app);
    palette_blame(&mut app);
    assert_eq!(app.notification.as_deref(), Some("Blame already running"));
    release.unwrap().send(()).unwrap();
    settle_blame(&mut app);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

// traceability: untraced - R935-GIT2-06 real provider enforces the output cap and the deadline and reports unavailable
#[test]
fn real_provider_caps_output_and_deadline_report_unavailable() {
    let tmp = TempDirGuard::new("blame-real-limits");
    let (_repo, file, _first, _second) = blame_repo(&tmp);
    for (provider, notice) in [
        (
            LocalGitBlameProvider {
                output_cap: 10,
                deadline: Duration::from_secs(2),
            },
            "Blame unavailable: query output too large",
        ),
        (
            LocalGitBlameProvider {
                output_cap: BLAME_OUTPUT_CAP,
                deadline: Duration::ZERO,
            },
            "Blame unavailable: query timed out",
        ),
    ] {
        let mut app = open_test_app(&file);
        app.bind_git_baseline();
        app.set_blame_provider(Arc::new(provider));
        let bytes = app.document_bytes();
        palette_blame(&mut app);
        settle_blame(&mut app);
        assert_eq!(app.notification.as_deref(), Some(notice));
        assert_eq!(app.document_bytes(), bytes);
    }
}

// traceability: untraced - R935-GIT2-06 linked worktrees and leading-dash file names are passed literally and blame correctly
#[test]
fn blame_works_in_a_linked_worktree_and_for_a_leading_dash_filename() {
    let tmp = TempDirGuard::new("blame-linked-dash");
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("-n.md"), "dash one\ndash two\n").unwrap();
    run_git(&repo, &["add", "--", "-n.md"]);
    run_git(&repo, &["commit", "-m", "dash commit"]);
    let head = rev_parse(&repo, "HEAD");
    let linked = tmp.path.join("linked");
    run_git(
        &repo,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    );
    let before = repo_state(&repo);
    for root in [&repo, &linked] {
        let mut app = open_test_app(&root.join("-n.md"));
        app.bind_git_baseline();
        app.cursor_row = 1;
        palette_blame(&mut app);
        let text = overlay_text(
            &mut app,
            "blame_works_in_a_linked_worktree_and_for_a_leading_dash_filename",
        );
        assert!(text.contains(&format!("Commit: {head}")), "{text}");
        assert!(text.contains("Summary: dash commit"), "{text}");
    }
    assert!(git_tree_drift(&before, &repo_state(&repo)).is_empty());
}

#[cfg(unix)]
fn canary_script(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    let marker = dir.join(format!("{name}.ran"));
    let script = dir.join(format!("{name}.sh"));
    stub_writer::write_executable_stub(
        &script,
        format!("#!/bin/sh\ntouch '{}'\ncat\n", marker.display()),
    )
    .unwrap();
    (script, marker)
}

// traceability: untraced - R935-GIT2-06 text-conversion, ssh and fsmonitor canaries in private config never execute
// mutant: drop the textconv preflight or the fixed core.fsmonitor/core.sshCommand overrides
#[cfg(unix)]
#[test]
fn network_and_conversion_canaries_stay_unexecuted() {
    let tmp = TempDirGuard::new("blame-canaries");
    let (repo, file, _first, second) = blame_repo(&tmp);
    let (textconv, textconv_marker) = canary_script(&tmp.path, "textconv");
    let (ssh, ssh_marker) = canary_script(&tmp.path, "ssh");
    let (fsmonitor, fsmonitor_marker) = canary_script(&tmp.path, "fsmonitor");

    // Config with only ssh and fsmonitor canaries: blame still succeeds, canaries do not run.
    run_git(&repo, &["config", "core.sshCommand", ssh.to_str().unwrap()]);
    run_git(
        &repo,
        &["config", "core.fsmonitor", fsmonitor.to_str().unwrap()],
    );
    let mut app = open_test_app(&file);
    app.bind_git_baseline();
    app.cursor_row = 1;
    palette_blame(&mut app);
    assert!(
        overlay_text(&mut app, "network_and_conversion_canaries_stay_unexecuted",)
            .contains(&format!("Commit: {second}"))
    );
    app.handle_key("esc");

    // A textconv driver on the path: unavailable, never a weaker retry, helper not run.
    run_git(
        &repo,
        &["config", "diff.canary.textconv", textconv.to_str().unwrap()],
    );
    fs::write(
        repo.join(".git").join("info").join("attributes"),
        "*.md diff=canary\n",
    )
    .unwrap();
    palette_blame(&mut app);
    settle_blame(&mut app);
    assert_eq!(
        app.notification.as_deref(),
        Some("Blame unavailable: read-only Git boundary not enforceable")
    );
    assert!(!app.is_git_blame_overlay_open());
    for marker in [&textconv_marker, &ssh_marker, &fsmonitor_marker] {
        assert!(!marker.exists(), "canary ran: {}", marker.display());
    }
}

// traceability: untraced - test-only coverage of #253 reviewer residual R1; no new product feature contract (EX-253)
// mutant: drop the overlay_arrival_blocked guard in poll_git_blame
// Keep every explicit reviewer matrix row in one function for readable table-driven evidence.
#[allow(clippy::too_many_lines)]
#[test]
fn blame_result_arriving_under_a_modal_is_dropped_and_the_modal_keeps_its_keys() {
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
        let tmp = TempDirGuard::new("blame-under-modal");
        let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
        let (blame, _calls, release) = scripted(Ok(tooltip(1)), true);
        app.set_blame_provider(blame);
        palette_blame(&mut app);
        open(&mut app);
        assert!(is_open(&app), "{name}: blocker fixture did not open");
        assert!(app.modal_owns_input(), "{name}");
        release.unwrap().send(()).unwrap();
        settle_blame(&mut app);
        assert!(
            !app.is_git_blame_overlay_open(),
            "{name}: blame drawn over the modal"
        );
        assert!(is_open(&app), "{name}: blocker closed when result arrived");
        assert_eq!(
            app.notification.as_deref(),
            Some("Blame result discarded: another dialog is open"),
            "{name}"
        );
        app.handle_key("esc");
        assert!(
            !is_open(&app),
            "{name}: Escape did not reach visible blocker"
        );
    }
    // The palette keeps its keys after the drop.
    let tmp = TempDirGuard::new("blame-under-palette-keys");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, release) = scripted(Ok(tooltip(1)), true);
    app.set_blame_provider(blame);
    palette_blame(&mut app);
    app.handle_key("ctrl+p");
    release.unwrap().send(()).unwrap();
    settle_blame(&mut app);
    app.handle_key("q");
    assert_eq!(app.command_palette.query(), "q");

    // Control: with no modal blocker, a completed blame result opens its card.
    let tmp = TempDirGuard::new("blame-unblocked-control");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, release) = scripted(Ok(tooltip(1)), true);
    app.set_blame_provider(blame);
    palette_blame(&mut app);
    release.unwrap().send(()).unwrap();
    wait_for_blame_overlay(
        &mut app,
        "blame_result_arriving_under_a_modal_is_dropped_and_the_modal_keeps_its_keys control",
    );
    assert!(app.is_git_blame_overlay_open());
}

// traceability: untraced - FB2-01 delayed scripted blame still opens the overlay under the appear wait (EX-662)
// mutant: M1 wait_for_blame_overlay returns immediately (this delayed case fails)
#[test]
fn fb2_01_delayed_blame_still_opens_overlay_within_deadline() {
    let tmp = TempDirGuard::new("fb2-delayed");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, _) = scripted_with_delay(Ok(tooltip(1)), false, Duration::from_millis(200));
    app.set_blame_provider(blame);
    app.cursor_row = 0;
    palette_blame(&mut app);
    wait_for_blame_overlay(
        &mut app,
        "fb2_01_delayed_blame_still_opens_overlay_within_deadline",
    );
    assert!(app.is_git_blame_overlay_open());
    let text = app
        .git_blame_overlay_lines()
        .expect("blame overlay open")
        .join("\n");
    assert!(text.contains(&format!("Commit: {OID_A}")), "{text}");
}

// traceability: untraced - FB2-02 never-arriving blame names the elapsed wait (EX-662)
// mutant: M2 drop the deadline check in wait_for_blame_overlay_within (this control hangs)
#[test]
fn fb2_02_never_arriving_blame_names_deadline_elapsed() {
    let tmp = TempDirGuard::new("fb2-never");
    let (mut app, _p, _r) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    let (blame, _calls, _release) = scripted(Ok(tooltip(1)), true);
    app.set_blame_provider(blame);
    app.cursor_row = 0;
    palette_blame(&mut app);
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_blame_overlay_within(
            &mut app,
            "fb2_02_never_arriving_blame_names_deadline_elapsed",
            Duration::from_millis(150),
        );
    }))
    .expect_err("never-arriving blame must panic with the named deadline");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(
        msg.contains("fb2_02_never_arriving_blame_names_deadline_elapsed"),
        "missing test name in panic: {msg}"
    );
    assert!(
        msg.contains("blame overlay did not appear within"),
        "missing appear wording: {msg}"
    );
    assert!(msg.contains("elapsed"), "missing elapsed wording: {msg}");
}

// ===== AUD-GIT regression tests (aud-git-fixes) =====

fn aud_repo(tmp: &TempDirGuard) -> (PathBuf, PathBuf) {
    let repo = tmp.path.join("repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-b", "main"]);
    let file = repo.join("doc.md");
    fs::write(&file, "alpha\nbeta\n").unwrap();
    run_git(&repo, &["add", "doc.md"]);
    run_git(&repo, &["commit", "-m", "initial"]);
    (repo, file)
}

// AUD-GIT-01: the periodic index query runs a repository-configured clean filter.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn audit_index_status_never_runs_repo_clean_filter() {
    let tmp = TempDirGuard::new("aud-filter");
    let (repo, file) = aud_repo(&tmp);
    let (script, marker) = canary_script(&tmp.path, "cleanfilter");
    run_git(
        &repo,
        &["config", "filter.canary.clean", script.to_str().unwrap()],
    );
    fs::write(repo.join(".git/info/attributes"), "*.md filter=canary\n").unwrap();
    // Same size, new mtime: git must compare content, which runs the clean filter.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(&file, "alpha\nbeta\n").unwrap();
    let _ = crate::git_refresh::query_index_status(&file);
    assert!(
        !marker.exists(),
        "git status executed repo-config clean filter {}",
        marker.display()
    );
}

// Negative result: .git is byte- and mtime-identical across every read-only invocation,
// starting from a stale-stat index (the case where plain git refreshes the index).
fn aud_snapshot_with_mtime(root: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Option<SystemTime>)> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, (Vec<u8>, Option<SystemTime>)>) {
        let Ok(entries) = fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            if meta.is_dir() {
                out.insert(rel, (Vec::new(), meta.modified().ok()));
                walk(base, &path, out);
            } else {
                out.insert(
                    rel,
                    (fs::read(&path).unwrap_or_default(), meta.modified().ok()),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[test]
fn audit_dot_git_untouched_by_every_invocation_with_stale_index() {
    use editxr_core::git::{BlameProvider, BlameRequest, LocalGitBlameProvider};
    let tmp = TempDirGuard::new("aud-bytes");
    let (repo, file) = aud_repo(&tmp);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(&file, "alpha\nbeta\n").unwrap(); // stat-dirty, content-clean
    fs::write(repo.join("untracked.md"), "u\n").unwrap();
    let before = aud_snapshot_with_mtime(&repo.join(".git"));
    let _ = editxr_core::git::load_head_baseline(&file);
    let _ = editxr_core::git::inspect_repository(&file);
    let _ = crate::git_refresh::query_index_status(&file);
    let _ = crate::git_refresh::query_index_status(&repo.join("untracked.md"));
    let head = rev_parse(&repo, "HEAD");
    let _ = LocalGitBlameProvider::default().blame_line(&BlameRequest {
        worktree_root: repo.canonicalize().unwrap(),
        relative_path: "doc.md".into(),
        head_oid: head,
        line: 1,
    });
    let mut app = open_test_app(&file);
    app.bind_git_baseline();
    app.cursor_row = 1;
    palette_blame(&mut app);
    settle_blame(&mut app);
    let after = aud_snapshot_with_mtime(&repo.join(".git"));
    let drift: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|k| before.get(*k) != after.get(*k))
        .collect();
    assert!(drift.is_empty(), ".git drift: {drift:?}");
}

// AUD-GIT-02: a repository created with --separate-git-dir has no commondir file; the
// fallback guesses common_git_dir = grandparent of the gitdir and the feature silently dies.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[test]
fn audit_separate_git_dir_repo_still_gets_head_baseline() {
    let tmp = TempDirGuard::new("aud-sepgit");
    let work = tmp.path.join("work");
    let sep = tmp.path.join("store").join("repo.git");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(sep.parent().unwrap()).unwrap();
    run_git(
        &work,
        &[
            "init",
            "-b",
            "main",
            "--separate-git-dir",
            sep.to_str().unwrap(),
        ],
    );
    let file = work.join("doc.md");
    fs::write(&file, "alpha\n").unwrap();
    run_git(&work, &["add", "doc.md"]);
    run_git(&work, &["commit", "-m", "initial"]);
    let outcome = editxr_core::git::load_head_baseline(&file);
    assert!(
        matches!(outcome, HeadBaselineOutcome::Bound(_)),
        "separate-git-dir repo must bind HEAD, got {outcome:?}"
    );
}

// AUD-GIT-03: a git that stalls (here: a config include that is a FIFO) never blocks the input thread.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn audit_drain_git_refresh_does_not_block_ui_thread_on_slow_git() {
    // The stalled baseline read (the real git behind a FIFO include) must run on the baseline
    // worker, never on the input thread. That is an EVENT, not a duration: the provider records the
    // thread it runs on, so the proof holds however slowly or quickly the host schedules the input
    // thread, and an inline read on the input thread cannot pass whatever its git deadline is.
    struct Recorder(Arc<Mutex<Vec<std::thread::ThreadId>>>);
    impl editxr_core::git::HeadBaselineProvider for Recorder {
        fn load_head_baseline(&self, path: &Path) -> HeadBaselineOutcome {
            self.0.lock().unwrap().push(std::thread::current().id());
            editxr_core::git::HeadBaselineProvider::load_head_baseline(
                &editxr_core::git::LocalGitHeadProvider,
                path,
            )
        }
    }
    let tmp = TempDirGuard::new("aud-ui");
    let (repo, file) = aud_repo(&tmp);
    let mut app = open_test_app(&file);
    let fifo = repo.join("stall.fifo");
    aud_fifo(&fifo);
    aud_append_raw(
        &repo.join(".git/config"),
        format!("[include]\n\tpath = {}\n", fifo.display()).as_bytes(),
    );
    let calls = Arc::new(Mutex::new(Vec::new()));
    app.set_head_baseline_provider(Box::new(Recorder(Arc::clone(&calls))));
    let me = std::thread::current().id();
    // Completion wait with a generous stall ceiling (the shared 30 s helper pattern).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut t = std::time::Instant::now();
    while calls.lock().unwrap().is_empty() {
        t += std::time::Duration::from_millis(1500);
        app.drain_git_refresh(t);
        app.refresh_git_status();
        assert!(
            std::time::Instant::now() < deadline,
            "no baseline read was started for the stalled repository"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    aud_release_fifo(&fifo);
    let ids = calls.lock().unwrap().clone();
    assert!(
        ids.iter().all(|id| *id != me),
        "a baseline read for a stalled git ran on the input thread"
    );
}

// AUD-GIT-01 (A7): a same-size edit with an in-tree .gitattributes filter still gets a status, and the
// filter never runs. Without --attr-source the clean filter would run and create the marker.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_index_status_still_works_with_a_filter_configured() {
    let tmp = TempDirGuard::new("aud-filter-ok");
    let (repo, file) = aud_repo(&tmp);
    let (script, marker) = canary_script(&tmp.path, "cleanfilter-ok");
    run_git(
        &repo,
        &["config", "filter.canary.clean", script.to_str().unwrap()],
    );
    fs::write(repo.join(".gitattributes"), "*.md filter=canary\n").unwrap();
    aud_dirty(&file);
    assert_eq!(
        crate::git_refresh::query_index_status(&file),
        Ok("unstaged")
    );
    assert!(!marker.exists(), "filter ran: {}", marker.display());
}

#[cfg(unix)]
fn aud_dirty(file: &Path) {
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // Same size as the committed content: only a content comparison (the clean filter) can tell.
    fs::write(file, "alpha\nbetb\n").unwrap();
}

#[cfg(unix)]
fn aud_append_raw(path: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

// AUD-GIT-01 (A1): a non-UTF-8 filter name cannot be selected by any attribute.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_non_utf8_filter_name_never_runs() {
    for (label, in_info) in [("gitattributes", false), ("info", true)] {
        let tmp = TempDirGuard::new("aud-nonutf8");
        let (repo, file) = aud_repo(&tmp);
        let (script, marker) = canary_script(&tmp.path, "nonutf8");
        let mut cfg = b"[filter \"\xff\"]\n\tclean = ".to_vec();
        cfg.extend_from_slice(script.to_str().unwrap().as_bytes());
        cfg.push(b'\n');
        aud_append_raw(&repo.join(".git/config"), &cfg);
        let target = if in_info {
            repo.join(".git/info/attributes")
        } else {
            repo.join(".gitattributes")
        };
        fs::write(target, b"*.md filter=\xff\n").unwrap();
        aud_dirty(&file);
        let _ = crate::git_refresh::query_index_status(&file);
        assert!(!marker.exists(), "{label}: filter ran");
    }
}

// AUD-GIT-01 (A2): a filter name containing '=' cannot be selected by any attribute.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_equals_in_filter_name_never_runs() {
    for (label, in_info) in [("gitattributes", false), ("info", true)] {
        let tmp = TempDirGuard::new("aud-equals");
        let (repo, file) = aud_repo(&tmp);
        let (script, marker) = canary_script(&tmp.path, "equals");
        aud_append_raw(
            &repo.join(".git/config"),
            format!("[filter \"a=b\"]\n\tclean = {}\n", script.display()).as_bytes(),
        );
        let target = if in_info {
            repo.join(".git/info/attributes")
        } else {
            repo.join(".gitattributes")
        };
        fs::write(target, "*.md filter=a=b\n").unwrap();
        aud_dirty(&file);
        let _ = crate::git_refresh::query_index_status(&file);
        assert!(!marker.exists(), "{label}: filter ran");
    }
}

#[cfg(unix)]
fn aud_fifo(path: &Path) {
    assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
}

#[cfg(unix)]
fn aud_release_fifo(path: &Path) {
    // A reader blocked in open(O_RDONLY) is released by one writer open and close.
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = fs::OpenOptions::new().write(true).open(&path);
    });
}

/// Runs the index query with a short budget in a thread and asserts it returns well inside 4 s.
#[cfg(unix)]
fn aud_query_returns_promptly(file: &Path, fifo: &Path) {
    let (tx, rx) = std::sync::mpsc::channel();
    let file = file.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(crate::git_refresh::query_index_status_within(
            &file,
            std::time::Duration::from_millis(300),
        ));
    });
    let got = rx.recv_timeout(std::time::Duration::from_secs(4));
    aud_release_fifo(fifo);
    assert!(got.is_ok(), "query was wedged by a FIFO");
}

// AUD-GIT-01 (A3): a repository-controlled FIFO cannot wedge the status child.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_fifo_excludes_file_does_not_wedge_status() {
    let tmp = TempDirGuard::new("aud-fifo-ex");
    let (repo, file) = aud_repo(&tmp);
    let fifo = tmp.path.join("excl.fifo");
    aud_fifo(&fifo);
    run_git(
        &repo,
        &["config", "core.excludesFile", fifo.to_str().unwrap()],
    );
    aud_query_returns_promptly(&file, &fifo);
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_fifo_attributes_file_does_not_wedge_status() {
    let tmp = TempDirGuard::new("aud-fifo-attr");
    let (repo, file) = aud_repo(&tmp);
    let fifo = tmp.path.join("attr.fifo");
    aud_fifo(&fifo);
    run_git(
        &repo,
        &["config", "core.attributesFile", fifo.to_str().unwrap()],
    );
    aud_query_returns_promptly(&file, &fifo);
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_fifo_gitattributes_does_not_wedge_status() {
    let tmp = TempDirGuard::new("aud-fifo-gattr");
    let (repo, file) = aud_repo(&tmp);
    let fifo = repo.join(".gitattributes");
    aud_fifo(&fifo);
    aud_query_returns_promptly(&file, &fifo);
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_fifo_info_attributes_does_not_wedge_status() {
    let tmp = TempDirGuard::new("aud-fifo-info");
    let (repo, file) = aud_repo(&tmp);
    let fifo = repo.join(".git/info/attributes");
    fs::create_dir_all(fifo.parent().unwrap()).unwrap();
    aud_fifo(&fifo);
    aud_query_returns_promptly(&file, &fifo);
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_01_fifo_index_does_not_wedge_status() {
    let tmp = TempDirGuard::new("aud-fifo-index");
    let (repo, file) = aud_repo(&tmp);
    let index = repo.join(".git/index");
    fs::remove_file(&index).unwrap();
    aud_fifo(&index);
    aud_query_returns_promptly(&file, &index);
}

// AUD-GIT-05 (A5): a FIFO .git/HEAD neither hangs the baseline load nor application startup.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_05_fifo_head_does_not_block_baseline_load_or_startup() {
    let tmp = TempDirGuard::new("aud-fifo-head");
    let (repo, file) = aud_repo(&tmp);
    let head = repo.join(".git/HEAD");
    fs::remove_file(&head).unwrap();
    aud_fifo(&head);
    let (tx, rx) = std::sync::mpsc::channel();
    let f = file.clone();
    std::thread::spawn(move || {
        let outcome =
            editxr_core::git::load_head_baseline_within(&f, std::time::Duration::from_millis(200));
        let app = open_test_app(&f);
        drop(app);
        let _ = tx.send(outcome);
    });
    let got = rx.recv_timeout(std::time::Duration::from_secs(4));
    aud_release_fifo(&head);
    assert!(got.is_ok(), "FIFO HEAD blocked the load or startup");
}

// AUD-GIT-05 (A5): the baseline after a save loads on the worker, not on the input thread.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[cfg(unix)]
#[test]
fn aud_git_05_save_baseline_loads_off_the_input_thread() {
    struct Recorder(Arc<Mutex<Vec<std::thread::ThreadId>>>);
    impl editxr_core::git::HeadBaselineProvider for Recorder {
        fn load_head_baseline(&self, _path: &Path) -> HeadBaselineOutcome {
            self.0.lock().unwrap().push(std::thread::current().id());
            HeadBaselineOutcome::NoRepository
        }
    }
    let tmp = TempDirGuard::new("aud-save-thread");
    let (_repo, file) = aud_repo(&tmp);
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut app = open_test_app(&file);
    app.set_head_baseline_provider(Box::new(Recorder(Arc::clone(&calls))));
    app.refresh_git_status();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while calls.lock().unwrap().is_empty() {
        app.drain_git_refresh(std::time::Instant::now());
        assert!(std::time::Instant::now() < deadline, "no reload happened");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let me = std::thread::current().id();
    assert!(calls.lock().unwrap().iter().all(|id| *id != me));
}

// AUD-GIT-06 (A6): an empty PATH entry must not run the repository's own ./git.
// Holds ProcessEnvLock for its whole body so PATH/cwd edits are serialised and restored on drop.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
// mutant: remove `.filter(|dir| dir.is_absolute())` in `crates/editxr-core/src/git/mod.rs` `git_program()` so an empty PATH entry runs `./git`.
#[cfg(unix)]
#[test]
fn aud_git_06_alone_empty_path_component_never_runs_repo_git() {
    let mut env_lock = editxr_testkit::ProcessEnvLock::acquire();
    let tmp = TempDirGuard::new("aud-path");
    let (repo, file) = aud_repo(&tmp);
    let marker = tmp.path.join("aud-path.ran");
    let evil = repo.join("git");
    stub_writer::write_executable_stub(
        &evil,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    let old = std::env::var("PATH").unwrap();
    // The empty entry means "the current directory": make that the repository.
    env_lock.set_current_dir(&repo).unwrap();
    env_lock.set_var("PATH", format!(":{old}"));
    let _ = crate::git_refresh::query_index_status(&file);
    assert!(!marker.exists(), "the worktree ./git ran");
}

// A4 (option b): any include.path or includeIf in the repository config fails the probe and status closed,
// so git can never be steered into reading a device or FIFO through an include.
// traceability: untraced - #662 A4 include refusal
#[cfg(unix)]
#[test]
fn aud_git_04_include_path_to_a_regular_file_makes_status_unavailable() {
    let tmp = TempDirGuard::new("aud-include-file");
    let (repo, file) = aud_repo(&tmp);
    let extra = tmp.path.join("extra.cfg");
    fs::write(&extra, "[user]\n\tname = x\n").unwrap();
    aud_append_raw(
        &repo.join(".git/config"),
        format!("[include]\n\tpath = {}\n", extra.display()).as_bytes(),
    );
    aud_dirty(&file);
    assert_eq!(crate::git_refresh::query_index_status(&file), Err(()));
}

// traceability: untraced - #662 A4 includeIf refusal
#[cfg(unix)]
#[test]
fn aud_git_04_include_if_makes_status_unavailable() {
    let tmp = TempDirGuard::new("aud-includeif");
    let (repo, file) = aud_repo(&tmp);
    let extra = tmp.path.join("extra.cfg");
    fs::write(&extra, "[user]\n\tname = x\n").unwrap();
    aud_append_raw(
        &repo.join(".git/config"),
        format!(
            "[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            tmp.path.display(),
            extra.display()
        )
        .as_bytes(),
    );
    assert_eq!(crate::git_refresh::query_index_status(&file), Err(()));
}

// traceability: untraced - #662 A4 FIFO include returns promptly
#[cfg(unix)]
#[test]
fn aud_git_04_fifo_include_returns_unavailable_promptly() {
    let tmp = TempDirGuard::new("aud-include-fifo");
    let (repo, file) = aud_repo(&tmp);
    let fifo = tmp.path.join("inc.fifo");
    aud_fifo(&fifo);
    aud_append_raw(
        &repo.join(".git/config"),
        format!("[include]\n\tpath = {}\n", fifo.display()).as_bytes(),
    );
    let started = std::time::Instant::now();
    let result =
        crate::git_refresh::query_index_status_within(&file, std::time::Duration::from_millis(300));
    aud_release_fifo(&fifo);
    assert_eq!(result, Err(()));
    assert!(started.elapsed() < std::time::Duration::from_secs(120));
}

// traceability: untraced - PV-GITSUM-04 postv1 #662 real overlay route and source-state preservation, outside v1 manifest
#[test]
fn pv_gitsum_overlay_renders_exact_summary_without_editing_or_rebinding() {
    let tmp = TempDirGuard::new("pv-gitsum-overlay");
    let (mut app, resolved) = hunk_app(&tmp, "summary.md", "old\nkeep\n", "new界🙂\nkeep\nextra\n");
    // A dirty buffer with both undo and redo history must remain untouched by the overlay.
    app.handle_key("!");
    app.handle_key("?");
    app.handle_key("ctrl+z");
    app.handle_key("shift+right");
    let state = |app: &EditorApp| {
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            (app.cursor_row, app.cursor_col),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.editor_state.document.history().applied().len(),
            app.editor_state.document.history().redoable().len(),
            app.git_diff_markers().to_vec(),
            app.git_file_status(),
            format!("{:?}", app.git_baseline_outcome()),
        )
    };
    assert_eq!(app.git_file_status(), FileGitStatus::Modified);
    assert_ne!(
        app.editor_state.document.revision(),
        app.editor_state.document.saved_revision()
    );
    assert!(!app.editor_state.document.history().applied().is_empty());
    assert!(!app.editor_state.document.history().redoable().is_empty());
    let before = state(&app);
    let disk_before = fs::read(&resolved).unwrap();
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert!(app.modal_owns_input());
    assert_eq!(
        app.git_diff_overlay_lines()
            .iter()
            .filter(|line| line.starts_with("Lines: "))
            .collect::<Vec<_>>(),
        vec!["Lines: +2 -1"]
    );
    assert!(app.git_diff_overlay_lines()[0].contains(&HUNK_OID[..8]));
    let frame = app.render_frame(100, 24);
    assert!((0..24).any(|row| frame_row_text(&frame, row).contains("Lines: +2 -1")));
    for key in [
        "x",
        "enter",
        "backspace",
        "delete",
        "ctrl+z",
        "ctrl+y",
        "down",
        "up",
    ] {
        app.handle_key(key);
    }
    for width in [1, 2, 3] {
        let _frame = app.render_frame(width, 8);
    }
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert_eq!(state(&app), before);
    assert_eq!(fs::read(&resolved).unwrap(), disk_before);
}

// traceability: untraced - PV-GITSUM-02/04 postv1 #662 unavailable HEAD is not a numeric clean diff, outside v1 manifest
#[test]
fn pv_gitsum_unavailable_overlay_never_implies_zero_changes() {
    let tmp = TempDirGuard::new("pv-gitsum-unavailable");
    let (mut app, resolved) = hunk_app(&tmp, "unavailable.md", "old\n", "new\n");
    let provider = MockHeadBaselineProvider::new();
    app.set_head_baseline_provider(Box::new(provider.clone()));
    for outcome in [
        HeadBaselineOutcome::NoRepository,
        HeadBaselineOutcome::Oversized {
            resolved_path: resolved.clone(),
            head_oid: HUNK_OID.to_owned(),
            blob_bytes: MAX_HEAD_BLOB_BYTES + 1,
        },
    ] {
        provider.insert(&resolved, outcome);
        app.bind_git_baseline();
        let bytes = app.document_bytes();
        let revision = app.editor_state.document.revision();
        app.handle_key("ctrl+d");
        assert!(app.is_git_diff_view_open());
        let lines = app.git_diff_overlay_lines();
        assert!(lines
            .iter()
            .any(|line| line.starts_with("No HEAD baseline")));
        assert!(!lines.iter().any(|line| line.starts_with("Lines: ")));
        app.handle_key("esc");
        assert_eq!(app.document_bytes(), bytes);
        assert_eq!(app.editor_state.document.revision(), revision);
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (mapping alt+n to HunkDirection::Prev or alt+p to HunkDirection::Next fails r1055_662_ghkey_01_02_05_alt_n_and_alt_p_jump_between_changed_hunks).
// traceability: untraced - R1055-662-GHKEY-01, R1055-662-GHKEY-02, R1055-662-GHKEY-05 (#662) Alt+N and Alt+P jump to the next and previous changed hunk at column 0 and clear active selection without mutating document state
#[test]
fn r1055_662_ghkey_01_02_05_alt_n_and_alt_p_jump_between_changed_hunks() {
    let tmp = TempDirGuard::new("ghkey-jump");
    let base = "l1\nl2\nl3\nl4\nl5\nl6\n";
    let current = "l1\nX2\nl3\nl4\nX5\nl6\n";
    let (mut app, _) = hunk_app(&tmp, "hunks.md", base, current);
    app.cursor_row = 0;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);

    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let saved_rev_before = app.editor_state.document.saved_revision();
    let applied_before = app.editor_state.document.history().applied().len();
    let redo_before = app.editor_state.document.history().redoable().len();

    app.handle_key("alt+n");
    assert_eq!(caret(&app), (1, 0));
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(app.selection_anchor_col, None);
    assert_eq!(app.notification, None);

    app.cursor_col = 1;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(0);
    app.handle_key("alt+n");
    assert_eq!(caret(&app), (4, 0));
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(app.selection_anchor_col, None);
    assert_eq!(app.notification, None);

    app.cursor_col = 2;
    app.selection_anchor_row = Some(4);
    app.selection_anchor_col = Some(0);
    app.handle_key("alt+p");
    assert_eq!(caret(&app), (1, 0));
    assert_eq!(app.selection_anchor_row, None);
    assert_eq!(app.selection_anchor_col, None);
    assert_eq!(app.notification, None);

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
    assert_eq!(app.editor_state.document.saved_revision(), saved_rev_before);
    assert_eq!(
        app.editor_state.document.history().applied().len(),
        applied_before
    );
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        redo_before
    );
    assert_eq!(app.git_file_status(), FileGitStatus::Modified);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (bypassing navigate_git_hunk boundary or precondition checks on alt+n / alt+p fails r1055_662_ghkey_03_boundary_and_precondition_refusals_match_palette_command).
// traceability: untraced - R1055-662-GHKEY-03, R1055-662-GHKEY-05 (#662) boundary and precondition refusals for Alt+N and Alt+P match the palette hunk-navigation commands without moving the caret
#[test]
fn r1055_662_ghkey_03_boundary_and_precondition_refusals_match_palette_command() {
    let tmp = TempDirGuard::new("ghkey-refusals");
    let base = "l1\nl2\nl3\nl4\nl5\nl6\n";
    let current = "l1\nX2\nl3\nl4\nX5\nl6\n";
    let (mut app, resolved) = hunk_app(&tmp, "refusals.md", base, current);
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();

    // Boundary pair N=3 (row before last changed hunk) vs N+1=4 (on last changed hunk):
    app.cursor_row = 3;
    app.cursor_col = 1;
    app.handle_key("alt+n");
    assert_eq!(caret(&app), (4, 0));
    assert_eq!(app.notification, None);
    app.cursor_col = 1;
    app.handle_key("alt+n");
    assert_eq!(caret(&app), (4, 1));
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));

    // Boundary: on the first changed hunk (row 1), alt+p refuses without moving.
    app.cursor_row = 1;
    app.cursor_col = 1;
    app.handle_key("alt+p");
    assert_eq!(caret(&app), (1, 1));
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );

    // Precondition: rendered view active.
    app.raw_view = false;
    app.cursor_row = 0;
    app.cursor_col = 1;
    for key in ["alt+n", "alt+p"] {
        app.notification = None;
        app.handle_key(key);
        assert_eq!(caret(&app), (0, 1), "{key} in rendered view");
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot navigate hunks: raw source view required")
        );
    }
    app.raw_view = true;

    // Precondition: secondary cursors present.
    assert!(app.add_cursor_below());
    for key in ["alt+n", "alt+p"] {
        app.notification = None;
        app.handle_key(key);
        assert_eq!(caret(&app), (0, 1), "{key} with secondary cursors");
        assert_eq!(
            app.notification.as_deref(),
            Some("Cannot navigate hunks: multiple cursors")
        );
    }
    app.clear_secondary_cursors();

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    // Precondition: missing HEAD baseline and unmodified clean buffer.
    let provider = MockHeadBaselineProvider::new();
    app.set_head_baseline_provider(Box::new(provider.clone()));
    for (outcome, expected_notice, expected_status) in [
        (
            HeadBaselineOutcome::NoRepository,
            "Cannot navigate hunks: no HEAD baseline",
            FileGitStatus::UntrackedOrNoRepo,
        ),
        (
            bound_outcome(&resolved, "refusals.md", current),
            "Cannot navigate hunks: no changed hunks against HEAD",
            FileGitStatus::Clean,
        ),
    ] {
        provider.insert(&resolved, outcome);
        app.bind_git_baseline();
        for key in ["alt+n", "alt+p"] {
            app.notification = None;
            app.handle_key(key);
            assert_eq!(caret(&app), (0, 1));
            assert_eq!(app.notification.as_deref(), Some(expected_notice));
            assert_eq!(app.git_file_status(), expected_status);
        }
    }
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (omitting the modal_editing.mode == Mode::Disabled or !emacs.enabled guard fails r1055_662_ghkey_04_modal_emacs_and_overlay_states_do_not_navigate_hunks).
// traceability: untraced - R1055-662-GHKEY-04, R1055-662-GHKEY-05 (#662) Alt+N and Alt+P do not navigate hunks when an overlay, palette, prompt, Modal profile or Emacs profile is active
#[test]
fn r1055_662_ghkey_04_modal_emacs_and_overlay_states_do_not_navigate_hunks() {
    let tmp = TempDirGuard::new("ghkey-guards");
    let base = "l1\nl2\nl3\nl4\nl5\nl6\n";
    let current = "l1\nX2\nl3\nl4\nX5\nl6\n";
    let (mut app, _) = hunk_app(&tmp, "guards.md", base, current);
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();

    // 1. HEAD diff overlay open.
    app.cursor_row = 0;
    app.cursor_col = 0;
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    app.handle_key("alt+n");
    app.handle_key("alt+p");
    assert_eq!(app.cursor_row, 0);
    assert!(app.is_git_diff_view_open());
    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());

    // 1b. Git blame overlay open: alt+n / alt+p scroll/ignore without running hunk navigation.
    let (mut blame_app, _, _) = mock_bound_app(&tmp, base, OID_A);
    let (blame_prov, _, _) = scripted(Ok(tooltip(1)), false);
    blame_app.set_blame_provider(blame_prov);
    palette_blame(&mut blame_app);
    wait_for_blame_overlay(
        &mut blame_app,
        "r1055_662_ghkey_04_modal_emacs_and_overlay_states_do_not_navigate_hunks",
    );
    assert!(blame_app.is_git_blame_overlay_open());
    blame_app.handle_key("alt+n");
    blame_app.handle_key("alt+p");
    assert!(blame_app.is_git_blame_overlay_open());
    assert_eq!(blame_app.notification, None);
    blame_app.handle_key("esc");

    // 2. Command palette open.
    app.handle_key("ctrl+p");
    assert!(app.command_palette.is_open());
    app.handle_key("alt+n");
    app.handle_key("alt+p");
    assert_eq!(app.cursor_row, 0);
    app.handle_key("esc");
    assert!(!app.command_palette.is_open());

    // 3. Prompt open (Find).
    app.handle_key("ctrl+f");
    assert!(app.modal_owns_input());
    app.handle_key("alt+n");
    app.handle_key("alt+p");
    assert_eq!(app.cursor_row, 0);
    app.handle_key("esc");
    assert!(!app.modal_owns_input());

    // 4. Modal profile active (Normal mode).
    app.toggle_modal_subset();
    assert_ne!(app.modal_editing.mode, super::modal_editing::Mode::Disabled);
    app.notification = None;
    app.cursor_row = 0;
    app.handle_key("alt+n");
    assert_eq!(app.cursor_row, 0);
    app.cursor_row = 4;
    app.handle_key("alt+p");
    assert_eq!(app.cursor_row, 4);
    assert_eq!(app.notification, None);
    app.toggle_modal_subset();
    assert_eq!(app.modal_editing.mode, super::modal_editing::Mode::Disabled);

    // 5. Emacs profile active.
    app.emacs_toggle();
    assert!(app.emacs.enabled);
    app.notification = None;
    app.cursor_row = 0;
    app.handle_key("alt+n");
    assert_eq!(app.cursor_row, 0);
    app.cursor_row = 4;
    app.handle_key("alt+p");
    assert_eq!(app.cursor_row, 4);
    assert_eq!(app.notification, None);
    app.emacs_toggle();
    assert!(!app.emacs.enabled);
    app.cursor_row = 0;
    app.notification = None;

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    // Sanity: once default profile owns input again, alt+n jumps to the first hunk on row 1.
    app.handle_key("alt+n");
    assert_eq!(caret(&app), (1, 0));
}

// ---------------------------------------------------------------------------
// R1059-662-GDHK: HEAD diff overlay n and p changed-run navigation (#662)
// ---------------------------------------------------------------------------

/// Builds a 60-line `(base, current)` pair where 1-based `changed_lines` are modified.
fn sixty_line_diff_fixture(changed_lines: &[usize]) -> (String, String) {
    use std::fmt::Write as _;
    let mut base = String::new();
    let mut current = String::new();
    for line_no in 1..=60 {
        let _ = writeln!(base, "line-{line_no}");
        if changed_lines.contains(&line_no) {
            let _ = writeln!(current, "CHANGED-{line_no}");
        } else {
            let _ = writeln!(current, "line-{line_no}");
        }
    }
    (base, current)
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (swapping "n" and "p" directions or counting every changed line in a multi-line run as its own start fails r1059_662_gdhk_01_02_05_n_and_p_walk_changed_runs_and_preserve_document_state).
// traceability: untraced - R1059-662-GDHK-01, R1059-662-GDHK-02, R1059-662-GDHK-05 (#662) n and p in the open HEAD diff overlay scroll to the next and previous changed run start while leaving document state, caret, selection and other overlays unchanged
#[test]
fn r1059_662_gdhk_01_02_05_n_and_p_walk_changed_runs_and_preserve_document_state() {
    let tmp = TempDirGuard::new("gdhk-walk");
    let (base, current) = sixty_line_diff_fixture(&[10, 30, 50]);
    let (mut app, _) = hunk_app(&tmp, "walk.md", &base, &current);
    app.viewport = (80, 12);
    app.cursor_row = 4;
    app.cursor_col = 2;
    app.selection_anchor_row = Some(1);
    app.selection_anchor_col = Some(0);

    let snap = |app: &EditorApp| {
        (
            app.document_bytes(),
            app.editor_state.document.revision(),
            app.editor_state.document.saved_revision(),
            caret(app),
            (app.selection_anchor_row, app.selection_anchor_col),
            app.editor_state.document.history().applied().len(),
            app.editor_state.document.history().redoable().len(),
        )
    };
    let before = snap(&app);

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    let run1 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-10")
        .expect("run 1 start");
    let run2 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-30")
        .expect("run 2 start");
    assert_eq!(
        app.git_diff_overlay_lines()[run1 + 1],
        "+CHANGED-10",
        "run 1 has two consecutive changed operation lines"
    );

    // First "n": top visible line is the first changed line of the first run.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, run1);
    assert_eq!(
        app.git_diff_overlay_lines()[app.view_offsets.overlay_scroll],
        "-line-10"
    );
    assert_eq!(app.notification, None);

    // Second "n": skips "+CHANGED-10" in the first run and lands on the second run.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, run2);
    assert_eq!(
        app.git_diff_overlay_lines()[app.view_offsets.overlay_scroll],
        "-line-30"
    );
    assert_eq!(app.notification, None);

    // "p": returns to the first changed line of the first run.
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, run1);
    assert_eq!(
        app.git_diff_overlay_lines()[app.view_offsets.overlay_scroll],
        "-line-10"
    );
    assert_eq!(app.notification, None);
    assert!(app.is_git_diff_view_open());
    assert_eq!(snap(&app), before);

    // Git blame overlay keeps its own key handling (ignores "n" and "p" without hunk notices).
    let (mut blame_app, _, _) = mock_bound_app(&tmp, "a\nb\nc\n", OID_A);
    blame_app.viewport = (80, 12);
    let (blame_prov, _, _) = scripted(Ok(tooltip(1)), false);
    blame_app.set_blame_provider(blame_prov);
    palette_blame(&mut blame_app);
    wait_for_blame_overlay(
        &mut blame_app,
        "r1055_662_ghkey_05_or_sibling_blame_overlay_n_p",
    );
    assert!(blame_app.is_git_blame_overlay_open());
    blame_app.handle_key("n");
    blame_app.handle_key("p");
    assert_eq!(blame_app.view_offsets.overlay_scroll, 0);
    assert_eq!(blame_app.notification, None);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::scroll_git_diff_overlay_hunk (omitting target.min(last) clamping or failing to preserve overlay_scroll and show NO_NEXT_HUNK / NO_PREV_HUNK when no run exists in direction fails r1059_662_gdhk_03_no_further_run_keeps_offset_and_shows_notice_with_clamping).
// traceability: untraced - R1059-662-GDHK-01, R1059-662-GDHK-02, R1059-662-GDHK-03, R1059-662-GDHK-05 (#662) when no changed run exists in the requested direction the scroll offset is unchanged and the notice is shown, and a target past total - rows is clamped
#[test]
fn r1059_662_gdhk_03_no_further_run_keeps_offset_and_shows_notice_with_clamping() {
    let tmp = TempDirGuard::new("gdhk-boundary");
    let (base, current) = sixty_line_diff_fixture(&[10, 30, 50]);
    let (mut app, _) = hunk_app(&tmp, "boundary.md", &base, &current);
    app.viewport = (80, 12);
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();

    app.handle_key("ctrl+d");
    let run1 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-10")
        .unwrap();
    let run3 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-50")
        .unwrap();

    // At the top (0), "p" has no earlier run.
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );

    // Boundary pair around run1: from run1 + 1, "p" lands on run1; from run1, "p" refuses.
    app.view_offsets.overlay_scroll = run1 + 1;
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, run1);
    assert_eq!(app.notification, None);
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, run1);
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );

    // Boundary pair around run3 (last run): from run3 - 1, "n" lands on run3; from run3, "n" refuses.
    app.view_offsets.overlay_scroll = run3 - 1;
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, run3);
    assert_eq!(app.notification, None);
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, run3);
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));
    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);

    // Clamping: a run near the bottom whose line index exceeds `total - rows` is clamped to `last`.
    let (base_tail, current_tail) = sixty_line_diff_fixture(&[60]);
    let (mut tail_app, _) = hunk_app(&tmp, "tail.md", &base_tail, &current_tail);
    tail_app.viewport = (80, 12);
    tail_app.handle_key("ctrl+d");
    let total = tail_app.git_diff_overlay_lines().len();
    let capacity = usize::from(tail_app.viewport.1).saturating_sub(2);
    let rows = capacity.saturating_sub(1).max(1);
    let last = total - rows;
    let tail_run = tail_app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-60")
        .unwrap();
    assert!(tail_run > last, "precondition: run start exceeds last");
    tail_app.handle_key("n");
    assert_eq!(tail_app.view_offsets.overlay_scroll, last);
    assert_eq!(tail_app.notification, None);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::nearest_overlay_changed_run_start (scanning before the @@ header so --- or +++ or @@ counts as a run, or matching unchanged operation lines whose source text starts with + or -, fails r1059_662_gdhk_04_header_lines_and_plus_minus_source_text_are_not_runs).
// traceability: untraced - R1059-662-GDHK-04 (#662) n and p treat only operation lines after the @@ header as changed and ignore ---, +++, Lines:, @@ and unchanged lines starting with + or -
#[test]
fn r1059_662_gdhk_04_header_lines_and_plus_minus_source_text_are_not_runs() {
    let tmp = TempDirGuard::new("gdhk-headers");
    let mut base = String::new();
    let mut current = String::new();
    for idx in 1..=25 {
        let line = match idx {
            1 => "-dash-unchanged\n".to_owned(),
            2 => "+plus-unchanged\n".to_owned(),
            3 => "---triple-dash-unchanged\n".to_owned(),
            4 => "+++triple-plus-unchanged\n".to_owned(),
            5 => "@@ -1,9 +1,9 @@ fake header\n".to_owned(),
            6 => "Lines: +99 -99\n".to_owned(),
            12 => "real-before\n".to_owned(),
            20 => "-trailing-dash-unchanged\n".to_owned(),
            21 => "+trailing-plus-unchanged\n".to_owned(),
            _ => format!("plain-{idx}\n"),
        };
        base.push_str(&line);
        if idx == 12 {
            current.push_str("real-after\n");
        } else {
            current.push_str(&line);
        }
    }

    let (mut app, _) = hunk_app(&tmp, "headers.md", &base, &current);
    app.viewport = (80, 12);
    app.handle_key("ctrl+d");

    let lines = app.git_diff_overlay_lines();
    assert!(lines[1].starts_with("--- a/"));
    assert!(lines[2].starts_with("+++ b/"));
    assert!(lines[3].starts_with("Lines: "));
    assert!(lines[4].starts_with("@@ "));
    assert_eq!(lines[5], " -dash-unchanged");
    assert_eq!(lines[6], " +plus-unchanged");
    let real_run = lines
        .iter()
        .position(|l| l == "-real-before")
        .expect("real changed operation line");

    // From top (0), "n" skips ---, +++, Lines:, @@ and unchanged " -..." / " +..." lines.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, real_run);
    assert_eq!(app.notification, None);

    // Trailing unchanged " -..." / " +..." lines after real_run are not runs.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, real_run);
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));

    // Preceding headers and unchanged " -..." / " +..." lines before real_run are not runs.
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, real_run);
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );
}

// mutant: crates/editxr-app/src/editor/git_view.rs::scroll_git_diff_overlay_hunk (omitting the total <= capacity guard fails r1059_662_gdhk_03_short_diff_fitting_viewport_keeps_zero_offset_and_shows_notice).
// traceability: untraced - R1059-662-GDHK-03 (#662) when the diff overlay fits in the viewport (total <= capacity), n and p keep offset 0 and show the corresponding notice
#[test]
fn r1059_662_gdhk_03_short_diff_fitting_viewport_keeps_zero_offset_and_shows_notice() {
    let tmp = TempDirGuard::new("gdhk-short");
    let base = "l1\nl2\nl3\nl4\n";
    let current = "l1\nX2\nl3\nX4\n";
    let (mut app, _) = hunk_app(&tmp, "short.md", base, current);
    app.handle_key("ctrl+d");
    let total = app.git_diff_overlay_lines().len();

    // Exact boundary: capacity == total (viewport.1 == total + 2) needs no scrolling.
    app.viewport = (80, u16::try_from(total + 2).unwrap());
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );

    // Adjacent boundary: capacity == total - 1 (viewport.1 == total + 1) scrolls on "n".
    app.viewport = (80, u16::try_from(total + 1).unwrap());
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, 2);
    assert_eq!(app.notification, None);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::scroll_git_diff_overlay_hunk (omitting the clamped == current_top guard or treating any target > last as unscrollable before reaching last fails r1061_662_gdnp_01_02_third_n_at_clamped_last_offset_shows_no_next_hunk_notice).
// traceability: untraced - R1061-662-GDNP-01, R1061-662-GDNP-02 (#662) when a changed run starts below the last scroll offset, n from above scrolls to last without a notice and n at last keeps the offset and shows No next changed hunk
#[test]
fn r1061_662_gdnp_01_02_third_n_at_clamped_last_offset_shows_no_next_hunk_notice() {
    let tmp = TempDirGuard::new("gdnp-past-last");
    let (base, current) = sixty_line_diff_fixture(&[10, 59]);
    let (mut app, _) = hunk_app(&tmp, "past_last.md", &base, &current);
    app.viewport = (80, 12);

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.git_diff_overlay_lines().len(), 67);
    let run1 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-10")
        .expect("run 1 at line 14");
    let run2 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "-line-59")
        .expect("run 2 at line 64");
    assert_eq!(run1, 14);
    assert_eq!(run2, 64);

    // 1st "n": scrolls to run 1 at 14, no notice.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, 14);
    assert_eq!(app.notification, None);

    // 2nd "n": run 2 starts at 64 > last (58), so scrolls to clamped last offset 58 without notice.
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, 58);
    assert_eq!(app.notification, None);

    // 3rd "n": already at clamped last offset 58 and run 2 at 64 clamps to 58 == current_top;
    // keeps offset 58 and shows "No next changed hunk".
    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, 58);
    assert_eq!(app.notification.as_deref(), Some("No next changed hunk"));

    // "p" from 58 jumps back to run 1 at 14 and clears notice; a second "p" shows "No previous changed hunk".
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, 14);
    assert_eq!(app.notification, None);
    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, 14);
    assert_eq!(
        app.notification.as_deref(),
        Some("No previous changed hunk")
    );
}

// mutant: crates/editxr-app/src/editor/git_view.rs::nearest_overlay_changed_run_start (counting only '-' operation lines as changed runs fails r1061_662_gdnp_03_insertion_only_plus_run_is_reached_by_n_and_p).
// traceability: untraced - R1061-662-GDNP-03 (#662) changed runs consisting solely of added '+' operation lines are reached by n and p
#[test]
fn r1061_662_gdnp_03_insertion_only_plus_run_is_reached_by_n_and_p() {
    use std::fmt::Write as _;
    let tmp = TempDirGuard::new("gdnp-plus-only");
    let mut base = String::new();
    let mut current = String::new();
    for line_no in 1..=60 {
        let _ = writeln!(base, "line-{line_no}");
        let _ = writeln!(current, "line-{line_no}");
        if line_no == 10 || line_no == 30 {
            let _ = writeln!(current, "inserted-after-{line_no}");
        }
    }

    let (mut app, _) = hunk_app(&tmp, "plus_only.md", &base, &current);
    app.viewport = (80, 12);
    app.handle_key("ctrl+d");

    let plus1 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "+inserted-after-10")
        .expect("first insertion-only run");
    let plus2 = app
        .git_diff_overlay_lines()
        .iter()
        .position(|l| l == "+inserted-after-30")
        .expect("second insertion-only run");
    assert!(
        !app.git_diff_overlay_lines()
            .iter()
            .skip(5)
            .any(|l| l.starts_with('-')),
        "fixture must have no '-' operation lines"
    );

    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, plus1);
    assert_eq!(app.notification, None);

    app.handle_key("n");
    assert_eq!(app.view_offsets.overlay_scroll, plus2);
    assert_eq!(app.notification, None);

    app.handle_key("p");
    assert_eq!(app.view_offsets.overlay_scroll, plus1);
    assert_eq!(app.notification, None);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (swapping "j" and "k" directions, scrolling "j" by "page-down" instead of "down", or failing to forward "j"/"k" to scroll_overlay("down"/"up", total) fails r1065_662_gdjk_01_02_j_and_k_scroll_open_diff_overlay_and_clamp).
// traceability: untraced - R1065-662-GDJK-01, R1065-662-GDJK-02 (#662) j and k scroll the open HEAD diff overlay by one line and clamp at both ends
#[test]
fn r1065_662_gdjk_01_02_j_and_k_scroll_open_diff_overlay_and_clamp() {
    let tmp = TempDirGuard::new("gdjk-scroll-clamp");
    let (base, current) = sixty_line_diff_fixture(&[10, 59]);
    let (mut app, _) = hunk_app(&tmp, "gdjk_scroll.md", &base, &current);
    app.viewport = (80, 12);

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);
    assert_eq!(app.git_diff_overlay_lines().len(), 67);

    // At offset 0, "k" clamps at 0 and keeps the overlay open.
    app.handle_key("k");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    // "j" twice scrolls down 1 line at a time (0 -> 1 -> 2).
    app.handle_key("j");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("j");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 2);

    // "k" scrolls back up 1 line (2 -> 1).
    app.handle_key("k");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 1);

    // After "end" (last scroll offset 58), "j" stays clamped at 58 while overlay remains open.
    app.handle_key("end");
    assert_eq!(app.view_offsets.overlay_scroll, 58);
    app.handle_key("j");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 58);

    // Short diff fitting viewport (total <= capacity): "j" and "k" leave overlay_scroll at 0.
    let (mut short_app, _) = hunk_app(
        &tmp,
        "gdjk_short.md",
        "l1\nl2\nl3\nl4\n",
        "l1\nX2\nl3\nX4\n",
    );
    short_app.handle_key("ctrl+d");
    let short_total = short_app.git_diff_overlay_lines().len();
    short_app.viewport = (80, u16::try_from(short_total + 2).unwrap());
    short_app.handle_key("j");
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
    short_app.handle_key("k");
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (consuming "j" or "k" when diff_open is false or mutating document state while diff_open is true fails r1065_662_gdjk_03_j_and_k_preserve_document_and_pass_through_when_closed).
// traceability: untraced - R1065-662-GDJK-03 (#662) j and k in the open HEAD diff overlay preserve document state and pass through when closed
#[test]
fn r1065_662_gdjk_03_j_and_k_preserve_document_and_pass_through_when_closed() {
    let tmp = TempDirGuard::new("gdjk-preserve-passthrough");
    let (base, current) = sixty_line_diff_fixture(&[10, 59]);
    let (mut app, _) = hunk_app(&tmp, "gdjk_preserve.md", &base, &current);
    app.viewport = (80, 12);

    app.handle_key("shift+right");
    let bytes_before = app.document_bytes();
    let rev_before = app.editor_state.document.revision();
    let cursor_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_depth_before = app.editor_state.document.history().applied().len();
    let redo_depth_before = app.editor_state.document.history().redoable().len();

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    app.handle_key("j");
    assert_eq!(app.view_offsets.overlay_scroll, 1);
    app.handle_key("k");
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), rev_before);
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

    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("j"));
    assert!(!app.try_git_diff_key("k"));

    // Pressing "j" in the closed editor reaches normal typing and replaces the selected character.
    app.handle_key("j");
    assert_ne!(app.document_bytes(), bytes_before);
    assert_ne!(app.editor_state.document.revision(), rev_before);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (swapping "g" and "G", scrolling "G" by one line instead of "end", or consuming either key while diff_open is false fails these tests).
// traceability: untraced - R1067-662-GDGG-01, R1067-662-GDGG-02 (#662) g and G jump the open HEAD diff overlay to top and bottom without closing it
#[test]
fn r1067_662_gdgg_01_02_g_and_upper_g_jump_to_top_and_bottom() {
    let tmp = TempDirGuard::new("gdgg-top-bottom");
    let (base, current) = sixty_line_diff_fixture(&[10, 59]);
    let (mut app, _) = hunk_app(&tmp, "gdgg_scroll.md", &base, &current);
    app.viewport = (80, 12);

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    let total = app.git_diff_overlay_lines().len();
    let last = total
        - (usize::from(app.viewport.1)
            .saturating_sub(2)
            .saturating_sub(1));
    assert_eq!(total, 67);
    assert_eq!(last, 58);

    app.handle_key("g");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    app.handle_key("G");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, last);

    app.handle_key("k");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, last - 1);

    app.handle_key("G");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, last);

    app.handle_key("g");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    let (mut short_app, _) = hunk_app(
        &tmp,
        "gdgg_short.md",
        "line-1\nline-2\n",
        "line-1\nCHANGED-2\n",
    );
    short_app.viewport = (80, 12);
    short_app.handle_key("ctrl+d");
    let short_total = short_app.git_diff_overlay_lines().len();
    let capacity = usize::from(short_app.viewport.1).saturating_sub(2);
    assert!(short_total <= capacity);
    short_app.handle_key("g");
    assert!(short_app.is_git_diff_view_open());
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
    short_app.handle_key("G");
    assert!(short_app.is_git_diff_view_open());
    assert_eq!(short_app.view_offsets.overlay_scroll, 0);
}

// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (mutating document state while the overlay is open or consuming g/G after it closes fails this test).
// traceability: untraced - R1067-662-GDGG-03 (#662) g and G preserve document state in the open overlay and pass through when closed
#[test]
fn r1067_662_gdgg_03_g_and_upper_g_preserve_document_and_pass_through_when_closed() {
    let tmp = TempDirGuard::new("gdgg-preserve-passthrough");
    let (base, current) = sixty_line_diff_fixture(&[10, 59]);
    let (mut app, _) = hunk_app(&tmp, "gdgg_preserve.md", &base, &current);
    app.viewport = (80, 12);

    app.handle_key("shift+right");
    let bytes_before = app.document_bytes();
    let revision_before = app.editor_state.document.revision();
    let caret_before = (app.cursor_row, app.cursor_col);
    let selection_before = (app.selection_anchor_row, app.selection_anchor_col);
    let undo_depth_before = app.editor_state.document.history().applied().len();
    let redo_depth_before = app.editor_state.document.history().redoable().len();

    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    app.handle_key("G");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 58);
    app.handle_key("g");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.view_offsets.overlay_scroll, 0);

    assert_eq!(app.document_bytes(), bytes_before);
    assert_eq!(app.editor_state.document.revision(), revision_before);
    assert_eq!((app.cursor_row, app.cursor_col), caret_before);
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

    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("g"));
    assert!(!app.try_git_diff_key("G"));
    app.handle_key("g");
    assert_ne!(app.document_bytes(), bytes_before);
    assert_ne!(app.editor_state.document.revision(), revision_before);
}

// traceability: untraced - GBF-01..03 post-v1 #662 disconnected baseline worker recovery.
#[test]
fn gbf_disconnected_worker_replays_one_queued_refresh() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct DisconnectOnce {
        calls: Arc<AtomicUsize>,
        started: Mutex<mpsc::Sender<()>>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl HeadBaselineProvider for DisconnectOnce {
        fn load_head_baseline(&self, path: &Path) -> HeadBaselineOutcome {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.started.lock().unwrap().send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .unwrap();
                panic!("intentional worker disconnect");
            }
            bound_outcome(path, "tracked.md", "baseline\n")
        }
    }
    let tmp = TempDirGuard::new("gbf-disconnect");
    let (repo, file) = aud_repo(&tmp);
    fs::write(&file, "editing\n").unwrap();
    let mut app = open_test_app(&file);
    let metadata = snapshot_tree(&repo.join(".git"));
    app.selection_anchor_row = Some(0);
    app.selection_anchor_col = Some(0);
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let undo = app.editor_state.document.history().applied().len();
    let future_history = app.editor_state.document.history().redoable().len();
    let bytes = app.editor_state.document.rope().to_bytes();
    let rev = app.editor_state.document.revision();
    let saved = app.editor_state.document.saved_revision();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_head_baseline_provider(Box::new(DisconnectOnce {
        calls: Arc::clone(&calls),
        started: Mutex::new(started_tx),
        release: Mutex::new(release_rx),
    }));
    app.start_git_baseline_reload();
    started_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    app.start_git_baseline_reload();
    let retarget = repo.join("retarget.md");
    fs::write(&retarget, "other\n").unwrap();
    let identity = app.editor_state.disk_identity.unwrap();
    app.session.retarget_save_as(&retarget, &identity);
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !matches!(app.git_baseline_outcome(), HeadBaselineOutcome::Bound(b) if b.resolved_path == retarget)
    {
        app.poll_git_baseline_reload();
        assert!(
            Instant::now() < deadline,
            "queued refresh was stranded after worker disconnected"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    match app.git_baseline_outcome() {
        HeadBaselineOutcome::Bound(baseline) => assert_eq!(baseline.resolved_path, retarget),
        other => panic!("expected retargeted baseline, got {other:?}"),
    }
    assert_eq!(app.editor_state.document.rope().to_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(app.editor_state.document.saved_revision(), saved);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection
    );
    assert_eq!(app.editor_state.document.history().applied().len(), undo);
    assert_eq!(
        app.editor_state.document.history().redoable().len(),
        future_history
    );
    assert_eq!(fs::read(&file).unwrap(), b"editing\n");
    assert_eq!(fs::read(&retarget).unwrap(), b"other\n");
    assert_eq!(snapshot_tree(&repo.join(".git")), metadata);
}

// traceability: untraced - GBF-01..03 post-v1 #662 baseline worker spawn failure recovery.
#[test]
fn gbf_failed_spawn_allows_later_refresh_for_same_path() {
    let tmp = TempDirGuard::new("gbf-spawn-failure");
    let file = tmp.path.join("tracked.md");
    fs::write(&file, "editing\n").unwrap();
    let mut app = open_test_app(&file);
    let resolved = app.session.resolved_path().to_path_buf();
    let provider = MockHeadBaselineProvider::new();
    provider.insert(
        &resolved,
        bound_outcome(&resolved, "tracked.md", "baseline\n"),
    );
    app.set_head_baseline_provider(Box::new(provider));
    let bytes = app.editor_state.document.rope().to_bytes();
    let rev = app.editor_state.document.revision();
    app.start_git_baseline_reload_with(|_| Err(std::io::Error::other("fixture spawn refusal")));
    assert_eq!(app.git_baseline_reload_state(), (false, false, false));
    app.recompute_git_diff();
    assert!(
        !app.has_bound_git_baseline(),
        "failed spawn must not retry on a frame"
    );
    app.start_git_baseline_reload();
    app.settle_git_baseline();
    assert!(
        app.has_bound_git_baseline(),
        "failed spawn suppressed later refresh"
    );
    assert_eq!(app.editor_state.document.rope().to_bytes(), bytes);
    assert_eq!(app.editor_state.document.revision(), rev);
    assert_eq!(fs::read(&file).unwrap(), b"editing\n");
}

// traceability: untraced - GBF-01..03 post-v1 #662 no automatic retry after disconnect.
#[test]
fn gbf_disconnected_worker_without_queue_waits_for_explicit_refresh() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    struct PanicFirst(Arc<AtomicUsize>);
    impl HeadBaselineProvider for PanicFirst {
        fn load_head_baseline(&self, path: &Path) -> HeadBaselineOutcome {
            assert!(
                self.0.fetch_add(1, Ordering::SeqCst) != 0,
                "intentional worker disconnect"
            );
            bound_outcome(path, "tracked.md", "baseline\n")
        }
    }
    let tmp = TempDirGuard::new("gbf-no-queue");
    let file = tmp.path.join("tracked.md");
    fs::write(&file, "editing\n").unwrap();
    let mut app = open_test_app(&file);
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_head_baseline_provider(Box::new(PanicFirst(Arc::clone(&calls))));
    app.start_git_baseline_reload();
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.git_baseline_reload_state().0 {
        app.poll_git_baseline_reload();
        assert!(Instant::now() < deadline, "worker disconnect not observed");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(app.git_baseline_reload_state(), (false, false, false));
    for _ in 0..4 {
        app.recompute_git_diff();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(app.git_baseline_reload_state(), (false, false, false));
    app.start_git_baseline_reload();
    app.settle_git_baseline();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(app.has_bound_git_baseline());
}

const GBR_OID_O: &str = "0000000000000000000000000000000000000001";
const GBR_OID_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const GBR_OID_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn gbr_bound(path: &Path, oid: &str, content: &str) -> HeadBaselineOutcome {
    HeadBaselineOutcome::Bound(HeadBaseline {
        resolved_path: path.to_path_buf(),
        relative_path: "doc.md".to_owned(),
        head_oid: oid.to_owned(),
        content: content.to_owned(),
    })
}

fn gbr_timeout(path: &Path) -> HeadBaselineOutcome {
    HeadBaselineOutcome::MetadataError {
        resolved_path: path.to_path_buf(),
        reason: editxr_core::git::GIT_READ_TIMED_OUT.to_owned(),
    }
}

/// Deterministic provider: call 0 reports `started` then blocks until `release`; every call
/// returns the outcome scripted for its index and is counted (no sleeps decide ordering).
struct GbrGatedProvider {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    started: Mutex<std::sync::mpsc::Sender<()>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    outcomes: Vec<HeadBaselineOutcome>,
}

impl HeadBaselineProvider for GbrGatedProvider {
    fn load_head_baseline(&self, _path: &Path) -> HeadBaselineOutcome {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            self.started.lock().unwrap().send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap();
        }
        self.outcomes[n.min(self.outcomes.len() - 1)].clone()
    }
}

struct GbrFixture {
    app: EditorApp,
    repo: PathBuf,
    file: PathBuf,
    resolved: PathBuf,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    release: std::sync::mpsc::Sender<()>,
    _tmp: TempDirGuard,
}

type GbrSnapshot = (
    Vec<u8>,
    editxr_document::BufferRevision,
    editxr_document::BufferRevision,
    usize,
    usize,
    Vec<u8>,
    BTreeMap<PathBuf, Vec<u8>>,
);

impl GbrFixture {
    /// A dirty tracked document bound to baseline O with the HEAD diff open, then a gated
    /// provider whose first call (the blocked worker) has already started.
    fn new(label: &str, outcomes: impl FnOnce(&Path) -> Vec<HeadBaselineOutcome>) -> Self {
        use std::sync::mpsc;
        let tmp = TempDirGuard::new(label);
        let (repo, file) = aud_repo(&tmp);
        let mut app = open_test_app(&file);
        let resolved = app.session.resolved_path().to_path_buf();
        let prior = MockHeadBaselineProvider::new();
        prior.insert(&resolved, gbr_bound(&resolved, GBR_OID_O, "alpha\nbeta\n"));
        app.set_head_baseline_provider(Box::new(prior));
        app.handle_key("!");
        app.bind_git_baseline();
        app.open_git_diff_view();
        let (started_tx, started_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        app.set_head_baseline_provider(Box::new(GbrGatedProvider {
            calls: Arc::clone(&calls),
            started: Mutex::new(started_tx),
            release: Mutex::new(release_rx),
            outcomes: outcomes(&resolved),
        }));
        app.start_git_baseline_reload();
        started_rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        Self {
            app,
            repo,
            file,
            resolved,
            calls,
            release,
            _tmp: tmp,
        }
    }

    fn snapshot(&self) -> GbrSnapshot {
        let doc = &self.app.editor_state.document;
        (
            doc.rope().to_bytes(),
            doc.revision(),
            doc.saved_revision(),
            doc.history().applied().len(),
            doc.history().redoable().len(),
            fs::read(&self.file).unwrap(),
            snapshot_tree(&self.repo.join(".git")),
        )
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Releases the blocked worker and polls until the rerun worker has started, stopping at
    /// the poll that consumed the first result (the rerun result is not polled yet).
    fn release_and_poll_first_result(&mut self) {
        self.release.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while self.call_count() < 2 {
            self.app.poll_git_baseline_reload();
            assert!(
                std::time::Instant::now() < deadline,
                "rerun worker never started"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn visible_oid(&self) -> Option<String> {
        match self.app.git_baseline_outcome() {
            HeadBaselineOutcome::Bound(b) => Some(b.head_oid.clone()),
            _ => None,
        }
    }
}

// traceability: untraced - GBR-01..02 post-v1 #662 superseded HEAD baseline refresh.
#[test]
fn gbr_01_02_newer_refresh_supersedes_blocked_worker_a_with_b() {
    let mut fx = GbrFixture::new("gbr-a-to-b", |p| {
        vec![
            gbr_bound(p, GBR_OID_A, "alpha\nstale-a\n"),
            gbr_bound(p, GBR_OID_B, "alpha\nbeta\nB-only\n"),
        ]
    });
    let before = fx.snapshot();
    let markers_before = fx.app.git_diff_markers().to_vec();
    fx.app.start_git_baseline_reload();
    fx.app.start_git_baseline_reload();
    assert_eq!(fx.app.git_baseline_reload_state(), (true, true, true));
    fx.release_and_poll_first_result();
    // A completed after the newer request: it is never published.
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_O));
    assert_eq!(fx.app.git_diff_markers(), markers_before.as_slice());
    let overlay = fx.app.git_diff_overlay_lines().join("\n");
    assert!(!overlay.contains("stale-a") && !overlay.contains(&GBR_OID_A[..8]));
    assert!(overlay.contains(&GBR_OID_O[..8]));
    fx.app.settle_git_baseline();
    // The completed B result controls status, markers and the open overlay.
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_B));
    assert_eq!(fx.app.git_file_status(), FileGitStatus::Modified);
    let overlay = fx.app.git_diff_overlay_lines().join("\n");
    assert!(
        overlay.contains(&GBR_OID_B[..8]) && overlay.contains("-B-only"),
        "{overlay}"
    );
    assert!(!overlay.contains(&GBR_OID_A[..8]) && !overlay.contains("stale-a"));
    let current = fx.app.editor_state.document.rope().to_bytes();
    let HeadBaselineOutcome::Bound(b) = fx.app.git_baseline_outcome() else {
        panic!("B must be bound");
    };
    assert_eq!(
        fx.app.git_diff_markers(),
        editxr_core::git::parse_and_diff_checked(&b.content, &String::from_utf8_lossy(&current))
            .unwrap()
            .as_slice()
    );
    // Bounded coalescing: three requests while blocked ran exactly one worker more.
    assert_eq!(fx.call_count(), 2);
    assert!(!fx.app.git_baseline_reload_state().0);
    assert_eq!(fx.snapshot(), before);
}

// traceability: untraced - GBR-02 post-v1 #662 unchanged HEAD across a superseding refresh.
#[test]
fn gbr_02_unchanged_head_superseded_refresh_binds_latest_identity() {
    let mut fx = GbrFixture::new("gbr-same-head", |p| {
        vec![
            gbr_bound(p, GBR_OID_A, "alpha\nbeta\n"),
            gbr_bound(p, GBR_OID_A, "alpha\nbeta\n"),
        ]
    });
    let before = fx.snapshot();
    fx.app.start_git_baseline_reload();
    fx.release_and_poll_first_result();
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_O));
    fx.app.settle_git_baseline();
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_A));
    assert_eq!(fx.app.git_file_status(), FileGitStatus::Modified);
    assert_eq!(fx.call_count(), 2);
    assert_eq!(fx.snapshot(), before);
}

// traceability: untraced - GBR-03 post-v1 #662 timeout policy preserved.
#[test]
fn gbr_03_timed_out_worker_keeps_prior_display_and_reruns_once_when_requested() {
    let mut fx = GbrFixture::new("gbr-timeout", |p| {
        vec![
            gbr_timeout(p),
            gbr_bound(p, GBR_OID_B, "alpha\nbeta\nB-only\n"),
        ]
    });
    let before = fx.snapshot();
    fx.app.start_git_baseline_reload();
    fx.release_and_poll_first_result();
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_O));
    fx.app.settle_git_baseline();
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_B));
    assert_eq!(fx.call_count(), 2);
    assert_eq!(fx.snapshot(), before);
}

// traceability: untraced - GBR-03 post-v1 #662 timeout without a newer request keeps display.
#[test]
fn gbr_03_timed_out_worker_without_newer_request_keeps_prior_display_and_does_not_rerun() {
    let mut fx = GbrFixture::new("gbr-timeout-alone", |p| vec![gbr_timeout(p)]);
    let before = fx.snapshot();
    fx.release.send(()).unwrap();
    fx.app.settle_git_baseline();
    assert_eq!(fx.visible_oid().as_deref(), Some(GBR_OID_O));
    assert_eq!(fx.call_count(), 1);
    assert!(!fx.app.git_baseline_reload_state().0);
    assert_eq!(fx.snapshot(), before);
}

// traceability: untraced - GBR-03 post-v1 #662 retargeted document refuses a late prior-path result.
#[test]
fn gbr_03_save_as_retarget_refuses_late_prior_path_result() {
    let mut fx = GbrFixture::new("gbr-retarget", |p| {
        vec![
            gbr_bound(p, GBR_OID_A, "alpha\nstale-a\n"),
            HeadBaselineOutcome::NoRepository,
        ]
    });
    let retarget = fx.repo.join("retarget.md");
    fs::write(&retarget, "other\n").unwrap();
    let identity = fx.app.editor_state.disk_identity.unwrap();
    fx.app.session.retarget_save_as(&retarget, &identity);
    // The next frame notices the retarget and clears the prior path's display.
    fx.app.recompute_git_diff();
    assert!(!fx.app.has_bound_git_baseline());
    let before = fx.snapshot();
    fx.release.send(()).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while fx.call_count() < 2 {
        fx.app.poll_git_baseline_reload();
        assert!(
            !matches!(fx.app.git_baseline_outcome(), HeadBaselineOutcome::Bound(b) if b.resolved_path == fx.resolved || b.head_oid == GBR_OID_A),
            "prior-path baseline applied to retargeted document"
        );
        assert!(std::time::Instant::now() < deadline, "rerun never started");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    fx.app.settle_git_baseline();
    assert!(!fx.app.has_bound_git_baseline());
    assert_eq!(fx.app.git_file_status(), FileGitStatus::UntrackedOrNoRepo);
    assert!(fx.app.git_diff_markers().is_empty());
    assert_eq!(fx.call_count(), 2);
    assert_eq!(fs::read(&retarget).unwrap(), b"other\n");
    assert_eq!(fx.snapshot().0, before.0);
    assert_eq!(fx.snapshot().6, before.6);
}
