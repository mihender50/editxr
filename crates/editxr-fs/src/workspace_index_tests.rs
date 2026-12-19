//! DOCS-05 (#1419) tests: the shared incremental workspace document index.
//!
//! Roadmap item with no `F-` contract in spec v3.0; the requirement-to-test
//! map lives in `docs/architecture/workspace-document-index.md`.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use super::testutil::ScratchDir;
use super::workspace_index::{
    cold_scan, observe, CancelToken, ChangeKind, EntryMeta, Freshness, FsChange, IgnoreRule,
    IndexConfig, PartialReason, PathSnapshot, Principal, Rejected, RelPath, RelPathError, ScanJob,
    WorkspaceIndex,
};

fn cfg(roots: &[&str]) -> IndexConfig {
    IndexConfig {
        roots: roots.iter().map(|r| (*r).to_owned()).collect(),
        ignore: vec![
            IgnoreRule::DirName("target".into()),
            IgnoreRule::DirName(".git".into()),
            IgnoreRule::Suffix(".tmp".into()),
        ],
        max_files: 10_000,
        max_bytes: 1 << 30,
        max_depth: 32,
    }
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, bytes).expect("write");
}

fn rp(s: &str) -> RelPath {
    RelPath::parse(s).expect("valid rel path")
}

fn paths(s: &PathSnapshot) -> Vec<String> {
    s.entries
        .iter()
        .map(|e| e.path.as_str().to_owned())
        .collect()
}

fn disk_view(s: &PathSnapshot) -> Vec<(String, Option<u64>)> {
    s.entries
        .iter()
        .filter(|e| e.len.is_some())
        .map(|e| (e.path.as_str().to_owned(), e.len))
        .collect()
}

fn cold_view(ws: &Path, c: &IndexConfig) -> Vec<(String, Option<u64>)> {
    cold_scan(ws, c, &CancelToken::new())
        .entries
        .iter()
        .map(|(p, m)| (p.as_str().to_owned(), Some(m.len)))
        .collect()
}

fn opened(ws: &Path, c: IndexConfig) -> WorkspaceIndex {
    let mut idx = WorkspaceIndex::open(ws, c);
    let done = idx.begin_scan().run();
    idx.complete_scan(done).expect("initial scan publishes");
    idx
}

fn anyone() -> Principal {
    Principal("nobody".into())
}

fn assert_clean_paths(s: &PathSnapshot, root: &str) {
    let ps = paths(s);
    let unique: BTreeSet<_> = ps.iter().collect();
    assert_eq!(unique.len(), ps.len(), "duplicate paths: {ps:?}");
    for p in &ps {
        assert!(p.starts_with(&format!("{root}/")), "escaped root: {p}");
        assert!(
            !p.split('/').any(|c| c == ".." || c == "." || c.is_empty()),
            "bad component: {p}"
        );
        assert!(!p.contains('\\'), "backslash: {p}");
    }
}

// --- R1 ------------------------------------------------------------------------------------

// traceability: untraced - roadmap DOCS-05-R1 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r1_relpath_identities_reject_escapes_and_ambiguity() {
    assert_eq!(rp("docs/a.md").as_str(), "docs/a.md");
    assert_eq!(RelPath::parse(""), Err(RelPathError::Empty));
    assert_eq!(RelPath::parse("/etc/passwd"), Err(RelPathError::Absolute));
    assert_eq!(RelPath::parse("../x"), Err(RelPathError::DotComponent));
    assert_eq!(RelPath::parse("a/./b"), Err(RelPathError::DotComponent));
    assert_eq!(RelPath::parse("a/../b"), Err(RelPathError::DotComponent));
    assert_eq!(RelPath::parse("a//b"), Err(RelPathError::EmptyComponent));
    assert_eq!(RelPath::parse("a/"), Err(RelPathError::EmptyComponent));
    assert_eq!(RelPath::parse("a\\b"), Err(RelPathError::Backslash));
    assert_eq!(RelPath::parse("a\0b"), Err(RelPathError::Nul));
    assert_eq!(
        RelPath::parse(&"x".repeat(5000)),
        Err(RelPathError::TooLong)
    );
}

