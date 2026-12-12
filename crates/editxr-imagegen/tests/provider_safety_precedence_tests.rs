//! Integration tests for `#471` (`r1207-471-provider-safety-precedence-over-inline-image`):
//! Enforce safety-block refusal precedence over inline image payloads (`PSP-01..03`).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use editxr_imagegen::image_check::{ImageFormat, ImageInfo};
use editxr_imagegen::provider::{
    generate, parse_response, parse_response_scrubbed, GenerateError, ImageRequest, ProviderError,
    MAX_RETRY_DELAY,
};
use editxr_imagegen::transport::{Endpoint, HttpResponse, HttpTransport, TransportError};
use editxr_imagegen::ApiKey;

const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

const SAFETY_FINISH_TOKENS: [&str; 8] = [
    "SAFETY",
    "IMAGE_SAFETY",
    "IMAGE_PROHIBITED_CONTENT",
    "PROHIBITED_CONTENT",
    "BLOCKLIST",
    "SPII",
    "RECITATION",
    "IMAGE_RECITATION",
];

struct MockTransport {
    status: u16,
    body: Vec<u8>,
    calls: AtomicUsize,
}

impl MockTransport {
    fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            body,
            calls: AtomicUsize::new(0),
        }
    }
}

impl HttpTransport for MockTransport {
    fn post_json(
        &self,
        _endpoint: &Endpoint,
        _key: &ApiKey,
        _body: &[u8],
    ) -> Result<HttpResponse, TransportError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse {
            status: self.status,
            body: self.body.clone(),
        })
    }
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

fn png_b64(width: u32, height: u32) -> String {
    base64::engine::general_purpose::STANDARD.encode(png_header(width, height))
}

fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("read editxr-imagegen test fixture")
}

fn assert_no_canary_or_controls(err: &ProviderError, context: &str) {
    let display = err.to_string();
    let debug = format!("{err:?}");
    assert!(
        !display.contains(CANARY) && !debug.contains(CANARY),
        "{context}: full key leaked in {display} / {debug}"
    );
    assert!(
        !display.contains(&CANARY[..8]) && !debug.contains(&CANARY[..8]),
        "{context}: key fragment leaked in {display} / {debug}"
    );
    assert!(
        !display.chars().any(char::is_control),
        "{context}: terminal control char leaked in {display:?}"
    );
}

fn assert_all_entrypoints_safety_blocked(body: &[u8], expected_substr: &str) {
    let key = ApiKey::new(CANARY.to_owned());

    let unkeyed_err = parse_response(200, body)
        .expect_err("parse_response must refuse safety-blocked payload")
        .scrubbed(&key);
    assert!(
        matches!(&unkeyed_err, ProviderError::SafetyBlocked { reason } if reason.contains(expected_substr)),
        "expected SafetyBlocked containing {expected_substr:?}, got {unkeyed_err:?}"
    );
    assert_no_canary_or_controls(&unkeyed_err, "parse_response.scrubbed");

    let scrubbed_err = parse_response_scrubbed(200, body, Some(&key))
        .expect_err("parse_response_scrubbed must refuse safety-blocked payload");
    assert!(
        matches!(&scrubbed_err, ProviderError::SafetyBlocked { reason } if reason.contains(expected_substr)),
        "expected SafetyBlocked containing {expected_substr:?}, got {scrubbed_err:?}"
    );
    assert_no_canary_or_controls(&scrubbed_err, "parse_response_scrubbed");

    let transport = MockTransport::new(200, body.to_vec());
    let req = ImageRequest::new("a mountain sunrise").expect("valid prompt");
    let gen_err = generate(&transport, &Endpoint::gemini(), &key, &req)
        .expect_err("generate must refuse safety-blocked payload");
    assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    let GenerateError::Provider(provider_err) = gen_err else {
        panic!("expected GenerateError::Provider, got {gen_err:?}");
    };
    assert!(
        matches!(&provider_err, ProviderError::SafetyBlocked { reason } if reason.contains(expected_substr)),
        "expected SafetyBlocked containing {expected_substr:?}, got {provider_err:?}"
    );
    assert_no_canary_or_controls(&provider_err, "generate");
}

