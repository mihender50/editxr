//! Read-only Git `HEAD` baseline binding, gutter diff marker composition, and `HEAD` diff view overlay (`R935-GIT-01..07`).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use editxr_core::command_palette::GitHunkAdmission;
use editxr_core::git::blame::format_blame_time;
use editxr_core::git::LineDiffState;
use editxr_core::git::{
    format_readonly_head_diff, parse_and_diff_checked, BlameProvider, BlameRequest, BlameTooltip,
    BlameUnavailable, GutterDiffMarker, HeadBaselineOutcome, HeadBaselineProvider,
    LocalGitBlameProvider, LocalGitHeadProvider, MAX_DIFF_LINES_PER_SIDE, MAX_HEAD_BLOB_BYTES,
};
use editxr_core::markdown_projection::{display_clusters, text_columns};
use editxr_core::state::FileGitStatus;
use editxr_core::state::{DocumentKey, PathKey};
use editxr_core::Frame;

use super::{render_scrolling_dialog, EditorApp};

/// Direction of changed-hunk navigation (`R935-GIT2-01`, `R935-GIT2-02`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HunkDirection {
    Next,
    Prev,
}

/// Marker lists longer than this are corrupt (`parse_and_diff_checked` bounds each side).
const MAX_HUNK_MARKERS: usize = MAX_DIFF_LINES_PER_SIDE;

const NO_NEXT_HUNK: &str = "No next changed hunk";
const NO_PREV_HUNK: &str = "No previous changed hunk";

/// Whether `msg` is one of the hunk navigation notices that report with error severity (`R935-GIT2-07`).
pub(crate) fn is_git_hunk_notice(msg: &str) -> bool {
    msg == NO_NEXT_HUNK || msg == NO_PREV_HUNK
}

/// Single pass over the markers: the 1-based start line of the nearest changed hunk strictly
/// after (`Next`) or strictly before (`Prev`) `caret_line`. A hunk is a maximal run of
/// consecutive non-`Unchanged` marker lines; no allocation (`R935-GIT2-01`, `R935-GIT2-02`).
fn nearest_hunk_start(
    markers: &[GutterDiffMarker],
    caret_line: usize,
    direction: HunkDirection,
) -> Option<usize> {
    let mut prev_changed_line: Option<usize> = None;
    let mut best: Option<usize> = None;
    for marker in markers {
        if marker.state == LineDiffState::Unchanged {
            prev_changed_line = None;
            continue;
        }
        let continues_run = prev_changed_line.is_some_and(|l| l + 1 == marker.line_number);
        prev_changed_line = Some(marker.line_number);
        if continues_run {
            continue;
        }
        let start = marker.line_number;
        match direction {
            HunkDirection::Next if start > caret_line => return Some(start),
            HunkDirection::Prev if start < caret_line => best = Some(start),
            _ => {}
        }
    }
    best
}

/// Single pass over the `HEAD` diff overlay lines: the 0-based line index of the first changed
/// run strictly after (`Next`) or the last changed run strictly before (`Prev`) `current_top`.
/// Only operation lines after the `@@` header starting with `+` or `-` form changed runs
/// (`R1059-662-GDHK-01`, `R1059-662-GDHK-02`, `R1059-662-GDHK-04`).
fn nearest_overlay_changed_run_start(
    lines: &[String],
    current_top: usize,
    direction: HunkDirection,
) -> Option<usize> {
    let header_idx = lines.iter().position(|line| line.starts_with("@@"))?;
    let mut in_changed_run = false;
    let mut best: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate().skip(header_idx + 1) {
        let changed = line.starts_with('+') || line.starts_with('-');
        if !changed {
            in_changed_run = false;
            continue;
        }
        if in_changed_run {
            continue;
        }
        in_changed_run = true;
        match direction {
            HunkDirection::Next if idx > current_top => return Some(idx),
            HunkDirection::Prev if idx < current_top => best = Some(idx),
            _ => {}
        }
    }
    best
}

/// Identity a blame query is joined to before its result may be shown (`R935-GIT2-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BlameContext {
    document_key: Option<DocumentKey>,
    path_key: Option<PathKey>,
    resolved_path: PathBuf,
    head_oid: String,
    revision: editxr_document::BufferRevision,
    line: usize,
}

struct PendingBlame {
    context: BlameContext,
    rx: Receiver<Result<BlameTooltip, BlameUnavailable>>,
}

struct BlameOverlay {
    context: BlameContext,
    lines: Vec<String>,
}

type BlameWorkerJob = Box<dyn FnOnce() + Send + 'static>;
type BlameWorkerSpawner =
    Arc<dyn Fn(BlameWorkerJob) -> std::io::Result<()> + Send + Sync + 'static>;

fn spawn_blame_worker_thread(job: BlameWorkerJob) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("editxr-git-blame".into())
        .spawn(job)
        .map(|_| ())
}

