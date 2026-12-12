//! Q close behavior for the read-only HEAD diff overlay (#662).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::EditorApp;
use crate::cli::OpenOptions;
use crate::session::Session;
use editxr_core::git::{HeadBaselineOutcome, HeadBaselineProvider};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
struct CountingHeadProvider(Arc<AtomicUsize>);

impl HeadBaselineProvider for CountingHeadProvider {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.0.fetch_add(1, Ordering::Relaxed);
        HeadBaselineOutcome::NoRepository
    }
}

fn install_counting_head_provider(app: &mut EditorApp) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    app.set_head_baseline_provider(Box::new(CountingHeadProvider(Arc::clone(&calls))));
    calls
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-r1068-git-diff-q-{}-{nanos}-{sequence}",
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

fn run_git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(repo)
        .args(["-c", "maintenance.auto=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "EditXR test")
        .env("GIT_AUTHOR_EMAIL", "editxr-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "EditXR test")
        .env("GIT_COMMITTER_EMAIL", "editxr-test@example.invalid")
        .status()
        .expect("start fixture git command");
    assert!(status.success(), "git {args:?} failed");
}

fn app_with_tracked_modified_document() -> (EditorApp, TempDir) {
    let dir = TempDir::new();
    let repo = dir.path().join("repo");
    fs::create_dir_all(&repo).expect("create fixture repository");
    run_git(&repo, &["init", "-b", "main"]);
    let path = repo.join("notes.md");
    let baseline = numbered_lines("tracked baseline line ");
    fs::write(&path, &baseline).expect("write fixture document");
    run_git(&repo, &["add", "notes.md"]);
    run_git(&repo, &["commit", "-m", "fixture baseline"]);
    let modified = numbered_lines("tracked modified line ");
    fs::write(&path, modified).expect("modify tracked fixture document");

    let (session, document) = Session::open(&path).expect("open fixture document");
    let options = OpenOptions {
        path,
        line: None,
        readonly: false,
        workspace_root: None,
    };
    let mut app = EditorApp::new(session, &document, &options);
    app.settle_git_baseline();
    (app, dir)
}

fn numbered_lines(prefix: &str) -> String {
    use std::fmt::Write as _;

    let mut lines = String::new();
    for line in 0..40 {
        writeln!(lines, "{prefix}{line}").expect("append fixture line");
    }
    lines
}

fn snapshot_tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(root: &Path, current: &Path, output: &mut Vec<(PathBuf, Vec<u8>)>) {
        let Ok(entries) = fs::read_dir(current) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, output);
            } else if let (Ok(relative), Ok(bytes)) = (path.strip_prefix(root), fs::read(&path)) {
                output.push((relative.to_path_buf(), bytes));
            }
        }
    }

    let mut output = Vec::new();
    walk(root, root, &mut output);
    output.sort_by(|left, right| left.0.cmp(&right.0));
    output
}

// traceability: untraced - R1068-662-GDQ-01 is a slice-local EARS contract not yet represented in the generated feature manifest.
#[test]
fn r1068_662_gdq_01_q_closes_the_open_diff_overlay_without_touching_the_document() {
    let (mut app, dir) = app_with_tracked_modified_document();
    app.viewport = (80, 12);
    app.open_git_diff_view();
    app.handle_key("down");
    assert!(
        app.is_git_diff_view_open(),
        "precondition: diff overlay is open"
    );
    assert!(
        app.view_offsets.overlay_scroll > 0,
        "precondition: overlay has scrolled"
    );

    let bytes = app.document_bytes();
    let revision = app.editor_state.document.revision();
    let saved_revision = app.editor_state.document.saved_revision();
    let selection = (app.selection_anchor_row, app.selection_anchor_col);
    let scroll = app.scroll_offset;
    let git_path = dir.path().join("repo/.git");
    let git_before = snapshot_tree(&git_path);
    let git_provider_calls = install_counting_head_provider(&mut app);

    app.handle_key("q");

    assert!(
        !app.is_git_diff_view_open(),
        "q closes the open HEAD diff overlay"
    );
    assert_eq!(
        app.view_offsets.overlay_scroll, 0,
        "q uses the ordinary overlay close path"
    );
    assert_eq!(
        app.document_bytes(),
        bytes,
        "closing the overlay leaves document bytes unchanged"
    );
    assert_eq!(app.editor_state.document.revision(), revision);
    assert_eq!(app.editor_state.document.saved_revision(), saved_revision);
    assert_eq!(
        (app.selection_anchor_row, app.selection_anchor_col),
        selection
    );
    assert_eq!(app.scroll_offset, scroll);
    assert_eq!(
        snapshot_tree(&git_path),
        git_before,
        "q does not mutate Git state"
    );
    assert_eq!(
        git_provider_calls.load(Ordering::Relaxed),
        0,
        "q starts no Git read"
    );
}

// traceability: untraced - R1068-662-GDQ-02 verifies q passes through unchanged when the HEAD diff overlay is closed.
#[test]
fn r1068_662_gdq_02_q_with_the_overlay_closed_is_not_consumed() {
    let (mut app, dir) = app_with_tracked_modified_document();
    assert!(
        !app.is_git_diff_view_open(),
        "precondition: diff overlay is closed"
    );
    let path = dir.path().join("repo/.git");
    let git_before = snapshot_tree(&path);
    let git_provider_calls = install_counting_head_provider(&mut app);

    let bytes_before = app.document_bytes();
    let revision_before = app.editor_state.document.revision();
    app.handle_key("q");

    assert!(!app.is_git_diff_view_open());
    assert_eq!(
        app.document_bytes(),
        [b"q".as_slice(), bytes_before.as_slice()].concat(),
        "q retains its ordinary document typing behavior when the overlay is closed"
    );
    assert_ne!(app.editor_state.document.revision(), revision_before);
    assert_eq!(
        snapshot_tree(&path),
        git_before,
        "q does not mutate Git state"
    );
    assert_eq!(
        git_provider_calls.load(Ordering::Relaxed),
        0,
        "q starts no Git read"
    );
}