fn assert_benign_prompt_feedback_controls(valid_1x1: &str) {
    let key = ApiKey::new(CANARY.to_owned());
    for benign in ["BLOCK_REASON_UNSPECIFIED", ""] {
        let ok_body = serde_json::to_vec(&serde_json::json!({
            "promptFeedback": { "blockReason": benign },
            "candidates": [{
                "finishReason": "STOP",
                "content": {
                    "parts": [{
                        "inlineData": {
                            "mimeType": "image/png",
                            "data": valid_1x1
                        }
                    }]
                }
            }],
            "modelVersion": "gemini-nano-banana-2.1"
        }))
        .expect("serialize benign feedback payload");

        for img in [
            parse_response(200, &ok_body).expect("unkeyed benign feedback must succeed"),
            parse_response_scrubbed(200, &ok_body, Some(&key))
                .expect("scrubbed benign feedback must succeed"),
            generate(
                &MockTransport::new(200, ok_body.clone()),
                &Endpoint::gemini(),
                &key,
                &ImageRequest::new("ok").expect("prompt"),
            )
            .expect("generate benign feedback must succeed"),
        ] {
            assert_eq!(
                img.info,
                ImageInfo {
                    format: ImageFormat::Png,
                    width: 1,
                    height: 1,
                }
            );
        }
    }

    // BLOCK_REASON_UNSPECIFIED without an image stays NoImage, never SafetyBlocked.
    let unspecified_empty =
        br#"{"promptFeedback":{"blockReason":"BLOCK_REASON_UNSPECIFIED"},"candidates":[]}"#;
    assert_eq!(
        parse_response_scrubbed(200, unspecified_empty, Some(&key)).unwrap_err(),
        ProviderError::NoImage {
            finish_reason: None,
            text: None,
        }
    );
}

// traceability: untraced - PSP-01 (#471) promptFeedback.blockReason (non-empty and not BLOCK_REASON_UNSPECIFIED) wins over candidate inlineData and scrubs echoed keys.
// mutant: M1 check prompt_feedback only after the candidates loop; M2 treat BLOCK_REASON_UNSPECIFIED as a safety block.
#[test]
fn psp_01_prompt_feedback_block_refuses_even_with_valid_inline_image_and_scrubs_key() {
    let valid_1x1 = png_b64(1, 1);

    for block_reason in [
        "PROHIBITED_CONTENT",
        "SAFETY",
        "IMAGE_SAFETY",
        "BLOCKLIST",
        "OTHER",
    ] {
        let body = serde_json::to_vec(&serde_json::json!({
            "promptFeedback": {
                "blockReason": block_reason,
                "blockReasonMessage": format!("blocked\u{1b}[2J\u{07} with key {CANARY}")
            },
            "candidates": [{
                "finishReason": "STOP",
                "content": {
                    "parts": [{
                        "inlineData": {
                            "mimeType": "image/png",
                            "data": valid_1x1
                        }
                    }]
                }
            }],
            "modelVersion": format!("gemini-nano-banana-2.1-{CANARY}")
        }))
        .expect("serialize promptFeedback block payload");

        assert_all_entrypoints_safety_blocked(&body, block_reason);
    }

    assert_benign_prompt_feedback_controls(&valid_1x1);
}

// traceability: untraced - PSP-02 (#471) candidate finishReason matching is_safety_finish never decodes or returns inlineData from that candidate.
// mutant: M3 omit continue after recording is_safety_finish on a candidate in parse_response_scrubbed.
#[test]
fn psp_02_safety_finish_reason_on_candidate_never_yields_its_inline_image() {
    let blocked_1x1 = png_b64(1, 1);
    let allowed_2x3 = png_b64(2, 3);
    let key = ApiKey::new(CANARY.to_owned());

    for token in SAFETY_FINISH_TOKENS {
        let body = serde_json::to_vec(&serde_json::json!({
            "candidates": [{
                "finishReason": token,
                "content": {
                    "parts": [
                        { "text": format!("echoed {CANARY}") },
                        {
                            "inlineData": {
                                "mimeType": "image/png",
                                "data": blocked_1x1
                            }
                        }
                    ]
                }
            }],
            "modelVersion": format!("model-{CANARY}")
        }))
        .expect("serialize candidate safety payload");

        assert_all_entrypoints_safety_blocked(&body, token);

        // Even corrupt base64 on a safety-blocked candidate must return SafetyBlocked, never BadBase64.
        let bad_b64_blocked = serde_json::to_vec(&serde_json::json!({
            "candidates": [{
                "finishReason": token,
                "content": {
                    "parts": [{ "inlineData": { "data": "!!!not-base64!!!" } }]
                }
            }]
        }))
        .expect("serialize bad-b64 safety payload");
        assert_eq!(
            parse_response_scrubbed(200, &bad_b64_blocked, Some(&key)).unwrap_err(),
            ProviderError::SafetyBlocked {
                reason: token.to_owned(),
            }
        );
    }

    // Safety-blocked candidate + non-image STOP candidate still reports SafetyBlocked.
    let mixed_no_image = serde_json::to_vec(&serde_json::json!({
        "candidates": [
            {
                "finishReason": "IMAGE_SAFETY",
                "content": { "parts": [{ "inlineData": { "data": blocked_1x1 } }] }
            },
            {
                "finishReason": "STOP",
                "content": { "parts": [{ "text": "fallback text without image" }] }
            }
        ]
    }))
    .expect("serialize mixed no-image payload");
    assert_eq!(
        parse_response_scrubbed(200, &mixed_no_image, Some(&key)).unwrap_err(),
        ProviderError::SafetyBlocked {
            reason: "IMAGE_SAFETY".to_owned(),
        }
    );

    // Safety-blocked first candidate's 1x1 PNG is skipped while a subsequent valid STOP 2x3 candidate succeeds.
    let fallback_valid = serde_json::to_vec(&serde_json::json!({
        "candidates": [
            {
                "finishReason": "SAFETY",
                "content": { "parts": [{ "inlineData": { "data": png_b64(1, 1) } }] }
            },
            {
                "finishReason": "STOP",
                "content": { "parts": [{ "inlineData": { "data": allowed_2x3 } }] }
            }
        ]
    }))
    .expect("serialize fallback valid payload");
    let img = parse_response_scrubbed(200, &fallback_valid, Some(&key))
        .expect("non-blocked second candidate must still yield its image");
    assert_eq!(
        img.info,
        ImageInfo {
            format: ImageFormat::Png,
            width: 2,
            height: 3,
        }
    );
}