// traceability: untraced - roadmap DOCS-05-R1 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r1_cold_scan_enumerates_only_authorized_roots_with_explicit_ignores() {
    let d = ScratchDir::new("docs05-roots");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    put(ws, "docs/sub/b.md", b"bb");
    put(ws, "docs/target/x.md", b"ignored dir");
    put(ws, "docs/.git/config", b"ignored dir");
    put(ws, "docs/c.tmp", b"ignored suffix");
    put(ws, "notes/n.md", b"other root");
    put(ws, "secret/s.md", b"unauthorized");
    let r = cold_scan(ws, &cfg(&["docs"]), &CancelToken::new());
    let got: Vec<_> = r.entries.iter().map(|(p, m)| (p.as_str(), m.len)).collect();
    assert_eq!(got, vec![("docs/a.md", 1), ("docs/sub/b.md", 2)]);
    assert!(r.coverage.is_complete(), "{:?}", r.coverage);
    assert_eq!(
        cold_scan(ws, &cfg(&["docs"]), &CancelToken::new()),
        r,
        "deterministic"
    );

    let both = cold_scan(
        ws,
        &cfg(&["notes", "docs", "docs/sub"]),
        &CancelToken::new(),
    );
    let names: Vec<_> = both.entries.keys().map(RelPath::as_str).collect();
    assert_eq!(
        names,
        vec!["docs/a.md", "docs/sub/b.md", "notes/n.md"],
        "nested roots dedupe"
    );

    let mut tight = cfg(&["docs", "docs/sub"]);
    tight.max_bytes = 3;
    let folded = cold_scan(ws, &tight, &CancelToken::new());
    assert_eq!(folded.entries.len(), 2);
    assert!(
        folded.coverage.is_complete(),
        "a nested root is not scanned or budgeted twice: {:?}",
        folded.coverage
    );

    let missing = cold_scan(
        ws,
        &cfg(&["nope", "../secret", "/secret"]),
        &CancelToken::new(),
    );
    assert!(missing.entries.is_empty());
    assert_eq!(
        missing.coverage.reasons.get(&PartialReason::RootMissing),
        Some(&1)
    );
    assert_eq!(
        missing.coverage.reasons.get(&PartialReason::RootRejected),
        Some(&2)
    );
    assert!(!missing.coverage.is_complete());

    let whole = cold_scan(ws, &cfg(&[""]), &CancelToken::new());
    assert!(
        whole.entries.contains_key(&rp("secret/s.md")),
        "empty root means whole workspace"
    );
}

// traceability: untraced - roadmap DOCS-05-R1 (#1419) has no F- contract in spec v3.0
#[cfg(unix)]
#[test]
fn docs05_r1_symlinks_are_never_followed_so_cycles_and_escapes_cannot_occur() {
    use std::os::unix::fs::symlink;
    let d = ScratchDir::new("docs05-symlink");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    put(ws, "secret/s.md", b"s");
    symlink("..", ws.join("docs/loop")).expect("cycle link");
    symlink(ws.join("secret"), ws.join("docs/out")).expect("escape link");
    symlink("../secret/s.md", ws.join("docs/link.md")).expect("file link");
    symlink(ws.join("secret"), ws.join("alias")).expect("root link");
    let r = cold_scan(ws, &cfg(&["docs"]), &CancelToken::new());
    let names: Vec<_> = r.entries.keys().map(RelPath::as_str).collect();
    assert_eq!(names, vec!["docs/a.md"]);
    assert_eq!(
        r.coverage.reasons.get(&PartialReason::SymlinkSkipped),
        Some(&3)
    );
    assert!(!r.coverage.is_complete());

    let aliased = cold_scan(ws, &cfg(&["alias"]), &CancelToken::new());
    assert!(aliased.entries.is_empty(), "a symlinked root is refused");
    assert_eq!(
        aliased.coverage.reasons.get(&PartialReason::RootRejected),
        Some(&1)
    );
    let through = cold_scan(ws, &cfg(&["docs/out"]), &CancelToken::new());
    assert!(
        through.entries.is_empty(),
        "a root reached through a symlinked component is refused"
    );
    assert_eq!(
        through.coverage.reasons.get(&PartialReason::RootRejected),
        Some(&1)
    );
}

