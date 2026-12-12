//! Integration tests for Gemini `Endpoint::parse` percent-escape and dot-segment refusal (#471).

use editxr_imagegen::transport::{Endpoint, TransportError};

// mutant: re-admit '%' in plain or validate host/path before scheme so http:// returns HostNotAllowed instead of InsecureUrl
// traceability: untraced - #471 EPE-01 percent-encoded dot-segments, delimiters, and malformed escapes in Endpoint::parse; no current F-059 clause states percent-escape path validation.
#[test]
fn epe_01_percent_encoded_dot_segments_delimiters_and_bad_hex_are_refused() {
    for url in [
        "https://generativelanguage.googleapis.com/%2e%2e",
        "https://generativelanguage.googleapis.com/%2E%2E",
        "https://generativelanguage.googleapis.com/.%2e",
        "https://generativelanguage.googleapis.com/.%2E",
        "https://generativelanguage.googleapis.com/%2e.",
        "https://generativelanguage.googleapis.com/%2E.",
        "https://generativelanguage.googleapis.com/v1beta/%2e%2e/models/x:generateContent",
        "https://generativelanguage.googleapis.com/v1beta/models%2fx:generateContent",
        "https://generativelanguage.googleapis.com/%2f",
        "https://generativelanguage.googleapis.com/%2F",
        "https://generativelanguage.googleapis.com/%5c",
        "https://generativelanguage.googleapis.com/%5C",
        "https://generativelanguage.googleapis.com/%3f",
        "https://generativelanguage.googleapis.com/v1beta/models/x:generateContent%3fkey=leak",
        "https://generativelanguage.googleapis.com/%23",
        "https://generativelanguage.googleapis.com/v1beta/models/x:generateContent%23frag",
        "https://generativelanguage.googleapis.com/%00",
        "https://generativelanguage.googleapis.com/%20",
        "https://generativelanguage.googleapis.com/%",
        "https://generativelanguage.googleapis.com/%2",
        "https://generativelanguage.googleapis.com/%zz",
        "https://generativelanguage.googleapis.com/%GG",
        "HTTPS://GenerativeLanguage.googleapis.com/v1beta/%2e%2e/x",
    ] {
        assert_eq!(
            Endpoint::parse(url),
            Err(TransportError::HostNotAllowed),
            "expected HostNotAllowed for {url}"
        );
    }

    for insecure in [
        "http://generativelanguage.googleapis.com/%2e%2e",
        "http://generativelanguage.googleapis.com/v1beta/./models/x",
        "ftp://generativelanguage.googleapis.com/%2f",
        "generativelanguage.googleapis.com/%2e%2e",
    ] {
        assert_eq!(
            Endpoint::parse(insecure),
            Err(TransportError::InsecureUrl),
            "expected InsecureUrl precedence for {insecure}"
        );
    }
}

// mutant: omit single-dot segment seg == "." check or omit ".." substring check in Endpoint::parse
// traceability: untraced - #471 EPE-02 single-dot and double-dot path segment refusal in Endpoint::parse; no current F-059 clause states dot-segment path validation.
#[test]
fn epe_02_single_dot_and_double_dot_segments_are_refused() {
    for url in [
        "https://generativelanguage.googleapis.com/v1beta/./models/x",
        "https://generativelanguage.googleapis.com/.",
        "https://generativelanguage.googleapis.com/./",
        "https://generativelanguage.googleapis.com/v1beta/.",
        "https://generativelanguage.googleapis.com/v1beta/./",
        "https://generativelanguage.googleapis.com/v1beta/..",
        "https://generativelanguage.googleapis.com/..",
        "https://generativelanguage.googleapis.com/../x",
        "https://generativelanguage.googleapis.com/v1beta/../x",
        "https://generativelanguage.googleapis.com/v1beta/models..v2/x",
        "https://generativelanguage.googleapis.com/..hidden/x",
        "https://generativelanguage.googleapis.com/v1beta/x..",
    ] {
        assert_eq!(
            Endpoint::parse(url),
            Err(TransportError::HostNotAllowed),
            "expected HostNotAllowed for {url}"
        );
    }
}

// mutant: disallow '.' in plain or stop normalizing the validated Gemini host to lowercase
// traceability: untraced - #471 EPE-03 preservation of canonical Gemini endpoints, allowed path characters, host normalization, and InsecureUrl precedence.
#[test]
fn epe_03_valid_gemini_model_paths_and_host_normalization_preserved() {
    let default_ep = Endpoint::gemini();
    assert_eq!(default_ep.host(), "generativelanguage.googleapis.com");
    assert_eq!(
        default_ep.url(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-2.1:generateContent"
    );
    assert_eq!(Endpoint::parse(default_ep.url()), Ok(default_ep));

    let gherkin_ep = Endpoint::parse(
        "HTTPS://GenerativeLanguage.googleapis.com/v1beta/models/gemini-nano-banana-2.1:generateContent",
    )
    .expect("canonical Gemini endpoint should parse");
    assert_eq!(gherkin_ep.host(), "generativelanguage.googleapis.com");
    assert_eq!(
        gherkin_ep.url(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-nano-banana-2.1:generateContent"
    );

    let flash_ep = Endpoint::parse(
        "HTTPS://GenerativeLanguage.googleapis.com/v1beta/models/gemini-2.5-flash_preview:generateContent",
    )
    .expect("valid model path with '.', '_', '-', ':' should parse");
    assert_eq!(flash_ep.host(), "generativelanguage.googleapis.com");
    assert_eq!(
        flash_ep.url(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash_preview:generateContent"
    );

    let empty_path_ep = Endpoint::parse("HTTPS://GenerativeLanguage.googleapis.com")
        .expect("empty path on Gemini host should parse");
    assert_eq!(empty_path_ep.host(), "generativelanguage.googleapis.com");
    assert_eq!(
        empty_path_ep.url(),
        "https://generativelanguage.googleapis.com"
    );

    let slash_ep = Endpoint::parse("https://generativelanguage.googleapis.com/")
        .expect("root slash path on Gemini host should parse");
    assert_eq!(slash_ep.host(), "generativelanguage.googleapis.com");
    assert_eq!(slash_ep.url(), "https://generativelanguage.googleapis.com/");

    assert_eq!(
        Endpoint::parse(
            "http://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash_preview:generateContent"
        ),
        Err(TransportError::InsecureUrl)
    );
    assert_eq!(
        Endpoint::parse("wss://generativelanguage.googleapis.com/v1beta"),
        Err(TransportError::InsecureUrl)
    );
    assert_eq!(
        Endpoint::parse("https://generativelanguage.googleapis.com:443/v1beta"),
        Err(TransportError::HostNotAllowed)
    );
    assert_eq!(
        Endpoint::parse("https://generativelanguage.googleapis.com/v1beta?alt=sse"),
        Err(TransportError::HostNotAllowed)
    );
    assert_eq!(
        Endpoint::parse("https://generativelanguage.googleapis.com/v1beta#section"),
        Err(TransportError::HostNotAllowed)
    );
}
