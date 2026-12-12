//! R1152 / GRS-01..03: one logical record in a `.git` pointer file.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{discover_git, GitDiscovery};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-grs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("create private fixture");
        Self(root.canonicalize().expect("canonical fixture"))
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).expect("create owned directory");
        path
    }

    fn snapshot(&self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn visit(root: &Path, path: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            let mut entries: Vec<_> = fs::read_dir(path)
                .expect("read fixture directory")
                .map(|entry| entry.expect("fixture entry").path())
                .collect();
            entries.sort();
            for entry in entries {
                let relative = entry.strip_prefix(root).expect("owned path").to_path_buf();
                if entry.is_dir() {
                    out.push((relative, None));
                    visit(root, &entry, out);
                } else {
                    out.push((relative, Some(fs::read(entry).expect("fixture bytes"))));
                }
            }
        }
        let mut result = Vec::new();
        visit(&self.0, &self.0, &mut result);
        result
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).expect("remove own fixture");
    }
}

// mutant: restore first-line parsing, or trim the whole file before counting records.
// traceability: untraced - #662 R1152 GRS-01/02 rejects extra gitdir records without mutating owned fixtures; no manifest scope granted.
#[test]
fn grs_01_extra_records_refused() {
    let fixture = Fixture::new();
    let work = fixture.directory("work");
    let target = fixture.directory("metadata with spaces");
    let other = fixture.directory("other metadata");
    fs::write(target.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    for first_ending in ["\n", "\r\n"] {
        for extra in [
            "\n".to_owned(),
            "\r\n".to_owned(),
            "garbage".to_owned(),
            "garbage\n".to_owned(),
            "garbage\r\n".to_owned(),
            format!("gitdir: {}\n", other.display()),
            " \t\r\n".to_owned(),
            "\r\nignored\n".to_owned(),
        ] {
            let pointer = format!("gitdir: {}{first_ending}{extra}", target.display());
            fs::write(work.join(".git"), &pointer).unwrap();
            let before = fixture.snapshot();
            assert_eq!(discover_git(&work), None, "extra record: {pointer:?}");
            assert_eq!(fixture.snapshot(), before, "refusal must remain read-only");
        }
    }
}

// mutant: reject a sole line terminator instead of allowing one LF/CRLF record.
// traceability: untraced - #662 R1152 GRS-01/03 pins complete single-record, directory and linked-worktree discovery compatibility.
#[test]
fn grs_02_single_record_and_worktree_controls() {
    let fixture = Fixture::new();
    let work = fixture.directory("work");
    let target = fixture.directory("metadata with spaces");
    fs::write(target.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let expected = GitDiscovery {
        repo_root: fixture.0.clone(),
        worktree_root: work.clone(),
        common_git_dir: target.clone(),
        git_dir: target.clone(),
        worktree_name: Some("metadata with spaces".to_owned()),
        is_linked_worktree: true,
    };
    for raw_target in [
        target.display().to_string(),
        "../metadata with spaces".into(),
    ] {
        for ending in ["", "\n", "\r\n"] {
            for padding in [false, true] {
                let pointer = if padding {
                    format!(" \tgitdir:  {raw_target} \t{ending}")
                } else {
                    format!("gitdir: {raw_target}{ending}")
                };
                fs::write(work.join(".git"), &pointer).unwrap();
                let before = fixture.snapshot();
                assert_eq!(discover_git(&work), Some(expected.clone()), "{pointer:?}");
                assert_eq!(
                    fixture.snapshot(),
                    before,
                    "discovery must remain read-only"
                );
            }
        }
    }

    let main = fixture.directory("main");
    let common = fixture.directory("main/.git");
    let meta = fixture.directory("main/.git/worktrees/topic");
    let linked = fixture.directory("linked");
    fs::write(meta.join("commondir"), "../..\n").unwrap();
    fs::write(
        linked.join(".git"),
        format!("gitdir: {}\r\n", meta.display()),
    )
    .unwrap();
    let before = fixture.snapshot();
    assert_eq!(
        discover_git(&linked),
        Some(GitDiscovery {
            repo_root: main.clone(),
            worktree_root: linked,
            common_git_dir: common.clone(),
            git_dir: meta,
            worktree_name: Some("topic".to_owned()),
            is_linked_worktree: true,
        })
    );
    assert_eq!(
        discover_git(&main),
        Some(GitDiscovery {
            repo_root: main.clone(),
            worktree_root: main,
            common_git_dir: common.clone(),
            git_dir: common,
            worktree_name: None,
            is_linked_worktree: false,
        })
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "worktree discovery is read-only"
    );
}
