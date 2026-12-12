//! Provider boundary for ADR-039 section 1. The editor worker constructs the
//! live adapter only after explicit selection and per-request consent.

use crate::provider::{self, GenerateError, GeneratedImage, ProviderError};
use crate::secret::ApiKey;
use crate::transport::{Endpoint, HttpTransport};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// A bounded provider request with prompt-redacted diagnostics.
/// This is data, not an authorization permit.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageRequest {
    inner: provider::ImageRequest,
}

impl From<provider::ImageRequest> for ImageRequest {
    fn from(inner: provider::ImageRequest) -> Self {
        Self { inner }
    }
}

impl fmt::Debug for ImageRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImageRequest")
            .field("prompt", &"[REDACTED]")
            .field("aspect_ratio", &self.inner.aspect_ratio)
            .field("size", &self.inner.size)
            .finish()
    }
}

/// Shared, one-way cancellation. A new operation needs a fresh flag.
#[derive(Debug, Clone, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    /// Cancel this operation, including calls using a clone of this flag.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub(crate) fn check(&self) -> Result<(), ImageError> {
        if self.0.load(Ordering::SeqCst) {
            Err(ImageError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Fixed diagnostic classes. No server text, prompt, credential or arbitrary
/// strings are retained in these errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// Default provider refuses live generation.
    Disabled,
    /// Cancellation was observed.
    Cancelled,
    /// Explicit selection could not obtain credentials.
    CredentialUnavailable,
    /// Fixed, actionable keychain or missing-key explanation.
    Credential(crate::credential::CredentialError),
    /// The editor session has exhausted its outbound attempts.
    SessionLimit,
    /// Valid image could not be safely saved beside the document.
    PublicationFailed,
    /// The image service rejected the supplied credentials.
    AuthenticationFailed,
    /// Request rejected by the existing provider.
    BadRequest,
    /// Service returned HTTP 429.
    RateLimited,
    /// Provider safety policy rejected the request/output.
    SafetyBlocked,
    /// Transport failed.
    TransportFailed,
    /// Other provider response failures.
    ProviderFailed,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Credential(error) => return error.fmt(f),
            Self::PublicationFailed => {
                "could not safely save the generated image; document unchanged"
            }
            Self::SessionLimit => "image generation session limit reached; no request sent",
            Self::Disabled => "live generation is disabled",
            Self::Cancelled => "image generation was cancelled",
            Self::CredentialUnavailable => "image credentials are unavailable",
            Self::AuthenticationFailed => "the image service rejected the credentials",
            Self::BadRequest => "the image request was invalid",
            Self::RateLimited => "the image service rate limit was reached",
            Self::SafetyBlocked => "the image service blocked the request or output",
            Self::TransportFailed => "the image service transport failed",
            Self::ProviderFailed => "the image service returned an unusable response",
        })
    }
}

impl std::error::Error for ImageError {}

impl From<GenerateError> for ImageError {
    fn from(error: GenerateError) -> Self {
        match error {
            GenerateError::Transport(_) => Self::TransportFailed,
            GenerateError::Provider(ProviderError::BadPrompt) => Self::BadRequest,
            GenerateError::Provider(ProviderError::RateLimited { .. }) => Self::RateLimited,
            GenerateError::Provider(ProviderError::SafetyBlocked { .. }) => Self::SafetyBlocked,
            GenerateError::Provider(ProviderError::Http {
                status: 401 | 403, ..
            }) => Self::AuthenticationFailed,
            GenerateError::Provider(
                ProviderError::Http { .. }
                | ProviderError::NoImage { .. }
                | ProviderError::ResponseTooLarge
                | ProviderError::Malformed
                | ProviderError::BadBase64
                | ProviderError::ImageTooLarge
                | ProviderError::InvalidImage(_),
            ) => Self::ProviderFailed,
        }
    }
}

/// Provider-independent, cancellable image boundary.
pub trait ImageProvider: Send + Sync {
    /// Generate an image. Implementations check cancellation before doing work.
    ///
    /// # Errors
    /// A fixed [`ImageError`] class without request or credential diagnostics.
    fn generate(
        &self,
        request: &ImageRequest,
        cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError>;
}

/// Default provider: no credential source or transport is stored or consulted.
#[derive(Default)]
pub struct StubProvider {
    #[cfg(test)]
    image: Option<GeneratedImage>,
}

impl fmt::Debug for StubProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StubProvider")
    }
}

