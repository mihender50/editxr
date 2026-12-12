//! Unicode backspace and key-preservation tests for Find and destination prompts (EX-253).

use editxr_core::find::{prompt_step_for_key as find_step, FindStep, MAX_FIND_QUERY_BYTES};
use editxr_core::save_as::{prompt_step_for_key as save_step, SaveAsStep};

// traceability: untraced - R1077-253-FSBG-01 post-v1 prompt Unicode parity (EX-253).
// mutant: restore scalar pop in Find; trailing multi-scalar clusters must disappear whole.
#[test]
fn find_backspace_removes_one_whole_grapheme() {
    for cluster in ["e\u{301}", "🇺🇸", "👩\u{200d}🔬"] {
        for prefix in ["", "keep/", "前🇨🇦"] {
            let typed = format!("{prefix}{cluster}");
            assert_eq!(
                find_step("backspace", &typed),
                FindStep::Edit(prefix.into()),
                "{typed:?}"
            );
        }
    }
}

// traceability: untraced - R1077-253-FSBG-02 shared destination prompt Unicode parity (EX-253).
// mutant: restore scalar pop in Save As; trailing multi-scalar clusters must disappear whole.
#[test]
fn save_as_backspace_removes_one_whole_grapheme() {
    for cluster in ["e\u{301}", "🇺🇸", "👩\u{200d}🔬"] {
        for prefix in ["", "keep/", "前🇨🇦"] {
            let typed = format!("{prefix}{cluster}");
            assert_eq!(
                save_step("backspace", &typed),
                SaveAsStep::Edit(prefix.into()),
                "{typed:?}"
            );
        }
    }
}

// traceability: untraced - R1077-253-FSBG-03 preserves ASCII, empty and neighboring key behavior (EX-253).
// mutant: clear the whole input on backspace; a nonempty ASCII prefix must survive.
#[test]
fn prompt_backspace_preserves_prefixes_and_other_keys() {
    for (typed, expected) in [("", ""), ("a", ""), ("fox", "fo"), ("/tmp", "/tm")] {
        assert_eq!(
            find_step("backspace", typed),
            FindStep::Edit(expected.into())
        );
        assert_eq!(
            save_step("backspace", typed),
            SaveAsStep::Edit(expected.into())
        );
    }
    for typed in ["", "keep/e\u{301}"] {
        assert_eq!(find_step("ctrl+u", typed), FindStep::Edit(String::new()));
        assert_eq!(save_step("ctrl+u", typed), SaveAsStep::Edit(String::new()));
        assert_eq!(
            find_step("space", typed),
            FindStep::Edit(format!("{typed} "))
        );
        assert_eq!(
            save_step("space", typed),
            SaveAsStep::Edit(format!("{typed} "))
        );
        assert_eq!(find_step("é", typed), FindStep::Edit(format!("{typed}é")));
        assert_eq!(save_step("é", typed), SaveAsStep::Edit(format!("{typed}é")));
        assert_eq!(find_step("esc", typed), FindStep::Cancel);
        assert_eq!(save_step("esc", typed), SaveAsStep::Cancel);
        assert_eq!(find_step("enter", typed), FindStep::Confirm);
        assert_eq!(save_step("enter", typed), SaveAsStep::Confirm);
        assert_eq!(find_step("up", typed), FindStep::Previous);
        for key in ["ctrl+unknown", "\n", "", "left"] {
            assert_eq!(find_step(key, typed), FindStep::Ignore);
            assert_eq!(save_step(key, typed), SaveAsStep::Ignore);
        }
    }
    for size in [
        MAX_FIND_QUERY_BYTES - 1,
        MAX_FIND_QUERY_BYTES,
        MAX_FIND_QUERY_BYTES + 1,
    ] {
        let typed = "a".repeat(size);
        let expected = if size < MAX_FIND_QUERY_BYTES {
            FindStep::Edit(format!("{typed} "))
        } else {
            FindStep::Ignore
        };
        assert_eq!(find_step("space", &typed), expected);
        assert_eq!(
            find_step("x", &typed),
            if size < MAX_FIND_QUERY_BYTES {
                FindStep::Edit(format!("{typed}x"))
            } else {
                FindStep::Ignore
            }
        );
    }
    let typed = "a".repeat(MAX_FIND_QUERY_BYTES - 2);
    assert_eq!(find_step("é", &typed), FindStep::Edit(format!("{typed}é")));
    let typed = "a".repeat(MAX_FIND_QUERY_BYTES - 1);
    assert_eq!(find_step("é", &typed), FindStep::Ignore);
}
