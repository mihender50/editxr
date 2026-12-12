//! DXT-01..03 (r1126-253): `encode_docx` streams run text through the checked output buffer and refuses a scalar that
//! XML 1.0 forbids instead of emitting a malformed `document.xml`.
//!
//! These tests build the plan through the real planner and then edit one run of the PUBLIC `ExportPlan` directly, the
//! way any caller of the public encoder can; the ASCII source planner and the export profile are not widened.
use std::time::{Duration, Instant};

use editxr_app::export::{encode_docx, escape_xml_text, ExportEncodeError};
use editxr_core::export::{build_export_plan, ExportPlan, MAX_EXPORT_OUTPUT_BYTES};

fn plan_with_first_run(text: &str) -> ExportPlan {
    let mut plan = build_export_plan(b"# Title\nParagraph body.\n").expect("plan");
    let run = plan
        .pages
        .first_mut()
        .and_then(|page| page.lines.first_mut())
        .and_then(|line| line.runs.first_mut())
        .expect("the fixture has a first run");
    text.clone_into(&mut run.text);
    plan
}

fn generous_deadline() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

// traceability: untraced - slice-local DOCX encoder contract: a direct plan holding an XML 1.0 forbidden scalar is refused (EX-253)
#[test]
fn dxt_01_forbidden_xml_scalars_refuse_direct_plan() {
    for scalar in [
        '\u{0000}', '\u{0001}', '\u{000B}', '\u{000C}', '\u{001F}', '\u{FFFE}', '\u{FFFF}',
    ] {
        let text = format!("a{scalar}b");
        let plan = plan_with_first_run(&text);
        assert_eq!(
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline()),
            Err(ExportEncodeError::InvalidXmlCharacter {
                scalar: u32::from(scalar)
            }),
            "U+{:04X} must refuse, not be emitted, deleted or replaced",
            u32::from(scalar)
        );
    }
    // Position does not matter: first, last, and past the periodic deadline checkpoints.
    for (label, text) in [
        ("first", "\u{0001}rest".to_owned()),
        ("last", "rest\u{0001}".to_owned()),
        ("deep", format!("{}\u{FFFF}", "x".repeat(10_000))),
    ] {
        let plan = plan_with_first_run(&text);
        assert_eq!(
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline()),
            Err(ExportEncodeError::InvalidXmlCharacter {
                scalar: u32::from(text.chars().find(|c| !c.is_ascii_alphanumeric()).unwrap())
            }),
            "{label}"
        );
    }
    // The error is bounded and names the scalar.
    let shown = ExportEncodeError::InvalidXmlCharacter { scalar: 0xFFFE }.to_string();
    assert!(shown.contains("U+FFFE"), "{shown}");
    assert!(shown.len() < 100, "{shown}");
}

// traceability: untraced - slice-local DOCX encoder contract: XML 1.0 permitted scalars stay byte-exact (EX-253)
#[test]
fn dxt_01_permitted_scalars_are_preserved_not_rejected() {
    // TAB/LF/CR, DEL and the C1 range, U+FFFD, supplementary noncharacters (XML 1.0 permits them), the last scalar.
    for scalar in [
        '\t',
        '\n',
        '\r',
        '\u{007F}',
        '\u{0085}',
        '\u{009F}',
        '\u{FFFD}',
        '\u{D7FF}',
        '\u{E000}',
        '\u{1FFFE}',
        '\u{10FFFF}',
    ] {
        let text = format!("a{scalar}b");
        let plan = plan_with_first_run(&text);
        let bytes = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline())
            .unwrap_or_else(|e| panic!("U+{:04X} is a valid XML 1.0 Char: {e}", u32::from(scalar)));
        assert!(
            contains(&bytes, text.as_bytes()),
            "U+{:04X} is emitted as itself",
            u32::from(scalar)
        );
    }
}

