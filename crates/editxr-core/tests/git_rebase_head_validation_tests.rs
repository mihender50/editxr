//! R1203-662-RHV-01..03: `parse_head` validates `rebase-merge` and `rebase-apply`
//! `head-name` records and `(step, total)` progress counters fail-closed without
//! mutating the repository on disk.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use editxr_core::git::head::parse_head;
use editxr_core::state::GitHead;

struct Fixture(PathBuf);

impl Fixture {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = crate::test_tmp::temp_dir();
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = root.join(format!("editxr-r1203-{tag}-{}-{id}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create fixture dir: {error}"),
            }
        }
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, bytes).expect("write fixture file");
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        collect_files(&self.0, &self.0, &mut out);
        out
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect_files(root: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in fs::read_dir(dir).expect("read fixture dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_files(root, &path, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .expect("relative path")
                .to_path_buf();
            out.insert(rel, fs::read(&path).expect("read fixture file"));
        }
    }
}

const BACKENDS: [(&str, &str, &str); 2] = [
    ("rebase-merge", "msgnum", "end"),
    ("rebase-apply", "next", "last"),
];

// traceability: untraced - R1203-662-RHV-01 multi-record, control, bidi, backslash, and traversal rebase head-name values fall back to "HEAD" without mutating disk state.
// mutant: crates/editxr-core/src/git/head.rs::parse_head (M1 skip control/bidi/multi-line/traversal validation in rebase-apply while keeping rebase-merge).
#[test]
fn rhv_01_multi_record_control_bidi_and_traversal_head_name_fall_back_to_head() {
    let invalid_names: [&[u8]; 25] = [
        b"refs/heads/topic\nextra\n",
        b"refs/heads/topic\r\nextra\r\n",
        b"refs/heads/topic\n\n",
        b"topic\nsecond",
        b"refs/heads/topic\rspoof\n",
        b"refs/heads/to\x00pic\n",
        b"refs/heads/\x1b[31mred\n",
        b"refs/heads/topic\x7f\n",
        "refs/heads/topic\u{0085}\n".as_bytes(),
        b"refs/heads/to\tpic\n",
        "refs/heads/to\u{061C}pic\n".as_bytes(),
        "refs/heads/to\u{200E}pic\n".as_bytes(),
        "refs/heads/to\u{200F}pic\n".as_bytes(),
        "refs/heads/to\u{202A}pic\n".as_bytes(),
        "refs/heads/to\u{202E}pic\n".as_bytes(),
        "refs/heads/to\u{2066}pic\n".as_bytes(),
        "refs/heads/to\u{2069}pic\n".as_bytes(),
        b"..\n",
        b"../escape\n",
        b"refs/heads/../escape\n",
        b"refs/heads/a/../b\n",
        b"refs/heads/a/..\n",
        b"refs/heads/a\\b\n",
        b"a\\b\n",
        b"refs/heads/  \n",
    ];

    for (layout, step_file, total_file) in BACKENDS {
        for (idx, raw) in invalid_names.iter().enumerate() {
            let fixture = Fixture::new(&format!("rhv01-{layout}-{idx}"));
            fixture.write_file("HEAD", b"ref: refs/heads/main\n");
            fixture.write_file(&format!("{layout}/head-name"), raw);
            fixture.write_file(&format!("{layout}/{step_file}"), b"2\n");
            fixture.write_file(&format!("{layout}/{total_file}"), b"5\n");

            let before = fixture.snapshot();
            assert_eq!(
                parse_head(&fixture.0),
                GitHead::Rebasing {
                    branch: "HEAD".to_owned(),
                    step: 2,
                    total: 5,
                },
                "{layout} case {idx} ({:?}) must fall back to HEAD",
                String::from_utf8_lossy(raw),
            );
            assert_eq!(
                fixture.snapshot(),
                before,
                "{layout} case {idx} must not mutate git dir"
            );
        }

        // Missing head-name also falls back to "HEAD".
        let missing = Fixture::new(&format!("rhv01-{layout}-missing"));
        missing.write_file("HEAD", b"ref: refs/heads/main\n");
        missing.write_file(&format!("{layout}/{step_file}"), b"2\n");
        missing.write_file(&format!("{layout}/{total_file}"), b"5\n");
        let before = missing.snapshot();
        assert_eq!(
            parse_head(&missing.0),
            GitHead::Rebasing {
                branch: "HEAD".to_owned(),
                step: 2,
                total: 5,
            }
        );
        assert_eq!(missing.snapshot(), before);
    }
}

