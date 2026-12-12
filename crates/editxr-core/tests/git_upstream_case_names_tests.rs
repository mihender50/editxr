//! ASCII case-insensitive Git config section and key names (R1151-408).

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_core::git::{parse_upstream, UpstreamStatus};

static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
const OID_A: &str = "1111111111111111111111111111111111111111";
const OID_B: &str = "2222222222222222222222222222222222222222";

/// Private regular-file repository whose refs live only in `packed-refs`, so
/// exact ref spelling is tested independent of the filesystem's case folding.
fn status(config: &str, packed: &[(&str, &str)]) -> UpstreamStatus {
    let sequence = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
    let root = crate::test_tmp::temp_dir()
        .join(format!("editxr-upstream-case-{}-{sequence}", process::id()));
    let git_dir: PathBuf = root.join(".git");
    fs::create_dir_all(&git_dir).expect("create git dir");
    fs::write(git_dir.join("config"), config).expect("write config");
    let mut refs = String::from("# pack-refs with: peeled\n");
    for (name, oid) in packed {
        writeln!(refs, "{oid} {name}").expect("append packed ref");
    }
    fs::write(git_dir.join("packed-refs"), refs).expect("write packed refs");
    let result = parse_upstream(&git_dir, &git_dir, "feature");
    let _ = fs::remove_dir_all(&root);
    result
}

const SYNCED_REFS: [(&str, &str); 2] = [
    ("refs/heads/feature", OID_A),
    ("refs/remotes/origin/main", OID_A),
];

// traceability: untraced - issue #408 adds bounded core Git parser regression coverage; feature-manifest mapping is out of scope.
#[test]
fn ucn_01_section_and_key_case() {
    let control = "[branch \"feature\"]\n\tremote = origin\n\tmerge = refs/heads/main\n";
    assert_eq!(status(control, &SYNCED_REFS), UpstreamStatus::Synced);
    for (section, remote, merge) in [
        ("BRANCH", "remote", "merge"),
        ("Branch", "remote", "merge"),
        ("branch", "REMOTE", "merge"),
        ("branch", "remote", "MERGE"),
        ("bRaNcH", "Remote", "Merge"),
    ] {
        let config =
            format!("[{section} \"feature\"]\n\t{remote} = origin\n\t{merge} = refs/heads/main\n");
        assert_eq!(
            status(&config, &SYNCED_REFS),
            UpstreamStatus::Synced,
            "{section}/{remote}/{merge}"
        );
    }
    // A folded section is still a real section: a later lowercase repeat keeps
    // the existing last-value behavior.
    let repeated = "[BRANCH \"feature\"]\n\tREMOTE = origin\n[branch \"other\"]\n\tmerge = x\n\
                    [Branch \"feature\"]\n\tMERGE = refs/heads/main\n";
    assert_eq!(status(repeated, &SYNCED_REFS), UpstreamStatus::Synced);
}

// traceability: untraced - issue #408 adds bounded core Git parser regression coverage; feature-manifest mapping is out of scope.
#[test]
fn ucn_02_case_sensitive_subsection_and_values() {
    // Subsection spelling is exact: "Feature" is a different branch.
    let subsection = "[branch \"Feature\"]\n\tremote = origin\n\tmerge = refs/heads/main\n";
    assert_eq!(status(subsection, &SYNCED_REFS), UpstreamStatus::NoUpstream);
    // Remote value is exact: refs/remotes/Origin/main is not refs/remotes/origin/main.
    let remote = "[BRANCH \"feature\"]\n\tREMOTE = Origin\n\tMERGE = refs/heads/main\n";
    assert_eq!(status(remote, &SYNCED_REFS), UpstreamStatus::Ahead(1));
    // Merge value is exact.
    let merge = "[BRANCH \"feature\"]\n\tREMOTE = origin\n\tMERGE = refs/heads/Main\n";
    assert_eq!(status(merge, &SYNCED_REFS), UpstreamStatus::Ahead(1));
    // Distinct-case refs must not alias: Main carries a different OID.
    let distinct = [
        ("refs/heads/feature", OID_A),
        ("refs/remotes/origin/main", OID_A),
        ("refs/remotes/origin/Main", OID_B),
    ];
    let upper = "[BRANCH \"feature\"]\n\tREMOTE = origin\n\tMERGE = refs/heads/Main\n";
    assert_eq!(status(upper, &distinct), UpstreamStatus::Ahead(1));
    // The token is only the three-word section: neighbours and prefixes never match.
    let neighbour = "[branchx \"feature\"]\n\tremote = origin\n\tmerge = refs/heads/main\n";
    assert_eq!(status(neighbour, &SYNCED_REFS), UpstreamStatus::NoUpstream);
    // Missing configuration and a lowercase unrelated key stay NoUpstream.
    let keys = "[BRANCH \"feature\"]\n\tremotes = origin\n\tmerges = refs/heads/main\n";
    assert_eq!(status(keys, &SYNCED_REFS), UpstreamStatus::NoUpstream);
}
