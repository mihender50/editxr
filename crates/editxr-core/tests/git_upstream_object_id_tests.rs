//! UOC-01..03: refuse malformed upstream/local object IDs in `parse_upstream` (`r1102-408`).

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

const OID40_A: &str = "1111111111111111111111111111111111111111";
const OID40_B: &str = "2222222222222222222222222222222222222222";
const OID40_MIXED: &str = "AbCdEf0123456789aBcDeF0123456789AbCdEf01";
const OID40_UPPER: &str = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
const OID64_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OID64_B: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const OID64_MIXED: &str = "0123456789AbCdEf0123456789aBcDeF0123456789AbCdEf0123456789aBcDeF";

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
            "editxr-uoc-{label}-{}-{nanos}-{sequence}",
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

    fn write_raw(base: &Path, rel: &str, bytes: &[u8]) {
        let path = base.join(rel);
        fs::create_dir_all(path.parent().expect("ref parent")).expect("create ref parent");
        fs::write(path, bytes).expect("write raw ref");
    }

    fn write_pair(base: &Path, local_ref: &str, local: &[u8], remote_ref: &str, remote: &[u8]) {
        Self::write_raw(base, local_ref, local);
        Self::write_raw(base, remote_ref, remote);
    }

    fn seeded(label: &str, linked: bool, remote: &str, merge: &str, l: &[u8], r: &[u8]) -> Self {
        let fx = Self::new(label, linked);
        fx.configure(remote, Some(merge));
        let r_ref = if remote == "." {
            "refs/heads/local/main"
        } else {
            "refs/remotes/origin/main"
        };
        Self::write_pair(&fx.git_dir, "refs/heads/feature", l, r_ref, r);
        fx
    }

    fn common_fallback(label: &str, oid_label: &str, payload: &[u8], valid: &[u8]) -> Self {
        let fx = Self::seeded(
            &format!("common-{label}-{oid_label}"),
            true,
            "origin",
            "refs/heads/main",
            payload,
            b"distinct-corrupt-remote\n",
        );
        Self::write_pair(
            &fx.common_git_dir,
            "refs/heads/feature",
            valid,
            "refs/remotes/origin/main",
            valid,
        );
        fx
    }

    fn packed_fallback(label: &str, oid_label: &str, payload: &[u8], valid_oid: &str) -> Self {
        let fx = Self::seeded(
            &format!("packed-{label}-{oid_label}"),
            true,
            ".",
            "refs/heads/local/main",
            payload,
            b"distinct-corrupt-local-main\n",
        );
        Self::write_pair(
            &fx.common_git_dir,
            "refs/heads/feature",
            payload,
            "refs/heads/local/main",
            b"distinct-corrupt-common-main\n",
        );
        fx.write_packed_raw(&format!(
            "# pack-refs with: peeled\ngarbage refs/heads/feature\n{valid_oid} refs/heads/feature\n^{OID40_A}\n{valid_oid} refs/heads/local/main\n"
        ));
        fx
    }

    fn write_packed_raw(&self, content: &str) {
        fs::write(self.common_git_dir.join("packed-refs"), content).expect("write packed-refs");
    }

    fn status(&self) -> UpstreamStatus {
        parse_upstream(&self.common_git_dir, &self.git_dir, "feature")
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
            for entry in fs::read_dir(dir).expect("read fixture dir") {
                let entry = entry.expect("read fixture entry");
                let path = entry.path();
                let key = path
                    .strip_prefix(root)
                    .expect("fixture relative")
                    .to_path_buf();
                if entry.file_type().expect("entry file type").is_dir() {
                    out.insert(key, None);
                    visit(root, &path, out);
                } else {
                    out.insert(key, Some(fs::read(path).expect("read fixture file")));
                }
            }
        }
        let mut out = BTreeMap::new();
        visit(&self.root, &self.root, &mut out);
        out
    }
}