#[cfg(test)]
impl StubProvider {
    fn with_image(image: GeneratedImage) -> Self {
        Self { image: Some(image) }
    }
}

impl ImageProvider for StubProvider {
    fn generate(
        &self,
        _request: &ImageRequest,
        cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        cancel.check()?;
        #[cfg(test)]
        if let Some(image) = &self.image {
            return Ok(GeneratedImage {
                bytes: image.bytes.clone(),
                info: image.info,
                model_version: image.model_version.clone(),
            });
        }
        Err(ImageError::Disabled)
    }
}

/// Offline provider that returns one pre-validated local image (F-059 reach
/// witness). It performs no credential lookup, no network IO and no billing;
/// the bytes are checked once at construction with the same header inspection
/// the live path applies. Selected only by an explicit `EDITXR_IMAGE_FIXTURE`
/// file path, never by a stored key or a default.
pub struct FixtureProvider {
    bytes: Vec<u8>,
    info: crate::image_check::ImageInfo,
}

impl FixtureProvider {
    /// Validate `bytes` (size cap and PNG/JPEG/WebP header) and wrap them.
    ///
    /// # Errors
    /// [`ImageError::ProviderFailed`] when the bytes are too large or not a
    /// supported image.
    pub fn new(bytes: Vec<u8>) -> Result<Self, ImageError> {
        if bytes.len() > provider::MAX_IMAGE_BYTES {
            return Err(ImageError::ProviderFailed);
        }
        let info = crate::image_check::inspect(&bytes).map_err(|_| ImageError::ProviderFailed)?;
        Ok(Self { bytes, info })
    }
}

impl fmt::Debug for FixtureProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FixtureProvider")
            .field("bytes", &self.bytes.len())
            .field("info", &self.info)
            .finish()
    }
}

impl ImageProvider for FixtureProvider {
    fn generate(
        &self,
        _request: &ImageRequest,
        cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        cancel.check()?;
        Ok(GeneratedImage {
            bytes: self.bytes.clone(),
            info: self.info,
            model_version: None,
        })
    }
}

/// Explicit Gemini adapter. Construction does not dispatch a request.
/// Construction is crate-private; the editor worker owns consent and lookup.
///
/// The compile-fail example kills M18-public-gemini-constructor.
/// ```compile_fail
/// use editxr_imagegen::{ApiKey, GeminiProvider};
/// fn bypass<T: editxr_imagegen::transport::HttpTransport>(transport: &T) {
///     let _ = GeminiProvider::new(transport, ApiKey::new("example".to_owned()));
/// }
/// ```
pub struct GeminiProvider<'a> {
    transport: &'a dyn HttpTransport,
    key: ApiKey,
    endpoint: Endpoint,
}

#[allow(clippy::elidable_lifetime_names)] // The constructor binds transport to the adapter lifetime.
impl<'a> GeminiProvider<'a> {
    /// Wrap the existing Gemini parser/transport without looking up credentials.
    /// Called by the consented editor worker and explicit test fixtures.
    #[must_use]
    pub(crate) fn new(transport: &'a dyn HttpTransport, key: ApiKey) -> Self {
        Self {
            transport,
            key,
            endpoint: Endpoint::gemini(),
        }
    }
}

impl fmt::Debug for GeminiProvider<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GeminiProvider { credentials: [REDACTED], .. }")
    }
}

impl ImageProvider for GeminiProvider<'_> {
    fn generate(
        &self,
        request: &ImageRequest,
        cancel: &CancelFlag,
    ) -> Result<GeneratedImage, ImageError> {
        cancel.check()?;
        let result =
            provider::generate_consented(self.transport, &self.endpoint, &self.key, &request.inner);
        // The synchronous transport cannot be interrupted here. A cancellation
        // during its bounded call suppresses delivery once that call returns.
        cancel.check()?;
        result.map_err(ImageError::from)
    }
}

