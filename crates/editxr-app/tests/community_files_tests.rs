//! Public community files: the code of conduct, the public issue and pull-request templates, and their export entries.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PUBLIC_REPO_URL: &str = "https://github.com/mihender50/editxr";

const CODE_OF_CONDUCT: &str = "CODE_OF_CONDUCT.md";
const BUG_REPORT_SOURCE: &str = "scripts/public_bug_report.md";
const BUG_REPORT_PUBLIC: &str = ".github/ISSUE_TEMPLATE/bug_report.md";
const PULL_REQUEST_SOURCE: &str = "scripts/public_pull_request_template.md";
const PULL_REQUEST_PUBLIC: &str = ".github/pull_request_template.md";

/// Words that belong to the internal build process and must not reach a public reporter or contributor.
const FACTORY_TERMS: &[&str] = &[
    "slice",
    "ears",
    "backlog",
    "check_pr_body",
    "lanes",
    "refs #",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize workspace root")
}

fn read_root_file(rel: &str) -> String {
    fs::read_to_string(workspace_root().join(rel))
        .unwrap_or_else(|e| panic!("{rel} must exist and be UTF-8 text: {e}"))
}

/// The `## ` headings of a Markdown text, lower-cased.
fn level_two_headings(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("## "))
        .map(|heading| heading.trim().to_lowercase())
        .collect()
}

/// The body under one `## ` heading, up to the next `## ` heading.
fn section_body(text: &str, heading_lower: &str) -> String {
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        if let Some(heading) = line.strip_prefix("## ") {
            inside = heading.trim().to_lowercase() == heading_lower;
            continue;
        }
        if inside {
            body.push_str(line);
            body.push('\n');
        }
    }
    body
}

/// A term counts only as a whole word, so "planes" is not "lanes"; a term with a space or `#` is matched as written.
fn contains_term(text_lower: &str, term: &str) -> bool {
    if term.contains(' ') || term.contains('#') {
        return text_lower.contains(term);
    }
    text_lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| word == term)
}

// traceability: untraced - community files: the root code of conduct states expected behaviour, unacceptable behaviour and the consequence of a violation, and names the SECURITY.md private channel (community-files R1)
#[test]
fn code_of_conduct_states_expected_unacceptable_consequence_and_names_security_channel() {
    // mutant: deleting CODE_OF_CONDUCT.md, removing any of the three sections, or dropping the SECURITY.md link from the reporting section fails this test.
    let text = read_root_file(CODE_OF_CONDUCT);
    let headings = level_two_headings(&text);
    for wanted in [
        "expected behaviour",
        "unacceptable behaviour",
        "reporting",
        "consequences of a violation",
    ] {
        assert!(
            headings.iter().any(|h| h == wanted),
            "{CODE_OF_CONDUCT} needs a `## {wanted}` section (found {headings:?})"
        );
        assert!(
            section_body(&text, wanted).split_whitespace().count() >= 15,
            "{CODE_OF_CONDUCT}: the `{wanted}` section is empty or a stub"
        );
    }
    let reporting = section_body(&text, "reporting");
    assert!(
        reporting.contains("](SECURITY.md)"),
        "{CODE_OF_CONDUCT}: the reporting section must link to SECURITY.md for the private channel"
    );
    assert!(
        reporting.to_lowercase().contains("private"),
        "{CODE_OF_CONDUCT}: the reporting section must say the channel is private"
    );
    assert!(
        workspace_root().join("SECURITY.md").is_file(),
        "SECURITY.md, the file the code of conduct points at, must exist"
    );
}

// traceability: untraced - community files: the code of conduct publishes no e-mail address and no @handle, and carries the Contributor Covenant attribution its licence requires (community-files R2)
#[test]
fn code_of_conduct_has_no_personal_contact_and_carries_covenant_attribution() {
    // mutant: putting an e-mail address or an @handle anywhere in CODE_OF_CONDUCT.md, or deleting the attribution paragraph, fails this test.
    let text = read_root_file(CODE_OF_CONDUCT);
    // Every e-mail address and every @handle needs this character, so its absence proves both.
    assert!(
        !text.contains('@'),
        "{CODE_OF_CONDUCT} must contain no `@`: no e-mail address and no @handle is published"
    );
    assert!(
        text.to_lowercase().contains("contributor covenant"),
        "{CODE_OF_CONDUCT} is adapted from the Contributor Covenant and must say so"
    );
    let attribution = section_body(&text, "attribution");
    for needed in [
        "https://www.contributor-covenant.org/version/2/1/code_of_conduct.html",
        "https://creativecommons.org/licenses/by/4.0/",
    ] {
        assert!(
            attribution.contains(needed),
            "{CODE_OF_CONDUCT}: the attribution section must cite {needed}"
        );
    }
    assert!(
        attribution.to_lowercase().contains("adapted"),
        "{CODE_OF_CONDUCT}: the attribution must say the text was adapted (CC BY 4.0 asks for changes to be indicated)"
    );
}

