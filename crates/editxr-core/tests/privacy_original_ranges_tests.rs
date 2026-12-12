//! Public-library #253 hardening; no live diagnostic-sink or feature-reach claim.

use editxr_core::privacy::{DiagnosticRecord, PrivacyRedactionPolicy, PrivacyRedactor};

// traceability: untraced - #253 original-byte-range redaction hardening without protected catalog edits (EX-r1078-253-privacy).
#[test]
fn privacy_original_ranges_repeated_prefixes() {
    let redactor = PrivacyRedactor::default();
    for input in [
        "token=a token=bbbbbbbbbbbbbbbbbbbbbbbb",
        "token=bbbbbbbbbbbbbbbbbbbbbbbb token=a",
    ] {
        assert_eq!(
            redactor.redact_text(input),
            "token=[REDACTED] token=[REDACTED]",
            "input: {input}"
        );
    }
    for prefix in [
        "bearer ",
        "bearer:",
        "ghp_",
        "gho_",
        "glpat-",
        "sk-",
        "xoxb-",
        "xoxp-",
        "api_key=",
        "apikey=",
        "token=",
        "secret=",
        "password=",
        "auth=",
    ] {
        for (first, second) in [
            ("a", "bbbbbbbbbbbbbbbbbbbbbbbb"),
            ("bbbbbbbbbbbbbbbbbbbbbbbb", "a"),
        ] {
            let upper = prefix.to_ascii_uppercase();
            let input = format!("left {prefix}{first}, middle {upper}{second}; right");
            assert_eq!(
                redactor.redact_text(&input),
                format!("left {prefix}[REDACTED], middle {upper}[REDACTED]; right"),
                "input: {input}"
            );
        }
    }
    assert_eq!(
        redactor.redact_text("token=token=inside; token=last"),
        "token=[REDACTED]; token=[REDACTED]"
    );
}

// traceability: untraced - #253 UTF-8 boundary regression without protected catalog edits (EX-r1078-253-privacy).
#[test]
fn privacy_original_ranges_unicode_context() {
    let redactor = PrivacyRedactor::default();
    for (input, expected) in [
        ("İ token=secret", "İ token=[REDACTED]"),
        ("\u{212a} TOKEN=secret", "\u{212a} TOKEN=[REDACTED]"),
        ("🙂e\u{301} TOKEN=🔒秘密", "🙂e\u{301} TOKEN=[REDACTED]"),
        (
            "İ token=first, İ token=second",
            "İ token=[REDACTED], İ token=[REDACTED]",
        ),
        ("api_\u{212a}ey=secret", "api_\u{212a}ey=[REDACTED]"),
    ] {
        assert_eq!(redactor.redact_text(input), expected, "input: {input}");
    }
}

// traceability: untraced - #253 public structured diagnostic boundary hardening (EX-r1078-253-privacy).
#[test]
fn privacy_original_ranges_structured_policy() {
    let redactor = PrivacyRedactor::default();
    let record = DiagnosticRecord {
        code: "FIXTURE-AUTH".to_owned(),
        message: "token=a token=bbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
        path_hint: Some("/fixture/private.md".to_owned()),
        details: "details: İ TOKEN=secret; token=next".to_owned(),
    };
    let original = record.clone();
    let sanitized = redactor.sanitize_diagnostic(&record);
    assert_eq!(sanitized.message, "token=[REDACTED] token=[REDACTED]");
    assert_eq!(
        sanitized.details,
        "details: İ TOKEN=[REDACTED]; token=[REDACTED]"
    );
    assert_eq!(sanitized.code, original.code);
    assert_eq!(
        sanitized.path_hint,
        Some(redactor.hash_path("/fixture/private.md"))
    );
    assert_eq!(record, original);
}

// traceability: untraced - #253 unchanged policy, delimiter and path-hash controls (EX-r1078-253-privacy).
#[test]
fn privacy_original_ranges_policy_controls() {
    let disabled = PrivacyRedactor::new(PrivacyRedactionPolicy {
        redact_secrets: false,
        redact_full_paths: false,
        ..PrivacyRedactionPolicy::default()
    });
    let input = "İ token=a, TOKEN=bbbbbbbbbbbbbbbbbbbbbbbb\n🔒 secret=秘密";
    assert_eq!(disabled.redact_text(input).as_bytes(), input.as_bytes());
    let record = DiagnosticRecord {
        code: "UNCHANGED".to_owned(),
        message: input.to_owned(),
        path_hint: Some("/fixture/private.md".to_owned()),
        details: input.to_owned(),
    };
    assert_eq!(disabled.sanitize_diagnostic(&record), record);
    assert_eq!(
        disabled.hash_path("/fixture/private.md"),
        "/fixture/private.md"
    );

    let enabled = PrivacyRedactor::default();
    assert_eq!(enabled.redact_text(""), "");
    assert_eq!(
        enabled.redact_text("token=,secret=;auth=\"password='"),
        "token=,secret=;auth=\"password='"
    );
    assert_eq!(
        enabled.redact_text("plain 🙂 e\u{301} text"),
        "plain 🙂 e\u{301} text"
    );
    for delimiter in [" ", "\t", "\n", "\r\n", "\u{2003}", ",", "\"", "'", ";"] {
        let input = format!("before TOKEN=abcdefghijklmnopqrstuvwx{delimiter}after");
        assert_eq!(
            enabled.redact_text(&input),
            format!("before TOKEN=[REDACTED]{delimiter}after")
        );
    }
    assert_eq!(
        enabled.hash_path("/fixture/private.md"),
        "path#6abc2961ff5c037a"
    );
    assert_eq!(
        enabled
            .sanitize_diagnostic(&DiagnosticRecord {
                path_hint: None,
                message: "plain message".to_owned(),
                details: "plain details".to_owned(),
                ..record
            })
            .path_hint,
        None
    );
}