/// Explicit backend choice. Credential possession cannot change the default.
/// Production selection is handled by the consented editor worker.
///
/// The compile-fail example kills M19-public-selection-build.
/// ```compile_fail
/// use editxr_imagegen::{ApiKey, ProviderSelection};
/// fn bypass<T: editxr_imagegen::transport::HttpTransport>(transport: &T) {
///     let _ = ProviderSelection::Gemini.build(transport, || {
///         Ok(ApiKey::new("example".to_owned()))
///     });
/// }
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProviderSelection {
    /// No live credentials or network activity.
    #[default]
    Stub,
    /// Explicitly selected live backend; not an authorization permit.
    Gemini,
}

impl ProviderSelection {
    /// Select a backend; consult the lazy credential lookup only for Gemini.
    /// This direct construction helper is restricted to explicit test fixtures.
    ///
    /// # Errors
    /// Credential lookup failures are returned without dispatching a request.
    #[cfg(test)]
    pub(crate) fn build<'a>(
        self,
        transport: &'a dyn HttpTransport,
        lookup: impl FnOnce() -> Result<ApiKey, ImageError>,
    ) -> Result<Box<dyn ImageProvider + 'a>, ImageError> {
        match self {
            Self::Stub => Ok(Box::new(StubProvider::default())),
            Self::Gemini => Ok(Box::new(GeminiProvider::new(transport, lookup()?))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{HttpResponse, TransportError};
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PROMPT: &str = "PROMPT-CANARY-471-private";
    const KEY: &str = "KEY-CANARY-471-private";
    const SUCCESS: &[u8] = include_bytes!("../tests/fixtures/gemini_success.json");

    #[test]
    fn fixture_provider_returns_the_validated_bytes_and_honours_cancel() {
        let png = crate::image_check::tests::png(8, 8);
        let provider = FixtureProvider::new(png.clone()).unwrap();
        let request: ImageRequest = provider::ImageRequest::new("a lighthouse").unwrap().into();
        let image = provider.generate(&request, &CancelFlag::default()).unwrap();
        assert_eq!(image.bytes, png);
        assert_eq!((image.info.width, image.info.height), (8, 8));
        assert!(image.model_version.is_none());
        let cancelled = CancelFlag::default();
        cancelled.cancel();
        assert!(matches!(
            provider.generate(&request, &cancelled),
            Err(ImageError::Cancelled)
        ));
        assert!(!format!("{provider:?}").contains("PNG"));
    }

    #[test]
    fn fixture_provider_refuses_non_images_and_oversized_files() {
        assert!(FixtureProvider::new(b"not an image".to_vec()).is_err());
        assert!(FixtureProvider::new(Vec::new()).is_err());
        let mut huge = crate::image_check::tests::png(8, 8);
        huge.resize(provider::MAX_IMAGE_BYTES + 1, 0);
        assert!(FixtureProvider::new(huge).is_err());
    }

    struct Recording {
        calls: AtomicUsize,
        status: u16,
        body: Vec<u8>,
        cancel_during_call: Option<CancelFlag>,
        transport_error: Option<TransportError>,
    }
    impl Recording {
        fn new(status: u16, body: &[u8]) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                status,
                body: body.to_vec(),
                cancel_during_call: None,
                transport_error: None,
            }
        }
    }
    impl HttpTransport for Recording {
        fn post_json(
            &self,
            _: &Endpoint,
            key: &ApiKey,
            body: &[u8],
        ) -> Result<HttpResponse, TransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = self.transport_error {
                return Err(error);
            }
            assert_eq!(key.expose(), KEY);
            let json: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(json["contents"][0]["parts"][0]["text"], PROMPT);
            if let Some(cancel) = &self.cancel_during_call {
                cancel.cancel();
            }
            Ok(HttpResponse {
                status: self.status,
                body: self.body.clone(),
            })
        }
    }
    fn request() -> ImageRequest {
        ImageRequest::from(provider::ImageRequest::new(PROMPT).unwrap())
    }
    fn same_image(a: &GeneratedImage, b: &GeneratedImage) {
        assert_eq!(a.bytes, b.bytes);
        assert_eq!(a.info, b.info);
        assert_eq!(a.model_version, b.model_version);
    }

    // Mutant M1-default-live: default selection flipped to Gemini.
    // traceability: untraced - #471 S6 seam; F-059 mapping belongs to the closeout slice.
    #[test]
    fn default_stub_skips_fake_env_backed_lookup() {
        let transport = Recording::new(200, SUCCESS);
        let lookups = AtomicUsize::new(0);
        let fake_env = |name: &str| {
            assert_eq!(name, "EDITXR_IMAGE_API_KEY");
            KEY.to_owned()
        };
        let lookup = || {
            lookups.fetch_add(1, Ordering::SeqCst);
            Ok(ApiKey::new(fake_env("EDITXR_IMAGE_API_KEY")))
        };
        let selected = ProviderSelection::default()
            .build(&transport, lookup)
            .unwrap();
        assert_eq!(
            selected
                .generate(&request(), &CancelFlag::default())
                .unwrap_err(),
            ImageError::Disabled
        );
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            StubProvider::default()
                .generate(&request(), &CancelFlag::default())
                .unwrap_err(),
            ImageError::Disabled
        );
        // Positive control: both spies are connected to the explicit adapter path.
        let live = ProviderSelection::Gemini.build(&transport, lookup).unwrap();
        live.generate(&request(), &CancelFlag::default()).unwrap();
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    }

    // Mutant M16-credential-error-empty-key: lookup errors become a live provider.
    // traceability: untraced - #471 S6 credential failure; F-059 mapping belongs to the closeout slice.
    #[test]
    fn credential_lookup_failure_returns_without_transport() {
        let transport = Recording::new(200, SUCCESS);
        let lookups = AtomicUsize::new(0);
        let result = ProviderSelection::Gemini.build(&transport, || {
            lookups.fetch_add(1, Ordering::SeqCst);
            Err(ImageError::CredentialUnavailable)
        });
        assert!(matches!(result, Err(ImageError::CredentialUnavailable)));
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
    }

    // Mutants M2-canned-empty-bytes and M11-stub-cancels-fresh attack this test.
    // traceability: untraced - #471 S6 canned stub; F-059 mapping belongs to the closeout slice.
    #[test]
    fn injected_stub_returns_the_fixture_image() {
        let image = provider::parse_response(200, SUCCESS).unwrap();
        let expected = provider::parse_response(200, SUCCESS).unwrap();
        let stub = StubProvider::with_image(image);
        same_image(
            &stub.generate(&request(), &CancelFlag::default()).unwrap(),
            &expected,
        );
        same_image(
            &stub.generate(&request(), &CancelFlag::default()).unwrap(),
            &expected,
        );
    }

    // Mutants M3-adapter-corrupt-success, M4-rate-class, M5-safety-class and
    // M17-widen-auth-status attack this test.
    // traceability: F-059-UNW-02, F-059-UNW-06 - adapter preserves response classes.
    #[test]
    fn gemini_adapter_preserves_success_and_error_classes() {
        for (status, body, expected_error) in [
            (200, SUCCESS, None),
            (
                402,
                br#"{"error":{"message":"payment required"}}"#.as_slice(),
                Some(ImageError::ProviderFailed),
            ),
            (
                429,
                include_bytes!("../tests/fixtures/gemini_error_429.json").as_slice(),
                Some(ImageError::RateLimited),
            ),
            (
                200,
                include_bytes!("../tests/fixtures/gemini_finish_safety.json").as_slice(),
                Some(ImageError::SafetyBlocked),
            ),
        ] {
            let transport = Recording::new(status, body);
            let key = ApiKey::new(KEY.to_owned());
            let req = request();
            let direct = provider::generate(&transport, &Endpoint::gemini(), &key, &req.inner);
            let adapter = GeminiProvider::new(&transport, key);
            let result = adapter.generate(&req, &CancelFlag::default());
            if let Some(expected) = expected_error {
                assert_eq!(ImageError::from(direct.unwrap_err()), expected);
                assert_eq!(result.unwrap_err(), expected);
            } else {
                same_image(&result.unwrap(), &direct.unwrap());
            }
            assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
        }
    }

    // Mutant M12-transport-to-providerfailed: transport failures lose their class.
    // traceability: F-059-UNW-06 - transport errors retain their distinct class.
    #[test]
    fn gemini_adapter_preserves_transport_error_class() {
        let mut transport = Recording::new(200, SUCCESS);
        transport.transport_error = Some(TransportError::Network);
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        assert_eq!(
            adapter
                .generate(&request(), &CancelFlag::default())
                .unwrap_err(),
            ImageError::TransportFailed
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    }

    // Mutant M13-badprompt-to-disabled: invalid request mapping changes class.
    // traceability: untraced - #471 S6 adapter errors; F-059 mapping belongs to the closeout slice.
    #[test]
    fn bad_prompt_error_keeps_bad_request_class() {
        assert_eq!(
            ImageError::from(GenerateError::Provider(ProviderError::BadPrompt)),
            ImageError::BadRequest
        );
    }

    // Mutant M14-unauthorized-to-providerfailed: rejected credentials become generic failures.
    // traceability: F-059-UNW-06 - unauthorized responses are authentication failures.
    #[test]
    fn unauthorized_response_is_not_mapped_to_provider_failed() {
        let transport = Recording::new(
            401,
            br#"{"error":{"message":"PROMPT-CANARY-471-private KEY-CANARY-471-private"}}"#,
        );
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        let error = adapter
            .generate(&request(), &CancelFlag::default())
            .unwrap_err();
        assert_eq!(error, ImageError::AuthenticationFailed);
        assert!(!format!("{error} {error:?}").contains(PROMPT));
        assert!(!format!("{error} {error:?}").contains(KEY));
    }

    // Mutant M15-forbidden-to-providerfailed: HTTP 403 loses the authentication class.
    // traceability: F-059-UNW-06 - forbidden responses are authentication failures.
    #[test]
    fn forbidden_response_is_not_mapped_to_provider_failed() {
        let transport = Recording::new(403, br#"{"error":{"message":"KEY-CANARY-471-private"}}"#);
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        assert_eq!(
            adapter
                .generate(&request(), &CancelFlag::default())
                .unwrap_err(),
            ImageError::AuthenticationFailed
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    }

    // Mutants M6-stub-ignore-cancel, M7-gemini-ignore-precancel and M8-gemini-deliver-after-cancel attack this test.
    // traceability: F-059-UNW-07 - cancellation suppresses dispatch and late delivery.
    #[test]
    fn cancellation_prevents_transport_and_suppresses_late_delivery() {
        let transport = Recording::new(200, SUCCESS);
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        let stub = StubProvider::with_image(provider::parse_response(200, SUCCESS).unwrap());
        let cancel = CancelFlag::default();
        cancel.clone().cancel();
        for selected in [&adapter as &dyn ImageProvider, &stub] {
            assert_eq!(
                selected.generate(&request(), &cancel).unwrap_err(),
                ImageError::Cancelled
            );
        }
        assert_eq!(transport.calls.load(Ordering::SeqCst), 0);
        let late = CancelFlag::default();
        let mut transport = Recording::new(200, SUCCESS);
        transport.cancel_during_call = Some(late.clone());
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        assert_eq!(
            adapter.generate(&request(), &late).unwrap_err(),
            ImageError::Cancelled
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    }

    // Mutants M9-request-debug-leak and M10-adapter-debug-key attack this test.
    // traceability: untraced - #471 S6 redaction; F-059 mapping belongs to the closeout slice.
    #[test]
    fn diagnostics_exclude_prompt_key_and_untrusted_provider_text() {
        let transport = Recording::new(
            400,
            br#"{"error":{"message":"PROMPT-CANARY-471-private KEY-CANARY-471-private"}}"#,
        );
        let adapter = GeminiProvider::new(&transport, ApiKey::new(KEY.to_owned()));
        let req = request();
        let error = adapter.generate(&req, &CancelFlag::default()).unwrap_err();
        assert_eq!(error, ImageError::ProviderFailed);
        let errors = [
            ImageError::Disabled,
            ImageError::Cancelled,
            ImageError::CredentialUnavailable,
            ImageError::AuthenticationFailed,
            ImageError::BadRequest,
            ImageError::RateLimited,
            ImageError::SafetyBlocked,
            ImageError::TransportFailed,
            ImageError::ProviderFailed,
        ];
        let mut text = format!(
            "{error} {error:?} {req:?} {adapter:?} {:?}",
            StubProvider::default()
        );
        for variant in errors {
            write!(text, "{variant} {variant:?}").unwrap();
        }
        assert!(text.contains("live generation is disabled"));
        assert!(!text.contains(PROMPT));
        assert!(!text.contains(KEY));
    }
    fn invalid_live_responses(
        good: &serde_json::Value,
    ) -> Vec<(u16, serde_json::Value, ImageError)> {
        let mut cases = Vec::new();
        for reason in [
            "SAFETY",
            "OTHER",
            "BLOCKLIST",
            "PROHIBITED_CONTENT",
            "IMAGE_SAFETY",
            "unknown",
        ] {
            let mut value = good.clone();
            value["promptFeedback"] = serde_json::json!({"blockReason": reason});
            cases.push((
                200,
                value,
                if reason == "unknown" {
                    ImageError::ProviderFailed
                } else {
                    ImageError::SafetyBlocked
                },
            ));
        }
        for reason in [
            "SAFETY",
            "BLOCKLIST",
            "PROHIBITED_CONTENT",
            "SPII",
            "RECITATION",
            "IMAGE_SAFETY",
            "IMAGE_PROHIBITED_CONTENT",
            "IMAGE_RECITATION",
            "NO_IMAGE",
            "OTHER",
            "IMAGE_OTHER",
            "MAX_TOKENS",
            "",
            "unknown",
        ] {
            let mut value = good.clone();
            value["candidates"][0]["finishReason"] = reason.into();
            let error = if matches!(
                reason,
                "SAFETY"
                    | "BLOCKLIST"
                    | "PROHIBITED_CONTENT"
                    | "SPII"
                    | "RECITATION"
                    | "IMAGE_SAFETY"
                    | "IMAGE_PROHIBITED_CONTENT"
                    | "IMAGE_RECITATION"
            ) {
                ImageError::SafetyBlocked
            } else {
                ImageError::ProviderFailed
            };
            cases.push((200, value, error));
        }
        let mut missing = good.clone();
        missing["candidates"][0]
            .as_object_mut()
            .unwrap()
            .remove("finishReason");
        cases.push((200, missing, ImageError::ProviderFailed));
        let mut two = good.clone();
        two["candidates"]
            .as_array_mut()
            .unwrap()
            .push(good["candidates"][0].clone());
        cases.push((200, two, ImageError::ProviderFailed));
        cases.push((201, good.clone(), ImageError::ProviderFailed));
        cases.push((
            200,
            serde_json::json!({"candidates":[]}),
            ImageError::ProviderFailed,
        ));
        cases.push((401, good.clone(), ImageError::AuthenticationFailed));
        cases.push((429, good.clone(), ImageError::RateLimited));
        for parts in [
            serde_json::json!([]),
            serde_json::json!([{"text": "no image"}]),
            serde_json::json!([{"thought": true, "inlineData": {"data": "ignored"}}]),
        ] {
            let value = serde_json::json!({"promptFeedback": {"blockReason": "BLOCK_REASON_UNSPECIFIED"},
                "candidates": [{"finishReason": "STOP", "content": {"parts": parts}}]});
            cases.push((200, value, ImageError::ProviderFailed));
        }
        cases
    }

    // mutant: accept image bytes before checking safety, candidate count and finish reasons.
    // traceability: untraced - R471-LIVE-01/04/05 contradictory and malformed live responses fail closed with fixed diagnostics.
    #[test]
    fn r471_live_response_precedence_rejects_partial_or_ambiguous_images() {
        let good: serde_json::Value = serde_json::from_slice(SUCCESS).unwrap();
        let cases = invalid_live_responses(&good);
        for (status, value, expected) in cases {
            let transport = Recording::new(status, &serde_json::to_vec(&value).unwrap());
            let provider = GeminiProvider::new(&transport, ApiKey::new(KEY.into()));
            assert_eq!(
                provider
                    .generate(&request(), &CancelFlag::default())
                    .unwrap_err(),
                expected
            );
            assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
        }
        for reason in ["", "BLOCK_REASON_UNSPECIFIED"] {
            let mut value = good.clone();
            value["promptFeedback"] = serde_json::json!({"blockReason": reason});
            let transport = Recording::new(200, &serde_json::to_vec(&value).unwrap());
            let provider = GeminiProvider::new(&transport, ApiKey::new(KEY.into()));
            assert!(provider
                .generate(&request(), &CancelFlag::default())
                .is_ok());
        }
    }
}
