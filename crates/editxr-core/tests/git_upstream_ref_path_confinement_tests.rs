//! URC-01..03: upstream ref inputs stay confined to refs.
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{parse_upstream, UpstreamStatus};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT: AtomicU64 = AtomicU64::new(0);
const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";
const A64: &str = "1111111111111111111111111111111111111111111111111111111111111111";

struct Fixture {
    root: PathBuf,
    git: PathBuf,
    common: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = crate::test_tmp::temp_dir()
            .join(format!("editxr-urc-{}-{stamp}-{n}", std::process::id()));
        let git = root.join("git");
        let common = root.join("common");
        fs::create_dir_all(&git).unwrap();
        fs::create_dir_all(&common).unwrap();
        Self { root, git, common }
    }
    fn write(base: &Path, name: &str, contents: &str) {
        let path = base.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    fn config(&self, branch: &str, remote: &str, merge: &str) {
        Self::write(
            &self.common,
            "config",
            &format!("[branch \"{branch}\"]\nremote = {remote}\nmerge = {merge}\n"),
        );
    }
    fn status(&self, branch: &str) -> UpstreamStatus {
        parse_upstream(&self.common, &self.git, branch)
    }
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    visit(root, &path, out);
                } else {
                    out.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut out = BTreeMap::new();
        visit(&self.root, &self.root, &mut out);
        out
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// traceability: untraced - issue #408 confinement regression; feature-manifest mapping is out of scope.
#[test]
fn urc_01_traversing_empty_backslash_and_control_targets_return_no_upstream() {
    let bad_remotes = [
        "..",
        "../..",
        "",
        "origin/..",
        "origin/.",
        "/origin",
        "origin/",
        "origin//x",
        "origin\\x",
        "ori\u{1}gin",
        "ori\u{7f}gin",
    ];
    let bad_merges = [
        "",
        "refs/heads/",
        "../../HEAD",
        "../HEAD",
        "./main",
        "/main",
        "main/",
        "topic//main",
        "topic\\main",
        "to\u{1}pic",
        "to\u{7f}pic",
    ];
    for oid in [A, A64] {
        for (remote, merge) in bad_remotes
            .iter()
            .map(|r| (*r, "HEAD"))
            .chain(bad_merges.iter().map(|m| ("origin", *m)))
        {
            let f = Fixture::new();
            f.config("feature", remote, merge);
            Fixture::write(&f.git, "refs/heads/feature", oid);
            Fixture::write(&f.git, "HEAD", oid);
            Fixture::write(&f.root, "HEAD", oid);
            Fixture::write(&f.git, "refs/HEAD", oid);
            Fixture::write(&f.git, "refs/remotes/origin/HEAD", oid);
            let before = f.snapshot();
            assert_eq!(
                f.status("feature"),
                UpstreamStatus::NoUpstream,
                "remote={remote:?} merge={merge:?}"
            );
            assert_eq!(f.snapshot(), before);
        }
        for branch in [
            "",
            "../HEAD",
            "x/../HEAD",
            ".",
            "/feature",
            "feature/",
            "topic//name",
            "topic\\name",
            "to\u{1}pic",
            "to\u{7f}pic",
        ] {
            let f = Fixture::new();
            f.config(branch, "origin", "main");
            Fixture::write(&f.git, "HEAD", oid);
            Fixture::write(&f.git, "refs/remotes/origin/main", oid);
            let before = f.snapshot();
            assert_eq!(
                f.status(branch),
                UpstreamStatus::NoUpstream,
                "branch={branch:?}"
            );
            assert_eq!(f.snapshot(), before);
        }
    }
}

// traceability: untraced - issue #408 confinement regression; feature-manifest mapping is out of scope.
#[test]
fn urc_02_dot_remote_self_tracking_returns_no_upstream() {
    for merge in ["feature", "refs/heads/feature"] {
        let f = Fixture::new();
        f.config("feature", ".", merge);
        Fixture::write(&f.git, "refs/heads/feature", A);
        assert_eq!(f.status("feature"), UpstreamStatus::NoUpstream, "{merge}");
    }
    for (local, remote, expected) in [
        (Some(A), Some(A), UpstreamStatus::Synced),
        (Some(A), Some(B), UpstreamStatus::Ahead(1)),
        (None, Some(A), UpstreamStatus::Behind(1)),
    ] {
        let f = Fixture::new();
        f.config("feature", ".", "refs/heads/main");
        if let Some(oid) = local {
            Fixture::write(&f.git, "refs/heads/feature", oid);
        }
        if let Some(oid) = remote {
            Fixture::write(&f.git, "refs/heads/main", oid);
        }
        assert_eq!(f.status("feature"), expected);
    }
}

// traceability: untraced - issue #408 confinement regression; feature-manifest mapping is out of scope.
#[test]
fn urc_03_valid_hierarchical_named_and_dot_remotes_preserved() {
    for remote in ["origin", "upstream/mirror", "."] {
        for storage in ["git", "common", "packed"] {
            let f = Fixture::new();
            f.config("feature/sub", remote, "refs/heads/topic/sub-1");
            let upstream = if remote == "." {
                "refs/heads/topic/sub-1".to_string()
            } else {
                format!("refs/remotes/{remote}/topic/sub-1")
            };
            if storage == "packed" {
                Fixture::write(
                    &f.common,
                    "packed-refs",
                    &format!("{A64} refs/heads/feature/sub\n{A64} {upstream}\n"),
                );
            } else {
                let base = if storage == "git" { &f.git } else { &f.common };
                Fixture::write(base, "refs/heads/feature/sub", A64);
                Fixture::write(base, &upstream, A64);
            }
            assert_eq!(
                f.status("feature/sub"),
                UpstreamStatus::Synced,
                "remote={remote} storage={storage}"
            );
        }
    }
}