// traceability: untraced - slice-local DOCX encoder contract: the five entity escapes and deterministic bytes (EX-253)
#[test]
fn dxt_02_valid_entities_and_deterministic_bytes() {
    let text = "a&b<c>d\"e'f \u{e9} tail";
    let plan = plan_with_first_run(text);
    let first = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline()).expect("encode");
    let second = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline()).expect("encode");
    assert_eq!(first, second, "output is deterministic");
    assert!(
        contains(&first, b"a&amp;b&lt;c&gt;d&quot;e&apos;f \xc3\xa9 tail"),
        "the five entities are emitted"
    );
    assert!(!contains(&first, b"a&b"), "no raw ampersand");
    assert!(!contains(&first, b"b<c"), "no raw less-than");
    // The streamed fragments equal the legacy public helper for every valid sample.
    for sample in [
        "",
        "plain",
        "&&&&",
        "<<>>",
        "\"'\"'",
        "mixed &<>\"' \u{1F600} end",
    ] {
        let plan = plan_with_first_run(sample);
        let bytes =
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, generous_deadline()).expect("encode");
        let expected = format!(
            "<w:t xml:space=\"preserve\">{}</w:t>",
            escape_xml_text(sample)
        );
        assert!(contains(&bytes, expected.as_bytes()), "{sample:?}");
    }
}

// traceability: untraced - slice-local DOCX encoder contract: the byte cap trips on the first bounded fragment and the deadline is polled in a long run (EX-253)
#[test]
fn dxt_03_output_cap_and_expired_deadline() {
    // Control: the artifact with an empty first run, then a cap 64 bytes above it (above every fixed prefix byte).
    let control = encode_docx(
        &plan_with_first_run(""),
        MAX_EXPORT_OUTPUT_BYTES,
        generous_deadline(),
    )
    .expect("empty-run control");
    let cap = control.len() + 64;
    let plan = plan_with_first_run(&"\"".repeat(100_000));
    match encode_docx(&plan, cap, generous_deadline()) {
        Err(ExportEncodeError::OutputTooLarge { bytes, limit }) => {
            assert_eq!(limit, cap);
            assert!(
                bytes > cap,
                "the rejected growth exceeds the cap: {bytes} vs {cap}"
            );
            assert!(
                bytes <= cap + 6,
                "the first rejected growth overshoots the cap by at most one entity fragment, not the whole escaped run: {bytes} vs {cap}"
            );
        }
        other => panic!("expected OutputTooLarge, got {other:?}"),
    }
    // Exact N passes and N - 1 refuses, with the typed error naming the limit that was set.
    let exact = encode_docx(
        &plan_with_first_run("a&b"),
        MAX_EXPORT_OUTPUT_BYTES,
        generous_deadline(),
    )
    .expect("valid run")
    .len();
    assert_eq!(
        encode_docx(&plan_with_first_run("a&b"), exact, generous_deadline())
            .expect("exact N bytes passes")
            .len(),
        exact
    );
    match encode_docx(&plan_with_first_run("a&b"), exact - 1, generous_deadline()) {
        Err(ExportEncodeError::OutputTooLarge { bytes, limit }) => {
            assert_eq!(limit, exact - 1);
            assert!(bytes > limit && bytes <= limit + 6, "{bytes} vs {limit}");
        }
        other => panic!("expected OutputTooLarge at N - 1, got {other:?}"),
    }
    // The cap also trips on plain text and on multibyte scalars with the same bound.
    for sample in ["a".repeat(100_000), "\u{10FFFF}".repeat(50_000)] {
        match encode_docx(&plan_with_first_run(&sample), cap, generous_deadline()) {
            Err(ExportEncodeError::OutputTooLarge { bytes, limit }) => {
                assert_eq!(limit, cap);
                assert!(bytes > cap && bytes <= cap + 6, "{bytes} vs {cap}");
            }
            other => panic!("expected OutputTooLarge, got {other:?}"),
        }
    }
    // A deadline that expires while one very long run is being written is observed inside the run.
    let long = plan_with_first_run(&"a".repeat(40_000_000));
    let deadline = Instant::now() + Duration::from_millis(20);
    assert_eq!(
        encode_docx(&long, 128 * 1024 * 1024, deadline),
        Err(ExportEncodeError::DeadlineExceeded),
        "the deadline is polled while a long run is emitted"
    );
    // An already expired deadline still refuses before any work.
    let expired = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    assert_eq!(
        encode_docx(&plan_with_first_run("x"), MAX_EXPORT_OUTPUT_BYTES, expired),
        Err(ExportEncodeError::DeadlineExceeded)
    );
}
