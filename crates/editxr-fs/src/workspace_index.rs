//! The shared incremental workspace document index (DOCS-05, #1419).
//!
//! This is the `workspace_inventory` owner named by the FOUND-01 contract
//! (`spec/architecture/shared-indexing-ownership.json`): one root-scoped file
//! inventory and one versioned change feed that both the document explorer
//! and the knowledge graph consume. It exposes a lightweight path snapshot, so
//! an explorer can ship before any graph storage exists.
//!
//! # Shape
//!
//! - [`cold_scan`] is the only code that enumerates directories. It runs inside
//!   a [`ScanJob`], which owns everything it needs and is `Send + 'static`, so
//!   [`WorkspaceIndex::spawn_scan`] can run it on a worker thread and keep
//!   filesystem I/O off the input thread (DOCS-05-R3).
//! - [`WorkspaceIndex`] is a pure state machine: it never touches the disk.
//!   Watcher workers turn events into [`FsChange`] values with [`observe`]
//!   (one `lstat` per path component) and the index applies them.
//!
//! # Rules
//!
//! - **Authorized roots only (R1).** Roots are workspace-relative and come
//!   from the caller's access grant. A root that is missing, escapes, or is
//!   reached through a symlinked component is reported, never followed.
//! - **Symlinks are never followed (R1).** Every symlink is skipped and
//!   counted, so cycles and escapes cannot occur by construction.
//! - **Bounded (INV-011).** File, byte and depth budgets cut the scan off
//!   deterministically (byte-ordered, depth-first) and the cut is
//!   reported as partial [`Coverage`], never hidden.
//! - **Versioned feed, late completions discarded (R2).** Every published
//!   change bumps the version. A scan whose epoch is not the latest, or an
//!   observation based on a version older than the last change to its path,
//!   is rejected with [`Rejected::LateCompletion`].
//! - **Overlays are session-private (R2).** Unsaved state is kept per
//!   [`Principal`], merged only into that principal's snapshot, never written
//!   into disk results, and never published on the shared feed.
//! - **Freshness is visible (R3).** [`WorkspaceIndex::events_dropped`] marks
//!   the index stale. It keeps answering from the last snapshot while a
//!   cancellable rescan runs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Longest accepted relative identity, in bytes.
pub const MAX_REL_PATH_BYTES: usize = 4096;
/// Changes retained on the shared feed. Consumers that fall further behind
/// take a fresh [`WorkspaceIndex::snapshot`] instead.
pub const FEED_CAPACITY: usize = 1024;
/// Per-path change stamps retained for staleness checks. When the table is
/// full it is cleared and the staleness horizon moves to the current version,
/// so older observations are refused conservatively.
pub const TOUCH_CAPACITY: usize = 4096;

/// A deterministic, workspace-relative file identity: `/`-separated, UTF-8,
/// no empty, `.` or `..` components, no backslash or NUL.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath(String);

/// Why a string is not a [`RelPath`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelPathError {
    /// The string is empty.
    Empty,
    /// The string starts with `/`.
    Absolute,
    /// The string contains `\`, which is ambiguous across platforms.
    Backslash,
    /// The string contains NUL.
    Nul,
    /// A component is `.` or `..`.
    DotComponent,
    /// A component is empty (`a//b`, trailing `/`).
    EmptyComponent,
    /// The string is longer than [`MAX_REL_PATH_BYTES`].
    TooLong,
}

impl RelPath {
    /// Validates `s` as a relative identity.
    ///
    /// # Errors
    ///
    /// The first [`RelPathError`] rule `s` breaks.
    pub fn parse(s: &str) -> Result<Self, RelPathError> {
        if s.is_empty() {
            return Err(RelPathError::Empty);
        }
        if s.len() > MAX_REL_PATH_BYTES {
            return Err(RelPathError::TooLong);
        }
        if s.starts_with('/') {
            return Err(RelPathError::Absolute);
        }
        if s.contains('\\') {
            return Err(RelPathError::Backslash);
        }
        if s.contains('\0') {
            return Err(RelPathError::Nul);
        }
        for c in s.split('/') {
            if c.is_empty() {
                return Err(RelPathError::EmptyComponent);
            }
            if c == "." || c == ".." {
                return Err(RelPathError::DotComponent);
            }
        }
        Ok(Self(s.to_owned()))
    }