// traceability: untraced - PSP-03 (#471) valid STOP responses, thought preambles, multi-candidate empty-content fallback, 429, HTTP error, NoImage, and SafetyBlocked fixtures stay intact.
// mutant: M4 treat finishReason "STOP" as a safety finish or skip non-safety fallback candidates in parse_response_scrubbed.
#[test]
fn psp_03_valid_stop_thought_and_unspecified_feedback_controls_unchanged() {
    let png = parse_response(200, &fixture_bytes("gemini_success.json")).expect("PNG fixture");
    assert_eq!(
        png.info,
        ImageInfo {
            format: ImageFormat::Png,
            width: 1,
            height: 1,
        }
    );
    assert_eq!(png.model_version.as_deref(), Some("gemini-nano-banana-2.1"));

    let jpeg =
        parse_response(200, &fixture_bytes("gemini_success_jpeg.json")).expect("JPEG fixture");
    assert_eq!(jpeg.info.format, ImageFormat::Jpeg);

    let thought = parse_response(200, &fixture_bytes("gemini_thought_then_image.json"))
        .expect("thought preamble fixture");
    assert_eq!(thought.info.format, ImageFormat::Png);

    // Earlier candidate without content does not hide the next valid STOP candidate.
    let fallback = serde_json::to_vec(&serde_json::json!({
        "candidates": [
            { "finishReason": "OTHER" },
            {
                "finishReason": "STOP",
                "content": { "parts": [{ "inlineData": { "data": png_b64(2, 3) } }] }
            }
        ]
    }))
    .expect("serialize empty-content fallback");
    let fb_img = parse_response(200, &fallback).expect("empty-content fallback must succeed");
    assert_eq!((fb_img.info.width, fb_img.info.height), (2, 3));

    assert_eq!(
        parse_response(429, &fixture_bytes("gemini_error_429.json")).unwrap_err(),
        ProviderError::RateLimited {
            retry_after: Some(MAX_RETRY_DELAY),
        }
    );
    assert_eq!(
        parse_response(503, br#"{"error":{"message":"unavailable"}}"#).unwrap_err(),
        ProviderError::Http {
            status: 503,
            message: Some("unavailable".to_owned()),
        }
    );
    assert_eq!(
        parse_response(200, &fixture_bytes("gemini_no_image.json")).unwrap_err(),
        ProviderError::NoImage {
            finish_reason: Some("STOP".to_owned()),
            text: Some("I cannot generate that image.".to_owned()),
        }
    );
    assert!(matches!(
        parse_response(200, &fixture_bytes("gemini_error_safety.json")).unwrap_err(),
        ProviderError::SafetyBlocked { reason } if reason.contains("IMAGE_SAFETY")
    ));
    assert_eq!(
        parse_response(200, &fixture_bytes("gemini_finish_safety.json")).unwrap_err(),
        ProviderError::SafetyBlocked {
            reason: "IMAGE_SAFETY".to_owned(),
        }
    );
    assert_eq!(Duration::from_secs(120), MAX_RETRY_DELAY);
}