// traceability: untraced - community files: CONTRIBUTING.md links to the code of conduct (community-files R3)
#[test]
fn contributing_links_to_the_code_of_conduct() {
    // mutant: removing the `(CODE_OF_CONDUCT.md)` link from CONTRIBUTING.md fails this test.
    let contributing = read_root_file("CONTRIBUTING.md");
    assert!(
        contributing.contains("](CODE_OF_CONDUCT.md)"),
        "CONTRIBUTING.md must link to CODE_OF_CONDUCT.md"
    );
    assert!(
        workspace_root().join(CODE_OF_CONDUCT).is_file(),
        "the link target {CODE_OF_CONDUCT} must exist"
    );
}

/// Asks the real `scripts/public_export.py` which of the given `source=public` pairs it would publish: one output line
/// per pair, `<public path> allowed=<bool> remap=<target or ->`. An empty source means the file is exported in place.
fn export_rules_for(pairs: &[(&str, &str)]) -> String {
    let root = workspace_root();
    let driver = "import sys\nsys.path.insert(0, sys.argv[1])\n\
        import public_export as E\n\
        for pair in sys.argv[2:]:\n\
        \x20   source, _, public = pair.partition('=')\n\
        \x20   print(public, 'allowed=%s' % E.is_allowed(public), 'remap=%s' % E.EXPORT_REMAPS.get(source, '-'))\n";
    let output = Command::new("python3")
        .args(["-B", "-c", driver])
        .arg(root.join("scripts"))
        .args(
            pairs
                .iter()
                .map(|(source, public)| format!("{source}={public}")),
        )
        .output()
        .expect("run python3 for the public export rules");
    assert!(
        output.status.success(),
        "public_export.py rules driver failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 driver output")
}

// traceability: untraced - public export: the allow-list carries the code of conduct and the two public templates, and the two scripts/ sources remap onto the .github paths (community-files R4)
#[test]
fn export_allows_the_three_community_files_and_remaps_the_two_templates() {
    // mutant: removing one of the three ALLOW_FILES entries, or one of the two EXPORT_REMAPS entries, in scripts/public_export.py fails this test.
    let rules = export_rules_for(&[
        ("", CODE_OF_CONDUCT),
        (BUG_REPORT_SOURCE, BUG_REPORT_PUBLIC),
        (PULL_REQUEST_SOURCE, PULL_REQUEST_PUBLIC),
        // Controls: the internal work-item template and the code-owner file stay out.
        ("", ".github/ISSUE_TEMPLATE/slice.md"),
        ("", ".github/ISSUE_TEMPLATE/config.yml"),
        ("", ".github/CODEOWNERS"),
    ]);
    let expected = format!(
        "{CODE_OF_CONDUCT} allowed=True remap=-\n\
         {BUG_REPORT_PUBLIC} allowed=True remap={BUG_REPORT_PUBLIC}\n\
         {PULL_REQUEST_PUBLIC} allowed=True remap={PULL_REQUEST_PUBLIC}\n\
         .github/ISSUE_TEMPLATE/slice.md allowed=False remap=-\n\
         .github/ISSUE_TEMPLATE/config.yml allowed=False remap=-\n\
         .github/CODEOWNERS allowed=False remap=-\n"
    );
    assert_eq!(
        rules, expected,
        "public export rules for the community files"
    );
    // Both remap sources must be present: a missing source would let the internal template at the public path through.
    for source in [BUG_REPORT_SOURCE, PULL_REQUEST_SOURCE] {
        assert!(
            workspace_root().join(source).is_file(),
            "remap source {source} must exist"
        );
    }
}

// traceability: untraced - community files: the public templates carry no internal process terms and ask only for what a public reporter or contributor can give (community-files R5)
#[test]
fn public_templates_ask_only_public_questions_and_carry_no_factory_terms() {
    // mutant: writing "slice" (or EARS, backlog, lanes, check_pr_body, "Refs #") into either public template, or deleting one of its asked-for headings, fails this test.
    let bug = read_root_file(BUG_REPORT_SOURCE);
    let pull = read_root_file(PULL_REQUEST_SOURCE);
    for (name, text) in [(BUG_REPORT_SOURCE, &bug), (PULL_REQUEST_SOURCE, &pull)] {
        let lower = text.to_lowercase();
        for term in FACTORY_TERMS {
            assert!(
                !contains_term(&lower, term),
                "{name} must not mention the internal term {term:?}"
            );
        }
    }
    assert!(
        bug.starts_with("---\nname: Bug report\n"),
        "{BUG_REPORT_SOURCE} must start with the issue-template front matter GitHub reads"
    );
    assert_eq!(
        level_two_headings(&bug),
        [
            "what happened",
            "what you expected",
            "steps to reproduce",
            "version and environment"
        ],
        "{BUG_REPORT_SOURCE} asks for what happened, expected, steps and version"
    );
    assert!(
        bug.contains("editxr --version"),
        "{BUG_REPORT_SOURCE} must ask for the `editxr --version` output"
    );
    assert_eq!(
        level_two_headings(&pull),
        ["summary", "tests run"],
        "{PULL_REQUEST_SOURCE} asks for a summary and the tests run"
    );
}