// traceability: untraced - R1203-662-RHV-02 zero, inverted, signed, multi-record, overflowing, or missing rebase counters normalize together to (1, 1).
// mutant: crates/editxr-core/src/git/head.rs::parse_rebase_progress (M2 allow step == 0 or step > total; M3 fall back only step to 1 while leaving total = 0).
#[test]
fn rhv_02_zero_inverted_or_malformed_step_and_total_normalize_to_one_of_one() {
    type CounterPair<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);
    let bad_pairs: [CounterPair<'_>; 15] = [
        (Some(b"0\n"), Some(b"0\n")),
        (Some(b"0\n"), Some(b"3\n")),
        (Some(b"4\n"), Some(b"0\n")),
        (Some(b"5\n"), Some(b"2\n")),
        (Some(b"+1\n"), Some(b"3\n")),
        (Some(b"1\n"), Some(b"+3\n")),
        (Some(b"-1\n"), Some(b"3\n")),
        (Some(b"2\n3\n"), Some(b"5\n")),
        (Some(b"2\n"), Some(b"5\n6\n")),
        (Some(b"2\n\n"), Some(b"5\n")),
        (Some(b"2\r3\n"), Some(b"5\n")),
        (Some(b"4294967296\n"), Some(b"5\n")),
        (Some(b"abc\n"), Some(b"5\n")),
        (Some(b"3\n"), None),
        (None, Some(b"5\n")),
    ];

    for (layout, step_file, total_file) in BACKENDS {
        for (idx, (step_bytes, total_bytes)) in bad_pairs.iter().enumerate() {
            let fixture = Fixture::new(&format!("rhv02-{layout}-{idx}"));
            fixture.write_file("HEAD", b"ref: refs/heads/main\n");
            fixture.write_file(&format!("{layout}/head-name"), b"refs/heads/topic\n");
            if let Some(bytes) = step_bytes {
                fixture.write_file(&format!("{layout}/{step_file}"), bytes);
            }
            if let Some(bytes) = total_bytes {
                fixture.write_file(&format!("{layout}/{total_file}"), bytes);
            }

            let before = fixture.snapshot();
            assert_eq!(
                parse_head(&fixture.0),
                GitHead::Rebasing {
                    branch: "topic".to_owned(),
                    step: 1,
                    total: 1,
                },
                "{layout} pair {idx} ({step_bytes:?}, {total_bytes:?}) must normalize to (1, 1)",
            );
            assert_eq!(
                fixture.snapshot(),
                before,
                "{layout} pair {idx} must not mutate git dir"
            );
        }
    }
}

// traceability: untraced - R1203-662-RHV-03 valid rebase-merge and rebase-apply metadata with LF/CRLF/unterminated records and 1 <= step <= total stay intact alongside symbolic/detached HEAD controls.
// mutant: crates/editxr-core/src/git/head.rs::parse_rebase_dir (M4 normalize valid progress to (1, 1) or reject valid refs/heads/feature/x).
#[test]
fn rhv_03_valid_rebase_merge_and_apply_controls_preserved() {
    let valid_cases = [
        ("refs/heads/feature/x\n", "1\n", "1\n", "feature/x", 1, 1),
        (
            "refs/heads/feature/x\r\n",
            "2\r\n",
            "5\r\n",
            "feature/x",
            2,
            5,
        ),
        ("refs/heads/feature/x", "5", "5", "feature/x", 5, 5),
        ("feature/x\n", "2\n", "5\n", "feature/x", 2, 5),
        ("feature/x\r\n", "1\r\n", "1\r\n", "feature/x", 1, 1),
        ("feature/x", "5", "5", "feature/x", 5, 5),
    ];

    for (layout, step_file, total_file) in BACKENDS {
        for (idx, (head_name, step_txt, total_txt, expected_branch, step, total)) in
            valid_cases.iter().enumerate()
        {
            let fixture = Fixture::new(&format!("rhv03-{layout}-{idx}"));
            fixture.write_file("HEAD", b"ref: refs/heads/main\n");
            fixture.write_file(&format!("{layout}/head-name"), head_name.as_bytes());
            fixture.write_file(&format!("{layout}/{step_file}"), step_txt.as_bytes());
            fixture.write_file(&format!("{layout}/{total_file}"), total_txt.as_bytes());

            let before = fixture.snapshot();
            assert_eq!(
                parse_head(&fixture.0),
                GitHead::Rebasing {
                    branch: (*expected_branch).to_owned(),
                    step: *step,
                    total: *total,
                },
                "{layout} valid case {idx}",
            );
            assert_eq!(fixture.snapshot(), before);
        }
    }

    // Symbolic and detached HEAD controls without active rebase remain unchanged.
    let sym = Fixture::new("rhv03-symbolic");
    sym.write_file("HEAD", b"ref: refs/heads/release/1.0\n");
    assert_eq!(
        parse_head(&sym.0),
        GitHead::Branch("release/1.0".to_owned())
    );

    let det = Fixture::new("rhv03-detached");
    det.write_file("HEAD", b"0123456789abcdef0123456789abcdef01234567\n");
    assert_eq!(
        parse_head(&det.0),
        GitHead::Detached {
            commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        }
    );
}
