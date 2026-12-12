//! Local-dot remote upstream resolution (R1097-408).

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use editxr_core::git::{parse_upstream, UpstreamStatus};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);

struct GitFixture {
    root: PathBuf,
    git_dir: PathBuf,
    common_git_dir: PathBuf,
}

impl GitFixture {
    fn new(label: &str, linked: bool) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-local-upstream-{label}-{}-{nanos}-{sequence}",
            process::id()
        ));
        let git_dir = root.join(if linked { "worktree-git" } else { ".git" });
        let common_git_dir = if linked {
            root.join("common-git")
        } else {
            git_dir.clone()
        };
        fs::create_dir_all(&git_dir).expect("create git dir");
        fs::create_dir_all(&common_git_dir).expect("create common git dir");
        Self {
            root,
            git_dir,
            common_git_dir,
        }
    }

    fn configure(&self, remote: &str, merge: Option<&str>) {
        let mut config = format!("[branch \"feature\"]\n\tremote = {remote}\n");
        if let Some(merge) = merge {
            writeln!(config, "\tmerge = {merge}").expect("append merge config");
        }
        fs::write(self.common_git_dir.join("config"), config).expect("write config");
    }

    fn write_ref(git_dir: &Path, name: &str, oid: &str) {
        let path = git_dir.join(name);
        fs::create_dir_all(path.parent().expect("ref parent")).expect("create ref parent");
        fs::write(path, format!("{oid}\n")).expect("write ref");
    }

    fn write_packed_ref(&self, name: &str, oid: &str) {
        let path = self.common_git_dir.join("packed-refs");
        let mut contents = fs::read_to_string(&path).unwrap_or_default();
        writeln!(contents, "{oid} {name}").expect("append packed ref");
        fs::write(path, contents).expect("write packed ref");
    }

    fn status(&self) -> UpstreamStatus {
        parse_upstream(&self.common_git_dir, &self.git_dir, "feature")
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn visit(root: &Path, dir: &Path, result: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).expect("read fixture directory") {
                let entry = entry.expect("read fixture entry");
                let path = entry.path();
                let file_type = entry.file_type().expect("inspect fixture entry");
                if file_type.is_dir() {
                    visit(root, &path, result);
                } else if file_type.is_file() {
                    let relative = path.strip_prefix(root).expect("fixture-relative path");
                    result.insert(
                        relative.to_path_buf(),
                        fs::read(path).expect("read fixture file"),
                    );
                }
            }
        }

        let mut result = BTreeMap::new();
        visit(&self.root, &self.root, &mut result);
        result
    }
}

impl Drop for GitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

// traceability: untraced - issue #408 adds bounded core Git parser regression coverage; feature-manifest mapping is out of scope.
#[test]
fn lur_01_dot_remote_uses_real_local_branch_ref() {
    const OID: &str = "1111111111111111111111111111111111111111";

    let fixture = GitFixture::new("dot-local", false);
    fixture.configure(".", Some("refs/heads/local/main"));
    GitFixture::write_ref(&fixture.git_dir, "refs/heads/feature", OID);
    GitFixture::write_ref(&fixture.git_dir, "refs/heads/local/main", OID);
    let before = fixture.snapshot();

    assert_eq!(fixture.status(), UpstreamStatus::Synced);
    assert_eq!(
        fixture.snapshot(),
        before,
        "status lookup must not write metadata"
    );
}