    /// The identity as a `/`-separated string.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn components(&self) -> std::str::Split<'_, char> {
        self.0.split('/')
    }

    fn within(&self, root: &str) -> bool {
        root.is_empty()
            || self
                .0
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// An explicit ignore rule. There are no implicit ignores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoreRule {
    /// Skip every directory with exactly this name.
    DirName(String),
    /// Skip every file whose name ends with this suffix.
    Suffix(String),
}

/// What the index may enumerate and how much.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexConfig {
    /// Authorized workspace-relative roots. `""` means the whole workspace.
    pub roots: Vec<String>,
    /// Explicit ignore rules.
    pub ignore: Vec<IgnoreRule>,
    /// Most files the index holds.
    pub max_files: usize,
    /// Most total file bytes the index holds.
    pub max_bytes: u64,
    /// Deepest directory level below a root that is descended into (the
    /// root's direct children are level 1).
    pub max_depth: usize,
}

impl IndexConfig {
    fn dir_ignored(&self, name: &str) -> bool {
        self.ignore
            .iter()
            .any(|r| matches!(r, IgnoreRule::DirName(d) if d == name))
    }

    fn file_ignored(&self, name: &str) -> bool {
        self.ignore
            .iter()
            .any(|r| matches!(r, IgnoreRule::Suffix(s) if name.ends_with(s.as_str())))
    }

    fn path_ignored(&self, p: &RelPath) -> bool {
        let comps: Vec<&str> = p.components().collect();
        let (file, dirs) = comps.split_last().map_or(("", &[][..]), |(f, d)| (*f, d));
        dirs.iter().any(|d| self.dir_ignored(d)) || self.file_ignored(file)
    }

    /// Valid roots with nested roots folded into their ancestors, plus the
    /// number rejected as malformed.
    fn normalized_roots(&self) -> (Vec<String>, u64) {
        let mut ok: BTreeSet<String> = BTreeSet::new();
        let mut rejected = 0;
        for r in &self.roots {
            if r.is_empty() {
                ok.insert(String::new());
            } else if RelPath::parse(r).is_ok() {
                ok.insert(r.clone());
            } else {
                rejected += 1;
            }
        }
        let all: Vec<String> = ok.into_iter().collect();
        let kept = all
            .iter()
            .filter(|r| {
                !all.iter().any(|o| {
                    o != *r
                        && (o.is_empty()
                            || r.strip_prefix(o.as_str())
                                .is_some_and(|x| x.starts_with('/')))
                })
            })
            .cloned()
            .collect();
        (kept, rejected)
    }

    fn root_of(&self, p: &RelPath) -> Option<String> {
        self.normalized_roots().0.into_iter().find(|r| p.within(r))
    }

    fn depth_below_root(p: &RelPath, root: &str) -> usize {
        let total = p.components().count();
        let root_len = if root.is_empty() {
            0
        } else {
            root.split('/').count()
        };
        // directories strictly between the root and the file
        total.saturating_sub(root_len + 1)
    }
}

/// Why coverage is partial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PartialReason {
    /// The file budget stopped the scan.
    FileBudget,
    /// Files were skipped to stay within the byte budget.
    ByteBudget,
    /// Directories deeper than the depth budget were not descended.
    DepthBudget,
    /// A directory or file could not be read.
    PermissionDenied,
    /// A name is not valid UTF-8 or not a valid identity.
    InvalidName,
    /// A symlink was skipped (never followed).
    SymlinkSkipped,
    /// An authorized root does not exist.
    RootMissing,
    /// A root is malformed, not a directory, or reached through a symlink.
    RootRejected,
    /// The scan was cancelled.
    Cancelled,
}

/// What a scan or the index could not see, with counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Coverage {
    /// Reason to number of occurrences observed. Budget reasons count the
    /// occurrences seen before the cut, not everything beyond it.
    pub reasons: BTreeMap<PartialReason, u64>,
}