impl Drop for GitFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn malformed_loose_payloads() -> Vec<(String, Vec<u8>)> {
    let mut cases: Vec<(String, Vec<u8>)> = vec![
        ("empty".into(), Vec::new()),
        ("lf-only".into(), b"\n".to_vec()),
        ("crlf-only".into(), b"\r\n".to_vec()),
        ("spaces-only".into(), b"   \n".to_vec()),
        ("garbage".into(), b"garbage\n".to_vec()),
        ("symbolic-ref".into(), b"ref: refs/heads/main\n".to_vec()),
        ("invalid-utf8-40".into(), vec![0xff; 40]),
    ];
    for len in [1, 7, 39, 41, 63, 65, 128] {
        cases.push((
            format!("len-{len}"),
            format!("{}\n", "a".repeat(len)).into_bytes(),
        ));
    }
    for len in [40usize, 64usize] {
        let valid = "a".repeat(len);
        let half = "a".repeat(len / 2);
        let tail = "a".repeat(len - 1);
        cases.extend([
            (format!("nonhex-start-{len}"), format!("g{tail}\n").into()),
            (
                format!("nonhex-mid-{len}"),
                format!("{}g{half}\n", "a".repeat(len / 2 - 1)).into(),
            ),
            (format!("nonhex-end-{len}"), format!("{tail}z\n").into()),
            (
                format!("nonascii-{len}"),
                format!("é{}\n", "a".repeat(len - 2)).into(),
            ),
            (format!("leading-space-{len}"), format!(" {valid}\n").into()),
            (
                format!("trailing-space-{len}"),
                format!("{valid} \n").into(),
            ),
            (format!("leading-tab-{len}"), format!("\t{valid}\n").into()),
            (format!("bare-cr-{len}"), format!("{valid}\r").into()),
            (
                format!("extra-line-{len}"),
                format!("{valid}\nextra\n").into(),
            ),
            (
                format!("duplicate-line-{len}"),
                format!("{valid}\n{valid}\n").into(),
            ),
            (
                format!("extra-blank-line-{len}"),
                format!("{valid}\n\n").into(),
            ),
        ]);
        for (name, byte) in [
            ("nul", 0u8),
            ("bel", 7u8),
            ("tab", b'\t'),
            ("lf", b'\n'),
            ("cr", b'\r'),
            ("esc", 27u8),
            ("space", b' '),
            ("del", 127u8),
        ] {
            let mut bytes = valid.as_bytes().to_vec();
            bytes[len / 2] = byte;
            bytes.push(b'\n');
            cases.push((format!("internal-{name}-{len}"), bytes));
        }
    }
    cases
}

fn malformed_packed_tokens() -> Vec<(String, String)> {
    let mut tokens = vec![
        ("packed-garbage".into(), "garbage".into()),
        ("packed-short-39".into(), "a".repeat(39)),
        ("packed-long-41".into(), "a".repeat(41)),
        ("packed-short-63".into(), "a".repeat(63)),
        ("packed-long-65".into(), "a".repeat(65)),
        ("packed-nonhex-40".into(), format!("g{}", "a".repeat(39))),
        ("packed-nonhex-64".into(), format!("{}z", "A".repeat(63))),
        ("packed-nonascii-40".into(), format!("é{}", "a".repeat(38))),
        (
            "packed-tab-40".into(),
            format!("{}\t{}", "a".repeat(19), "a".repeat(20)),
        ),
        (
            "packed-trailing-tab-40".into(),
            format!("{}\t", "a".repeat(40)),
        ),
        (
            "packed-nul-40".into(),
            format!("{}\0{}", "a".repeat(19), "a".repeat(20)),
        ),
        (
            "packed-del-64".into(),
            format!("{}\x7f{}", "a".repeat(31), "a".repeat(32)),
        ),
    ];
    for len in [1, 7, 128] {
        tokens.push((format!("packed-len-{len}"), "f".repeat(len)));
    }
    tokens
}

// traceability: untraced - issue #408 r1102 UOC-01 bounded core Git parser regression coverage; feature-manifest mapping is out of scope.
// mutant: M1 restore accepting arbitrary trimmed loose text; M2 skip validation only for packed refs.
#[test]
fn uoc_01_identical_corrupt_refs_never_mean_synced() {
    let mut loose_failures = Vec::new();
    for (label, payload) in malformed_loose_payloads() {
        let fx = GitFixture::new(&format!("loose-{label}"), false);
        fx.configure("origin", Some("refs/heads/main"));
        GitFixture::write_pair(
            &fx.git_dir,
            "refs/heads/feature",
            &payload,
            "refs/remotes/origin/main",
            &payload,
        );
        let before = fx.snapshot();
        let actual = fx.status();
        assert_eq!(fx.snapshot(), before, "loose fixture unchanged ({label})");
        if actual != UpstreamStatus::NoUpstream {
            loose_failures.push((label.clone(), actual));
        }

        let dot_fx = GitFixture::new(&format!("dot-loose-{label}"), false);
        dot_fx.configure(".", Some("refs/heads/local/main"));
        GitFixture::write_pair(
            &dot_fx.git_dir,
            "refs/heads/feature",
            &payload,
            "refs/heads/local/main",
            &payload,
        );
        let dot_before = dot_fx.snapshot();
        let dot_actual = dot_fx.status();
        assert_eq!(dot_fx.snapshot(), dot_before);
        if dot_actual != UpstreamStatus::NoUpstream {
            loose_failures.push((format!("dot-{label}"), dot_actual));
        }
    }

    let mut packed_failures = Vec::new();
    for (label, token) in malformed_packed_tokens() {
        let fx = GitFixture::new(&format!("packed-{label}"), false);
        fx.configure("origin", Some("refs/heads/main"));
        fx.write_packed_raw(&format!(
            "# pack-refs with: peeled\n{token} refs/heads/feature\n{token} refs/remotes/origin/main\n"
        ));
        let before = fx.snapshot();
        let actual = fx.status();
        assert_eq!(fx.snapshot(), before, "packed fixture unchanged ({label})");
        if actual != UpstreamStatus::NoUpstream {
            packed_failures.push((label.clone(), actual));
        }

        let mixed = GitFixture::new(&format!("mixed-{label}"), true);
        mixed.configure("origin", Some("refs/heads/main"));
        GitFixture::write_raw(
            &mixed.git_dir,
            "refs/heads/feature",
            format!("{token}\n").as_bytes(),
        );
        mixed.write_packed_raw(&format!("{token} refs/remotes/origin/main\n"));
        let mixed_before = mixed.snapshot();
        let mixed_actual = mixed.status();
        assert_eq!(mixed.snapshot(), mixed_before);
        if mixed_actual != UpstreamStatus::NoUpstream {
            packed_failures.push((format!("mixed-{label}"), mixed_actual));
        }
    }

    assert!(
        loose_failures.is_empty() && packed_failures.is_empty(),
        "corrupt refs accepted instead of NoUpstream: loose={loose_failures:?}, packed={packed_failures:?}"
    );
}