/// Session state for read-only Git `HEAD` baseline comparison and diff overlay (`#662`).
pub(crate) struct GitViewState {
    provider: Arc<dyn HeadBaselineProvider>,
    /// In-flight background baseline reload started by the periodic refresh (`AUD-GIT-03`).
    reload: Option<Receiver<(PathBuf, HeadBaselineOutcome)>>,
    /// A fresh reload was requested while one was in flight (save, retarget): run once more.
    reload_again: bool,
    /// Path of the most recent reload request, so a retarget requests one reload, not one per frame.
    reload_for: Option<PathBuf>,
    /// Failed path is suppressed only for implicit per-frame retries.
    reload_failed_for: Option<PathBuf>,
    outcome: HeadBaselineOutcome,
    markers: Vec<GutterDiffMarker>,
    file_status: FileGitStatus,
    diff_open: bool,
    diff_lines: Vec<String>,
    /// Horizontal text offset of the open HEAD diff overlay in display cells (`R1168-662-DHP-01..04`).
    diff_pan: usize,
    blame_provider: Arc<dyn BlameProvider>,
    blame_spawner: BlameWorkerSpawner,
    blame_pending: Option<PendingBlame>,
    blame_overlay: Option<BlameOverlay>,
}

impl GitViewState {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            provider: Arc::new(LocalGitHeadProvider),
            reload: None,
            reload_again: false,
            reload_for: None,
            reload_failed_for: None,
            outcome: HeadBaselineOutcome::NoRepository,
            markers: Vec::new(),
            file_status: FileGitStatus::UntrackedOrNoRepo,
            diff_open: false,
            diff_lines: Vec::new(),
            diff_pan: 0,
            blame_provider: Arc::new(LocalGitBlameProvider::default()),
            blame_spawner: Arc::new(spawn_blame_worker_thread),
            blame_pending: None,
            blame_overlay: None,
        }
    }
}

/// Display cells one Left or Right press moves the HEAD diff text (`R1168-662-DHP-01`).
const DIFF_PAN_STEP: usize = 8;

/// The columns of the dialog box the diff rows are drawn in and the largest pan: the box is as
/// wide as the widest row, no wider than the frame leaves room for, and at least 20 cells.
fn diff_pan_geometry(lines: &[String], frame_width: u16) -> (usize, usize) {
    let widest = lines
        .iter()
        .map(|line| text_columns(line))
        .max()
        .unwrap_or(0);
    let view = widest
        .min(usize::from(frame_width).saturating_sub(4))
        .max(20);
    (view, widest.saturating_sub(view))
}

/// `line` from display cell `pan` for `view` cells, cut at whole clusters and padded with spaces to
/// exactly `view` cells so the dialog box keeps its width. A cluster straddling the left edge is
/// replaced by blanks for its visible cells; one straddling the right edge is left out whole.
fn pan_diff_row(line: &str, pan: usize, view: usize) -> String {
    let end = pan + view;
    let mut out = String::new();
    let mut col = 0usize;
    for (_, cluster, columns) in display_clusters(line) {
        let columns = usize::from(columns);
        if col + columns <= pan {
            col += columns;
            continue;
        }
        if col < pan {
            out.extend(std::iter::repeat_n(' ', col + columns - pan));
            col += columns;
            continue;
        }
        if col + columns > end {
            break;
        }
        out.push_str(cluster);
        col += columns;
    }
    let used = text_columns(&out);
    out.extend(std::iter::repeat_n(' ', view.saturating_sub(used)));
    out
}

/// Recovers the worktree root by removing `relative_path`'s components from `resolved_path`.
fn worktree_root_of(resolved_path: &Path, relative_path: &str) -> Option<PathBuf> {
    let mut root = resolved_path.to_path_buf();
    for component in relative_path.rsplit('/') {
        if root.file_name()?.to_str()? != component {
            return None;
        }
        root.pop();
    }
    Some(root)
}