// traceability: untraced - roadmap DOCS-05-R1 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r1_file_byte_and_depth_budgets_bound_the_scan_and_report_partial_coverage() {
    let d = ScratchDir::new("docs05-budget");
    let ws = d.path();
    for n in ["e", "a", "d", "b", "c"] {
        put(ws, &format!("docs/{n}.md"), &[b'x'; 10]);
    }
    put(ws, "docs/deep/one/two.md", b"deep");
    let mut c = cfg(&["docs"]);
    c.max_files = 3;
    let r = cold_scan(ws, &c, &CancelToken::new());
    let names: Vec<_> = r.entries.keys().map(RelPath::as_str).collect();
    assert_eq!(
        names,
        vec!["docs/a.md", "docs/b.md", "docs/c.md"],
        "deterministic cut-off"
    );
    assert!(r.coverage.reasons.contains_key(&PartialReason::FileBudget));

    let mut c = cfg(&["docs"]);
    c.max_bytes = 25;
    let r = cold_scan(ws, &c, &CancelToken::new());
    assert_eq!(
        r.entries.values().map(|m| m.len).sum::<u64>(),
        24,
        "a.md, b.md and the 4-byte deep file fit"
    );
    assert!(r.entries.len() == 3 && r.coverage.reasons.contains_key(&PartialReason::ByteBudget));

    let mut c = cfg(&["docs"]);
    c.max_depth = 1;
    let r = cold_scan(ws, &c, &CancelToken::new());
    assert!(!r.entries.contains_key(&rp("docs/deep/one/two.md")));
    assert_eq!(r.entries.len(), 5);
    assert_eq!(
        r.coverage.reasons.get(&PartialReason::DepthBudget),
        Some(&1)
    );
    c.max_depth = 2;
    assert!(cold_scan(ws, &c, &CancelToken::new())
        .entries
        .contains_key(&rp("docs/deep/one/two.md")));
}

// traceability: untraced - roadmap DOCS-05-R1 (#1419) has no F- contract in spec v3.0
#[cfg(unix)]
#[test]
fn docs05_r1_permission_loss_and_invalid_names_degrade_to_partial_coverage() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    // Linux accepts a non-UTF-8 file name; macOS (APFS) refuses it with EILSEQ. Skip only the
    // InvalidName expectations where the host cannot create the name; any other error is real.
    #[cfg(target_os = "macos")]
    const EILSEQ: i32 = 92;
    #[cfg(not(target_os = "macos"))]
    const EILSEQ: i32 = 84;
    let d = ScratchDir::new("docs05-perm");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    put(ws, "docs/locked/f.md", b"f");
    let invalid_name_created = match fs::write(
        ws.join("docs").join(OsStr::from_bytes(b"bad-\xff.md")),
        b"x",
    ) {
        Ok(()) => true,
        Err(err) if err.raw_os_error() == Some(EILSEQ) => {
            eprintln!("host refuses non-UTF-8 file names ({err}); InvalidName part skipped");
            false
        }
        Err(err) => panic!("non-utf8: {err}"),
    };
    let locked = ws.join("docs/locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    let can_still_read = fs::read_dir(&locked).is_ok(); // running as root
    let r = cold_scan(ws, &cfg(&["docs"]), &CancelToken::new());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore");
    assert!(r.entries.contains_key(&rp("docs/a.md")));
    if invalid_name_created {
        assert_eq!(
            r.coverage.reasons.get(&PartialReason::InvalidName),
            Some(&1)
        );
        assert!(r.entries.keys().all(|p| !p.as_str().contains("bad-")));
    }
    if !can_still_read {
        assert_eq!(
            r.coverage.reasons.get(&PartialReason::PermissionDenied),
            Some(&1)
        );
        assert!(!r.entries.contains_key(&rp("docs/locked/f.md")));
    }
}

// --- R2 ------------------------------------------------------------------------------------