impl Coverage {
    /// True when nothing was skipped.
    pub fn is_complete(&self) -> bool {
        self.reasons.is_empty()
    }

    fn note(&mut self, r: PartialReason) {
        *self.reasons.entry(r).or_insert(0) += 1;
    }
}

/// What the index knows about a file on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMeta {
    /// Length in bytes.
    pub len: u64,
}

/// The output of [`cold_scan`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScanResult {
    /// Every indexed file.
    pub entries: BTreeMap<RelPath, EntryMeta>,
    /// What was skipped.
    pub coverage: Coverage,
}

/// Cooperative cancellation shared between the index and a scan job.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }
    /// Requests cancellation; the scan stops at its next entry.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    /// Whether cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

fn lstat_is_dir_without_symlinks(workspace: &Path, rel: &str) -> Result<bool, PartialReason> {
    let mut p = workspace.to_path_buf();
    for c in rel.split('/').filter(|c| !c.is_empty()) {
        p.push(c);
        match fs::symlink_metadata(&p) {
            // `lstat` reports a symlink as neither a directory nor a file, so a
            // symlinked component (and anything that is not a directory) is refused.
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(PartialReason::RootRejected),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(PartialReason::RootMissing)
            }
            Err(_) => return Err(PartialReason::PermissionDenied),
        }
    }
    Ok(true)
}

/// Enumerates the authorized roots of `workspace` under `cfg`.
///
/// Deterministic: each directory's entries are read in byte order of their
/// names, its files before its subdirectories, depth first, so budget
/// cut-offs always fall at the same place.
pub fn cold_scan(workspace: &Path, cfg: &IndexConfig, cancel: &CancelToken) -> ScanResult {
    let mut out = ScanResult::default();
    let (roots, rejected) = cfg.normalized_roots();
    for _ in 0..rejected {
        out.coverage.note(PartialReason::RootRejected);
    }
    let mut bytes: u64 = 0;
    for root in roots {
        if let Err(r) = lstat_is_dir_without_symlinks(workspace, &root) {
            out.coverage.note(r);
            continue;
        }
        // (relative dir, depth)
        let mut stack: Vec<(String, usize)> = vec![(root, 0)];
        while let Some((dir, depth)) = stack.pop() {
            if cancel.is_cancelled() {
                out.coverage.note(PartialReason::Cancelled);
                return out;
            }
            let abs = if dir.is_empty() {
                workspace.to_path_buf()
            } else {
                workspace.join(&dir)
            };
            let Ok(rd) = fs::read_dir(&abs) else {
                out.coverage.note(PartialReason::PermissionDenied);
                continue;
            };
            let mut names: Vec<(String, fs::FileType)> = Vec::new();
            for ent in rd {
                let Ok(ent) = ent else {
                    out.coverage.note(PartialReason::PermissionDenied);
                    continue;
                };
                let Ok(ft) = ent.file_type() else {
                    out.coverage.note(PartialReason::PermissionDenied);
                    continue;
                };
                match ent.file_name().into_string() {
                    Ok(n) => names.push((n, ft)),
                    Err(_) => out.coverage.note(PartialReason::InvalidName),
                }
            }
            names.sort_by(|a, b| a.0.cmp(&b.0));
            let mut subdirs: Vec<String> = Vec::new();
            for (name, ft) in names {
                if cancel.is_cancelled() {
                    out.coverage.note(PartialReason::Cancelled);
                    return out;
                }
                let rel = if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                };
                if ft.is_symlink() {
                    out.coverage.note(PartialReason::SymlinkSkipped);
                } else if ft.is_dir() {
                    if cfg.dir_ignored(&name) {
                        continue;
                    }
                    if depth + 1 > cfg.max_depth {
                        out.coverage.note(PartialReason::DepthBudget);
                        continue;
                    }
                    subdirs.push(rel);
                } else if ft.is_file() {
                    if cfg.file_ignored(&name) {
                        continue;
                    }
                    let Ok(rp) = RelPath::parse(&rel) else {
                        out.coverage.note(PartialReason::InvalidName);
                        continue;
                    };
                    if out.entries.len() >= cfg.max_files {
                        out.coverage.note(PartialReason::FileBudget);
                        return out;
                    }
                    let Ok(m) = fs::symlink_metadata(workspace.join(&rel)) else {
                        out.coverage.note(PartialReason::PermissionDenied);
                        continue;
                    };
                    if bytes.saturating_add(m.len()) > cfg.max_bytes {
                        out.coverage.note(PartialReason::ByteBudget);
                        continue;
                    }
                    bytes += m.len();
                    out.entries.insert(rp, EntryMeta { len: m.len() });
                }
                // sockets, fifos and devices are not documents
            }
            // reverse so the stack pops subdirectories in ascending order
            for s in subdirs.into_iter().rev() {
                stack.push((s, depth + 1));
            }
        }
    }
    out
}