fn blame_overlay_lines(tooltip: &BlameTooltip) -> Vec<String> {
    vec![
        format!("Git blame: line {}", tooltip.line_number),
        format!("Commit: {}", tooltip.commit_hash),
        format!("Author: {}", tooltip.author),
        format!(
            "Time: {} ({})",
            format_blame_time(tooltip.timestamp),
            tooltip.timestamp
        ),
        format!("Summary: {}", tooltip.summary),
        "Read-only blame (Esc to close)".to_owned(),
    ]
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let ca = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let cb = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

impl EditorApp {
    #[allow(dead_code)]
    pub(crate) fn set_head_baseline_provider(&mut self, provider: Box<dyn HeadBaselineProvider>) {
        self.git_view.provider = Arc::from(provider);
    }

    #[allow(dead_code)]
    pub(crate) fn set_blame_provider(&mut self, provider: Arc<dyn BlameProvider>) {
        self.git_view.blame_provider = provider;
    }

    #[cfg(test)]
    fn set_blame_worker_spawner(&mut self, spawner: BlameWorkerSpawner) {
        self.git_view.blame_spawner = spawner;
    }

    /// Identity of the current clean-or-dirty document line, when a baseline is bound.
    fn current_blame_context(&self) -> Option<BlameContext> {
        let HeadBaselineOutcome::Bound(baseline) = &self.git_view.outcome else {
            return None;
        };
        let current = self.session.resolved_path_opt()?;
        if !paths_match(&baseline.resolved_path, current) {
            return None;
        }
        Some(BlameContext {
            document_key: self.editor_state.document_key,
            path_key: self.editor_state.path_key.clone(),
            resolved_path: baseline.resolved_path.clone(),
            head_oid: baseline.head_oid.clone(),
            revision: self.editor_state.document.revision(),
            line: self.cursor_row + 1,
        })
    }

    /// `git.blame_line`: explicit, one-shot, read-only single-line blame (`R935-GIT2-01`, `R935-GIT2-02`).
    pub(crate) fn request_git_blame_line(&mut self) {
        let spawner = Arc::clone(&self.git_view.blame_spawner);
        self.request_git_blame_line_with(|job| spawner(job));
    }

    fn request_git_blame_line_with<F>(&mut self, spawn: F)
    where
        F: FnOnce(BlameWorkerJob) -> std::io::Result<()>,
    {
        if self.git_view.blame_pending.is_some() {
            self.notification = Some("Blame already running".to_owned());
            return;
        }
        let unavailable = |app: &mut Self, why: &str| {
            app.notification = Some(format!("Blame unavailable: {why}"));
        };
        let baseline = match &self.git_view.outcome {
            HeadBaselineOutcome::Bound(baseline) => baseline.clone(),
            HeadBaselineOutcome::NoRepository => {
                unavailable(self, "file is outside a Git repository");
                return;
            }
            HeadBaselineOutcome::UnbornHead { .. } => {
                unavailable(self, "repository HEAD is unborn");
                return;
            }
            HeadBaselineOutcome::Untracked { .. } => {
                unavailable(self, "file is untracked in HEAD");
                return;
            }
            HeadBaselineOutcome::Oversized { .. }
            | HeadBaselineOutcome::Binary { .. }
            | HeadBaselineOutcome::MetadataError { .. } => {
                unavailable(self, "no usable HEAD baseline");
                return;
            }
        };
        if self.editor_state.document.rope().to_bytes() != baseline.content.as_bytes() {
            unavailable(self, "buffer differs from HEAD");
            return;
        }
        let committed_lines = baseline.content.split_inclusive('\n').count();
        if self.cursor_row >= committed_lines {
            unavailable(self, "cursor line is not a committed line");
            return;
        }
        let Some(context) = self.current_blame_context() else {
            unavailable(self, "no usable HEAD baseline");
            return;
        };
        let Some(worktree_root) =
            worktree_root_of(&baseline.resolved_path, &baseline.relative_path)
        else {
            unavailable(self, "invalid request");
            return;
        };
        let request = BlameRequest {
            worktree_root,
            relative_path: baseline.relative_path.clone(),
            head_oid: baseline.head_oid.clone(),
            line: context.line,
        };
        let provider = Arc::clone(&self.git_view.blame_provider);
        let (tx, rx) = mpsc::channel();
        if spawn(Box::new(move || {
            let _ = tx.send(provider.blame_line(&request));
        }))
        .is_err()
        {
            unavailable(self, "could not start query");
            return;
        }
        self.git_view.blame_pending = Some(PendingBlame { context, rx });
        self.notification = Some("Blame requested".to_owned());
    }

    /// Drains a finished blame query, joining it to the context it was requested for and
    /// discarding stale results and overlays (`R935-GIT2-03`, `R935-GIT2-05`).
    pub(crate) fn poll_git_blame(&mut self) {
        let now = self.current_blame_context();
        if self
            .git_view
            .blame_overlay
            .as_ref()
            .is_some_and(|overlay| Some(&overlay.context) != now.as_ref())
        {
            self.git_view.blame_overlay = None;
            self.view_offsets.overlay_scroll = 0;
        }
        let Some(pending) = self.git_view.blame_pending.as_ref() else {
            return;
        };
        let result = match pending.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(BlameUnavailable::Failed),
        };
        let Some(pending) = self.git_view.blame_pending.take() else {
            return;
        };
        if Some(&pending.context) != now.as_ref() {
            self.notification = Some("Stale blame discarded".to_owned());
            return;
        }
        match result {
            Ok(tooltip) if tooltip.line_number == pending.context.line => {
                if self.overlay_arrival_blocked(true, true) {
                    // S2: keep a late blame card from covering an already-open overlay.
                    self.notification =
                        Some("Blame result discarded: another dialog is open".to_owned());
                    return;
                }
                self.git_view.blame_overlay = Some(BlameOverlay {
                    lines: blame_overlay_lines(&tooltip),
                    context: pending.context,
                });
                self.notification = None;
                self.view_offsets.overlay_scroll = 0;
            }
            Ok(_) => self.notification = Some(BlameUnavailable::Malformed.notice().to_owned()),
            Err(why) => self.notification = Some(why.notice().to_owned()),
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn is_git_blame_pending(&self) -> bool {
        self.git_view.blame_pending.is_some()
    }

    #[must_use]
    pub(crate) fn is_git_blame_overlay_open(&self) -> bool {
        self.git_view.blame_overlay.is_some()
    }

    /// True while any read-only Git overlay (HEAD diff or blame) owns the keyboard.
    #[must_use]
    pub(crate) fn is_git_overlay_open(&self) -> bool {
        self.is_git_diff_view_open() || self.is_git_blame_overlay_open()
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn git_blame_overlay_lines(&self) -> Option<&[String]> {
        self.git_view
            .blame_overlay
            .as_ref()
            .map(|o| o.lines.as_slice())
    }

    /// Starts one background `HEAD` baseline reload; the input thread never spawns git for the
    /// periodic refresh (`AUD-GIT-03`). A reload already in flight is not duplicated.
    pub(crate) fn start_git_baseline_reload(&mut self) {
        self.start_git_baseline_reload_with(|job| {
            std::thread::Builder::new()
                .name("editxr-git-baseline".into())
                .spawn(job)
                .map(|_| ())
        });
    }

    pub(crate) fn start_git_baseline_reload_with<F>(&mut self, spawn: F)
    where
        F: FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    {
        let Some(path) = self.session.resolved_path_opt().map(Path::to_path_buf) else {
            return;
        };
        if self.git_view.reload.is_some() {
            self.git_view.reload_again = true;
            return;
        }
        self.git_view.reload_failed_for = None;
        self.git_view.reload_for = Some(path.clone());
        let provider = Arc::clone(&self.git_view.provider);
        let (tx, rx) = mpsc::channel();
        let spawned = spawn(Box::new(move || {
            let outcome = provider.load_head_baseline(&path);
            let _ = tx.send((path, outcome));
        }));
        if spawned.is_ok() {
            self.git_view.reload = Some(rx);
        } else {
            self.git_view.reload_failed_for = self.git_view.reload_for.take();
            self.git_view.reload_again = false;
        }
    }

    /// Applies a finished background reload for the still-current path. A deadline expiry keeps
    /// the previous display (`AUD-GIT-03-C`).
    pub(crate) fn poll_git_baseline_reload(&mut self) {
        let Some(rx) = self.git_view.reload.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((path, outcome)) => {
                self.git_view.reload = None;
                let timed_out = matches!(
                    &outcome,
                    HeadBaselineOutcome::MetadataError { reason, .. }
                        if reason == editxr_core::git::GIT_READ_TIMED_OUT
                );
                let current = self
                    .session
                    .resolved_path_opt()
                    .is_some_and(|cur| paths_match(&path, cur));
                // A newer request queued while this worker ran supersedes its result (R935-GIT-05):
                // publish only the latest request's outcome, never an interim one.
                let superseded = std::mem::take(&mut self.git_view.reload_again);
                if current && !timed_out && !superseded {
                    self.apply_git_baseline_outcome(outcome);
                }
                if superseded || !current {
                    self.start_git_baseline_reload();
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.git_view.reload = None;
                self.git_view.reload_failed_for = self.git_view.reload_for.take();
                if std::mem::take(&mut self.git_view.reload_again) {
                    self.start_git_baseline_reload();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn git_baseline_reload_state(&self) -> (bool, bool, bool) {
        (
            self.git_view.reload.is_some(),
            self.git_view.reload_for.is_some(),
            self.git_view.reload_again,
        )
    }

    /// Test helper: waits for the background baseline reload (and any queued re-run) to be applied.
    #[cfg(test)]
    pub(crate) fn settle_git_baseline(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            self.poll_git_baseline_reload();
            if self.git_view.reload.is_none() && !self.git_view.reload_again {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "baseline reload hung");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Replaces the bound baseline and resets open diff scroll when the HEAD OID changes for the
    /// same canonical path (`R1071-662-GDRO-01..02`).
    fn apply_git_baseline_outcome(&mut self, outcome: HeadBaselineOutcome) {
        let head_changed = matches!(
            (&self.git_view.outcome, &outcome),
            (
                HeadBaselineOutcome::Bound(prev),
                HeadBaselineOutcome::Bound(next),
            ) if paths_match(&prev.resolved_path, &next.resolved_path)
                && prev.head_oid != next.head_oid
        );
        if self.git_view.diff_open && head_changed {
            self.view_offsets.overlay_scroll = 0;
        }
        let same_identity = matches!(
            (&self.git_view.outcome, &outcome),
            (
                HeadBaselineOutcome::Bound(prev),
                HeadBaselineOutcome::Bound(next),
            ) if paths_match(&prev.resolved_path, &next.resolved_path)
                && prev.head_oid == next.head_oid
        );
        if !same_identity {
            self.git_view.diff_pan = 0;
        }
        self.git_view.outcome = outcome;
        self.recompute_git_diff();
    }

    /// Synchronous bind for tests; production binds only through the worker reload (`AUD-GIT-03`).
    #[cfg(test)]
    pub(crate) fn bind_git_baseline(&mut self) {
        let outcome = self
            .session
            .resolved_path_opt()
            .map(Path::to_path_buf)
            .map_or(HeadBaselineOutcome::NoRepository, |path| {
                self.git_view.provider.load_head_baseline(&path)
            });
        self.apply_git_baseline_outcome(outcome);
    }

    /// Recomputes live line-diff markers and `FileGitStatus` against the bound `HEAD` baseline (`R935-GIT-02`, `R935-GIT-04`, `R935-GIT-05`, `R935-GIT-06`).
    pub(crate) fn recompute_git_diff(&mut self) {
        // Verify canonical path binding: if the session path changed (e.g. Save As or detach), rebind first.
        let current_path = self.session.resolved_path_opt().map(Path::to_path_buf);
        let bound_matches = match (&self.git_view.outcome, current_path.as_deref()) {
            (HeadBaselineOutcome::Bound(b), Some(cur)) => paths_match(&b.resolved_path, cur),
            (
                HeadBaselineOutcome::UnbornHead { resolved_path }
                | HeadBaselineOutcome::Untracked { resolved_path, .. }
                | HeadBaselineOutcome::Oversized { resolved_path, .. }
                | HeadBaselineOutcome::Binary { resolved_path, .. }
                | HeadBaselineOutcome::MetadataError { resolved_path, .. },
                Some(cur),
            ) => paths_match(resolved_path, cur),
            (HeadBaselineOutcome::NoRepository, None) => true,
            _ => false,
        };
        if !bound_matches {
            // A retarget never reads git on the input thread: show nothing until the worker answers.
            self.git_view.outcome = HeadBaselineOutcome::NoRepository;
            if current_path.is_some()
                && self.git_view.reload_for != current_path
                && self.git_view.reload_failed_for != current_path
            {
                self.start_git_baseline_reload();
            }
        }

        let current_bytes = self.editor_state.document.rope().to_bytes();
        let current_text = String::from_utf8_lossy(&current_bytes);

        match &self.git_view.outcome {
            HeadBaselineOutcome::Bound(baseline) => {
                self.git_view.file_status = if current_text.as_ref() == baseline.content {
                    FileGitStatus::Clean
                } else {
                    FileGitStatus::Modified
                };
                self.git_view.markers =
                    parse_and_diff_checked(&baseline.content, current_text.as_ref())
                        .unwrap_or_default();
            }
            HeadBaselineOutcome::Oversized { .. } | HeadBaselineOutcome::Binary { .. } => {
                self.git_view.file_status = FileGitStatus::Modified;
                self.git_view.markers.clear();
            }
            HeadBaselineOutcome::NoRepository
            | HeadBaselineOutcome::UnbornHead { .. }
            | HeadBaselineOutcome::Untracked { .. }
            | HeadBaselineOutcome::MetadataError { .. } => {
                self.git_view.file_status = FileGitStatus::UntrackedOrNoRepo;
                self.git_view.markers.clear();
            }
        }

        if self.git_view.diff_open {
            self.git_view.diff_lines = self.build_git_diff_overlay_lines(current_text.as_ref());
            self.git_view.diff_pan = self.clamped_git_diff_pan();
        }
    }

    fn build_git_diff_overlay_lines(&self, current_text: &str) -> Vec<String> {
        match &self.git_view.outcome {
            HeadBaselineOutcome::Bound(baseline) => format_readonly_head_diff(
                &baseline.relative_path,
                &baseline.head_oid,
                &baseline.content,
                current_text,
            ),
            HeadBaselineOutcome::Oversized { blob_bytes, .. } => vec![
                "HEAD diff view".to_owned(),
                format!(
                    "No HEAD baseline diff: committed HEAD blob ({blob_bytes} bytes) exceeds 4 MiB ({MAX_HEAD_BLOB_BYTES} bytes) limit."
                ),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
            HeadBaselineOutcome::Binary { .. } => vec![
                "HEAD diff view".to_owned(),
                "No HEAD baseline: committed HEAD object is binary.".to_owned(),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
            HeadBaselineOutcome::Untracked { .. } => vec![
                "HEAD diff view".to_owned(),
                "No HEAD baseline: file is untracked in HEAD.".to_owned(),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
            HeadBaselineOutcome::UnbornHead { .. } => vec![
                "HEAD diff view".to_owned(),
                "No HEAD baseline: repository HEAD is unborn.".to_owned(),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
            HeadBaselineOutcome::NoRepository => vec![
                "HEAD diff view".to_owned(),
                "No HEAD baseline: file is outside a Git repository.".to_owned(),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
            HeadBaselineOutcome::MetadataError { reason, .. } => vec![
                "HEAD diff view".to_owned(),
                format!("No HEAD baseline: Git metadata unavailable ({reason})."),
                "Read-only HEAD diff view (Esc to close)".to_owned(),
            ],
        }
    }

    #[must_use]
    pub(crate) fn has_bound_git_baseline(&self) -> bool {
        matches!(self.git_baseline_outcome(), HeadBaselineOutcome::Bound(_))
    }

    #[must_use]
    pub(crate) fn git_baseline_outcome(&self) -> &HeadBaselineOutcome {
        &self.git_view.outcome
    }

    /// Palette admission for the hunk commands from current state (`R935-GIT2-05`).
    fn git_hunk_admission(&self) -> GitHunkAdmission {
        if !self.has_bound_git_baseline() {
            GitHunkAdmission::NoBaseline
        } else if self
            .git_view
            .markers
            .iter()
            .any(|m| m.state != LineDiffState::Unchanged)
        {
            GitHunkAdmission::Available
        } else {
            GitHunkAdmission::NoHunks
        }
    }

    pub(crate) fn refresh_git_hunk_admission(&mut self) {
        // Rebind and recompute first so admission never reflects a prior path or commit.
        self.recompute_git_diff();
        let admission = self.git_hunk_admission();
        self.command_palette.set_git_hunk_admission(admission);
    }

    /// Moves the primary caret to the nearest changed hunk start; read-only (`R935-GIT2-01..06`).
    pub(crate) fn navigate_git_hunk(&mut self, direction: HunkDirection) {
        if self.git_view.diff_open {
            self.notification = Some("Cannot navigate hunks: HEAD diff view is open".to_owned());
            return;
        }
        if self.has_secondary_cursors() {
            self.notification = Some("Cannot navigate hunks: multiple cursors".to_owned());
            return;
        }
        if !self.raw_view {
            self.notification = Some("Cannot navigate hunks: raw source view required".to_owned());
            return;
        }
        // Recompute so a prior path or commit's markers are never navigated (`R935-GIT2-06`).
        self.recompute_git_diff();
        if !self.has_bound_git_baseline() {
            self.notification = Some("Cannot navigate hunks: no HEAD baseline".to_owned());
            return;
        }
        if self.git_view.markers.len() > MAX_HUNK_MARKERS {
            self.notification = Some("Cannot navigate hunks: marker list too large".to_owned());
            return;
        }
        if !self
            .git_view
            .markers
            .iter()
            .any(|m| m.state != LineDiffState::Unchanged)
        {
            self.notification =
                Some("Cannot navigate hunks: no changed hunks against HEAD".to_owned());
            return;
        }
        let caret_line = self.cursor_row + 1;
        let Some(target) = nearest_hunk_start(&self.git_view.markers, caret_line, direction) else {
            self.notification = Some(
                match direction {
                    HunkDirection::Next => NO_NEXT_HUNK,
                    HunkDirection::Prev => NO_PREV_HUNK,
                }
                .to_owned(),
            );
            return;
        };
        self.cancel_modal_operator();
        self.clear_selection();
        self.cursor_row = target - 1;
        self.cursor_col = 0;
        self.clamp_cursor();
        self.goal_screen_col = None;
        self.caret_focus = Some(self.cursor_row);
        self.notification = None;
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn git_file_status(&self) -> FileGitStatus {
        self.git_view.file_status
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn git_diff_markers(&self) -> &[GutterDiffMarker] {
        &self.git_view.markers
    }

    pub(crate) fn open_git_diff_view(&mut self) {
        let current_bytes = self.editor_state.document.rope().to_bytes();
        let current_text = String::from_utf8_lossy(&current_bytes);
        self.git_view.diff_lines = self.build_git_diff_overlay_lines(current_text.as_ref());
        self.git_view.diff_open = true;
        self.git_view.diff_pan = 0;
        self.notification = None;
        self.view_offsets.overlay_scroll = 0;
    }

    pub(crate) fn close_git_diff_view(&mut self) {
        self.git_view.diff_open = false;
        self.git_view.diff_pan = 0;
        self.notification = None;
        self.view_offsets.overlay_scroll = 0;
    }

    #[must_use]
    pub(crate) fn is_git_diff_view_open(&self) -> bool {
        self.git_view.diff_open
    }

    #[allow(dead_code)]
    #[must_use]
    pub(crate) fn git_diff_overlay_lines(&self) -> &[String] {
        &self.git_view.diff_lines
    }

    /// Scrolls the open `HEAD` diff overlay to the next or previous changed run, clamped
    /// identically to `scroll_overlay` (`R1059-662-GDHK-01..05`).
    fn scroll_git_diff_overlay_hunk(&mut self, direction: HunkDirection) {
        let no_hunk_notice = match direction {
            HunkDirection::Next => NO_NEXT_HUNK,
            HunkDirection::Prev => NO_PREV_HUNK,
        };
        let total = self.git_view.diff_lines.len();
        let capacity = usize::from(self.viewport.1).saturating_sub(2);
        if total <= capacity {
            self.notification = Some(no_hunk_notice.to_owned());
            return;
        }
        let rows = capacity.saturating_sub(1).max(1);
        let last = total - rows;
        let current_top = self.view_offsets.overlay_scroll.min(last);
        let Some(target) =
            nearest_overlay_changed_run_start(&self.git_view.diff_lines, current_top, direction)
        else {
            self.notification = Some(no_hunk_notice.to_owned());
            return;
        };
        let clamped = target.min(last);
        if clamped == current_top {
            self.notification = Some(no_hunk_notice.to_owned());
            return;
        }
        self.view_offsets.overlay_scroll = clamped;
        self.notification = None;
    }

    /// The stored pan limited to what the current rows and frame width can show.
    fn clamped_git_diff_pan(&self) -> usize {
        let (_, max_pan) = diff_pan_geometry(&self.git_view.diff_lines, self.viewport.0);
        self.git_view.diff_pan.min(max_pan)
    }

    /// Moves the open HEAD diff text one step left or right, clamped (`R1168-662-DHP-01`).
    fn pan_git_diff_overlay(&mut self, right: bool) {
        let (_, max_pan) = diff_pan_geometry(&self.git_view.diff_lines, self.viewport.0);
        let current = self.clamped_git_diff_pan();
        self.git_view.diff_pan = if right {
            current.saturating_add(DIFF_PAN_STEP).min(max_pan)
        } else {
            current.saturating_sub(DIFF_PAN_STEP)
        };
    }

    /// Jumps the open HEAD diff horizontal pan to the left or right edge (`R1212-662-DHPE-01..03`).
    fn pan_git_diff_overlay_edge(&mut self, right: bool) {
        self.git_view.diff_pan = if right {
            diff_pan_geometry(&self.git_view.diff_lines, self.viewport.0).1
        } else {
            0
        };
    }

    pub(crate) fn try_git_diff_key(&mut self, key: &str) -> bool {
        if let Some(overlay) = self.git_view.blame_overlay.as_ref() {
            if matches!(key, "esc" | "q" | "ctrl+g" | "ctrl+c" | "ctrl+[") {
                self.git_view.blame_overlay = None;
                self.notification = None;
                self.view_offsets.overlay_scroll = 0;
            } else {
                let total = overlay.lines.len();
                let scroll_key = match key {
                    "j" => "down",
                    "k" => "up",
                    "space" | " " => "page-down",
                    "b" => "page-up",
                    other => other,
                };
                self.scroll_overlay(scroll_key, total);
            }
            return true;
        }
        if self.git_view.diff_open {
            match key {
                "esc" | "ctrl+d" | "ctrl+g" | "q" | "ctrl+c" | "ctrl+[" => {
                    self.close_git_diff_view();
                }
                "left" | "h" => self.pan_git_diff_overlay(false),
                "right" | "l" => self.pan_git_diff_overlay(true),
                "0" => self.pan_git_diff_overlay_edge(false),
                "$" => self.pan_git_diff_overlay_edge(true),
                "n" => self.scroll_git_diff_overlay_hunk(HunkDirection::Next),
                "p" => self.scroll_git_diff_overlay_hunk(HunkDirection::Prev),
                "j" => self.scroll_overlay("down", self.git_view.diff_lines.len()),
                "k" => self.scroll_overlay("up", self.git_view.diff_lines.len()),
                "g" | "ctrl+home" => self.scroll_overlay("home", self.git_view.diff_lines.len()),
                "G" | "ctrl+end" => self.scroll_overlay("end", self.git_view.diff_lines.len()),
                // R1067-662-01..03: less-style Space/b paging is scoped to the open diff overlay.
                "space" | " " => self.scroll_overlay("page-down", self.git_view.diff_lines.len()),
                "b" => self.scroll_overlay("page-up", self.git_view.diff_lines.len()),
                _ => {
                    let total = self.git_view.diff_lines.len();
                    self.scroll_overlay(key, total);
                }
            }
            return true;
        }
        if key == "ctrl+d" {
            self.open_git_diff_view();
            return true;
        }
        // R1055-662-GHKEY-01..05: default profile Alt+N / Alt+P changed-hunk navigation.
        if self.modal_editing.mode == super::modal_editing::Mode::Disabled && !self.emacs.enabled {
            match key {
                "alt+n" => {
                    self.navigate_git_hunk(HunkDirection::Next);
                    return true;
                }
                "alt+p" => {
                    self.navigate_git_hunk(HunkDirection::Prev);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    #[must_use]
    pub(crate) fn git_gutter_char_for_line(&self, line_number_1based: usize) -> char {
        if !self.has_bound_git_baseline() || self.git_view.markers.is_empty() {
            return ' ';
        }
        self.git_view
            .markers
            .get(line_number_1based.saturating_sub(1))
            .filter(|m| m.line_number == line_number_1based)
            .or_else(|| {
                self.git_view
                    .markers
                    .iter()
                    .find(|m| m.line_number == line_number_1based)
            })
            .map_or(' ', |m| m.glyph().chars().next().unwrap_or(' '))
    }

    #[must_use]
    pub(crate) fn git_gutter_markers_for_labels(
        &self,
        labels: &[Option<usize>],
    ) -> Vec<Option<char>> {
        labels
            .iter()
            .map(|label| label.map(|line_num| self.git_gutter_char_for_line(line_num)))
            .collect()
    }

    pub(crate) fn attach_git_gutter_markers(&self, frame: &mut Frame, labels: &[Option<usize>]) {
        let markers = self.git_gutter_markers_for_labels(labels);
        frame.set_gutter_diff_markers(markers);
    }

    pub(crate) fn render_git_diff_overlay(
        &self,
        frame: &mut Frame,
        width: u16,
        height: u16,
        theme: &editxr_core::theme::Theme,
        mode: editxr_core::theme::ColorMode,
    ) {
        let panned;
        let lines = if let Some(overlay) = self.git_view.blame_overlay.as_ref() {
            overlay.lines.as_slice()
        } else {
            let pan = self.clamped_git_diff_pan();
            if pan == 0 {
                self.git_view.diff_lines.as_slice()
            } else {
                let (view, _) = diff_pan_geometry(&self.git_view.diff_lines, width);
                panned = self
                    .git_view
                    .diff_lines
                    .iter()
                    .map(|line| pan_diff_row(line, pan, view))
                    .collect::<Vec<_>>();
                panned.as_slice()
            }
        };
        render_scrolling_dialog(
            frame,
            lines,
            width,
            height,
            self.view_offsets.overlay_scroll,
            theme,
            mode,
        );
    }
}

#[cfg(test)]
#[path = "git_diff_q_close_tests.rs"]
mod git_diff_q_close_tests;

#[cfg(test)]
#[path = "git_blame_ctrl_c_close_tests.rs"]
mod git_blame_ctrl_c_close_tests;

#[cfg(test)]
#[path = "git_diff_ctrl_home_end_tests.rs"]
mod git_diff_ctrl_home_end_tests;

#[cfg(test)]
#[path = "git_diff_refresh_overlay_tests.rs"]
mod git_diff_refresh_overlay_tests;

#[cfg(test)]
#[path = "git_blame_q_close_tests.rs"]
mod git_blame_q_close_tests;

#[cfg(test)]
#[path = "git_blame_ctrl_g_close_tests.rs"]
mod git_blame_ctrl_g_close_tests;

#[cfg(test)]
#[path = "git_diff_ctrl_g_close_tests.rs"]
mod git_diff_ctrl_g_close_tests;

#[cfg(test)]
#[path = "head_diff_ctrl_c_close_tests.rs"]
mod head_diff_ctrl_c_close_tests;

#[cfg(test)]
#[path = "git_blame_spawn_failure_tests.rs"]
mod git_blame_spawn_failure_tests;

#[cfg(test)]
#[path = "git_blame_space_b_tests.rs"]
mod git_blame_space_b_tests;

#[cfg(test)]
#[path = "git_diff_horizontal_pan_tests.rs"]
mod git_diff_horizontal_pan_tests;

#[cfg(test)]
#[path = "git_diff_pan_edges_tests.rs"]
mod git_diff_pan_edges_tests;

#[cfg(test)]
#[path = "git_blame_j_k_scroll_tests.rs"]
mod git_blame_j_k_scroll_tests;

#[cfg(test)]
#[path = "git_diff_h_l_pan_tests.rs"]
mod git_diff_h_l_pan_tests;

#[cfg(test)]
#[path = "git_diff_space_b_tests.rs"]
mod git_diff_space_b_tests;

#[cfg(test)]
#[path = "git_overlay_ctrl_bracket_close_tests.rs"]
mod git_overlay_ctrl_bracket_close_tests;