// traceability: untraced - roadmap DOCS-05-R2 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r2_edits_saves_renames_and_deletes_publish_versioned_changes() {
    let d = ScratchDir::new("docs05-feed");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    let mut idx = opened(ws, cfg(&["docs"]));
    assert_eq!(idx.version(), 1);
    assert_eq!(
        idx.feed_since(0),
        vec![super::workspace_index::IndexChange {
            version: 1,
            kind: ChangeKind::Rebuilt
        }]
    );
    let v = idx.version();
    let m = |len| EntryMeta { len };
    assert_eq!(
        idx.apply(
            v,
            FsChange::Upserted {
                path: rp("docs/new.md"),
                meta: m(3)
            }
        )
        .expect("add")[0]
            .kind,
        ChangeKind::Added(rp("docs/new.md"))
    );
    assert_eq!(
        idx.apply(
            idx.version(),
            FsChange::Upserted {
                path: rp("docs/a.md"),
                meta: m(9)
            }
        )
        .expect("save")[0]
            .kind,
        ChangeKind::Modified(rp("docs/a.md"))
    );
    assert_eq!(
        idx.apply(
            idx.version(),
            FsChange::Renamed {
                from: rp("docs/a.md"),
                to: rp("docs/z.md"),
                meta: m(9)
            }
        )
        .expect("rename")[0]
            .kind,
        ChangeKind::Renamed {
            from: rp("docs/a.md"),
            to: rp("docs/z.md")
        }
    );
    assert_eq!(
        idx.apply(
            idx.version(),
            FsChange::Removed {
                path: rp("docs/new.md")
            }
        )
        .expect("delete")[0]
            .kind,
        ChangeKind::Removed(rp("docs/new.md"))
    );
    let feed = idx.feed_since(1);
    assert_eq!(
        feed.iter().map(|c| c.version).collect::<Vec<_>>(),
        vec![2, 3, 4, 5]
    );
    assert_eq!(idx.version(), 5);
    assert_eq!(
        disk_view(&idx.snapshot(&anyone())),
        vec![("docs/z.md".to_owned(), Some(9))]
    );
    assert!(
        idx.apply(
            idx.version(),
            FsChange::Removed {
                path: rp("docs/never.md")
            }
        )
        .expect("noop")
        .is_empty(),
        "removing an unknown path publishes nothing"
    );
    assert_eq!(idx.version(), 5);
}

// traceability: untraced - roadmap DOCS-05-R2 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r2_late_scan_and_observation_completions_are_discarded() {
    let d = ScratchDir::new("docs05-late");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    let mut idx = WorkspaceIndex::open(ws, cfg(&["docs"]));
    let first = idx.begin_scan();
    let second = idx.begin_scan();
    let (r1, r2) = (first.run(), second.run());
    let early = idx.begin_scan().run();
    let third = idx.begin_scan();
    assert_eq!(
        idx.complete_scan(early),
        Err(Rejected::LateCompletion),
        "an older epoch is late even while a newer scan is in flight"
    );
    assert_eq!(idx.freshness(), Freshness::Rescanning);
    idx.events_dropped(); // lost while the newest scan runs
    let r3 = third.run();
    idx.complete_scan(r3).expect("newest scan publishes");
    assert_eq!(
        idx.freshness(),
        Freshness::Stale,
        "events lost during a rescan keep the index stale after it lands"
    );
    drop(r2); // superseded long ago
    let clean = idx.begin_scan().run();
    idx.complete_scan(clean).expect("a clean rescan publishes");
    assert_eq!(idx.freshness(), Freshness::Fresh);
    let before = idx.snapshot(&anyone());
    assert_eq!(idx.complete_scan(r1), Err(Rejected::LateCompletion));
    assert_eq!(idx.snapshot(&anyone()), before);

    let v = idx.version();
    idx.apply(
        v,
        FsChange::Removed {
            path: rp("docs/a.md"),
        },
    )
    .expect("delete");
    let late = idx.apply(
        v,
        FsChange::Upserted {
            path: rp("docs/a.md"),
            meta: EntryMeta { len: 1 },
        },
    );
    assert_eq!(
        late,
        Err(Rejected::LateCompletion),
        "an observation older than the last change to that path is stale"
    );
    assert!(disk_view(&idx.snapshot(&anyone())).is_empty());
    idx.apply(
        v,
        FsChange::Upserted {
            path: rp("docs/other.md"),
            meta: EntryMeta { len: 2 },
        },
    )
    .expect("an unrelated path is not stale");
    let ren = idx.apply(
        v,
        FsChange::Renamed {
            from: rp("docs/other.md"),
            to: rp("docs/b.md"),
            meta: EntryMeta { len: 2 },
        },
    );
    assert_eq!(
        ren,
        Err(Rejected::LateCompletion),
        "rename staleness checks both endpoints"
    );
}

