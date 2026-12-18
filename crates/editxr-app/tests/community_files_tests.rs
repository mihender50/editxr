//! Public community files: the code of conduct and the public issue and pull-request templates.

use std::fs;
use std::path::{Path, PathBuf};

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

// traceability: untraced - community files: the public templates carry no internal process terms and ask only for what a public reporter or contributor can give (community-files R5)
#[test]
fn public_templates_ask_only_public_questions_and_carry_no_factory_terms() {
    // mutant: writing "slice" (or EARS, backlog, lanes, check_pr_body, "Refs #") into either public template, or deleting one of its asked-for headings, fails this test.
    // In editxr-factory, scripts/ holds the remapped sources; in the exported public repo, scripts/ is absent and the remapped .github/ files are checked directly.
    let has_scripts = workspace_root().join("scripts").is_dir();
    let (bug_path, pull_path) = if has_scripts {
        (BUG_REPORT_SOURCE, PULL_REQUEST_SOURCE)
    } else {
        (BUG_REPORT_PUBLIC, PULL_REQUEST_PUBLIC)
    };
    let bug = read_root_file(bug_path);
    let pull = read_root_file(pull_path);
    for (name, text) in [(bug_path, &bug), (pull_path, &pull)] {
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
        "{bug_path} must start with the issue-template front matter GitHub reads"
    );
    assert_eq!(
        level_two_headings(&bug),
        [
            "what happened",
            "what you expected",
            "steps to reproduce",
            "version and environment"
        ],
        "{bug_path} asks for what happened, expected, steps and version"
    );
    assert!(
        bug.contains("editxr --version"),
        "{bug_path} must ask for the `editxr --version` output"
    );
    assert_eq!(
        level_two_headings(&pull),
        ["summary", "tests run"],
        "{pull_path} asks for a summary and the tests run"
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