/// What a watcher worker observes for one path: the file's metadata if it is
/// a regular file reached without any symlinked component, otherwise `None`.
pub fn observe(workspace: &Path, path: &RelPath) -> Option<EntryMeta> {
    let mut p = workspace.to_path_buf();
    let comps: Vec<&str> = path.components().collect();
    for (i, c) in comps.iter().enumerate() {
        p.push(c);
        // `lstat` never follows: a symlink is neither `is_file` nor `is_dir`.
        let m = fs::symlink_metadata(&p).ok()?;
        if i + 1 == comps.len() {
            return m.is_file().then_some(EntryMeta { len: m.len() });
        }
        if !m.is_dir() {
            return None;
        }
    }
    None
}

/// How current the index is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Every change since the last scan was applied.
    Fresh,
    /// Events were lost or a scan never completed; answers may be old.
    Stale,
    /// A rescan is in flight; answers come from the last snapshot.
    Rescanning,
}

/// The session a set of unsaved overlays belongs to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Principal(pub String);

/// A change observed by a watcher worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsChange {
    /// A file was created or saved.
    Upserted {
        /// The file.
        path: RelPath,
        /// Its observed metadata.
        meta: EntryMeta,
    },
    /// A file was deleted.
    Removed {
        /// The file.
        path: RelPath,
    },
    /// A file was renamed.
    Renamed {
        /// The old identity.
        from: RelPath,
        /// The new identity.
        to: RelPath,
        /// Metadata observed at the new identity.
        meta: EntryMeta,
    },
}

/// What a published change did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    /// A new entry.
    Added(RelPath),
    /// An existing entry changed.
    Modified(RelPath),
    /// An entry went away.
    Removed(RelPath),
    /// An entry moved.
    Renamed {
        /// The old identity.
        from: RelPath,
        /// The new identity.
        to: RelPath,
    },
    /// A scan replaced the inventory; consumers re-read the snapshot.
    Rebuilt,
}

/// One entry on the shared feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexChange {
    /// The index version this change produced.
    pub version: u64,
    /// What changed.
    pub kind: ChangeKind,
}

/// Why the index refused a completion or change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejected {
    /// A newer scan or change superseded it.
    LateCompletion,
    /// The scan was cancelled.
    Cancelled,
    /// The path is outside every authorized root.
    OutsideRoots,
    /// An explicit ignore rule matches the path.
    Ignored,
    /// Adding the file would exceed the file budget.
    FileBudget,
    /// Adding the bytes would exceed the byte budget.
    ByteBudget,
    /// The file is deeper than the depth budget.
    DepthBudget,
}

/// One row of a [`PathSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotEntry {
    /// The file.
    pub path: RelPath,
    /// Disk length, or `None` for an unsaved file that is not on disk.
    pub len: Option<u64>,
    /// Whether the requesting principal has unsaved changes for it.
    pub unsaved: bool,
}

/// A lightweight, sorted path listing for one principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSnapshot {
    /// The shared disk version this snapshot reflects.
    pub version: u64,
    /// How current it is.
    pub freshness: Freshness,
    /// What the index could not see.
    pub coverage: Coverage,
    /// Entries in identity order.
    pub entries: Vec<SnapshotEntry>,
}