// traceability: untraced - roadmap DOCS-05-R2 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r2_changes_outside_roots_or_ignored_are_rejected() {
    let d = ScratchDir::new("docs05-reject");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    let mut c = cfg(&["docs"]);
    c.max_files = 2;
    let mut idx = opened(ws, c);
    let v = idx.version();
    let up = |p: &str| FsChange::Upserted {
        path: rp(p),
        meta: EntryMeta { len: 1 },
    };
    assert_eq!(idx.apply(v, up("secret/s.md")), Err(Rejected::OutsideRoots));
    assert_eq!(
        idx.apply(v, up("docsx/s.md")),
        Err(Rejected::OutsideRoots),
        "root match is per component"
    );
    assert_eq!(idx.apply(v, up("docs/target/x.md")), Err(Rejected::Ignored));
    assert_eq!(idx.apply(v, up("docs/c.tmp")), Err(Rejected::Ignored));
    assert_eq!(
        idx.set_overlay(&anyone(), rp("secret/s.md"), true),
        Err(Rejected::OutsideRoots)
    );
    idx.apply(v, up("docs/b.md")).expect("within budget");
    assert_eq!(
        idx.apply(idx.version(), up("docs/c.md")),
        Err(Rejected::FileBudget)
    );
    assert!(idx
        .snapshot(&anyone())
        .coverage
        .reasons
        .contains_key(&PartialReason::FileBudget));
    assert_eq!(idx.version(), v + 1);
    // A rename that leaves the authorized roots drops the entry without revealing the destination,
    // and one that enters them adds the entry without revealing the source.
    let out = idx.apply(
        idx.version(),
        FsChange::Renamed {
            from: rp("docs/a.md"),
            to: rp("secret/a.md"),
            meta: EntryMeta { len: 1 },
        },
    );
    assert_eq!(
        out.expect("leave roots")[0].kind,
        ChangeKind::Removed(rp("docs/a.md"))
    );
    let back = idx.apply(
        idx.version(),
        FsChange::Renamed {
            from: rp("secret/q.md"),
            to: rp("docs/q.md"),
            meta: EntryMeta { len: 1 },
        },
    );
    assert_eq!(
        back.expect("enter roots")[0].kind,
        ChangeKind::Added(rp("docs/q.md"))
    );
    let hidden = idx.apply(
        idx.version(),
        FsChange::Renamed {
            from: rp("secret/q.md"),
            to: rp("secret/r.md"),
            meta: EntryMeta { len: 1 },
        },
    );
    assert_eq!(hidden, Err(Rejected::OutsideRoots));
    assert_eq!(
        paths(&idx.snapshot(&anyone())),
        vec!["docs/b.md", "docs/q.md"]
    );
}