// traceability: untraced - issue #408 r1102 UOC-02/03 lower-priority fallback and status controls; feature-manifest mapping is out of scope.
// mutant: M3 return immediately on an invalid loose candidate instead of continuing.
#[test]
fn uoc_02_valid_lower_priority_refs_and_status_controls() {
    for (label, oid_a, oid_b) in [
        ("sha1-lower", OID40_A, OID40_B),
        ("sha1-mixed", OID40_MIXED, OID40_UPPER),
        ("sha256-lower", OID64_A, OID64_B),
        ("sha256-mixed", OID64_MIXED, OID64_B),
    ] {
        for ending in ["", "\n", "\r\n"] {
            let a = format!("{oid_a}{ending}").into_bytes();
            let b = format!("{oid_b}{ending}").into_bytes();
            let eq = GitFixture::seeded(label, false, "origin", "refs/heads/main", &a, &a);
            let before = eq.snapshot();
            assert_eq!(eq.status(), UpstreamStatus::Synced, "{label}");
            assert_eq!(eq.snapshot(), before);

            let neq = GitFixture::seeded(label, false, "origin", "refs/heads/main", &a, &b);
            let neq_before = neq.snapshot();
            assert_eq!(neq.status(), UpstreamStatus::Ahead(1), "{label}");
            assert_eq!(neq.snapshot(), neq_before);
        }
    }

    let prec = GitFixture::seeded(
        "prec",
        true,
        "origin",
        "refs/heads/main",
        OID40_A.as_bytes(),
        OID40_A.as_bytes(),
    );
    GitFixture::write_raw(
        &prec.common_git_dir,
        "refs/heads/feature",
        OID40_B.as_bytes(),
    );
    prec.write_packed_raw(&format!(
        "{OID40_B} refs/heads/feature\n{OID40_A} refs/remotes/origin/main\n"
    ));
    assert_eq!(prec.status(), UpstreamStatus::Synced);

    for (label, payload) in malformed_loose_payloads() {
        for (oid_label, valid_oid, other_oid) in
            [("40", OID40_MIXED, OID40_B), ("64", OID64_MIXED, OID64_B)]
        {
            let v = format!("{valid_oid}\n").into_bytes();
            let o = format!("{other_oid}\n").into_bytes();
            let common_fx = GitFixture::common_fallback(&label, oid_label, &payload, &v);
            let before = common_fx.snapshot();
            assert_eq!(
                common_fx.status(),
                UpstreamStatus::Synced,
                "malformed worktree loose falls back to valid common loose ({label}/{oid_label})"
            );
            assert_eq!(common_fx.snapshot(), before);

            GitFixture::write_raw(&common_fx.common_git_dir, "refs/remotes/origin/main", &o);
            assert_eq!(
                common_fx.status(),
                UpstreamStatus::Ahead(1),
                "malformed worktree loose falls back to unequal common loose ({label}/{oid_label})"
            );

            let packed_fx = GitFixture::packed_fallback(&label, oid_label, &payload, valid_oid);
            let p_before = packed_fx.snapshot();
            assert_eq!(
                packed_fx.status(),
                UpstreamStatus::Synced,
                "malformed loose refs fall back to valid packed-refs ({label}/{oid_label})"
            );
            assert_eq!(packed_fx.snapshot(), p_before);
        }
    }

    let ahead = GitFixture::seeded(
        "ahead",
        false,
        "origin",
        "refs/heads/main",
        OID64_A.as_bytes(),
        b"corrupt\n",
    );
    assert_eq!(ahead.status(), UpstreamStatus::Ahead(1));
    let behind = GitFixture::seeded(
        "behind",
        false,
        "origin",
        "refs/heads/main",
        b"corrupt\n",
        OID64_A.as_bytes(),
    );
    assert_eq!(behind.status(), UpstreamStatus::Behind(1));
    assert_eq!(
        GitFixture::new("no-config", false).status(),
        UpstreamStatus::NoUpstream
    );
}
