//! R1153 / URS-01..03: repeated exact branch sections retain last per-key values.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{parse_upstream, UpstreamStatus};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
const LOCAL: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-urs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        fixture.write("refs/heads/feature", LOCAL);
        fixture.write("refs/remotes/origin/old", OTHER);
        fixture.write("refs/remotes/origin/main", LOCAL);
        fixture.write("refs/remotes/backup/main", OTHER);
        fixture.write("refs/heads/local/main", LOCAL);
        fixture
    }

    fn write(&self, name: &str, value: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let key = path.strip_prefix(root).unwrap().to_path_buf();
                if entry.file_type().unwrap().is_dir() {
                    out.insert(key, None);
                    visit(root, &path, out);
                } else {
                    out.insert(key, Some(fs::read(path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        visit(&self.0, &self.0, &mut out);
        out
    }

    fn check(&self, config: &str, expected: &UpstreamStatus) {
        self.write("config", config);
        let before = self.snapshot();
        assert_eq!(
            &parse_upstream(&self.0, &self.0, "feature"),
            expected,
            "config: {config:?}"
        );
        assert_eq!(self.snapshot(), before, "parser must remain read-only");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// traceability: untraced - #408 R1153 URS-01/02 parser regression; manifest changes are outside authorized scope.
#[test]
fn urs_01_later_matching_sections_win() {
    let f = Fixture::new();
    for config in [
        "[branch \"feature\"]\nremote=origin\nmerge=refs/heads/old\n[core]\nbare=false\n[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n",
        "[branch \"feature\"]\nremote=backup\nmerge=refs/heads/main\n[branch \"other\"]\nremote=backup\n[branch \"feature\"]\nremote=origin\n",
        "[branch \"feature\"]\nremote=origin\n[core]\nbare=false\n[branch \"feature\"]\nmerge=refs/heads/main\n",
        "[branch \"feature\"]\nmerge=refs/heads/main\n[core]\nbare=false\n[branch \"feature\"]\nremote=origin\n",
        "[branch \"feature\"]\nremote=origin\nmerge=refs/heads/old\n[branch \"feature\"]\nmerge=refs/heads/main\n",
    ] {
        f.check(config, &UpstreamStatus::Synced);
    }
}

// traceability: untraced - #408 R1153 URS-01..03 compatibility, section isolation and read-only controls; no manifest scope granted.
#[test]
fn urs_02_partial_override_and_other_sections() {
    let f = Fixture::new();
    for config in [
        "[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n[branch \"feature\"]\n",
        "[branch \"other\"]\nremote=backup\nmerge=refs/heads/old\n[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n[core]\nremote=backup\nmerge=refs/heads/old\n[branch \"feature\"]\n[branch \"Feature\"]\nremote=backup\nmerge=refs/heads/old\n",
        "[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n",
        "[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n[branch \"feature\"]\nremote=.\nmerge=refs/heads/local/main\n",
    ] {
        f.check(config, &UpstreamStatus::Synced);
    }
    f.check(
        "[branch \"feature\"]\nremote=origin\n[branch \"other\"]\nmerge=refs/heads/main\n",
        &UpstreamStatus::NoUpstream,
    );
    f.check(
        "[branch \"other\"]\nremote=origin\n[branch \"feature\"]\nmerge=refs/heads/main\n",
        &UpstreamStatus::NoUpstream,
    );
    f.check("[branch \"feature\"]\nremote=origin\nmerge=refs/heads/main\n[branch \"feature\"]\nmerge=refs/heads/old\n", &UpstreamStatus::Ahead(1));
    fs::remove_file(f.0.join("refs/remotes/origin/main")).unwrap();
    f.write(
        "packed-refs",
        &format!("{LOCAL} refs/remotes/origin/main\n"),
    );
    f.check(
        "[branch \"feature\"]\nremote=origin\n[branch \"feature\"]\nmerge=refs/heads/main\n",
        &UpstreamStatus::Synced,
    );
}