// traceability: untraced - roadmap DOCS-05-R2 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r2_unsaved_overlays_are_isolated_per_principal_and_from_disk_results() {
    let d = ScratchDir::new("docs05-overlay");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    let c = cfg(&["docs"]);
    let mut idx = opened(ws, c.clone());
    let (alice, bob) = (Principal("alice".into()), Principal("bob".into()));
    idx.set_overlay(&alice, rp("docs/a.md"), true)
        .expect("overlay");
    idx.set_overlay(&alice, rp("docs/draft.md"), true)
        .expect("untitled overlay");
    let snap_a = idx.snapshot(&alice);
    let snap_b = idx.snapshot(&bob);
    assert_eq!(paths(&snap_a), vec!["docs/a.md", "docs/draft.md"]);
    assert!(snap_a.entries.iter().all(|e| e.unsaved));
    assert_eq!(
        snap_a.entries[1].len, None,
        "an unsaved new file has no disk length"
    );
    assert_eq!(paths(&snap_b), vec!["docs/a.md"]);
    assert!(!snap_b.entries[0].unsaved);
    assert_eq!(
        disk_view(&snap_b),
        cold_view(ws, &c),
        "overlays never reach disk results"
    );
    assert_eq!(
        idx.version(),
        1,
        "overlays do not bump the shared disk version"
    );
    assert!(
        idx.feed_since(1).is_empty(),
        "overlays are never published on the shared feed"
    );

    let v = idx.version();
    let done = idx.begin_scan().run();
    idx.complete_scan(done).expect("rescan");
    assert!(idx.version() > v);
    assert_eq!(
        paths(&idx.snapshot(&alice)),
        vec!["docs/a.md", "docs/draft.md"],
        "overlays survive a rebuild"
    );
    assert_eq!(paths(&idx.snapshot(&bob)), vec!["docs/a.md"]);
    idx.set_overlay(&alice, rp("docs/draft.md"), false)
        .expect("clear");
    assert_eq!(paths(&idx.snapshot(&alice)), vec!["docs/a.md"]);
}

// traceability: untraced - roadmap DOCS-05-R2 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r2_changes_applied_during_a_rescan_win_over_the_older_scan_result() {
    let d = ScratchDir::new("docs05-race");
    let ws = d.path();
    put(ws, "docs/a.md", b"a");
    put(ws, "docs/gone.md", b"g");
    let mut idx = opened(ws, cfg(&["docs"]));
    let job = idx.begin_scan();
    let done = job.run(); // sees a.md and gone.md, not z.md
    put(ws, "docs/z.md", b"zz");
    fs::remove_file(ws.join("docs/gone.md")).expect("rm");
    idx.apply(
        idx.version(),
        FsChange::Upserted {
            path: rp("docs/z.md"),
            meta: EntryMeta { len: 2 },
        },
    )
    .expect("add");
    idx.apply(
        idx.version(),
        FsChange::Removed {
            path: rp("docs/gone.md"),
        },
    )
    .expect("rm");
    idx.complete_scan(done).expect("scan publishes");
    assert_eq!(
        disk_view(&idx.snapshot(&anyone())),
        vec![
            ("docs/a.md".to_owned(), Some(1)),
            ("docs/z.md".to_owned(), Some(2))
        ]
    );
}

// --- R3 ------------------------------------------------------------------------------------

// traceability: untraced - roadmap DOCS-05 acceptance scenario (#1419) has no F- contract in spec v3.0
#[cfg(unix)]
#[test]
fn docs05_acceptance_lost_events_then_rescan_matches_a_clean_rebuild() {
    use std::os::unix::fs::symlink;
    let d = ScratchDir::new("docs05-accept");
    let ws = d.path();
    put(ws, "docs/a.md", b"alpha");
    put(ws, "docs/keep.md", b"k");
    put(ws, "docs/target/build.md", b"ignored");
    symlink("..", ws.join("docs/loop")).expect("cycle");
    let c = cfg(&["docs"]);
    let mut idx = opened(ws, c.clone());
    assert_eq!(idx.freshness(), Freshness::Fresh);

    fs::rename(ws.join("docs/a.md"), ws.join("docs/b.md")).expect("rename on disk");
    idx.events_dropped(); // the watcher lost the rename
    let stale = idx.snapshot(&anyone());
    assert_eq!(stale.freshness, Freshness::Stale);
    assert_eq!(
        paths(&stale),
        vec!["docs/a.md", "docs/keep.md"],
        "browsing still answers from the last snapshot"
    );

    let (_cancel, handle) = idx.spawn_scan();
    assert_eq!(idx.freshness(), Freshness::Rescanning);
    assert_eq!(
        paths(&idx.snapshot(&anyone())),
        vec!["docs/a.md", "docs/keep.md"],
        "browsable while rescanning"
    );
    idx.complete_scan(handle.join().expect("worker"))
        .expect("publish");
    let snap = idx.snapshot(&anyone());
    assert_eq!(snap.freshness, Freshness::Fresh);
    assert_eq!(
        disk_view(&snap),
        cold_view(ws, &c),
        "matches a clean rebuild"
    );
    assert_eq!(paths(&snap), vec!["docs/b.md", "docs/keep.md"]);
    assert_clean_paths(&snap, "docs");
    assert_eq!(
        idx.feed_since(idx.version() - 1)[0].kind,
        ChangeKind::Rebuilt
    );
}

