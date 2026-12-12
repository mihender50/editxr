//! R1067-662 Space/b scrolling controls for the open HEAD diff overlay.

use super::*;
use crate::cli::OpenOptions;
use crate::session::Session;
use editxr_core::git::{HeadBaseline, HeadBaselineOutcome};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "editxr-r1067-662-space-b-{}-{nanos}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temporary test directory");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct FixedBaseline(HeadBaselineOutcome);

impl HeadBaselineProvider for FixedBaseline {
    fn load_head_baseline(&self, _resolved_path: &Path) -> HeadBaselineOutcome {
        self.0.clone()
    }
}

fn long_diff_app(temp: &TempDirGuard) -> EditorApp {
    let path = temp.path.join("space-b.md");
    let mut base = String::new();
    let mut current = String::new();
    for line in 1..=60 {
        writeln!(base, "line-{line}").expect("append base line");
        if matches!(line, 10 | 50) {
            writeln!(current, "changed-{line}").expect("append changed line");
        } else {
            writeln!(current, "line-{line}").expect("append current line");
        }
    }
    fs::write(&path, current).expect("write current fixture");

    let options = OpenOptions {
        path: path.clone(),
        line: None,
        readonly: false,
        workspace_root: None,
    };
    let (session, document) = Session::open(&path).expect("open fixture session");
    let mut app = EditorApp::new_with_startup_inputs(session, &document, &options, None, None);
    app.settle_git_baseline();
    let resolved_path = app.session.resolved_path().to_path_buf();
    app.set_head_baseline_provider(Box::new(FixedBaseline(HeadBaselineOutcome::Bound(
        HeadBaseline {
            resolved_path,
            relative_path: "space-b.md".to_owned(),
            head_oid: "5555555555555555555555555555555555555555".to_owned(),
            content: base,
        },
    ))));
    app.bind_git_baseline();
    app.raw_view = true;
    app.viewport = (80, 12);
    app.handle_key("ctrl+d");
    assert!(app.is_git_diff_view_open());
    assert_eq!(app.git_diff_overlay_lines().len(), 67);
    app
}

// traceability: untraced - R1067-662-01, R1067-662-02, R1067-662-03 (#662) Space and b page-scroll only the open HEAD diff overlay without changing document state.
// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (remove the "space" arm or route it to page-up; this test must fail).
// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (remove the "b" arm or route it to page-down; this test must fail).
// mutant: crates/editxr-app/src/editor/git_view.rs::try_git_diff_key (route either key into document input while the diff overlay is open; document-preservation assertions must fail).
#[test]
fn r1067_662_diff_overlay_01_03_space_and_b_scroll_one_page() {
    let temp = TempDirGuard::new();
    let mut app = long_diff_app(&temp);
    let total = app.git_diff_overlay_lines().len();
    let page_rows = usize::from(app.viewport.1)
        .saturating_sub(2)
        .saturating_sub(1);
    let last = total - page_rows;
    assert_eq!((total, page_rows, last), (67, 9, 58));

    let bytes_before = app.document_bytes();
    let revision_before = app.editor_state.document.revision();
    let cursor_before = (app.cursor_row, app.cursor_col);

    app.handle_key("page-down");
    let page_down = app.view_offsets.overlay_scroll;
    app.handle_key("home");
    app.handle_key("space");
    let space = app.view_offsets.overlay_scroll;

    app.handle_key("end");
    app.handle_key("page-up");
    let page_up = app.view_offsets.overlay_scroll;
    app.handle_key("end");
    app.handle_key("b");
    let b = app.view_offsets.overlay_scroll;

    assert!(app.is_git_diff_view_open());
    assert!(
        app.document_bytes() == bytes_before,
        "overlay key changed document bytes"
    );
    assert_eq!(app.editor_state.document.revision(), revision_before);
    assert_eq!((app.cursor_row, app.cursor_col), cursor_before);
    assert_eq!((page_down, space), (9, 9));
    assert_eq!((page_up, b), (49, 49));

    app.handle_key("esc");
    assert!(!app.is_git_diff_view_open());
    assert!(!app.try_git_diff_key("space"));
    assert!(!app.try_git_diff_key("b"));
}
