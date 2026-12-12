//! Integration tests for `.git`-file target directory validation in `discover_git` (Refs #662, GTD-01..GTD-03).

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_core::git::{
    discover_git, inspect_repository, FileGitStatus, GitDiscovery, GitHead, UpstreamStatus,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct DiscoveryFixture {
    root: PathBuf,
}

impl DiscoveryFixture {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-gtd-662-{label}-{}-{nanos}-{seq}",
            process::id()
        ));
        fs::create_dir_all(&root).expect("create discovery fixture root");
        Self { root }
    }

    fn make_worktree_dir(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        fs::create_dir_all(&dir).expect("create worktree dir");
        dir
    }
}

impl Drop for DiscoveryFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// traceability: untraced - empty, missing, or non-directory .git-file targets return None without guessed discovery (EX-662)
// mutant: M1 restore empty target acceptance or M2 bypass the observed target-directory type check.
#[test]
fn gtd_01_empty_and_missing_targets_do_not_publish_discovery() {
    let fx = DiscoveryFixture::new("gtd01-invalid-targets");

    // 1. Empty and whitespace-only `gitdir:` targets must return None rather than joining `""` to
    //    `worktree_root` and publishing the worktree directory itself as a pseudo-repository.
    for (idx, raw) in ["gitdir:", "gitdir:   ", "gitdir:\t  \n"]
        .iter()
        .enumerate()
    {
        let wt = fx.make_worktree_dir(&format!("wt-empty-{idx}"));
        let dot_git = wt.join(".git");
        fs::write(&dot_git, raw).expect("write empty gitdir file");
        let doc = wt.join("notes.md");
        fs::write(&doc, "hello\n").expect("write doc");

        assert_eq!(
            discover_git(&wt),
            None,
            "empty gitdir target {raw:?} from directory must return None"
        );
        assert_eq!(
            discover_git(&doc),
            None,
            "empty gitdir target {raw:?} from file must return None"
        );
        let state = inspect_repository(&doc);
        assert_eq!(state.repo_root, None);
        assert_eq!(state.head, GitHead::NoRepo);
        assert_eq!(state.upstream, UpstreamStatus::None);
        assert_eq!(state.file_status, FileGitStatus::UntrackedOrNoRepo);
        assert_eq!(fs::read_to_string(&dot_git).unwrap(), *raw);
    }

    // 2. A nonexistent relative (or absolute) `gitdir:` target must return None rather than falling
    //    back via `unwrap_or(git_dir)` to an unresolvable path.
    let wt_missing = fx.make_worktree_dir("wt-missing-rel");
    fs::write(
        wt_missing.join(".git"),
        "gitdir: ../does-not-exist-gitdir\n",
    )
    .expect("write missing relative gitdir");
    let missing_doc = wt_missing.join("doc.md");
    fs::write(&missing_doc, "content\n").expect("write missing doc");
    assert_eq!(
        discover_git(&wt_missing),
        None,
        "nonexistent relative gitdir target must return None"
    );
    assert_eq!(
        discover_git(&missing_doc),
        None,
        "nonexistent relative gitdir target from child file must return None"
    );

    // 3. An existing regular-file `gitdir:` target must return None rather than publishing a file
    //    path as `git_dir`.
    let wt_file = fx.make_worktree_dir("wt-regular-file-target");
    let regular_target = fx.root.join("not-a-directory.gitdir");
    fs::write(&regular_target, "plain file bytes\n").expect("write regular target file");
    fs::write(
        wt_file.join(".git"),
        format!("gitdir: {}\n", regular_target.display()),
    )
    .expect("write regular-file gitdir");
    let file_doc = wt_file.join("doc.md");
    fs::write(&file_doc, "content\n").expect("write file doc");
    assert_eq!(
        discover_git(&wt_file),
        None,
        "existing regular-file gitdir target must return None"
    );
    assert_eq!(
        discover_git(&file_doc),
        None,
        "existing regular-file gitdir target from child file must return None"
    );
}

// traceability: untraced - valid relative, absolute, and symlink .git-file directory targets preserve exact GitDiscovery fields (EX-662)
// mutant: M3 reject all gitdir files or valid symlink directories.
#[test]
fn gtd_02_valid_relative_absolute_and_symlink_directory_targets() {
    let fx = DiscoveryFixture::new("gtd02-valid-targets");

    // 1. Valid relative directory target without `commondir` (separate-git-dir / submodule fallback),
    //    with no HEAD/config file inside the target directory.
    let wt_rel = fx.make_worktree_dir("nested/wt-rel");
    let rel_store = fx.root.join("nested").join("stores").join("rel-target.git");
    fs::create_dir_all(&rel_store).expect("create relative target dir");
    fs::write(wt_rel.join(".git"), "gitdir: ../stores/rel-target.git\n")
        .expect("write relative gitdir");
    let canonical_rel_store = rel_store.canonicalize().expect("canonical rel store");
    let expected_rel = GitDiscovery {
        repo_root: canonical_rel_store
            .parent()
            .map(Path::to_path_buf)
            .expect("rel store parent"),
        worktree_root: wt_rel.clone(),
        common_git_dir: canonical_rel_store.clone(),
        git_dir: canonical_rel_store,
        worktree_name: Some("rel-target.git".to_string()),
        is_linked_worktree: true,
    };
    assert_eq!(discover_git(&wt_rel), Some(expected_rel));

    // 2. Valid absolute directory target with `commondir` (linked worktree metadata layout).
    let wt_abs = fx.make_worktree_dir("wt-abs");
    let main_repo = fx.root.join("main-repo");
    let common_git = main_repo.join(".git");
    let linked_meta = common_git.join("worktrees").join("wt-abs-slot");
    fs::create_dir_all(&linked_meta).expect("create linked worktree meta dir");
    fs::write(linked_meta.join("commondir"), "../..\n").expect("write commondir");
    fs::write(
        wt_abs.join(".git"),
        format!("gitdir: {}\n", linked_meta.display()),
    )
    .expect("write absolute gitdir");
    let canonical_common = common_git.canonicalize().expect("canonical common .git");
    let canonical_linked = linked_meta.canonicalize().expect("canonical linked meta");
    let expected_abs = GitDiscovery {
        repo_root: canonical_common
            .parent()
            .map(Path::to_path_buf)
            .expect("common git parent"),
        worktree_root: wt_abs.clone(),
        common_git_dir: canonical_common.clone(),
        git_dir: canonical_linked.clone(),
        worktree_name: Some("wt-abs-slot".to_string()),
        is_linked_worktree: true,
    };
    assert_eq!(discover_git(&wt_abs), Some(expected_abs));

    // 3. Valid symlink-to-directory target resolves through the symlink to the canonical target directory.
    #[cfg(unix)]
    {
        let wt_sym = fx.make_worktree_dir("wt-sym");
        let link_path = fx.root.join("symlinked-gitdir");
        std::os::unix::fs::symlink(&linked_meta, &link_path).expect("create symlink to gitdir");
        fs::write(
            wt_sym.join(".git"),
            format!("gitdir: {}\n", link_path.display()),
        )
        .expect("write symlink gitdir");
        let expected_sym = GitDiscovery {
            repo_root: canonical_common
                .parent()
                .map(Path::to_path_buf)
                .expect("common git parent"),
            worktree_root: wt_sym.clone(),
            common_git_dir: canonical_common,
            git_dir: canonical_linked,
            worktree_name: Some("wt-abs-slot".to_string()),
            is_linked_worktree: true,
        };
        assert_eq!(discover_git(&wt_sym), Some(expected_sym));
    }
}