// traceability: untraced - roadmap DOCS-05-R3 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r3_cancelled_rescan_keeps_the_index_browsable_and_stale() {
    let d = ScratchDir::new("docs05-cancel");
    let ws = d.path();
    for i in 0..50 {
        put(ws, &format!("docs/f{i:03}.md"), b"x");
    }
    let mut idx = opened(ws, cfg(&["docs"]));
    let v = idx.version();
    let before = paths(&idx.snapshot(&anyone()));
    idx.events_dropped();
    let job = idx.begin_scan();
    job.cancel_token().cancel();
    assert_eq!(idx.complete_scan(job.run()), Err(Rejected::Cancelled));
    assert_eq!(
        idx.freshness(),
        Freshness::Stale,
        "a cancelled rescan leaves the index marked stale"
    );
    assert_eq!(idx.version(), v);
    assert_eq!(paths(&idx.snapshot(&anyone())), before);

    let cancel = CancelToken::new();
    cancel.cancel();
    let partial = cold_scan(ws, &cfg(&["docs"]), &cancel);
    assert!(partial.entries.is_empty());
    assert_eq!(
        partial.coverage.reasons.get(&PartialReason::Cancelled),
        Some(&1)
    );
}

// traceability: untraced - roadmap DOCS-05-R3 (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_r3_scan_jobs_run_off_the_input_thread() {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<ScanJob>();
    assert_send::<super::workspace_index::ScanCompletion>();
    let d = ScratchDir::new("docs05-thread");
    put(d.path(), "docs/a.md", b"a");
    let mut idx = WorkspaceIndex::open(d.path(), cfg(&["docs"]));
    let main = std::thread::current().id();
    let (_c, h) = idx.spawn_scan();
    assert_ne!(h.thread().id(), main);
    idx.complete_scan(h.join().expect("join")).expect("publish");
    assert_eq!(paths(&idx.snapshot(&anyone())), vec!["docs/a.md"]);
}

// --- Verification: randomized incremental vs cold, and measurements --------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

// traceability: untraced - roadmap DOCS-05 verification (#1419) has no F- contract in spec v3.0
#[test]
fn docs05_randomized_incremental_updates_match_cold_scans() {
    for seed in [0x9E37_79B9_u64, 7, 0xDEAD_BEEF] {
        let d = ScratchDir::new("docs05-rand");
        let ws = d.path();
        let c = cfg(&["docs"]);
        let names: Vec<String> = (0..12)
            .map(|i| format!("docs/{}/f{i}.md", ["a", "b", "target"][i % 3]))
            .collect();
        let mut idx = opened(ws, c.clone());
        let mut rng = Rng(seed);
        for step in 0..90 {
            let name = &names[usize::try_from(rng.below(12)).expect("index")];
            let p = ws.join(name);
            let lose = rng.below(10) == 0;
            let change = match rng.below(4) {
                0 | 1 => {
                    put(
                        ws,
                        name,
                        &vec![b'x'; usize::try_from(rng.below(40)).expect("len")],
                    );
                    observe(ws, &rp(name)).map(|meta| FsChange::Upserted {
                        path: rp(name),
                        meta,
                    })
                }
                2 => {
                    let _ = fs::remove_file(&p);
                    Some(FsChange::Removed { path: rp(name) })
                }
                _ => {
                    let to = &names[usize::try_from(rng.below(12)).expect("index")];
                    if p.exists() && to != name {
                        fs::create_dir_all(ws.join(to).parent().expect("parent")).expect("mkdir");
                        fs::rename(&p, ws.join(to)).expect("rename");
                        observe(ws, &rp(to)).map(|meta| FsChange::Renamed {
                            from: rp(name),
                            to: rp(to),
                            meta,
                        })
                    } else {
                        None
                    }
                }
            };
            if lose {
                idx.events_dropped();
            } else if let Some(ch) = change {
                match idx.apply(idx.version(), ch) {
                    Ok(_) | Err(Rejected::Ignored) => {}
                    Err(e) => panic!("seed {seed} step {step}: unexpected {e:?}"),
                }
            }
            if step % 15 == 14 {
                if idx.freshness() != Freshness::Fresh {
                    let done = idx.begin_scan().run();
                    idx.complete_scan(done).expect("rescan");
                }
                let snap = idx.snapshot(&anyone());
                assert_eq!(
                    disk_view(&snap),
                    cold_view(ws, &c),
                    "seed {seed} step {step}"
                );
                assert_clean_paths(&snap, "docs");
            }
        }
    }
}

