//! Integration tests for git discovery, worktree detection, and status inspection (F-016).

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use editxr_core::git::{
    inspect_repository, inspect_repository_with_timeout, parse_head, FileGitStatus, GitError,
    GitHead, UpstreamStatus,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct GitFixture {
    root: PathBuf,
}

#[allow(clippy::unused_self)]
impl GitFixture {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-git-test-{label}-{}-{nanos}-{n}",
            process::id()
        ));
        fs::create_dir_all(&root).expect("create git fixture root");
        Self { root }
    }

    fn init_repo(&self, name: &str, branch: &str) -> PathBuf {
        let repo_dir = self.root.join(name);
        let git_dir = repo_dir.join(".git");
        fs::create_dir_all(&git_dir).expect("create .git");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("create refs/heads");
        fs::create_dir_all(git_dir.join("refs/remotes/origin")).expect("create refs/remotes");

        fs::write(git_dir.join("HEAD"), format!("ref: refs/heads/{branch}\n")).expect("write HEAD");

        let commit_hash = "1111111111111111111111111111111111111111\n";
        fs::write(git_dir.join(format!("refs/heads/{branch}")), commit_hash)
            .expect("write branch ref");

        let config = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n";
        fs::write(git_dir.join("config"), config).expect("write config");

        repo_dir
    }

    fn add_linked_worktree(&self, repo_dir: &Path, name: &str, branch: &str) -> PathBuf {
        let wt_dir = self.root.join(name);
        fs::create_dir_all(&wt_dir).expect("create wt dir");

        let main_git_dir = repo_dir.join(".git");
        let wt_meta = main_git_dir.join(format!("worktrees/{name}"));
        fs::create_dir_all(&wt_meta).expect("create wt meta");

        fs::write(wt_meta.join("commondir"), "../..\n").expect("write commondir");
        fs::write(wt_meta.join("HEAD"), format!("ref: refs/heads/{branch}\n"))
            .expect("write wt HEAD");

        let gitdir_line = format!("gitdir: {}\n", wt_meta.display());
        fs::write(wt_dir.join(".git"), gitdir_line).expect("write .git file");

        wt_dir
    }

    fn set_detached(&self, repo_dir: &Path, hash: &str) {
        let git_dir = repo_dir.join(".git");
        fs::write(git_dir.join("HEAD"), format!("{hash}\n")).expect("write detached HEAD");
    }

    fn set_rebase(&self, repo_dir: &Path, branch: &str, step: u32, total: u32) {
        let rebase_dir = repo_dir.join(".git/rebase-merge");
        fs::create_dir_all(&rebase_dir).expect("create rebase-merge");
        fs::write(
            rebase_dir.join("head-name"),
            format!("refs/heads/{branch}\n"),
        )
        .expect("write head-name");
        fs::write(rebase_dir.join("msgnum"), format!("{step}\n")).expect("write msgnum");
        fs::write(rebase_dir.join("end"), format!("{total}\n")).expect("write end");
    }

    fn configure_upstream(
        &self,
        repo_dir: &Path,
        branch: &str,
        remote: &str,
        remote_branch: &str,
        synced: bool,
    ) {
        let git_dir = repo_dir.join(".git");
        let config_file = git_dir.join("config");
        let mut config = fs::read_to_string(&config_file).unwrap_or_default();
        let _ = write!(
            config,
            "\n[branch \"{branch}\"]\n\tremote = {remote}\n\tmerge = refs/heads/{remote_branch}\n"
        );
        fs::write(config_file, config).expect("update config");

        let branch_hash = fs::read_to_string(git_dir.join(format!("refs/heads/{branch}")))
            .unwrap_or_else(|_| "1111111111111111111111111111111111111111\n".to_string());

        let remote_hash = if synced {
            branch_hash
        } else {
            "2222222222222222222222222222222222222222\n".to_string()
        };

        let remote_ref_dir = git_dir.join(format!("refs/remotes/{remote}"));
        fs::create_dir_all(&remote_ref_dir).expect("create remote ref dir");
        fs::write(remote_ref_dir.join(remote_branch), remote_hash).expect("write remote ref");
    }
}

impl Drop for GitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn scenario_normal_branch() {
    let fixture = GitFixture::new("normal-branch");
    let repo = fixture.init_repo("my_repo", "main");
    fixture.configure_upstream(&repo, "main", "origin", "main", true);

    let file_path = repo.join("docs/spec.md");
    fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    fs::write(&file_path, "test document").unwrap();

    let state = inspect_repository(&file_path);
    assert!(state.repo_root.is_some());
    assert_eq!(state.head, GitHead::Branch("main".to_string()));
    assert_eq!(state.upstream, UpstreamStatus::Synced);
    // This fixture is a hand-built .git with no object storage: the file cannot be compared with
    // HEAD, so it is the unknown state and never a verified Clean (R1051-408).
    assert_eq!(state.file_status, FileGitStatus::UntrackedOrNoRepo);
    assert!(!state.is_linked_worktree);
    assert_eq!(state.compact_status(true), "main ✓");
    // Dirty buffer adds *
    assert_eq!(state.compact_status(false), "main* ✓");
}

