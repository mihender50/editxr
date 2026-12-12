//! R1103-662 / SHX-01..03: validate symbolic HEAD record shape through public `parse_head`.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{parse_head, GitHead};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-shx-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("exclusive private fixture directory");
        Self(root)
    }

    fn write_head(&self, bytes: &[u8]) {
        fs::write(self.0.join("HEAD"), bytes).expect("write HEAD fixture");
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
                    out.push((relative, Some(fs::read(&entry).expect("fixture bytes"))));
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
        let _ = fs::remove_dir_all(&self.0);
    }
}

// traceability: untraced - #662 r1103-662-symbolic-head-extra-record-refusal SHX-01/02 rejects extra or control-bearing symbolic HEAD records; no manifest scope granted.
// mutant: M1 restore first-line-only symbolic acceptance; M2 trim all trailing newlines before counting records.
#[test]
fn shx_01_extra_symbolic_records_do_not_select_a_branch() {
    let fixture = Fixture::new();
    let cases: &[&[u8]] = &[
        b"ref: refs/heads/main\nref: refs/heads/other\n",
        b"ref: refs/heads/main\r\nref: refs/heads/other\r\n",
        b"ref: refs/heads/main\ngarbage",
        b"ref: refs/heads/main\ngarbage\n",
        b"ref: refs/heads/main\r\ngarbage\r\n",
        b"ref: refs/heads/main\n\n",
        b"ref: refs/heads/main\r\n\r\n",
        b"ref: refs/heads/main\r\n\n",
        b"ref: refs/heads/main\n\r\n",
        b"ref: refs/heads/main\n \t\n",
        b"ref: refs/heads/main\r\n \t\r\n",
        b"ref: refs/heads/main\r\nextra\n",
        b"ref: refs/heads/main\nextra\r\n",
        b"ref: refs/heads/main\rextra",
        b"ref: refs/heads/main\r",
        b"ref: refs/heads/main\0",
        b"ref: refs/heads/main\0\n",
        b"ref: refs/heads/main\0extra\n",
        b"ref: refs/heads/main\n\0",
        b"ref: refs/heads/ma\0in\n",
        b"ref: refs/heads/ma\rin\n",
    ];

    let mut accepted = Vec::new();
    for &input in cases {
        fixture.write_head(input);
        let before = fixture.snapshot();
        let actual = parse_head(&fixture.0);
        assert_eq!(
            fixture.snapshot(),
            before,
            "parse_head must remain read-only on malformed symbolic HEAD"
        );
        if actual != GitHead::NoRepo {
            accepted.push((String::from_utf8_lossy(input).into_owned(), actual));
        }
    }
    assert!(
        accepted.is_empty(),
        "malformed symbolic HEAD records must return NoRepo, got: {accepted:?}"
    );
}

// traceability: untraced - #662 r1103-662-symbolic-head-extra-record-refusal SHX-02/03 single-record symbolic branches, empty symbolic refusal, detached controls and active rebase precedence.
// mutant: M3 apply symbolic refusal before active rebase detection.
#[test]
fn shx_02_single_record_and_rebase_controls_survive() {
    let fixture = Fixture::new();

    for (raw_ref, expected_branch) in [
        ("refs/heads/main", "main"),
        ("refs/heads/feature/x", "feature/x"),
        ("refs/heads/release/2026/rc-1", "release/2026/rc-1"),
        ("refs/custom/topic", "refs/custom/topic"),
    ] {
        for ending in ["", "\n", "\r\n"] {
            let input = format!("ref: {raw_ref}{ending}");
            fixture.write_head(input.as_bytes());
            let before = fixture.snapshot();
            let head = parse_head(&fixture.0);
            assert_eq!(
                head,
                GitHead::Branch(expected_branch.to_string()),
                "valid symbolic HEAD {input:?} must preserve Branch"
            );
            if let GitHead::Branch(ref name) = head {
                assert!(
                    !name.contains(['\r', '\n', '\0']),
                    "branch value must never echo embedded CR/LF/NUL controls: {name:?}"
                );
            }
            assert_eq!(
                fs::read(fixture.0.join("HEAD")).expect("read HEAD"),
                input.as_bytes(),
                "HEAD bytes must remain untouched"
            );
            assert_eq!(fixture.snapshot(), before, "fixture snapshot must match");
        }
    }

    for empty_or_ctrl in [
        "ref:",
        "ref:   ",
        "ref: refs/heads/",
        "ref: refs/heads/  \n",
        "ref: refs/heads/\r\n",
        "ref: refs/heads/ma\0in\n",
        "ref: refs/heads/ma\rin\n",
    ] {
        fixture.write_head(empty_or_ctrl.as_bytes());
        let before = fixture.snapshot();
        assert_eq!(
            parse_head(&fixture.0),
            GitHead::NoRepo,
            "empty or control-bearing symbolic HEAD {empty_or_ctrl:?} must return NoRepo"
        );
        assert_eq!(fixture.snapshot(), before);
    }

    for commit in ["abcdef0", "1111111111111111111111111111111111111111"] {
        for ending in ["", "\n", "\r\n"] {
            let input = format!("{commit}{ending}");
            fixture.write_head(input.as_bytes());
            let before = fixture.snapshot();
            assert_eq!(
                parse_head(&fixture.0),
                GitHead::Detached {
                    commit: commit.to_string()
                },
                "detached control {input:?}"
            );
            assert_eq!(fixture.snapshot(), before);
        }
    }

    assert_active_rebase_layouts_outrank_malformed_symbolic_head(&fixture);

    fs::remove_file(fixture.0.join("HEAD")).expect("remove HEAD");
    assert_eq!(parse_head(&fixture.0), GitHead::NoRepo);
    fs::create_dir(fixture.0.join("HEAD")).expect("create directory HEAD");
    assert_eq!(parse_head(&fixture.0), GitHead::NoRepo);
}

fn assert_active_rebase_layouts_outrank_malformed_symbolic_head(fixture: &Fixture) {
    for (layout, step_file, total_file, step_val, total_val) in [
        ("rebase-merge", "msgnum", "end", 2_u32, 5_u32),
        ("rebase-apply", "next", "last", 3_u32, 7_u32),
    ] {
        let dir = fixture.0.join(layout);
        fs::create_dir(&dir).expect("create rebase dir");
        fs::write(dir.join("head-name"), "refs/heads/feature/rebase\n").expect("write head-name");
        fs::write(dir.join(step_file), format!("{step_val}\n")).expect("write step");
        fs::write(dir.join(total_file), format!("{total_val}\n")).expect("write total");
        fixture.write_head(b"ref: refs/heads/main\nref: refs/heads/extra\n\0");
        let before = fixture.snapshot();
        assert_eq!(
            parse_head(&fixture.0),
            GitHead::Rebasing {
                branch: "feature/rebase".to_string(),
                step: step_val,
                total: total_val,
            },
            "active {layout} must outrank malformed symbolic HEAD"
        );
        assert_eq!(fixture.snapshot(), before);

        fs::write(dir.join("head-name"), "refs/heads/  \n").expect("write empty head-name");
        let before_fallback = fixture.snapshot();
        assert_eq!(
            parse_head(&fixture.0),
            GitHead::Rebasing {
                branch: "HEAD".to_string(),
                step: step_val,
                total: total_val,
            },
            "active {layout} empty head-name fallback must survive with malformed symbolic HEAD"
        );
        assert_eq!(fixture.snapshot(), before_fallback);
        fs::remove_dir_all(&dir).expect("remove rebase dir");
    }
}