// traceability: untraced - roadmap DOCS-05 verification (#1419) measurements, no F- contract in spec v3.0
#[test]
fn docs05_measure_cold_start_refresh_and_input_latency_on_synthetic_repositories() {
    for (label, files) in [("small", 200_usize), ("large", 3000)] {
        let d = ScratchDir::new("docs05-perf");
        let ws = d.path();
        for i in 0..files {
            put(ws, &format!("docs/d{}/f{i:05}.md", i % 37), b"# t\n");
        }
        let c = cfg(&["docs"]);
        let t0 = Instant::now();
        let mut idx = opened(ws, c);
        let cold = t0.elapsed();
        let t1 = Instant::now();
        let done = idx.begin_scan().run();
        idx.complete_scan(done).expect("refresh");
        let refresh = t1.elapsed();
        let t2 = Instant::now();
        for i in 0..100 {
            let v = idx.version();
            idx.apply(
                v,
                FsChange::Upserted {
                    path: rp(&format!("docs/new/n{i}.md")),
                    meta: EntryMeta { len: 1 },
                },
            )
            .expect("apply");
            let _ = idx.snapshot(&anyone());
        }
        let per_input = t2.elapsed() / 100;
        let heap = idx.approx_heap_bytes();
        eprintln!("DOCS-05 {label}: files={files} cold={cold:?} refresh={refresh:?} apply+snapshot={per_input:?} approx_heap={heap}B");
        assert_eq!(idx.snapshot(&anyone()).entries.len(), files + 100);
        assert!(
            cold.as_secs() < 20 && refresh.as_secs() < 20,
            "{label}: scan budget"
        );
        assert!(
            per_input.as_millis() < 100,
            "{label}: apply+snapshot must stay interactive, got {per_input:?}"
        );
        assert!(
            heap > 0 && heap < (files + 100) * 512,
            "{label}: heap estimate {heap}"
        );
    }
}

// traceability: untraced - roadmap DOCS-05-R1/R2 (#1419) has no F- contract in spec v3.0
#[cfg(unix)]
#[test]
fn docs05_observe_reports_only_regular_files_reached_without_symlinks() {
    use std::os::unix::fs::symlink;
    let d = ScratchDir::new("docs05-observe");
    let ws = d.path();
    put(ws, "docs/a.md", b"abc");
    put(ws, "secret/s.md", b"s");
    fs::create_dir_all(ws.join("docs/dir.md")).expect("dir named like a file");
    symlink("../secret/s.md", ws.join("docs/link.md")).expect("file link");
    symlink(ws.join("secret"), ws.join("docs/out")).expect("dir link");
    assert_eq!(observe(ws, &rp("docs/a.md")), Some(EntryMeta { len: 3 }));
    assert_eq!(
        observe(ws, &rp("docs/dir.md")),
        None,
        "a directory is not a document"
    );
    assert_eq!(
        observe(ws, &rp("docs/link.md")),
        None,
        "a symlinked file is not followed"
    );
    assert_eq!(
        observe(ws, &rp("docs/out/s.md")),
        None,
        "a symlinked parent is not followed"
    );
    assert_eq!(
        observe(ws, &rp("docs/a.md/x")),
        None,
        "a file used as a directory"
    );
    assert_eq!(observe(ws, &rp("docs/missing.md")), None);
}