#[test]
fn scenario_detached_head() {
    let fixture = GitFixture::new("detached-head");
    let repo = fixture.init_repo("my_repo", "main");
    let commit_hash = "abcdef0123456789abcdef0123456789abcdef01";
    fixture.set_detached(&repo, commit_hash);

    let file_path = repo.join("README.md");
    fs::write(&file_path, "hello").unwrap();

    let state = inspect_repository(&file_path);
    assert_eq!(
        state.head,
        GitHead::Detached {
            commit: commit_hash.to_string()
        }
    );
    assert_eq!(state.compact_status(true), "@abcdef0");
    assert_eq!(state.compact_status(false), "@abcdef0*");
}

#[test]
fn scenario_rebase() {
    let fixture = GitFixture::new("rebase");
    let repo = fixture.init_repo("my_repo", "main");
    fixture.set_rebase(&repo, "feature-x", 2, 5);

    let file_path = repo.join("README.md");
    fs::write(&file_path, "hello").unwrap();

    let state = inspect_repository(&file_path);
    assert_eq!(
        state.head,
        GitHead::Rebasing {
            branch: "feature-x".to_string(),
            step: 2,
            total: 5,
        }
    );
    assert_eq!(state.compact_status(true), "rebase feature-x (2/5)");
    assert_eq!(state.compact_status(false), "rebase feature-x (2/5)*");
}

#[test]
fn scenario_linked_worktree() {
    let fixture = GitFixture::new("linked-worktree");
    let repo = fixture.init_repo("main_repo", "main");
    let wt = fixture.add_linked_worktree(&repo, "wt-feature", "feature-branch");

    let file_path = wt.join("src/lib.rs");
    fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    fs::write(&file_path, "// code").unwrap();

    let state = inspect_repository(&file_path);
    assert!(state.is_linked_worktree);
    assert_eq!(state.worktree_name, Some("wt-feature".to_string()));
    assert_eq!(state.head, GitHead::Branch("feature-branch".to_string()));
    assert_eq!(state.workspace_id, Some("ws-wt-feature".to_string()));
    assert_ne!(state.worktree_root, state.repo_root);
}

#[test]
fn scenario_no_repository() {
    let fixture = GitFixture::new("no-repo");
    let non_repo_dir = fixture.root.join("plain_folder");
    fs::create_dir_all(&non_repo_dir).unwrap();

    let file_path = non_repo_dir.join("scratch.txt");
    fs::write(&file_path, "no git here").unwrap();

    let state = inspect_repository(&file_path);
    assert!(state.repo_root.is_none());
    assert_eq!(state.head, GitHead::NoRepo);
    assert_eq!(state.upstream, UpstreamStatus::None);
    // Non-alarming: compact status is completely empty
    assert_eq!(state.compact_status(true), "");
    assert_eq!(state.compact_status(false), "");
}

#[test]
fn scenario_no_upstream() {
    let fixture = GitFixture::new("no-upstream");
    let repo = fixture.init_repo("my_repo", "local-dev");
    // No upstream configured for local-dev

    let file_path = repo.join("notes.md");
    fs::write(&file_path, "local notes").unwrap();

    let state = inspect_repository(&file_path);
    assert_eq!(state.head, GitHead::Branch("local-dev".to_string()));
    // F-016-STA-01: While repository has no upstream, the system shall show no-upstream rather than false sync status
    assert_eq!(state.upstream, UpstreamStatus::NoUpstream);
    assert_eq!(state.compact_status(true), "local-dev [no upstream]");
    assert!(!state.compact_status(true).contains('✓'));
}

#[test]
fn stalled_git_query_times_out_without_blocking_input_latency() {
    // F-016-UNW-01: If Git query stalls, the system shall timeout/defer without affecting input latency.
    let fixture = GitFixture::new("timeout-check");
    let repo = fixture.init_repo("repo", "main");
    let file = repo.join("test.md");
    fs::write(&file, "content").unwrap();

    // With zero timeout, inspection must return Timeout without hanging
    let result = inspect_repository_with_timeout(&file, Duration::ZERO);
    assert_eq!(result, Err(GitError::Timeout));

    // With reasonable timeout, inspection completes successfully
    let ok_result = inspect_repository_with_timeout(&file, Duration::from_secs(5));
    assert!(ok_result.is_ok());
}

