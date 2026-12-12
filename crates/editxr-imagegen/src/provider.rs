//! Gemini `generateContent` provider (ADR-471 D1, D6): request building with
//! `serde` structs, response parsing with `serde_json`, and error mapping.
//!
//! Every server-controlled string is sanitised before it reaches an error
//! message, and the API key is scrubbed from it.

use crate::image_check::{self, ImageError, ImageInfo};
use crate::secret::{sanitize_display, ApiKey};
use crate::transport::{Endpoint, HttpTransport, TransportError};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;

/// Gemini API host. The only host the key is ever sent to.
pub const GEMINI_HOST: &str = "generativelanguage.googleapis.com";
/// Model id confirmed by the 2026-10-13 live check.
pub const GEMINI_MODEL: &str = "gemini-nano-banana-2.1";
/// Header carrying the key. Never a URL query parameter.
pub const KEY_HEADER: &str = "x-goog-api-key";
/// Hard cap on a response body.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Hard cap on decoded image bytes. Base64 of this fits the response cap.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// Longest accepted prompt in characters.
pub const MAX_PROMPT_CHARS: usize = 4000;
/// Upper clamp on a server-supplied retry delay.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(120);
const MAX_MESSAGE_CHARS: usize = 200;

/// Request path for the production model.
#[must_use]
pub fn generate_path() -> String {
    format!("/v1beta/models/{GEMINI_MODEL}:generateContent")
}

/// Output aspect ratio. A closed set, so nothing user-typed reaches the JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectRatio {
    /// 1:1
    Square,
    /// 16:9 (default)
    Wide,
    /// 9:16
    Tall,
    /// 4:3
    Landscape,
    /// 3:4
    Portrait,
}

impl AspectRatio {
    fn as_str(self) -> &'static str {
        match self {
            Self::Square => "1:1",
            Self::Wide => "16:9",
            Self::Tall => "9:16",
            Self::Landscape => "4:3",
            Self::Portrait => "3:4",
        }
    }
}

/// Output size tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageSize {
    /// 1K (default; about $0.034 per image).
    OneK,
    /// 2K.
    TwoK,
}

impl ImageSize {
    fn as_str(self) -> &'static str {
        match self {
            Self::OneK => "1K",
            Self::TwoK => "2K",
        }
    }
}

/// One image request: exactly the typed prompt plus closed-set options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRequest {
    prompt: String,
    /// Aspect ratio.
    pub aspect_ratio: AspectRatio,
    /// Size tier.
    pub size: ImageSize,
}

impl ImageRequest {
    /// Builds a request with the default 16:9, 1K options.
    ///
    /// # Errors
    ///
    /// [`ProviderError::BadPrompt`] for an empty or over-long prompt.
    pub fn new(prompt: &str) -> Result<Self, ProviderError> {
        let prompt = prompt.trim();
        if prompt.is_empty() || prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(ProviderError::BadPrompt);
        }
        Ok(Self {
            prompt: prompt.to_owned(),
            aspect_ratio: AspectRatio::Wide,
            size: ImageSize::OneK,
        })
    }

    /// The prompt text.
    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireRequest<'a> {
    contents: [WireContent<'a>; 1],
    generation_config: WireConfig,
}

#[derive(Serialize)]
struct WireContent<'a> {
    parts: [WirePart<'a>; 1],
}