/// A rescan that owns everything it needs, so it can run on any thread.
#[derive(Debug)]
pub struct ScanJob {
    epoch: u64,
    workspace: PathBuf,
    cfg: IndexConfig,
    cancel: CancelToken,
}

/// The result of a [`ScanJob`], handed back to [`WorkspaceIndex::complete_scan`].
#[derive(Debug)]
pub struct ScanCompletion {
    epoch: u64,
    result: Option<ScanResult>,
}

impl ScanJob {
    /// The token that cancels this job.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Runs the scan. Blocking; call it on a worker thread.
    pub fn run(self) -> ScanCompletion {
        let r = cold_scan(&self.workspace, &self.cfg, &self.cancel);
        let result = (!self.cancel.is_cancelled()).then_some(r);
        ScanCompletion {
            epoch: self.epoch,
            result,
        }
    }
}

/// The shared incremental workspace inventory.
#[derive(Debug)]
pub struct WorkspaceIndex {
    workspace: PathBuf,
    cfg: IndexConfig,
    version: u64,
    epoch: u64,
    scan_started_at: u64,
    in_flight: bool,
    dropped: bool,
    dropped_during_scan: bool,
    disk: BTreeMap<RelPath, EntryMeta>,
    bytes: u64,
    coverage: Coverage,
    touched: BTreeMap<RelPath, u64>,
    touch_horizon: u64,
    overlays: BTreeMap<Principal, BTreeSet<RelPath>>,
    feed: VecDeque<IndexChange>,
}

impl WorkspaceIndex {
    /// An empty, stale index. Nothing is read until a scan runs.
    pub fn open(workspace: &Path, cfg: IndexConfig) -> Self {
        Self {
            workspace: workspace.to_owned(),
            cfg,
            version: 0,
            epoch: 0,
            scan_started_at: 0,
            in_flight: false,
            dropped: true,
            dropped_during_scan: false,
            disk: BTreeMap::new(),
            bytes: 0,
            coverage: Coverage::default(),
            touched: BTreeMap::new(),
            touch_horizon: 0,
            overlays: BTreeMap::new(),
            feed: VecDeque::new(),
        }
    }

    /// The shared disk version.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// How current the index is.
    pub fn freshness(&self) -> Freshness {
        if self.in_flight {
            Freshness::Rescanning
        } else if self.dropped {
            Freshness::Stale
        } else {
            Freshness::Fresh
        }
    }

    /// Starts a new scan epoch. Any older in-flight job becomes late.
    pub fn begin_scan(&mut self) -> ScanJob {
        self.epoch += 1;
        self.scan_started_at = self.version;
        self.in_flight = true;
        self.dropped_during_scan = false;
        ScanJob {
            epoch: self.epoch,
            workspace: self.workspace.clone(),
            cfg: self.cfg.clone(),
            cancel: CancelToken::new(),
        }
    }

    /// Starts a scan on a worker thread.
    pub fn spawn_scan(&mut self) -> (CancelToken, JoinHandle<ScanCompletion>) {
        let job = self.begin_scan();
        let token = job.cancel_token();
        (token, std::thread::spawn(move || job.run()))
    }

    /// Publishes a finished scan, keeping every change applied after the scan
    /// started (those are newer than what the scan saw).
    ///
    /// # Errors
    ///
    /// [`Rejected::LateCompletion`] when a newer scan began after this one or
    /// no scan is in flight; [`Rejected::Cancelled`] when the job was
    /// cancelled. Neither changes the published inventory.
    pub fn complete_scan(&mut self, c: ScanCompletion) -> Result<IndexChange, Rejected> {
        if c.epoch != self.epoch || !self.in_flight {
            return Err(Rejected::LateCompletion);
        }
        self.in_flight = false;
        let Some(scan) = c.result else {
            return Err(Rejected::Cancelled);
        };
        let mut disk = scan.entries;
        for (p, &at) in &self.touched {
            if at > self.scan_started_at {
                match self.disk.get(p) {
                    Some(m) => disk.insert(p.clone(), *m),
                    None => disk.remove(p),
                };
            }
        }
        self.bytes = disk.values().map(|m| m.len).sum();
        self.disk = disk;
        self.coverage = scan.coverage;
        self.dropped = self.dropped_during_scan;
        Ok(self.publish(ChangeKind::Rebuilt))
    }