// traceability: untraced - issue #408 adds bounded core Git parser regression coverage; feature-manifest mapping is out of scope.
#[test]
fn lur_02_local_ref_lookup_and_named_remote_controls() {
    const LOCAL: &str = "1111111111111111111111111111111111111111";
    const OTHER: &str = "2222222222222222222222222222222222222222";
    let upstream = "refs/heads/topic/name";

    let loose = GitFixture::new("loose-poisoned", false);
    loose.configure(".", Some(upstream));
    GitFixture::write_ref(&loose.git_dir, "refs/heads/feature", LOCAL);
    GitFixture::write_ref(&loose.git_dir, upstream, LOCAL);
    GitFixture::write_ref(&loose.git_dir, "refs/remotes/./topic/name", OTHER);
    let before = loose.snapshot();
    assert_eq!(
        loose.status(),
        UpstreamStatus::Synced,
        "local branch ref beats fabricated remote ref"
    );
    assert_eq!(loose.snapshot(), before);

    let unequal = GitFixture::new("dot-unequal", false);
    unequal.configure(".", Some(upstream));
    GitFixture::write_ref(&unequal.git_dir, "refs/heads/feature", LOCAL);
    GitFixture::write_ref(&unequal.git_dir, upstream, OTHER);
    let before = unequal.snapshot();
    assert_eq!(unequal.status(), UpstreamStatus::Ahead(1));
    assert_eq!(unequal.snapshot(), before);

    let missing = GitFixture::new("dot-missing", false);
    missing.configure(".", Some(upstream));
    GitFixture::write_ref(&missing.git_dir, "refs/heads/feature", LOCAL);
    let before = missing.snapshot();
    assert_eq!(missing.status(), UpstreamStatus::Ahead(1));
    assert_eq!(missing.snapshot(), before);

    let upstream_only = GitFixture::new("dot-upstream-only", false);
    upstream_only.configure(".", Some(upstream));
    GitFixture::write_ref(&upstream_only.git_dir, upstream, OTHER);
    let before = upstream_only.snapshot();
    assert_eq!(upstream_only.status(), UpstreamStatus::Behind(1));
    assert_eq!(upstream_only.snapshot(), before);

    let both_missing = GitFixture::new("dot-both-missing", false);
    both_missing.configure(".", Some(upstream));
    let before = both_missing.snapshot();
    assert_eq!(both_missing.status(), UpstreamStatus::NoUpstream);
    assert_eq!(both_missing.snapshot(), before);

    let common = GitFixture::new("common-loose", true);
    common.configure(".", Some(upstream));
    GitFixture::write_ref(&common.git_dir, "refs/heads/feature", LOCAL);
    GitFixture::write_ref(&common.common_git_dir, upstream, LOCAL);
    let before = common.snapshot();
    assert_eq!(
        common.status(),
        UpstreamStatus::Synced,
        "common-dir loose local ref is used"
    );
    assert_eq!(common.snapshot(), before);

    let packed = GitFixture::new("packed", true);
    packed.configure(".", Some(upstream));
    GitFixture::write_ref(&packed.git_dir, "refs/heads/feature", LOCAL);
    packed.write_packed_ref(upstream, LOCAL);
    let before = packed.snapshot();
    assert_eq!(
        packed.status(),
        UpstreamStatus::Synced,
        "packed local branch ref is used"
    );
    assert_eq!(packed.snapshot(), before);

    let named_equal = GitFixture::new("named-origin-equal", true);
    named_equal.configure("origin", Some(upstream));
    GitFixture::write_ref(&named_equal.git_dir, "refs/heads/feature", LOCAL);
    GitFixture::write_ref(
        &named_equal.common_git_dir,
        "refs/remotes/origin/topic/name",
        LOCAL,
    );
    let before = named_equal.snapshot();
    assert_eq!(named_equal.status(), UpstreamStatus::Synced);
    assert_eq!(named_equal.snapshot(), before);

    let named = GitFixture::new("named-origin", true);
    named.configure("origin", Some(upstream));
    GitFixture::write_ref(&named.git_dir, "refs/heads/feature", LOCAL);
    GitFixture::write_ref(&named.common_git_dir, upstream, LOCAL);
    GitFixture::write_ref(
        &named.common_git_dir,
        "refs/remotes/origin/topic/name",
        OTHER,
    );
    let before = named.snapshot();
    assert_eq!(
        named.status(),
        UpstreamStatus::Ahead(1),
        "named remote retains remote-ref selection"
    );
    assert_eq!(named.snapshot(), before);

    let absent = GitFixture::new("missing-merge", false);
    absent.configure(".", None);
    GitFixture::write_ref(&absent.git_dir, "refs/heads/feature", LOCAL);
    let before = absent.snapshot();
    assert_eq!(absent.status(), UpstreamStatus::NoUpstream);
    assert_eq!(absent.snapshot(), before);
}