// AUD-GIT-02: a gitdir without a `commondir` file (separate-git-dir, submodule gitdir) is its own
// common dir; the old fallback guessed the grandparent directory.
// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[test]
fn aud_git_02_gitdir_without_commondir_is_its_own_common_dir() {
    let fx = GitFixture::new("sepgit");
    let work = fx.root.join("work");
    let store = fx.root.join("store").join("repo.git");
    fs::create_dir_all(&work).expect("create work");
    fs::create_dir_all(store.join("objects")).expect("create objects");
    fs::write(store.join("HEAD"), "ref: refs/heads/main\n").expect("write HEAD");
    fs::write(work.join(".git"), format!("gitdir: {}\n", store.display())).expect("write .git");
    let discovery = editxr_core::git::discover_git(&work).expect("discovered");
    let canonical = store.canonicalize().expect("canonical store");
    assert_eq!(discovery.git_dir, canonical);
    assert_eq!(discovery.common_git_dir, canonical);
    assert!(discovery.common_git_dir.join("objects").is_dir());
}

// traceability: untraced - #662 aud-git-fixes regression test, tracked by the slice spec, not a manifest requirement
#[test]
fn aud_git_02_linked_worktree_keeps_its_commondir() {
    let fx = GitFixture::new("sepgit-linked");
    let repo = fx.init_repo("main", "main");
    let wt = fx.add_linked_worktree(&repo, "wt", "topic");
    let discovery = editxr_core::git::discover_git(&wt).expect("discovered");
    assert_eq!(
        discovery.common_git_dir,
        repo.join(".git").canonicalize().expect("canonical .git")
    );
}

// traceability: untraced - #662 r1067-662-git-head-refuse-empty-symbolic-branch slice test (R1067-662-GHEB-01, R1067-662-GHEB-03)
#[test]
fn r1067_662_gheb_01_03_empty_symbolic_head_ref_degrades_to_norepo() {
    let fixture = GitFixture::new("empty-symbolic-head");
    let repo = fixture.init_repo("my_repo", "main");
    let git_dir = repo.join(".git");
    let file_path = repo.join("README.md");
    fs::write(&file_path, "hello").expect("write file");

    for corrupt in [
        "ref:",
        "ref:   ",
        "ref: refs/heads/",
        "ref: refs/heads/  \n",
    ] {
        fs::write(git_dir.join("HEAD"), corrupt).expect("write corrupt HEAD");
        assert_eq!(
            parse_head(&git_dir),
            GitHead::NoRepo,
            "corrupt symbolic HEAD {corrupt:?} must degrade to NoRepo"
        );
        let state = inspect_repository(&file_path);
        assert_eq!(state.head, GitHead::NoRepo);
        assert_eq!(state.compact_status(true), "");
        assert_eq!(state.compact_status(false), "");
    }

    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").expect("restore valid HEAD");
    assert_eq!(parse_head(&git_dir), GitHead::Branch("main".to_string()));
    let valid_state = inspect_repository(&file_path);
    assert_eq!(valid_state.head, GitHead::Branch("main".to_string()));

    fs::write(git_dir.join("HEAD"), "ref: refs/heads/feature/x\n").expect("write sub-branch HEAD");
    assert_eq!(
        parse_head(&git_dir),
        GitHead::Branch("feature/x".to_string())
    );
}

// traceability: untraced - #662 r1067-662-git-head-refuse-empty-symbolic-branch slice test (R1067-662-GHEB-02)
#[test]
fn r1067_662_gheb_02_empty_rebase_head_name_falls_back_to_head() {
    let fixture = GitFixture::new("empty-rebase-head-name");
    let repo = fixture.init_repo("my_repo", "main");
    let git_dir = repo.join(".git");

    let rebase_merge = git_dir.join("rebase-merge");
    fs::create_dir_all(&rebase_merge).expect("create rebase-merge");
    fs::write(rebase_merge.join("msgnum"), "2\n").expect("write msgnum");
    fs::write(rebase_merge.join("end"), "4\n").expect("write end");
    for empty_name in ["", "   \n", "refs/heads/", "refs/heads/  \n"] {
        fs::write(rebase_merge.join("head-name"), empty_name)
            .expect("write rebase-merge head-name");
        assert_eq!(
            parse_head(&git_dir),
            GitHead::Rebasing {
                branch: "HEAD".to_string(),
                step: 2,
                total: 4,
            },
            "rebase-merge head-name {empty_name:?} must fall back to HEAD"
        );
    }
    fs::remove_dir_all(&rebase_merge).expect("remove rebase-merge");

    let rebase_apply = git_dir.join("rebase-apply");
    fs::create_dir_all(&rebase_apply).expect("create rebase-apply");
    fs::write(rebase_apply.join("next"), "1\n").expect("write next");
    fs::write(rebase_apply.join("last"), "3\n").expect("write last");
    for empty_name in ["", "   \n", "refs/heads/", "refs/heads/  \n"] {
        fs::write(rebase_apply.join("head-name"), empty_name)
            .expect("write rebase-apply head-name");
        assert_eq!(
            parse_head(&git_dir),
            GitHead::Rebasing {
                branch: "HEAD".to_string(),
                step: 1,
                total: 3,
            },
            "rebase-apply head-name {empty_name:?} must fall back to HEAD"
        );
    }
}