    /// Records that the watcher lost events. The index keeps answering and
    /// reports itself stale until a scan started after this call completes.
    pub fn events_dropped(&mut self) {
        self.dropped = true;
        if self.in_flight {
            self.dropped_during_scan = true;
        }
    }

    fn admit(&self, p: &RelPath) -> Result<(), Rejected> {
        let root = self.cfg.root_of(p).ok_or(Rejected::OutsideRoots)?;
        if self.cfg.path_ignored(p) {
            return Err(Rejected::Ignored);
        }
        if IndexConfig::depth_below_root(p, &root) > self.cfg.max_depth {
            return Err(Rejected::DepthBudget);
        }
        Ok(())
    }

    fn is_late(&self, based_on: u64, p: &RelPath) -> bool {
        based_on < self.touch_horizon || self.touched.get(p).is_some_and(|&at| at > based_on)
    }

    /// Applies one observed change made when the index was at `based_on`.
    ///
    /// # Errors
    ///
    /// [`Rejected::LateCompletion`] when a path it names changed after
    /// `based_on`; [`Rejected::OutsideRoots`], [`Rejected::Ignored`] or
    /// [`Rejected::DepthBudget`] when no named path is admissible; a budget
    /// variant when admitting the file would exceed it. Nothing is published.
    pub fn apply(&mut self, based_on: u64, change: FsChange) -> Result<Vec<IndexChange>, Rejected> {
        match change {
            FsChange::Upserted { path, meta } => {
                self.admit(&path)?;
                if self.is_late(based_on, &path) {
                    return Err(Rejected::LateCompletion);
                }
                Ok(self.upsert(path, meta)?.into_iter().collect())
            }
            FsChange::Removed { path } => {
                self.admit(&path)?;
                if self.is_late(based_on, &path) {
                    return Err(Rejected::LateCompletion);
                }
                Ok(self.remove(&path).into_iter().collect())
            }
            FsChange::Renamed { from, to, meta } => {
                let from_ok = self.admit(&from);
                let to_ok = self.admit(&to);
                let from_in = from_ok.is_ok();
                let to_in = to_ok.is_ok();
                if (from_in && self.is_late(based_on, &from))
                    || (to_in && self.is_late(based_on, &to))
                {
                    return Err(Rejected::LateCompletion);
                }
                match (from_in, to_in) {
                    (false, false) => Err(from_ok.err().unwrap_or(Rejected::OutsideRoots)),
                    // leaving the visible set: never reveal the destination
                    (true, false) => Ok(self.remove(&from).into_iter().collect()),
                    // entering the visible set: never reveal the source
                    (false, true) => Ok(self.upsert(to, meta)?.into_iter().collect()),
                    (true, true) => {
                        if !self.disk.contains_key(&from) {
                            return Ok(self.upsert(to, meta)?.into_iter().collect());
                        }
                        let old = self.disk[&from];
                        let replaced = self.disk.get(&to).map_or(0, |m| m.len);
                        let next = self.bytes - old.len - replaced + meta.len;
                        if next > self.cfg.max_bytes {
                            self.coverage.note(PartialReason::ByteBudget);
                            return Err(Rejected::ByteBudget);
                        }
                        self.disk.remove(&from);
                        self.disk.insert(to.clone(), meta);
                        self.bytes = next;
                        self.touch(&from);
                        self.touch(&to);
                        Ok(vec![self.publish(ChangeKind::Renamed { from, to })])
                    }
                }
            }
        }
    }

