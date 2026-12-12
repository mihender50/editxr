//! DHO-01..03: validate detached HEAD object-id bytes through public `parse_head`.
#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_core::git::{parse_head, GitHead};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-dho-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("exclusive private fixture directory");
        Self(root)
    }
    fn write(&self, bytes: &[u8]) {
        fs::write(self.0.join("HEAD"), bytes).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// traceability: untraced - DHO-02 defect regression under issue 662; no new feature contract (r1093).
// mutant: M1 accept any nonempty line; M2 omit hex predicate; M3 validate first line only.
#[test]
fn dho_01_malformed_detached_head_is_not_a_commit() {
    let f = Fixture::new();
    let mut cases = vec![String::new(), "garbage".into()];
    for len in [65, 66, 128] {
        cases.push("a".repeat(len));
    }
    for len in [40, 64] {
        let id = "a".repeat(len);
        cases.extend([
            format!("g{}", "a".repeat(len - 1)),
            format!(" {id}"),
            format!("{id} "),
            format!("{id}\r"),
            format!("{id}\nextra"),
            format!("{id}\r\nextra\r\n"),
            format!("{id}\n\n"),
        ]);
        for byte in [0, 9, 10, 13, 27, 32, 127] {
            let mut bytes = id.as_bytes().to_vec();
            bytes[len / 2] = byte;
            cases.push(String::from_utf8(bytes).unwrap());
        }
        cases.push(format!("é{}", "a".repeat(len - 2)));
    }
    let mut accepted = Vec::new();
    for input in cases {
        f.write(input.as_bytes());
        let actual = parse_head(&f.0);
        if actual != GitHead::NoRepo {
            accepted.push((input, actual));
        }
    }
    // Aggregate every malformed vector, so RED proves the whole matrix ran.
    assert!(
        accepted.is_empty(),
        "malformed detached HEAD accepted: {accepted:?}"
    );
    f.write(&[0xff; 40]);
    assert_eq!(parse_head(&f.0), GitHead::NoRepo, "invalid UTF-8");
}

// traceability: untraced - DHO-01/03 object-id and unchanged-route controls, issue 662 (r1093).
// mutant: M4 require complete 40/64-byte ids; the short safe hex controls fail.
#[test]
fn dho_02_complete_object_ids_and_existing_routes_survive() {
    let f = Fixture::new();
    for len in [1, 3, 6, 7, 8, 38, 39, 40, 41, 63, 64] {
        for digit in ["a", "F"] {
            let id = digit.repeat(len);
            for ending in ["", "\n", "\r\n"] {
                let input = format!("{id}{ending}");
                f.write(input.as_bytes());
                assert_eq!(
                    parse_head(&f.0),
                    GitHead::Detached { commit: id.clone() },
                    "safe hex label len={len} ending={ending:?}"
                );
                assert_eq!(
                    fs::read(f.0.join("HEAD")).unwrap(),
                    input.as_bytes(),
                    "HEAD stays unchanged"
                );
            }
        }
    }
    for branch in ["main", "feature/x"] {
        f.write(format!("ref: refs/heads/{branch}\n").as_bytes());
        assert_eq!(parse_head(&f.0), GitHead::Branch(branch.into()));
    }
    for empty in ["ref:", "ref: \n", "ref: refs/heads/\n"] {
        f.write(empty.as_bytes());
        assert_eq!(parse_head(&f.0), GitHead::NoRepo);
    }
    for (layout, step, total) in [
        ("rebase-merge", "msgnum", "end"),
        ("rebase-apply", "next", "last"),
    ] {
        let dir = f.0.join(layout);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("head-name"), "refs/heads/feature/x\n").unwrap();
        fs::write(dir.join(step), "2\n").unwrap();
        fs::write(dir.join(total), "5\n").unwrap();
        f.write(b"malformed detached data");
        assert_eq!(
            parse_head(&f.0),
            GitHead::Rebasing {
                branch: "feature/x".into(),
                step: 2,
                total: 5
            }
        );
        fs::write(dir.join("head-name"), " \n").unwrap();
        assert_eq!(
            parse_head(&f.0),
            GitHead::Rebasing {
                branch: "HEAD".into(),
                step: 2,
                total: 5
            }
        );
        fs::remove_dir_all(dir).unwrap();
    }
    fs::remove_file(f.0.join("HEAD")).unwrap();
    assert_eq!(parse_head(&f.0), GitHead::NoRepo);
    fs::create_dir(f.0.join("HEAD")).unwrap();
    assert_eq!(parse_head(&f.0), GitHead::NoRepo);
}