// traceability: untraced - community files: control for the whole-word matcher of the R5 term scan, so a broken matcher cannot pass the templates silently
#[test]
fn factory_term_matcher_finds_whole_words_only() {
    // mutant: making contains_term return false always, or match substrings, fails this test.
    assert!(contains_term("one slice of work", "slice"));
    assert!(contains_term("see lanes/editxr", "lanes"));
    assert!(contains_term(
        "run scripts/check_pr_body.py",
        "check_pr_body"
    ));
    assert!(contains_term("refs #12", "refs #"));
    assert!(!contains_term("two planes and some gears", "lanes"));
    assert!(!contains_term("two planes and some gears", "ears"));
    assert!(!contains_term("sliced bread", "slice"));
}

/// Runs the real `scripts/public_export_scan.py` deny-list (the scan `public_export.py` runs before it publishes), with
/// the production handle set, over a candidate directory holding the given `(public path, text)` files.
fn deny_list_scan(files: &[(&str, &str)], tag: &str) -> (bool, String) {
    let root = workspace_root();
    let candidate = std::env::temp_dir().join(format!(
        "editxr-community-scan-{}-{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&candidate);
    for (rel, text) in files {
        let target = candidate.join(rel);
        fs::create_dir_all(target.parent().expect("candidate file parent"))
            .expect("create scan candidate dir");
        fs::write(&target, text).expect("write candidate file");
    }
    let driver = "import sys\nfrom pathlib import Path\nsys.path.insert(0, sys.argv[1])\n\
        import public_export_scan as S\n\
        try:\n\
        \x20   S.run_denylist_scan(Path(sys.argv[2]), repo_url=sys.argv[3], handles=S.collect_internal_handles(sys.argv[3]))\n\
        except S.ScanRefusal as err:\n\
        \x20   sys.stderr.write(str(err))\n\
        \x20   sys.exit(2)\n";
    let output = Command::new("python3")
        .args(["-B", "-c", driver])
        .arg(root.join("scripts"))
        .arg(&candidate)
        .arg(PUBLIC_REPO_URL)
        .output()
        .expect("run python3 for the public export deny-list scan");
    let _ = fs::remove_dir_all(&candidate);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

// traceability: untraced - public export: the three new public files pass the real public_export_scan deny-list with the production handle set (community-files R6)
#[test]
fn the_three_community_files_pass_the_real_public_export_deny_list() {
    // mutant: a personal e-mail address, the repository owner's handle, or a home-directory path in any of the three files fails this test.
    let conduct = read_root_file(CODE_OF_CONDUCT);
    let bug = read_root_file(BUG_REPORT_SOURCE);
    let pull = read_root_file(PULL_REQUEST_SOURCE);
    let (clean, stderr) = deny_list_scan(
        &[
            (CODE_OF_CONDUCT, &conduct),
            (BUG_REPORT_PUBLIC, &bug),
            (PULL_REQUEST_PUBLIC, &pull),
        ],
        "real",
    );
    assert!(
        clean,
        "the real public export deny-list refuses a community file: {stderr}"
    );

    // Controls: the scan is not vacuous for these paths. Each file in turn gets one refused string and must be named.
    // The owner comes from the repository URL constant, so this file never carries a bare handle the scan would refuse.
    let owner = PUBLIC_REPO_URL
        .trim_start_matches("https://github.com/")
        .split('/')
        .next()
        .expect("repository owner");
    let with_handle = format!("{conduct}\nContact {owner} directly.\n");
    let with_email = format!("{bug}\nWrite to reporter{}mailbox.dev\n", '@');
    let with_handle_pr = format!("{pull}\nAsk {owner} to look.\n");
    for (tag, files, class, location) in [
        (
            "conduct",
            [
                (CODE_OF_CONDUCT, with_handle.as_str()),
                (BUG_REPORT_PUBLIC, bug.as_str()),
                (PULL_REQUEST_PUBLIC, pull.as_str()),
            ],
            "deny-list:internal-handle",
            CODE_OF_CONDUCT,
        ),
        (
            "bug",
            [
                (CODE_OF_CONDUCT, conduct.as_str()),
                (BUG_REPORT_PUBLIC, with_email.as_str()),
                (PULL_REQUEST_PUBLIC, pull.as_str()),
            ],
            "deny-list:personal-email",
            BUG_REPORT_PUBLIC,
        ),
        (
            "pull",
            [
                (CODE_OF_CONDUCT, conduct.as_str()),
                (BUG_REPORT_PUBLIC, bug.as_str()),
                (PULL_REQUEST_PUBLIC, with_handle_pr.as_str()),
            ],
            "deny-list:internal-handle",
            PULL_REQUEST_PUBLIC,
        ),
    ] {
        let (clean, stderr) = deny_list_scan(&files, tag);
        assert!(
            !clean && stderr.contains(class) && stderr.contains(location),
            "control failed: {location} with a refused string must trip {class} (got clean={clean}, stderr={stderr:?})"
        );
    }
}