    fn upsert(&mut self, path: RelPath, meta: EntryMeta) -> Result<Option<IndexChange>, Rejected> {
        let prior = self.disk.get(&path).copied();
        if prior.is_none() && self.disk.len() >= self.cfg.max_files {
            self.coverage.note(PartialReason::FileBudget);
            return Err(Rejected::FileBudget);
        }
        let next = self.bytes - prior.map_or(0, |m| m.len) + meta.len;
        if next > self.cfg.max_bytes {
            self.coverage.note(PartialReason::ByteBudget);
            return Err(Rejected::ByteBudget);
        }
        if prior == Some(meta) {
            return Ok(None); // nothing changed, nothing published
        }
        self.bytes = next;
        self.disk.insert(path.clone(), meta);
        self.touch(&path);
        let kind = if prior.is_some() {
            ChangeKind::Modified(path)
        } else {
            ChangeKind::Added(path)
        };
        Ok(Some(self.publish(kind)))
    }

    fn remove(&mut self, path: &RelPath) -> Option<IndexChange> {
        let old = self.disk.remove(path)?;
        self.bytes -= old.len;
        self.touch(path);
        Some(self.publish(ChangeKind::Removed(path.clone())))
    }

    fn touch(&mut self, p: &RelPath) {
        if self.touched.len() >= TOUCH_CAPACITY && !self.touched.contains_key(p) {
            self.touched.clear();
            self.touch_horizon = self.version;
        }
        // stamped with the version the pending publish will produce
        self.touched.insert(p.clone(), self.version + 1);
    }

    fn publish(&mut self, kind: ChangeKind) -> IndexChange {
        self.version += 1;
        let c = IndexChange {
            version: self.version,
            kind,
        };
        if self.feed.len() >= FEED_CAPACITY {
            self.feed.pop_front();
        }
        self.feed.push_back(c.clone());
        c
    }

    /// Marks or clears `path` as having unsaved changes for `who` only.
    ///
    /// # Errors
    ///
    /// The same admission errors as [`Self::apply`] for paths the index may
    /// not hold.
    pub fn set_overlay(
        &mut self,
        who: &Principal,
        path: RelPath,
        unsaved: bool,
    ) -> Result<(), Rejected> {
        self.admit(&path)?;
        let set = self.overlays.entry(who.clone()).or_default();
        if unsaved {
            set.insert(path);
        } else {
            set.remove(&path);
            if set.is_empty() {
                self.overlays.remove(who);
            }
        }
        Ok(())
    }

    /// The path listing `who` sees: shared disk entries plus `who`'s own
    /// unsaved overlays.
    pub fn snapshot(&self, who: &Principal) -> PathSnapshot {
        let empty = BTreeSet::new();
        let mine = self.overlays.get(who).unwrap_or(&empty);
        let mut entries: Vec<SnapshotEntry> = self
            .disk
            .iter()
            .map(|(p, m)| SnapshotEntry {
                path: p.clone(),
                len: Some(m.len),
                unsaved: mine.contains(p),
            })
            .collect();
        entries.extend(
            mine.iter()
                .filter(|p| !self.disk.contains_key(*p))
                .map(|p| SnapshotEntry {
                    path: p.clone(),
                    len: None,
                    unsaved: true,
                }),
        );
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        PathSnapshot {
            version: self.version,
            freshness: self.freshness(),
            coverage: self.coverage.clone(),
            entries,
        }
    }

    /// Retained feed entries newer than `version`, oldest first. At most
    /// [`FEED_CAPACITY`] are kept; a consumer whose `version` is older than
    /// the first retained entry minus one must re-read [`Self::snapshot`].
    pub fn feed_since(&self, version: u64) -> Vec<IndexChange> {
        self.feed
            .iter()
            .filter(|c| c.version > version)
            .cloned()
            .collect()
    }

    /// A rough estimate of the heap the index holds, for measurement only.
    pub fn approx_heap_bytes(&self) -> usize {
        const NODE: usize = 48;
        let paths = |it: &mut dyn Iterator<Item = &RelPath>| {
            it.map(|p| p.0.capacity() + NODE).sum::<usize>()
        };
        paths(&mut self.disk.keys())
            + self.disk.len() * std::mem::size_of::<EntryMeta>()
            + paths(&mut self.touched.keys())
            + self
                .overlays
                .values()
                .map(|s| paths(&mut s.iter()))
                .sum::<usize>()
            + self.feed.len() * (std::mem::size_of::<IndexChange>() + NODE)
    }
}