#[derive(Serialize)]
struct WirePart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireConfig {
    response_modalities: [&'static str; 1],
    candidate_count: u8,
    image_config: WireImageConfig,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireImageConfig {
    aspect_ratio: &'static str,
    image_size: &'static str,
}

/// Serialises the request body. The prompt is escaped by `serde_json`.
///
/// # Errors
///
/// [`ProviderError::Malformed`] only if serialisation fails, which cannot
/// happen for these types.
pub fn build_request_body(req: &ImageRequest) -> Result<Vec<u8>, ProviderError> {
    let wire = WireRequest {
        contents: [WireContent {
            parts: [WirePart { text: &req.prompt }],
        }],
        generation_config: WireConfig {
            response_modalities: ["IMAGE"],
            candidate_count: 1,
            image_config: WireImageConfig {
                aspect_ratio: req.aspect_ratio.as_str(),
                image_size: req.size.as_str(),
            },
        },
    };
    serde_json::to_vec(&wire).map_err(|_| ProviderError::Malformed)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireResponse {
    #[serde(default)]
    candidates: Vec<WireCandidate>,
    prompt_feedback: Option<WirePromptFeedback>,
    model_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCandidate {
    content: Option<WireResponseContent>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireResponseContent {
    #[serde(default)]
    parts: Vec<WireResponsePart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireResponsePart {
    text: Option<String>,
    inline_data: Option<WireInlineData>,
    #[serde(default)]
    thought: bool,
}

#[derive(Deserialize)]
struct WireInlineData {
    data: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePromptFeedback {
    block_reason: Option<String>,
    block_reason_message: Option<String>,
}

#[derive(Deserialize)]
struct WireErrorEnvelope {
    error: WireError,
}

#[derive(Deserialize)]
struct WireError {
    message: Option<String>,
    #[serde(default)]
    details: Vec<serde_json::Value>,
}

/// A decoded, header-checked image.
pub struct GeneratedImage {
    /// The image bytes exactly as the server sent them (PNG, JPEG or WebP).
    pub bytes: Vec<u8>,
    /// Sniffed format and dimensions.
    pub info: ImageInfo,
    /// `modelVersion` echoed by the server, sanitised.
    pub model_version: Option<String>,
}

impl fmt::Debug for GeneratedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedImage")
            .field("bytes", &self.bytes.len())
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

/// Provider-level failures. Strings are sanitised and key-scrubbed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// Empty or over-long prompt.
    BadPrompt,
    /// HTTP 429. `retry_after` is clamped to [`MAX_RETRY_DELAY`].
    RateLimited {
        /// Server-suggested wait, if it sent a usable one.
        retry_after: Option<Duration>,
    },
    /// The request or output was blocked by a safety filter.
    SafetyBlocked {
        /// Block reason or finish reason, sanitised.
        reason: String,
    },
    /// 200 with no image part.
    NoImage {
        /// Finish reason, sanitised.
        finish_reason: Option<String>,
        /// Model text, sanitised.
        text: Option<String>,
    },
    /// Any other non-success HTTP status.
    Http {
        /// Status code.
        status: u16,
        /// Server message, sanitised.
        message: Option<String>,
    },
    /// Body larger than [`MAX_RESPONSE_BYTES`].
    ResponseTooLarge,
    /// Body is not the expected JSON.
    Malformed,
    /// `inlineData.data` is not valid base64.
    BadBase64,
    /// Decoded image larger than [`MAX_IMAGE_BYTES`].
    ImageTooLarge,
    /// Image failed the magic-number or dimension checks.
    InvalidImage(ImageError),
}

impl ProviderError {
    /// Removes `key` from every string in the error.
    #[must_use]
    pub fn scrubbed(self, key: &ApiKey) -> Self {
        let s = |t: String| key.scrub(&t);
        match self {
            Self::SafetyBlocked { reason } => Self::SafetyBlocked { reason: s(reason) },
            Self::NoImage {
                finish_reason,
                text,
            } => Self::NoImage {
                finish_reason: finish_reason.map(s),
                text: text.map(|t| key.scrub(&t)),
            },
            Self::Http { status, message } => Self::Http {
                status,
                message: message.map(|t| key.scrub(&t)),
            },
            other => other,
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadPrompt => write!(
                f,
                "the prompt is empty or longer than {MAX_PROMPT_CHARS} characters"
            ),
            Self::RateLimited {
                retry_after: Some(d),
            } => {
                write!(
                    f,
                    "rate limited by the image service; retry in {} s",
                    d.as_secs()
                )
            }
            Self::RateLimited { retry_after: None } => {
                f.write_str("rate limited by the image service")
            }
            Self::SafetyBlocked { reason } => {
                write!(f, "the image service blocked this request ({reason})")
            }
            Self::NoImage {
                finish_reason,
                text,
            } => {
                f.write_str("the image service returned no image")?;
                if let Some(r) = finish_reason {
                    write!(f, " (finish reason {r})")?;
                }
                if let Some(t) = text {
                    write!(f, ": {t}")?;
                }
                Ok(())
            }
            Self::Http { status, message } => {
                write!(f, "the image service returned HTTP {status}")?;
                if let Some(m) = message {
                    write!(f, ": {m}")?;
                }
                Ok(())
            }
            Self::ResponseTooLarge => f.write_str("the image service response is too large"),
            Self::Malformed => f.write_str("the image service response was not valid"),
            Self::BadBase64 => f.write_str("the image data was not valid base64"),
            Self::ImageTooLarge => f.write_str("the image is larger than the size cap"),
            Self::InvalidImage(why) => write!(f, "rejected the returned image: {why}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Parses a Google duration string such as `"21824s"` or `"1.5s"`. Negative,
/// non-finite and unparsable values give `None`; the rest is clamped to
/// [`MAX_RETRY_DELAY`]. Never panics.
#[must_use]
pub fn parse_retry_delay(text: &str) -> Option<Duration> {
    let secs: f64 = text.trim().strip_suffix('s')?.parse().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(Duration::from_secs_f64(
        secs.min(MAX_RETRY_DELAY.as_secs_f64()),
    ))
}

/// Scrub the key from the RAW text, then sanitise and truncate (in that order).
fn clean(text: &str, key: Option<&ApiKey>) -> String {
    match key {
        Some(k) => k.scrub_and_sanitize(text, MAX_MESSAGE_CHARS),
        None => sanitize_display(text, MAX_MESSAGE_CHARS),
    }
}

fn error_body(body: &[u8]) -> Option<WireError> {
    serde_json::from_slice::<WireErrorEnvelope>(body)
        .ok()
        .map(|e| e.error)
}

fn is_safety_finish(reason: &str) -> bool {
    matches!(
        reason,
        "SAFETY"
            | "IMAGE_SAFETY"
            | "IMAGE_PROHIBITED_CONTENT"
            | "PROHIBITED_CONTENT"
            | "BLOCKLIST"
            | "SPII"
            | "RECITATION"
            | "IMAGE_RECITATION"
    )
}

fn decode_image(
    data: &str,
    model_version: Option<String>,
) -> Result<GeneratedImage, ProviderError> {
    // Pre-check the encoded length so a hostile string cannot force a big allocation.
    if data.len() / 4 * 3 > MAX_IMAGE_BYTES + 3 {
        return Err(ProviderError::ImageTooLarge);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|_| ProviderError::BadBase64)?;
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(ProviderError::ImageTooLarge);
    }
    let info = image_check::inspect(&bytes).map_err(ProviderError::InvalidImage)?;
    Ok(GeneratedImage {
        bytes,
        info,
        model_version,
    })
}

/// Turns one HTTP response into an image or a precise error.
///
/// # Errors
///
/// See [`ProviderError`]; every failure leaves nothing partial behind.
pub fn parse_response(status: u16, body: &[u8]) -> Result<GeneratedImage, ProviderError> {
    parse_response_scrubbed(status, body, None)
}

/// [`parse_response`] that also redacts `key` (and long fragments of it) from
/// every server-supplied string before it is truncated.
///
/// # Errors
///
/// See [`ProviderError`].
pub fn parse_response_scrubbed(
    status: u16,
    body: &[u8],
    key: Option<&ApiKey>,
) -> Result<GeneratedImage, ProviderError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(ProviderError::ResponseTooLarge);
    }
    if status == 429 {
        let retry_after = error_body(body).and_then(|e| {
            e.details
                .iter()
                .filter_map(|d| d.get("retryDelay")?.as_str())
                .find_map(parse_retry_delay)
        });
        return Err(ProviderError::RateLimited { retry_after });
    }
    if !(200..300).contains(&status) {
        let message = error_body(body)
            .and_then(|e| e.message)
            .map(|m| clean(&m, key));
        return Err(ProviderError::Http { status, message });
    }
    let response: WireResponse =
        serde_json::from_slice(body).map_err(|_| ProviderError::Malformed)?;
    if let Some(feedback) = &response.prompt_feedback {
        if let Some(reason) = feedback
            .block_reason
            .as_deref()
            .filter(|r| !r.is_empty() && *r != "BLOCK_REASON_UNSPECIFIED")
        {
            let detail = feedback
                .block_reason_message
                .as_deref()
                .map_or_else(String::new, |m| format!(": {}", clean(m, key)));
            return Err(ProviderError::SafetyBlocked {
                reason: format!("{}{detail}", clean(reason, key)),
            });
        }
    }
    let model_version = response.model_version.as_deref().map(|m| clean(m, key));

    let mut first_text: Option<String> = None;
    let mut finish: Option<String> = None;
    let mut safety_finish: Option<String> = None;
    for candidate in &response.candidates {
        if let Some(reason) = candidate.finish_reason.as_deref() {
            if is_safety_finish(reason) {
                if safety_finish.is_none() {
                    safety_finish = Some(clean(reason, key));
                }
                continue;
            }
            finish.get_or_insert_with(|| clean(reason, key));
        }
        let Some(content) = &candidate.content else {
            continue;
        };
        for part in &content.parts {
            // Only `thought: true` marks reasoning output. A `thoughtSignature`
            // can ride on the real image part, so it is not a skip criterion.
            if part.thought {
                continue;
            }
            if let Some(inline) = &part.inline_data {
                return decode_image(&inline.data, model_version);
            }
            if first_text.is_none() {
                first_text = part.text.as_deref().map(|m| clean(m, key));
            }
        }
    }
    if let Some(reason) = safety_finish {
        return Err(ProviderError::SafetyBlocked { reason });
    }
    Err(ProviderError::NoImage {
        finish_reason: finish,
        text: first_text,
    })
}

/// Failure of one full generate call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenerateError {
    /// Refused or failed before a usable HTTP response.
    Transport(TransportError),
    /// The service answered, but not with an image.
    Provider(ProviderError),
}

impl fmt::Display for GenerateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(e) => e.fmt(f),
            Self::Provider(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for GenerateError {}

/// One request/response round trip: build, post once, parse. There is no retry
/// here; a 429 is reported to the caller, who decides (ADR-471 D5).
///
/// # Errors
///
/// [`GenerateError`], with the key scrubbed from every string.
pub fn generate(
    transport: &dyn HttpTransport,
    endpoint: &Endpoint,
    key: &ApiKey,
    request: &ImageRequest,
) -> Result<GeneratedImage, GenerateError> {
    let body = build_request_body(request).map_err(GenerateError::Provider)?;
    let response = transport
        .post_json(endpoint, key, &body)
        .map_err(GenerateError::Transport)?;
    parse_response_scrubbed(response.status, &response.body, Some(key))
        .map_err(|e| GenerateError::Provider(e.scrubbed(key)))
}

/// ADR-039 error precedence for the explicitly enabled adapter. Keep the
/// legacy parser contract separate for callers of the original worker API.
fn validate_consented_response(status: u16, body: &[u8]) -> Result<(), ProviderError> {
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(ProviderError::ResponseTooLarge);
    }
    if !(200..300).contains(&status) {
        return Ok(());
    } // HTTP error class wins.
    if status != 200 {
        return Err(ProviderError::Malformed);
    }
    let response: WireResponse =
        serde_json::from_slice(body).map_err(|_| ProviderError::Malformed)?;
    if let Some(reason) = response
        .prompt_feedback
        .as_ref()
        .and_then(|f| f.block_reason.as_deref())
    {
        match reason {
            "" | "BLOCK_REASON_UNSPECIFIED" => {}
            "SAFETY" | "OTHER" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "IMAGE_SAFETY" => {
                return Err(ProviderError::SafetyBlocked {
                    reason: "provider safety policy".into(),
                })
            }
            _ => return Err(ProviderError::Malformed),
        }
    }
    let candidate = match response.candidates.as_slice() {
        [] => {
            return Err(ProviderError::NoImage {
                finish_reason: None,
                text: None,
            })
        }
        [candidate] => candidate,
        _ => return Err(ProviderError::Malformed),
    };
    match candidate.finish_reason.as_deref() {
        Some("STOP") => {
            if candidate.content.as_ref().is_some_and(|content| {
                content
                    .parts
                    .iter()
                    .any(|part| !part.thought && part.inline_data.is_some())
            }) {
                Ok(())
            } else {
                Err(ProviderError::NoImage {
                    finish_reason: None,
                    text: None,
                })
            }
        }
        Some(reason) if is_safety_finish(reason) => Err(ProviderError::SafetyBlocked {
            reason: "provider safety policy".into(),
        }),
        Some("NO_IMAGE") => Err(ProviderError::NoImage {
            finish_reason: None,
            text: None,
        }),
        _ => Err(ProviderError::Malformed),
    }
}

pub(crate) fn generate_consented(
    transport: &dyn HttpTransport,
    endpoint: &Endpoint,
    key: &ApiKey,
    request: &ImageRequest,
) -> Result<GeneratedImage, GenerateError> {
    let body = build_request_body(request).map_err(GenerateError::Provider)?;
    let response = transport
        .post_json(endpoint, key, &body)
        .map_err(GenerateError::Transport)?;
    validate_consented_response(response.status, &response.body)
        .map_err(GenerateError::Provider)?;
    parse_response_scrubbed(response.status, &response.body, Some(key))
        .map_err(|e| GenerateError::Provider(e.scrubbed(key)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_check::ImageFormat;

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn envelope(parts_json: &str, finish: &str) -> Vec<u8> {
        format!(
            r#"{{"candidates":[{{"content":{{"parts":{parts_json}}},"finishReason":"{finish}"}}]}}"#
        )
        .into_bytes()
    }

    // F-059-UBI-01
    #[test]
    fn model_and_path_match_the_live_check() {
        assert_eq!(GEMINI_MODEL, "gemini-nano-banana-2.1");
        assert_eq!(
            generate_path(),
            "/v1beta/models/gemini-nano-banana-2.1:generateContent"
        );
        assert_eq!(KEY_HEADER, "x-goog-api-key");
    }

    // mutant: send candidateCount 2 instead of the accepted single-image request.
    // F-059-UBI-01
    #[test]
    fn request_body_has_the_live_checked_shape() {
        let mut req = ImageRequest::new("a red fox").unwrap();
        req.aspect_ratio = AspectRatio::Square;
        let body: serde_json::Value =
            serde_json::from_slice(&build_request_body(&req).unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "contents": [{"parts": [{"text": "a red fox"}]}],
                "generationConfig": {
                    "responseModalities": ["IMAGE"],
                    "candidateCount": 1,
                    "imageConfig": {"aspectRatio": "1:1", "imageSize": "1K"}
                }
            })
        );
    }

    // F-059-UNW-01
    #[test]
    fn prompt_with_quotes_and_control_text_cannot_break_the_json() {
        let prompt = "a \"quoted\" \\ prompt\nwith {\"injected\": true} and \u{1b}[2J";
        let req = ImageRequest::new(prompt).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&build_request_body(&req).unwrap()).unwrap();
        assert_eq!(v["contents"][0]["parts"][0]["text"], prompt);
        assert!(v.get("injected").is_none());
    }

    // F-059-UNW-01
    #[test]
    fn empty_or_huge_prompts_are_refused() {
        assert_eq!(
            ImageRequest::new("   ").unwrap_err(),
            ProviderError::BadPrompt
        );
        assert_eq!(
            ImageRequest::new(&"x".repeat(MAX_PROMPT_CHARS + 1)).unwrap_err(),
            ProviderError::BadPrompt
        );
    }

    // F-059-UBI-01
    #[test]
    fn success_fixtures_yield_images_with_sniffed_formats() {
        let png = parse_response(200, &fixture("gemini_success.json")).unwrap();
        assert_eq!(
            (png.info.format, png.info.width, png.info.height),
            (ImageFormat::Png, 1, 1)
        );
        assert_eq!(png.model_version.as_deref(), Some("gemini-nano-banana-2.1"));
        let jpeg = parse_response(200, &fixture("gemini_success_jpeg.json")).unwrap();
        assert_eq!(jpeg.info.format, ImageFormat::Jpeg);
        // The claimed MIME is ignored: a JPEG labelled image/png is a JPEG.
        let mismatch = parse_response(200, &fixture("gemini_mismatch_mime.json")).unwrap();
        assert_eq!(mismatch.info.format, ImageFormat::Jpeg);
    }

    // F-059-UBI-01
    #[test]
    fn live_shaped_response_with_a_signature_on_the_image_part_parses() {
        let img = parse_response(200, &fixture("gemini_live_shape.json")).unwrap();
        assert_eq!(
            (img.info.format, img.info.width, img.info.height),
            (ImageFormat::Jpeg, 1024, 1024)
        );
        assert!(img.bytes.len() > 100_000);
        assert!(
            format!("{img:?}").contains("bytes"),
            "Debug shows a length, not the bytes"
        );
        assert!(format!("{img:?}").len() < 200);
    }

    // F-059-UBI-01
    #[test]
    fn thought_parts_are_skipped_but_a_signature_alone_is_not() {
        let img = parse_response(200, &fixture("gemini_thought_then_image.json")).unwrap();
        assert_eq!(img.info.format, ImageFormat::Png);
        let only_thought = envelope(
            r#"[{"thought":true,"inlineData":{"mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGIAAQAABQABADYo4QoAAAAASUVORK5CYII="}}]"#,
            "STOP",
        );
        assert!(matches!(
            parse_response(200, &only_thought),
            Err(ProviderError::NoImage { .. })
        ));
    }

    // F-059-UBI-01
    #[test]
    fn a_candidate_without_content_does_not_hide_the_next_candidate() {
        let good = String::from_utf8(fixture("gemini_success.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&good).unwrap();
        let two = serde_json::json!({"candidates": [{"finishReason": "OTHER"}, v["candidates"][0].clone()]});
        assert!(parse_response(200, two.to_string().as_bytes()).is_ok());
    }

    // F-059-UNW-02
    #[test]
    fn rate_limit_maps_with_a_bounded_delay() {
        let err = parse_response(429, &fixture("gemini_error_429.json")).unwrap_err();
        assert_eq!(
            err,
            ProviderError::RateLimited {
                retry_after: Some(MAX_RETRY_DELAY)
            }
        );
        assert_eq!(
            parse_response(429, b"not json").unwrap_err(),
            ProviderError::RateLimited { retry_after: None },
            "a 429 with no structured body is still a rate limit"
        );
        let short = br#"{"error":{"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1.5s"}]}}"#;
        assert_eq!(
            parse_response(429, short).unwrap_err(),
            ProviderError::RateLimited {
                retry_after: Some(Duration::from_millis(1500))
            }
        );
    }

    // F-059-UNW-01
    #[test]
    fn hostile_retry_delays_never_panic() {
        for bad in [
            "-1s", "infs", "nans", "1e400s", "-0.0001s", "", "s", "5", "1.5.5s", "\u{0}s", "NaNs",
        ] {
            let parsed = parse_retry_delay(bad);
            assert!(
                parsed.is_none_or(|d| d <= MAX_RETRY_DELAY),
                "{bad:?} -> {parsed:?}"
            );
        }
        assert_eq!(parse_retry_delay("0s"), Some(Duration::ZERO));
        assert_eq!(parse_retry_delay("99999999999999s"), Some(MAX_RETRY_DELAY));
        let body = br#"{"error":{"details":[{"retryDelay":"-1s"}]}}"#;
        assert_eq!(
            parse_response(429, body).unwrap_err(),
            ProviderError::RateLimited { retry_after: None }
        );
    }

    // F-059-UNW-02
    #[test]
    fn safety_blocks_map_from_prompt_feedback_and_finish_reason() {
        let a = parse_response(200, &fixture("gemini_error_safety.json")).unwrap_err();
        assert!(
            matches!(&a, ProviderError::SafetyBlocked { reason } if reason.contains("IMAGE_SAFETY"))
        );
        let b = parse_response(200, &fixture("gemini_finish_safety.json")).unwrap_err();
        assert!(matches!(&b, ProviderError::SafetyBlocked { reason } if reason == "IMAGE_SAFETY"));
        let c = parse_response(200, &envelope(r#"[{"text":"no"}]"#, "SAFETY")).unwrap_err();
        assert!(
            matches!(c, ProviderError::SafetyBlocked { .. }),
            "plain SAFETY also blocks"
        );
    }

    // F-059-UNW-02
    #[test]
    fn a_200_without_an_image_is_a_first_class_error_with_the_model_text() {
        let err = parse_response(200, &fixture("gemini_no_image.json")).unwrap_err();
        match err {
            ProviderError::NoImage {
                finish_reason,
                text,
            } => {
                assert_eq!(finish_reason.as_deref(), Some("STOP"));
                assert_eq!(text.as_deref(), Some("I cannot generate that image."));
            }
            other => panic!("expected NoImage, got {other:?}"),
        }
        assert!(matches!(
            parse_response(200, b"{}").unwrap_err(),
            ProviderError::NoImage { .. }
        ));
    }

    // F-059-UNW-02
    #[test]
    fn other_http_statuses_carry_a_sanitised_message() {
        let body = br#"{"error":{"code":500,"message":"boom\u001b[2J\u0007 done"}}"#;
        match parse_response(500, body).unwrap_err() {
            ProviderError::Http {
                status: 500,
                message: Some(m),
            } => {
                assert!(
                    !m.chars().any(char::is_control),
                    "terminal control chars removed: {m:?}"
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(
            parse_response(502, b"<html>").unwrap_err(),
            ProviderError::Http {
                status: 502,
                message: None
            }
        );
    }

    // F-059-UNW-01
    #[test]
    fn malformed_and_hostile_json_is_an_error_never_a_panic() {
        assert_eq!(
            parse_response(200, &fixture("gemini_truncated.json")).unwrap_err(),
            ProviderError::Malformed
        );
        assert_eq!(
            parse_response(200, b"").unwrap_err(),
            ProviderError::Malformed
        );
        // Lone and reversed surrogates in a string (the hand-written parser underflowed here).
        for body in [r#"{"candidates":"\udc00"}"#, r#"{"candidates":"\ud800A"}"#] {
            assert_eq!(
                parse_response(200, body.as_bytes()).unwrap_err(),
                ProviderError::Malformed
            );
        }
        // Deep nesting hits serde_json's recursion limit instead of the stack.
        let deep = format!("{}{}", "[".repeat(200_000), "]".repeat(200_000));
        assert_eq!(
            parse_response(200, deep.as_bytes()).unwrap_err(),
            ProviderError::Malformed
        );
        // Deep nesting inside an ignored field is skipped iteratively by
        // serde_json: no stack growth, and no image either.
        let deep_field = format!(r#"{{"x":{}0{}}}"#, "[".repeat(100_000), "]".repeat(100_000));
        assert!(parse_response(200, deep_field.as_bytes()).is_err());
        // Wrong types.
        assert_eq!(
            parse_response(
                200,
                br#"{"candidates":[{"content":{"parts":[{"inlineData":{"data":5}}]}}]}"#
            )
            .unwrap_err(),
            ProviderError::Malformed
        );
    }

    // F-059-UNW-01
    #[test]
    fn long_non_ascii_strings_parse_in_linear_time() {
        let work = |len| {
            let text = "é".repeat(len);
            let body =
                format!(r#"{{"candidates":[{{"content":{{"parts":[{{"text":"{text}"}}]}}}}]}}"#);
            crate::secret::reset_sanitize_work();
            let err = parse_response(200, body.as_bytes()).unwrap_err();
            assert!(matches!(err, ProviderError::NoImage { .. }));
            crate::secret::sanitize_work()
        };
        let small = work(500_000);
        let large = work(2_000_000);
        assert!(
            small > 0 && large <= small * 5,
            "non-ASCII diagnostic: 4x input work {large} against {small}"
        );
    }

    // F-059-UNW-01
    #[test]
    fn response_body_over_the_cap_is_rejected_unparsed() {
        let big = vec![b' '; MAX_RESPONSE_BYTES + 1];
        assert_eq!(
            parse_response(200, &big).unwrap_err(),
            ProviderError::ResponseTooLarge
        );
        assert_eq!(
            parse_response(500, &big).unwrap_err(),
            ProviderError::ResponseTooLarge
        );
    }

    // F-059-UNW-01
    #[test]
    fn bad_base64_and_oversized_images_are_rejected() {
        assert_eq!(
            parse_response(200, &fixture("gemini_invalid_base64.json")).unwrap_err(),
            ProviderError::BadBase64
        );
        // '=' in the middle of the data is not canonical base64.
        let mid = envelope(r#"[{"inlineData":{"data":"iVBO=Rw0KGgo="}}]"#, "STOP");
        assert_eq!(
            parse_response(200, &mid).unwrap_err(),
            ProviderError::BadBase64
        );
        let huge = "A".repeat((MAX_IMAGE_BYTES / 3 + 10) * 4);
        let body = envelope(
            &format!(r#"[{{"inlineData":{{"data":"{huge}"}}}}]"#),
            "STOP",
        );
        assert_eq!(
            parse_response(200, &body).unwrap_err(),
            ProviderError::ImageTooLarge
        );
    }

    // F-059-UNW-01
    #[test]
    fn images_failing_the_magic_or_dimension_check_are_rejected() {
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let wrap = |bytes: &[u8]| {
            envelope(
                &format!(
                    r#"[{{"inlineData":{{"mimeType":"image/png","data":"{}"}}}}]"#,
                    b64(bytes)
                ),
                "STOP",
            )
        };
        let big = crate::image_check::tests::png(60000, 60000);
        assert!(matches!(
            parse_response(200, &wrap(&big)).unwrap_err(),
            ProviderError::InvalidImage(ImageError::TooLarge { .. })
        ));
        assert_eq!(
            parse_response(200, &wrap(b"<svg onload=alert(1)>")).unwrap_err(),
            ProviderError::InvalidImage(ImageError::UnknownFormat)
        );
        assert_eq!(
            parse_response(200, &wrap(b"")).unwrap_err(),
            ProviderError::InvalidImage(ImageError::Empty)
        );
        let zero = crate::image_check::tests::png(0, 0);
        assert_eq!(
            parse_response(200, &wrap(&zero)).unwrap_err(),
            ProviderError::InvalidImage(ImageError::ZeroDimension)
        );
    }

    // F-059-UBI-02
    #[test]
    fn provider_errors_scrub_the_key_even_when_the_server_echoes_it() {
        let key = ApiKey::new(CANARY.to_owned());
        let echoing = format!(r#"{{"error":{{"message":"API key {CANARY} is invalid"}}}}"#);
        let err = parse_response(400, echoing.as_bytes())
            .unwrap_err()
            .scrubbed(&key);
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(CANARY), "key leaked: {shown}");
        assert!(shown.contains("[REDACTED]"));
        let block = format!(r#"{{"promptFeedback":{{"blockReason":"{CANARY}"}}}}"#);
        let err = parse_response(200, block.as_bytes())
            .unwrap_err()
            .scrubbed(&key);
        assert!(!format!("{err} {err:?}").contains(CANARY));
        let text = envelope(&format!(r#"[{{"text":"{CANARY}"}}]"#), "STOP");
        let err = parse_response(200, &text).unwrap_err().scrubbed(&key);
        assert!(!format!("{err} {err:?}").contains(CANARY));
    }

    // F-059-UBI-01
    #[test]
    fn end_to_end_against_a_local_server_with_the_live_shaped_fixture() {
        use crate::transport::test_server::{http, serve};
        use crate::transport::{TransportLimits, UreqTransport};
        let server = serve(vec![http("200 OK", "", &fixture("gemini_live_shape.json"))]);
        let transport = UreqTransport::plain_http_for_tests(TransportLimits::default());
        let key = ApiKey::new(CANARY.to_owned());
        let endpoint = Endpoint::loopback(server.port, &generate_path());
        let req = ImageRequest::new("an icon").unwrap();
        let img = generate(&transport, &endpoint, &key, &req).unwrap();
        assert_eq!((img.info.width, img.info.height), (1024, 1024));
        let sent = server.requests.lock().unwrap()[0].clone();
        assert!(sent.contains("\"responseModalities\":[\"IMAGE\"]"));
        assert!(sent.contains("\"aspectRatio\":\"16:9\""));
    }

    // F-059-UNW-02
    #[test]
    fn one_call_is_one_request_and_a_429_is_not_retried() {
        use crate::transport::test_server::{http, serve};
        use crate::transport::{TransportLimits, UreqTransport};
        let server = serve(vec![
            http(
                "429 Too Many Requests",
                "",
                &fixture("gemini_error_429.json"),
            ),
            http("200 OK", "", &fixture("gemini_success.json")),
        ]);
        let transport = UreqTransport::plain_http_for_tests(TransportLimits::default());
        let key = ApiKey::new(CANARY.to_owned());
        let endpoint = Endpoint::loopback(server.port, &generate_path());
        let err = generate(
            &transport,
            &endpoint,
            &key,
            &ImageRequest::new("x").unwrap(),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            GenerateError::Provider(ProviderError::RateLimited { .. })
        ));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            server.requests.lock().unwrap().len(),
            1,
            "no automatic retry"
        );
    }

    // F-059-UBI-02
    #[test]
    fn echoed_keys_are_scrubbed_before_the_message_is_truncated() {
        let key = ApiKey::new(CANARY.to_owned());
        let long = format!(r#"{{"error":{{"message":"{}{CANARY}"}}}}"#, "m".repeat(190));
        let err = parse_response_scrubbed(400, long.as_bytes(), Some(&key)).unwrap_err();
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("CANARY"), "{shown}");
        let split = format!(
            r#"{{"error":{{"message":"k {}\u0007{}"}}}}"#,
            &CANARY[..10],
            &CANARY[10..]
        );
        let err = parse_response_scrubbed(400, split.as_bytes(), Some(&key)).unwrap_err();
        assert!(!format!("{err}").contains(&CANARY[..8]), "{err}");
    }
    // mutant: omit the explicit single-candidate request constraint.
    // traceability: untraced - R471-LIVE-01/05 accepted Gemini request shape without a live call.
    #[test]
    fn r471_live_request_explicitly_limits_candidates_to_one() {
        let body = build_request_body(&ImageRequest::new("a cat").unwrap()).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["generationConfig"]["candidateCount"], 1);
    }
}
