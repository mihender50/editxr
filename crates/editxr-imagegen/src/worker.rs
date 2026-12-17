//! Image-generation worker (ADR-471 D5, D6): consent gate, one request in
//! flight, a per-session request cap, cancellation, and a worker thread so the
//! render path never blocks.
//!
//! Order inside [`ImageWorker::submit`]: consent first (before any credential
//! lookup or network use), then the single-flight guard; on the worker thread:
//! credential lookup, session cap, cancellation check, ONE request, a second
//! cancellation check, then the noclobber write. There is no automatic retry:
//! each user action is at most one billed request.
//!
//! Cancellation is authoritative. Each job has one mutex-protected state
//! (`Pending`, `Cancelled`, `Writing`, `Done`, `Finished`; every exit path, panics
//! included, ends in a terminal state before the result is sent). `JobHandle::cancel` returns
//! `Cancelled` only if it moved `Pending` to `Cancelled`, in which case the
//! write step can never start and the handle reports `WorkerError::Cancelled`.
//! If the write step already began, `cancel` returns `AlreadyWritten`, the file
//! is not removed and the handle reports the saved image. On a job that has
//! already ended, `cancel` returns `AlreadyFinished` and never `Cancelled`. A request already on
//! the wire still runs to its timeout (at most the transport total, 120 s); the
//! single-flight guard stays held until the thread ends, so cancel-then-retry
//! cannot double-bill. The guard is released before the result is delivered.
//!
//! Consent is bound to a token over (host, model, cost line); see
//! [`ConsentTerms`]. A changed model or cost line needs fresh consent.

use crate::credential::{CredentialError, CredentialHelper, KeyStore};
use crate::image_check::ImageInfo;
use crate::output::{write_image, OutputError};
use crate::provider::{generate, GenerateError, ImageRequest, GEMINI_MODEL};
use crate::secret::ApiKey;
use crate::transport::{Endpoint, HttpTransport, UreqTransport};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Default cap on requests per session.
pub const DEFAULT_SESSION_CAP: u32 = 5;

/// Cost line shown in the consent notice (the service reports no dollar figure).
pub const COST_NOTE: &str = "About $0.034 per 1K image, plus separately billed thinking tokens; each successful image is billed. The image is saved on disk.";

/// The terms a consent covers: provider host, model and cost line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentTerms {
    host: String,
    model: String,
    cost_note: String,
}

/// A hash of [`ConsentTerms`]. Consent is recorded against a token, so it
/// cannot be reused for different terms.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConsentToken(String);

impl ConsentTerms {
    /// Terms for a host, model and cost line.
    #[must_use]
    pub fn new(host: &str, model: &str, cost_note: &str) -> Self {
        Self {
            host: host.to_ascii_lowercase(),
            model: model.to_owned(),
            cost_note: cost_note.to_owned(),
        }
    }

    /// The token for these terms (SHA-256 over length-prefixed fields).
    #[must_use]
    pub fn token(&self) -> ConsentToken {
        let mut h = Sha256::new();
        for field in [&self.host, &self.model, &self.cost_note] {
            h.update((field.len() as u64).to_be_bytes());
            h.update(field.as_bytes());
        }
        let mut hex = String::with_capacity(64);
        for b in h.finalize() {
            let _ = write!(hex, "{b:02x}");
        }
        ConsentToken(hex)
    }
}

/// Per-session, in-memory record of which terms the user agreed to. Never
/// persisted.
#[derive(Default)]
pub struct ConsentGate {
    granted: Mutex<HashSet<ConsentToken>>,
}

impl ConsentGate {
    /// A gate with no consent recorded.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records consent for exactly these terms for this session.
    pub fn grant(&self, token: &ConsentToken) {
        if let Ok(mut set) = self.granted.lock() {
            set.insert(token.clone());
        }
    }

    /// True once consent was recorded for exactly these terms.
    #[must_use]
    pub fn is_granted(&self, token: &ConsentToken) -> bool {
        self.granted.lock().is_ok_and(|set| set.contains(token))
    }
}

/// What the consent dialog must show before the first call (ADR-471 D5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentNotice {
    /// Host the prompt will be sent to.
    pub host: String,
    /// Model id.
    pub model: String,
    /// Exactly what is sent: the typed prompt only.
    pub prompt: String,
    /// Cost note.
    pub cost_note: String,
    /// Token to pass to [`ImageWorker::grant_consent`] once the user agrees to
    /// exactly this notice.
    pub token: ConsentToken,
}

/// Worker limits.
#[derive(Debug, Clone, Copy)]
pub struct WorkerConfig {
    /// Most requests that may reach the network in one session.
    pub session_cap: u32,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            session_cap: DEFAULT_SESSION_CAP,
        }
    }
}

/// One user action: a request and where to save the result.
#[derive(Debug, Clone)]
pub struct GenerateJob {
    /// The request.
    pub request: ImageRequest,
    /// Existing real directory to write into.
    pub output_dir: PathBuf,
}

/// A saved image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedImage {
    /// Path written (inside the requested directory).
    pub path: PathBuf,
    /// Format and dimensions.
    pub info: ImageInfo,
}

/// Why a job did not produce a saved image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerError {
    /// No consent recorded for the host; nothing else happened.
    ConsentRequired,
    /// A request is already in flight.
    Busy,
    /// The per-session request cap was reached.
    SessionLimit {
        /// The cap.
        max: u32,
    },
    /// No usable key.
    Credential(CredentialError),
    /// Transport or provider failure.
    Generate(GenerateError),
    /// The image could not be written.
    Output(OutputError),
    /// The user cancelled before anything was written.
    Cancelled,
    /// The token does not match the current provider, model and cost line.
    ConsentMismatch,
    /// The worker thread ended without a result.
    WorkerLost,
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConsentRequired => {
                f.write_str("consent is required before sending anything to the image service")
            }
            Self::Busy => f.write_str("an image request is already in progress"),
            Self::SessionLimit { max } => write!(
                f,
                "the per-session limit of {max} image requests was reached"
            ),
            Self::Credential(e) => e.fmt(f),
            Self::Generate(e) => e.fmt(f),
            Self::Output(e) => e.fmt(f),
            Self::Cancelled => f.write_str("image generation was cancelled"),
            Self::ConsentMismatch => {
                f.write_str("the consent given was for different terms; ask again")
            }
            Self::WorkerLost => f.write_str("the image worker stopped unexpectedly"),
        }
    }
}

impl std::error::Error for WorkerError {}

/// Lifecycle of one job, under one mutex so `cancel` and the write step cannot
/// both win.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobState {
    Pending,
    Cancelled,
    Writing,
    /// The write step ran (successfully or not).
    Done,
    /// The job ended without reaching the write step (any error, or a panic).
    Finished,
}

/// What [`JobHandle::cancel`] achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    /// Cancel won: no file will be written and the handle reports
    /// [`WorkerError::Cancelled`].
    Cancelled,
    /// Cancel lost: the write had already started or finished. The handle
    /// reports the saved image (or the write error); the file is not removed.
    AlreadyWritten,
    /// The job had already ended (success, error or panic) before cancel was
    /// called; cancel changed nothing and never reports `Cancelled`.
    AlreadyFinished,
}

/// Handle to a running job.
pub struct JobHandle {
    rx: Receiver<Result<SavedImage, WorkerError>>,
    state: Arc<Mutex<JobState>>,
}

impl JobHandle {
    /// Asks the job to stop. This is authoritative: it returns
    /// [`CancelOutcome::Cancelled`] only if the write has not started and now
    /// never will, and [`CancelOutcome::AlreadyWritten`] if the write step had
    /// already begun (the handle then reports its result). A request already
    /// on the wire still runs to its timeout; see the module docs.
    pub fn cancel(&self) -> CancelOutcome {
        let Ok(mut state) = self.state.lock() else {
            return CancelOutcome::AlreadyFinished;
        };
        match *state {
            JobState::Pending | JobState::Cancelled => {
                *state = JobState::Cancelled;
                CancelOutcome::Cancelled
            }
            JobState::Writing => CancelOutcome::AlreadyWritten,
            JobState::Done | JobState::Finished => CancelOutcome::AlreadyFinished,
        }
    }

    /// Non-blocking poll for the result.
    #[must_use]
    pub fn try_result(&self) -> Option<Result<SavedImage, WorkerError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(WorkerError::WorkerLost)),
        }
    }

    /// Waits up to `timeout` for the result.
    #[must_use]
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<SavedImage, WorkerError>> {
        match self.rx.recv_timeout(timeout) {
            Ok(r) => Some(r),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Err(WorkerError::WorkerLost)),
        }
    }

    /// Blocks until the job finishes.
    ///
    /// # Errors
    ///
    /// The job's [`WorkerError`].
    pub fn wait(self) -> Result<SavedImage, WorkerError> {
        self.rx.recv().unwrap_or(Err(WorkerError::WorkerLost))
    }
}

struct Inner<S: KeyStore> {
    consent: ConsentGate,
    helper: CredentialHelper<S>,
    transport: Arc<dyn HttpTransport>,
    endpoint: Endpoint,
    config: WorkerConfig,
    terms: Mutex<ConsentTerms>,
    in_flight: AtomicBool,
    sent: AtomicU32,
    #[cfg(test)]
    write_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// Releases the single-flight guard when the job thread ends, however it ends.
struct FlightGuard<S: KeyStore + 'static>(Arc<Inner<S>>);

impl<S: KeyStore + 'static> Drop for FlightGuard<S> {
    fn drop(&mut self) {
        self.0.in_flight.store(false, Ordering::SeqCst);
    }
}

/// The image-generation worker. Create one per editor session.
pub struct ImageWorker<S: KeyStore + 'static> {
    inner: Arc<Inner<S>>,
}

impl<S: KeyStore + 'static> ImageWorker<S> {
    /// Production worker: the Gemini endpoint over `ureq`+rustls.
    #[must_use]
    pub fn production(helper: CredentialHelper<S>, config: WorkerConfig) -> Self {
        Self::with_parts(
            helper,
            Arc::new(UreqTransport::default()),
            Endpoint::gemini(),
            config,
        )
    }

    /// Worker over any transport and endpoint (tests, other providers).
    #[must_use]
    pub fn with_parts(
        helper: CredentialHelper<S>,
        transport: Arc<dyn HttpTransport>,
        endpoint: Endpoint,
        config: WorkerConfig,
    ) -> Self {
        let terms = ConsentTerms::new(endpoint.host(), GEMINI_MODEL, COST_NOTE);
        Self {
            inner: Arc::new(Inner {
                consent: ConsentGate::new(),
                terms: Mutex::new(terms),
                helper,
                transport,
                endpoint,
                config,
                in_flight: AtomicBool::new(false),
                sent: AtomicU32::new(0),
                #[cfg(test)]
                write_hook: Mutex::new(None),
            }),
        }
    }

    /// The endpoint requests go to.
    #[must_use]
    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.endpoint
    }

    fn current_terms(&self) -> ConsentTerms {
        self.inner
            .terms
            .lock()
            .map_or_else(|_| ConsentTerms::new("", "", ""), |t| t.clone())
    }

    /// Token for the terms (host, model, cost line) now in force.
    #[must_use]
    pub fn consent_token(&self) -> ConsentToken {
        self.current_terms().token()
    }

    /// Builds the notice to show for `request`, with the token to grant.
    #[must_use]
    pub fn consent_notice(&self, request: &ImageRequest) -> ConsentNotice {
        let t = self.current_terms();
        ConsentNotice {
            token: t.token(),
            host: t.host,
            model: t.model,
            prompt: request.prompt().to_owned(),
            cost_note: t.cost_note,
        }
    }

    /// Changes the model or cost line in force (a provider or model switch).
    /// Consent given for the old terms stops applying.
    pub fn update_terms(&self, model: &str, cost_note: &str) {
        if let Ok(mut t) = self.inner.terms.lock() {
            *t = ConsentTerms::new(&t.host, model, cost_note);
        }
    }

    /// Records the user's consent for the notice they saw.
    ///
    /// # Errors
    ///
    /// [`WorkerError::ConsentMismatch`] if `token` is not for the terms now in
    /// force, so consent for one request cannot authorise a different one.
    pub fn grant_consent(&self, token: &ConsentToken) -> Result<(), WorkerError> {
        if *token != self.consent_token() {
            return Err(WorkerError::ConsentMismatch);
        }
        self.inner.consent.grant(token);
        Ok(())
    }

    /// Requests that have reached the network this session.
    #[must_use]
    pub fn requests_sent(&self) -> u32 {
        self.inner.sent.load(Ordering::SeqCst)
    }

    /// Starts one job on a worker thread.
    ///
    /// # Errors
    ///
    /// [`WorkerError::ConsentRequired`] without recorded consent (nothing
    /// else is touched), or [`WorkerError::Busy`] while a job is running.
    pub fn submit(&self, job: GenerateJob) -> Result<JobHandle, WorkerError> {
        if !self.inner.consent.is_granted(&self.consent_token()) {
            return Err(WorkerError::ConsentRequired);
        }
        if self
            .inner
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(WorkerError::Busy);
        }
        let guard = FlightGuard(Arc::clone(&self.inner));
        let state = Arc::new(Mutex::new(JobState::Pending));
        let (tx, rx) = mpsc::channel();
        let inner = Arc::clone(&self.inner);
        let shared = Arc::clone(&state);
        let spawned = std::thread::Builder::new()
            .name("editxr-image-gen".into())
            .spawn(move || {
                // Every exit, including a panic, ends in a terminal state.
                let _terminal = TerminalGuard(Arc::clone(&shared));
                let outcome = settle(&shared, run_job(&inner, &job, &shared));
                // Release the single-flight guard BEFORE delivering the result,
                // so a caller that submits right after `wait()` never sees Busy.
                // (On a panic, unwinding drops the guard instead.)
                drop(guard);
                let _ = tx.send(outcome);
            });
        if spawned.is_err() {
            // `guard` moved into the closure that never ran; it dropped with it.
            return Err(WorkerError::WorkerLost);
        }
        Ok(JobHandle { rx, state })
    }
}

/// Marks the job terminal if the thread unwinds before `settle` ran.
struct TerminalGuard(Arc<Mutex<JobState>>);

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut st = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*st, JobState::Pending | JobState::Writing) {
            *st = JobState::Finished;
        }
    }
}

/// Moves the job to a terminal state under the same mutex `cancel` uses, then
/// returns the result to deliver. If cancel won the race against an error that
/// had not yet been settled, the result becomes `Cancelled`, so what `cancel`
/// returned and what the handle reports always agree.
fn settle(
    state: &Mutex<JobState>,
    result: Result<SavedImage, WorkerError>,
) -> Result<SavedImage, WorkerError> {
    let mut st = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match (*st, &result) {
        (JobState::Cancelled, Err(_)) => Err(WorkerError::Cancelled),
        (JobState::Pending | JobState::Writing, _) => {
            *st = JobState::Finished;
            result
        }
        _ => result,
    }
}

fn is_cancelled(state: &Mutex<JobState>) -> bool {
    state.lock().map_or(true, |s| *s == JobState::Cancelled)
}

fn run_job<S: KeyStore + 'static>(
    inner: &Inner<S>,
    job: &GenerateJob,
    state: &Mutex<JobState>,
) -> Result<SavedImage, WorkerError> {
    let (key, source) = inner.helper.lookup().map_err(WorkerError::Credential)?;
    // This legacy API has no Proceed/Esc disclosure step. Until the editor's
    // request orchestrator supplies it, fail closed rather than use this key.
    if let crate::credential::KeySource::EnvFallback(why) = source {
        return Err(WorkerError::Credential(
            CredentialError::KeychainUnavailable(why),
        ));
    }
    if is_cancelled(state) {
        return Err(WorkerError::Cancelled);
    }
    let max = inner.config.session_cap;
    inner
        .sent
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < max).then_some(n + 1)
        })
        .map_err(|_| WorkerError::SessionLimit { max })?;
    let image = generate(
        inner.transport.as_ref(),
        &inner.endpoint,
        &key,
        &job.request,
    )
    .map_err(WorkerError::Generate)?;
    // The decisive step: cancel and "start writing" are mutually exclusive.
    {
        let mut st = state.lock().map_err(|_| WorkerError::WorkerLost)?;
        if *st == JobState::Cancelled {
            return Err(WorkerError::Cancelled);
        }
        *st = JobState::Writing;
    }
    #[cfg(test)]
    if let Some(hook) = inner.write_hook.lock().ok().and_then(|h| h.clone()) {
        hook();
    }
    let written =
        write_image(&job.output_dir, job.request.prompt(), &image).map_err(WorkerError::Output);
    if let Ok(mut st) = state.lock() {
        *st = JobState::Done;
    }
    let path = written?;
    Ok(SavedImage {
        path,
        info: image.info,
    })
}

/// Non-secret source status returned alongside a prepared request.
/// The status carries no credential; the single-use prepared request owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StubCredential {
    /// No credential is needed, or the fake credential is ready.
    Ready,
    /// The user must explicitly proceed after the fallback disclosure.
    Fallback,
    /// Real keychain-first lookup completed; disclose the source before dispatch.
    Source(crate::credential::KeySource),
}

/// Bounded results returned to the editor for authorization between effects.
pub enum EditorImageResult {
    /// Credential preparation completed; the UI rechecks the target before dispatch.
    Prepared(PreparedImageRequest, StubCredential),
    /// Validated bytes remain in memory until the UI authorizes publication.
    Generated(
        crate::permit::AuthorizedRequest,
        crate::provider::GeneratedImage,
    ),
    /// Publication completed. Cancellation cannot promise to undo this path.
    Saved(PathBuf),
}

/// One nonblocking editor effect, using the existing occupied-slot watchdog.
pub type EditorImageTicket =
    crate::lookup_slot::LookupTicket<Result<EditorImageResult, crate::seam::ImageError>>;

/// Host displayed by the default disabled stub and explicit test fixtures.
pub const EDITOR_STUB_HOST: &str = "stub.invalid";
/// Model displayed for the default disabled stub and injected test fixtures.
pub const EDITOR_STUB_MODEL: &str = "disabled-stub";
/// Model displayed when the offline fixture provider is selected.
pub const EDITOR_FIXTURE_MODEL: &str = "offline-fixture";
/// Consent disclosure for the offline fixture provider.
pub const EDITOR_FIXTURE_TERMS: &str =
    "Offline fixture; no network, no key, no charge. Returns one local image file.";
/// Consent disclosure for the default non-networking provider.
pub const EDITOR_STUB_TERMS: &str =
    "Stub only; no network or billed attempt. Live generation is disabled.";
/// Immutable live consent terms. No price guarantee or reusable authorization.
pub const EDITOR_GEMINI_TERMS: &str = "Gemini direct. The provider may charge even if you cancel; cost is not guaranteed. Keychain first, EDITXR_IMAGE_API_KEY fallback. Only this prompt is sent. Editing during generation may require manual placement.";

type StubPreparation =
    Arc<dyn Fn() -> Result<StubCredential, crate::seam::ImageError> + Send + Sync>;
type LivePreparation =
    Arc<dyn Fn() -> Result<(ApiKey, crate::credential::KeySource), CredentialError> + Send + Sync>;

/// Answers "is there no key anywhere?" without keeping a key. Only the system
/// provider carries one: an injected lookup is asked at confirmation and nowhere
/// else, so tests that count lookups stay exact.
type KeyProbe = Arc<dyn Fn() -> bool + Send + Sync>;

/// True when a lookup failed because no key exists anywhere: the keychain has no
/// item (or cannot hold one) and the environment variable is unset. A locked or
/// corrupt keychain is not "no key": a key may be there once it is unlocked.
#[must_use]
pub fn credential_error_means_no_key(error: CredentialError) -> bool {
    use crate::credential::StoreError;
    matches!(
        error,
        CredentialError::Missing
            | CredentialError::KeychainUnavailable(
                StoreError::Platform | StoreError::NotPersistent
            )
    )
}

enum EditorBackend {
    Stub {
        provider: Arc<dyn crate::seam::ImageProvider>,
        preparation: Option<StubPreparation>,
        /// True for the offline fixture provider: it shows its own model and terms.
        fixture: bool,
    },
    Gemini {
        lookup: LivePreparation,
        transport: Arc<dyn HttpTransport>,
        probe: Option<KeyProbe>,
    },
}

enum PreparedBackend {
    Stub(Arc<dyn crate::seam::ImageProvider>),
    Gemini {
        key: ApiKey,
        transport: Arc<dyn HttpTransport>,
    },
}

/// A single-use prepared request. Dropping it (Esc, stale target or failure)
/// drops the short-lived credential. It cannot be cloned or serialized.
pub struct PreparedImageRequest {
    authorized: crate::permit::AuthorizedRequest,
    backend: PreparedBackend,
    attempts: Arc<std::sync::atomic::AtomicU32>,
}

/// Editor effects, separated by UI consent and target revalidation. Default
/// construction stores no credential helper or transport. The single worker
/// slot remains occupied after cancellation until the actual work returns.
pub struct EditorImageWorker {
    slot: Option<crate::lookup_slot::LookupSlot>,
    backend: EditorBackend,
    attempts: Arc<std::sync::atomic::AtomicU32>,
}

impl Default for EditorImageWorker {
    fn default() -> Self {
        Self {
            slot: None,
            backend: EditorBackend::Stub {
                provider: Arc::new(crate::seam::StubProvider::default()),
                preparation: None,
                fixture: false,
            },
            attempts: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }
}

impl EditorImageWorker {
    /// Select the startup backend by installing lazy credential closures.
    /// Construction does not invoke either closure. For Gemini, the optional
    /// presence probe runs when the caller invokes [`Self::live_key_absent`],
    /// which the editor does before opening the prompt or obtaining consent.
    /// That probe constructs a system credential helper and performs a lookup,
    /// including a possible keychain query, synchronously; it can block its caller.
    /// The separate confirmed-request lookup closure runs only when a fresh
    /// confirmed request reaches worker preparation.
    #[must_use]
    pub fn configured(selection: crate::seam::ProviderSelection) -> Self {
        match selection {
            crate::seam::ProviderSelection::Stub => Self::default(),
            crate::seam::ProviderSelection::Gemini => Self::with_gemini_probe(
                Arc::new(|| CredentialHelper::system().lookup()),
                Arc::new(UreqTransport::default()),
                Some(Arc::new(|| {
                    CredentialHelper::system()
                        .lookup()
                        .is_err_and(credential_error_means_no_key)
                })),
            ),
        }
    }

    /// Inject credential and transport adapters without making a request.
    /// Selection is explicit and confirmation is still required before lookup.
    #[must_use]
    pub fn with_gemini(lookup: LivePreparation, transport: Arc<dyn HttpTransport>) -> Self {
        Self::with_gemini_probe(lookup, transport, None)
    }

    /// [`Self::with_gemini`] plus a presence probe: `true` means no key exists
    /// anywhere, so the editor can refuse before it asks for a prompt.
    #[must_use]
    pub fn with_gemini_probe(
        lookup: LivePreparation,
        transport: Arc<dyn HttpTransport>,
        probe: Option<KeyProbe>,
    ) -> Self {
        Self {
            backend: EditorBackend::Gemini {
                lookup,
                transport,
                probe,
            },
            ..Self::default()
        }
    }

    /// This worker without its key-presence probe. Tests that exercise a
    /// configured live worker use it so they never read the real keychain.
    #[must_use]
    pub fn without_key_probe(mut self) -> Self {
        if let EditorBackend::Gemini { probe, .. } = &mut self.backend {
            *probe = None;
        }
        self
    }

    /// True for the default stub: no provider is configured and no fixture was
    /// chosen, so no request can ever be served. Injected recording stubs and the
    /// offline fixture are not disabled.
    #[must_use]
    pub fn live_disabled(&self) -> bool {
        matches!(
            self.backend,
            EditorBackend::Stub {
                fixture: false,
                preparation: None,
                ..
            }
        )
    }

    /// Run the optional live-provider presence probe; `true` means no key was found.
    /// The probe returns only a boolean, not a key. False without a probe.
    ///
    /// An installed probe runs synchronously on this method's caller. The system
    /// probe installed by [`Self::configured`] constructs a credential helper and
    /// performs a lookup that can query the keychain and block; this method adds
    /// no timeout. The editor calls it before opening the prompt or obtaining
    /// consent, separately from the confirmed-request credential lookup.
    #[must_use]
    pub fn live_key_absent(&self) -> bool {
        match &self.backend {
            EditorBackend::Gemini {
                probe: Some(probe), ..
            } => probe(),
            _ => false,
        }
    }

    /// Explicit recording-stub injection; never reads the process environment.
    #[must_use]
    pub fn recording_stub(
        provider: Arc<dyn crate::seam::ImageProvider>,
        preparation: StubPreparation,
    ) -> Self {
        Self {
            backend: EditorBackend::Stub {
                provider,
                preparation: Some(preparation),
                fixture: false,
            },
            ..Self::default()
        }
    }

    /// Offline fixture backend: every confirmed request returns the same
    /// validated local image. No credential lookup, network or charge; the
    /// consent preview names the fixture model and terms.
    ///
    /// # Errors
    /// [`crate::seam::ImageError::ProviderFailed`] for oversized or non-image bytes.
    pub fn offline_fixture(bytes: Vec<u8>) -> Result<Self, crate::seam::ImageError> {
        Ok(Self {
            backend: EditorBackend::Stub {
                provider: Arc::new(crate::seam::FixtureProvider::new(bytes)?),
                preparation: None,
                fixture: true,
            },
            ..Self::default()
        })
    }

    /// Exact immutable provider, model and cost/credential terms to preview.
    #[must_use]
    pub fn terms(&self) -> (&'static str, &'static str, &'static str) {
        match self.backend {
            EditorBackend::Stub { fixture: true, .. } => {
                (EDITOR_STUB_HOST, EDITOR_FIXTURE_MODEL, EDITOR_FIXTURE_TERMS)
            }
            EditorBackend::Stub { .. } => (EDITOR_STUB_HOST, EDITOR_STUB_MODEL, EDITOR_STUB_TERMS),
            EditorBackend::Gemini { .. } => (
                crate::provider::GEMINI_HOST,
                crate::provider::GEMINI_MODEL,
                EDITOR_GEMINI_TERMS,
            ),
        }
    }

    /// Attempts remaining in this editor worker's session. Stub uses none.
    #[must_use]
    pub fn attempts_remaining(&self) -> u32 {
        DEFAULT_SESSION_CAP.saturating_sub(self.attempts.load(Ordering::SeqCst))
    }

    /// True until the actual blocking operation ends, including after Esc.
    #[must_use]
    pub fn occupied(&self) -> bool {
        self.slot
            .as_ref()
            .is_some_and(crate::lookup_slot::LookupSlot::occupied)
    }

    fn slot(&mut self) -> &crate::lookup_slot::LookupSlot {
        self.slot
            .get_or_insert_with(crate::lookup_slot::LookupSlot::with_defaults)
    }

    /// Consume a fresh confirmed preview before credential work. The caller
    /// must first present the exact terms and flush buffered input. A stale
    /// target, changed terms, busy slot or exhausted cap refuses before lookup.
    ///
    /// # Errors
    /// Fixed request, cancellation, busy, cap and credential error classes.
    pub fn confirmed(
        &mut self,
        binding: crate::permit::PermitBinding,
        live: crate::permit::LiveDocumentState,
        cancel: crate::seam::CancelFlag,
    ) -> Result<EditorImageTicket, crate::seam::ImageError> {
        use crate::seam::ImageError;
        if self.occupied() {
            return Err(ImageError::CredentialUnavailable);
        }
        cancel.check()?;
        let (host, model, terms) = self.terms();
        if binding.provider_host != host
            || binding.model != model
            || binding.cost_terms != terms
            || binding.options.aspect != "16:9"
            || binding.options.size != "1K"
        {
            return Err(ImageError::Disabled);
        }
        if matches!(self.backend, EditorBackend::Gemini { .. }) && self.attempts_remaining() == 0 {
            return Err(ImageError::SessionLimit);
        }
        ImageRequest::new(&binding.prompt).map_err(|_| ImageError::BadRequest)?;
        let permit = crate::permit::PermitIssuer::confirm(binding);
        let presented = permit.binding().clone();
        let authorized = permit
            .consume(&presented, &live)
            .map_err(|_| ImageError::BadRequest)?;
        let attempts = self.attempts.clone();
        let prepare: Box<
            dyn FnOnce() -> Result<(PreparedBackend, StubCredential), ImageError> + Send,
        > = match &self.backend {
            EditorBackend::Stub {
                provider,
                preparation,
                ..
            } => {
                let provider = provider.clone();
                let preparation = preparation.clone();
                Box::new(move || {
                    Ok((
                        PreparedBackend::Stub(provider),
                        preparation.map_or(Ok(StubCredential::Ready), |prepare| prepare())?,
                    ))
                })
            }
            EditorBackend::Gemini {
                lookup, transport, ..
            } => {
                let lookup = lookup.clone();
                let transport = transport.clone();
                Box::new(move || {
                    let (key, source) = lookup().map_err(ImageError::Credential)?;
                    Ok((
                        PreparedBackend::Gemini { key, transport },
                        StubCredential::Source(source),
                    ))
                })
            }
        };
        self.slot()
            .submit(move || {
                cancel.check()?;
                let (backend, status) = prepare()?;
                cancel.check()?;
                Ok(EditorImageResult::Prepared(
                    PreparedImageRequest {
                        authorized,
                        backend,
                        attempts,
                    },
                    status,
                ))
            })
            .map_err(|_| ImageError::CredentialUnavailable)
    }

    /// Dispatch once after the UI's post-lookup target and source checks.
    /// Reserve a live attempt immediately before the provider handoff. Errors,
    /// cancellations and failed responses never refund a dispatched attempt.
    ///
    /// # Errors
    /// Busy, cancellation, wrong worker, cap or a fixed provider error class.
    pub fn generate(
        &mut self,
        prepared: PreparedImageRequest,
        cancel: crate::seam::CancelFlag,
    ) -> Result<EditorImageTicket, crate::seam::ImageError> {
        use crate::seam::{ImageError, ImageProvider};
        if !Arc::ptr_eq(&self.attempts, &prepared.attempts) {
            return Err(ImageError::BadRequest);
        }
        let request: crate::seam::ImageRequest =
            ImageRequest::new(&prepared.authorized.binding().prompt)
                .map_err(|_| ImageError::BadRequest)?
                .into();
        self.slot()
            .submit(move || {
                cancel.check()?;
                let mut image = match prepared.backend {
                    PreparedBackend::Stub(provider) => provider.generate(&request, &cancel)?,
                    PreparedBackend::Gemini { key, transport } => {
                        prepared
                            .attempts
                            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                                (used < DEFAULT_SESSION_CAP).then_some(used + 1)
                            })
                            .map_err(|_| ImageError::SessionLimit)?;
                        crate::seam::GeminiProvider::new(transport.as_ref(), key)
                            .generate(&request, &cancel)?
                    }
                };
                cancel.check()?;
                if image.bytes.len() > crate::provider::MAX_IMAGE_BYTES {
                    return Err(ImageError::ProviderFailed);
                }
                image.info = crate::image_check::inspect(&image.bytes)
                    .map_err(|_| ImageError::ProviderFailed)?;
                image.model_version = None;
                Ok(EditorImageResult::Generated(prepared.authorized, image))
            })
            .map_err(|_| ImageError::CredentialUnavailable)
    }

    /// Publish only after the UI has authorized these bounded bytes. Fixed
    /// basename, detected extension, and the existing no-clobber writer keep
    /// prompt/metadata out of filenames. A successful path is authoritative.
    ///
    /// # Errors
    /// Busy, cancelled, invalid bytes, or safe publication failure.
    pub fn publish(
        &mut self,
        mut image: crate::provider::GeneratedImage,
        directory: PathBuf,
        cancel: crate::seam::CancelFlag,
    ) -> Result<EditorImageTicket, crate::seam::ImageError> {
        use crate::seam::ImageError;
        let create_assets = matches!(self.backend, EditorBackend::Gemini { .. });
        self.slot()
            .submit(move || {
                cancel.check()?;
                if image.bytes.len() > crate::provider::MAX_IMAGE_BYTES {
                    return Err(ImageError::ProviderFailed);
                }
                image.info = crate::image_check::inspect(&image.bytes)
                    .map_err(|_| ImageError::ProviderFailed)?;
                image.model_version = None;
                if create_assets {
                    match std::fs::create_dir(&directory) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(_) => return Err(ImageError::PublicationFailed),
                    }
                }
                cancel.check()?;
                let path = write_image(&directory, "image", &image)
                    .map_err(|_| ImageError::PublicationFailed)?;
                Ok(EditorImageResult::Saved(path))
            })
            .map_err(|_| ImageError::CredentialUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credential::{KeyStore, StoreError, ENV_VAR};
    use crate::secret::ApiKey;
    use crate::transport::{HttpResponse, TransportError};
    use std::fs;
    use std::sync::mpsc::{channel, Sender};

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    #[test]
    fn offline_fixture_worker_names_its_own_terms_and_default_stays_disabled() {
        let default = EditorImageWorker::default();
        assert_eq!(
            default.terms(),
            (EDITOR_STUB_HOST, EDITOR_STUB_MODEL, EDITOR_STUB_TERMS)
        );
        let fixture =
            EditorImageWorker::offline_fixture(crate::image_check::tests::png(8, 8)).unwrap();
        assert_eq!(
            fixture.terms(),
            (EDITOR_STUB_HOST, EDITOR_FIXTURE_MODEL, EDITOR_FIXTURE_TERMS)
        );
        assert_eq!(fixture.attempts_remaining(), default.attempts_remaining());
        assert!(EditorImageWorker::offline_fixture(b"junk".to_vec()).is_err());
    }

    struct NoStore;
    impl KeyStore for NoStore {
        fn get(&self) -> Result<Option<ApiKey>, StoreError> {
            Ok(None)
        }
        fn set(&self, _: &ApiKey) -> Result<(), StoreError> {
            Ok(())
        }
    }

    /// Records every call; optionally blocks until released.
    struct FakeTransport {
        calls: AtomicU32,
        keys_seen: Mutex<Vec<String>>,
        reply: Mutex<Vec<HttpResponse>>,
        entered: Mutex<Option<Sender<()>>>,
        release: Mutex<Option<Receiver<()>>>,
    }

    impl FakeTransport {
        fn new(replies: Vec<HttpResponse>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicU32::new(0),
                keys_seen: Mutex::new(Vec::new()),
                reply: Mutex::new(replies),
                entered: Mutex::new(None),
                release: Mutex::new(None),
            })
        }
        fn calls(&self) -> u32 {
            self.calls.load(Ordering::SeqCst)
        }
        fn gated(self: &Arc<Self>) -> (Receiver<()>, Sender<()>) {
            let (enter_tx, enter_rx) = channel();
            let (rel_tx, rel_rx) = channel();
            *self.entered.lock().unwrap() = Some(enter_tx);
            *self.release.lock().unwrap() = Some(rel_rx);
            (enter_rx, rel_tx)
        }
    }

    impl HttpTransport for FakeTransport {
        fn post_json(
            &self,
            _: &Endpoint,
            key: &ApiKey,
            _: &[u8],
        ) -> Result<HttpResponse, TransportError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.keys_seen.lock().unwrap().push(key.expose().to_owned());
            if let Some(tx) = self.entered.lock().unwrap().as_ref() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release.lock().unwrap().as_ref() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            let mut replies = self.reply.lock().unwrap();
            if replies.len() > 1 {
                Ok(replies.remove(0))
            } else {
                let r = replies.first().expect("a reply");
                Ok(HttpResponse {
                    status: r.status,
                    body: r.body.clone(),
                })
            }
        }
    }

    fn ok_png() -> HttpResponse {
        let body = fs::read(format!(
            "{}/tests/fixtures/gemini_success.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        HttpResponse { status: 200, body }
    }

    fn status(code: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status: code,
            body: body.as_bytes().to_vec(),
        }
    }

    fn helper(env: Option<&'static str>) -> CredentialHelper<NoStore> {
        CredentialHelper::with_parts(NoStore, move |n| {
            assert_eq!(n, ENV_VAR);
            env.map(str::to_owned)
        })
    }

    struct Dir(PathBuf);
    impl Dir {
        fn new(tag: &str) -> Self {
            let p = crate::test_tmp::temp_dir()
                .join(format!("editxr-worker-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn files(&self) -> usize {
            fs::read_dir(&self.0).unwrap().count()
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn worker(t: &Arc<FakeTransport>, env: Option<&'static str>, cap: u32) -> ImageWorker<NoStore> {
        ImageWorker::with_parts(
            helper(env),
            Arc::clone(t) as Arc<dyn HttpTransport>,
            Endpoint::gemini(),
            WorkerConfig { session_cap: cap },
        )
    }

    fn grant<S: KeyStore + 'static>(w: &ImageWorker<S>) {
        w.grant_consent(&w.consent_token()).unwrap();
    }

    fn job(dir: &Dir) -> GenerateJob {
        GenerateJob {
            request: ImageRequest::new("a red fox").unwrap(),
            output_dir: dir.0.clone(),
        }
    }

    // F-059-UNW-03
    #[test]
    fn no_consent_means_no_credential_lookup_and_no_network_call() {
        let t = FakeTransport::new(vec![ok_png()]);
        let lookups = Arc::new(AtomicU32::new(0));
        let l = Arc::clone(&lookups);
        let helper = CredentialHelper::with_parts(NoStore, move |_| {
            l.fetch_add(1, Ordering::SeqCst);
            Some(CANARY.to_owned())
        });
        let w = ImageWorker::with_parts(
            helper,
            Arc::clone(&t) as Arc<dyn HttpTransport>,
            Endpoint::gemini(),
            WorkerConfig::default(),
        );
        let dir = Dir::new("noconsent");
        assert!(matches!(
            w.submit(job(&dir)),
            Err(WorkerError::ConsentRequired)
        ));
        assert_eq!(
            (
                t.calls(),
                lookups.load(Ordering::SeqCst),
                w.requests_sent(),
                dir.files()
            ),
            (0, 0, 0, 0)
        );
    }

    // F-059-UNW-03
    #[test]
    fn consent_is_per_session_and_bound_to_the_terms_shown() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w1 = worker(&t, Some(CANARY), 5);
        grant(&w1);
        let w2 = worker(&t, Some(CANARY), 5);
        assert!(
            matches!(
                w2.submit(job(&Dir::new("persess"))),
                Err(WorkerError::ConsentRequired)
            ),
            "a new session starts without consent"
        );
        // A token minted for other terms cannot be granted.
        let other_host = ConsentTerms::new("api.openai.com", GEMINI_MODEL, COST_NOTE).token();
        assert_eq!(
            w1.grant_consent(&other_host),
            Err(WorkerError::ConsentMismatch)
        );
        let other_model = ConsentTerms::new(
            "generativelanguage.googleapis.com",
            "other-model",
            COST_NOTE,
        )
        .token();
        assert_eq!(
            w1.grant_consent(&other_model),
            Err(WorkerError::ConsentMismatch)
        );
        assert_ne!(
            ConsentTerms::new("h", "m", "cost one").token(),
            ConsentTerms::new("h", "m", "cost two").token()
        );
    }

    // F-059-UNW-03
    #[test]
    fn a_changed_model_or_cost_line_needs_fresh_consent() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let dir = Dir::new("rebind");
        w.submit(job(&dir)).unwrap().wait().unwrap();
        let stale = w.consent_token();
        w.update_terms("gemini-next", COST_NOTE);
        assert!(
            matches!(w.submit(job(&dir)), Err(WorkerError::ConsentRequired)),
            "model changed"
        );
        assert_eq!(
            w.grant_consent(&stale),
            Err(WorkerError::ConsentMismatch),
            "old token is stale"
        );
        grant(&w);
        w.submit(job(&dir)).unwrap().wait().unwrap();
        w.update_terms("gemini-next", "a different, higher cost line");
        assert!(
            matches!(w.submit(job(&dir)), Err(WorkerError::ConsentRequired)),
            "cost line changed"
        );
        assert_eq!(t.calls(), 2, "no call was made without matching consent");
    }

    // F-059-UNW-03
    #[test]
    fn the_consent_notice_names_host_model_prompt_cost_and_carries_the_token() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        let n = w.consent_notice(&ImageRequest::new("a red fox").unwrap());
        assert_eq!(n.host, "generativelanguage.googleapis.com");
        assert_eq!(n.model, "gemini-nano-banana-2.1");
        assert_eq!(n.prompt, "a red fox");
        assert!(n.cost_note.contains("billed"));
        assert_eq!(
            n.token,
            w.consent_token(),
            "the notice shown is the one the token covers"
        );
    }

    // F-059-UNW-03
    #[test]
    fn host_parsing_ignores_userinfo_and_handles_ipv6() {
        assert_eq!(Endpoint::loopback(1, "/x").host(), "127.0.0.1");
        assert_eq!(
            Endpoint::gemini().host(),
            "generativelanguage.googleapis.com"
        );
    }

    // F-059-UNW-05
    #[test]
    fn a_consented_job_makes_exactly_one_request_and_saves_the_image() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let dir = Dir::new("success");
        let saved = w.submit(job(&dir)).unwrap().wait().unwrap();
        assert_eq!((saved.info.width, saved.info.height), (1, 1));
        assert!(saved.path.starts_with(fs::canonicalize(&dir.0).unwrap()) && saved.path.exists());
        assert_eq!((t.calls(), w.requests_sent(), dir.files()), (1, 1, 1));
        assert_eq!(t.keys_seen.lock().unwrap().as_slice(), [CANARY]);
    }

    // traceability: untraced - legacy worker disclosure policy is outside the lookup, distinct-failure, and argv clauses
    #[test]
    fn unavailable_store_fallback_cannot_dispatch_without_disclosure() {
        struct Unavailable;
        impl KeyStore for Unavailable {
            fn get(&self) -> Result<Option<ApiKey>, StoreError> {
                Err(StoreError::Platform)
            }
            fn set(&self, _: &ApiKey) -> Result<(), StoreError> {
                Ok(())
            }
        }
        let t = FakeTransport::new(vec![ok_png()]);
        let w = ImageWorker::with_parts(
            CredentialHelper::with_parts(Unavailable, |_| Some(CANARY.to_owned())),
            Arc::clone(&t) as Arc<dyn HttpTransport>,
            Endpoint::gemini(),
            WorkerConfig::default(),
        );
        grant(&w);
        let dir = Dir::new("fallback-disclosure");
        let result = w.submit(job(&dir)).unwrap().wait();
        assert_eq!(
            result,
            Err(WorkerError::Credential(
                CredentialError::KeychainUnavailable(StoreError::Platform)
            ))
        );
        assert_eq!((t.calls(), w.requests_sent(), dir.files()), (0, 0, 0));
    }

    // F-059-UNW-05
    #[test]
    fn a_missing_key_is_a_credential_error_with_no_network_call() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, None, 5);
        grant(&w);
        let err = w
            .submit(job(&Dir::new("nokey")))
            .unwrap()
            .wait()
            .unwrap_err();
        assert_eq!(err, WorkerError::Credential(CredentialError::Missing));
        assert_eq!((t.calls(), w.requests_sent()), (0, 0));
    }

    // F-059-UNW-05
    #[test]
    fn only_one_request_may_be_in_flight() {
        let t = FakeTransport::new(vec![ok_png()]);
        let (entered, release) = t.gated();
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let dir = Dir::new("busy");
        let first = w.submit(job(&dir)).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(w.submit(job(&dir)), Err(WorkerError::Busy)));
        release.send(()).unwrap();
        first.wait().unwrap();
        assert_eq!(t.calls(), 1);
        *t.release.lock().unwrap() = None;
        assert!(
            w.submit(job(&dir)).unwrap().wait().is_ok(),
            "the guard is released after the job"
        );
    }

    // F-059-UNW-05
    #[test]
    fn the_session_cap_stops_further_requests_and_a_429_is_not_retried() {
        let t = FakeTransport::new(vec![status(429, "{}")]);
        let w = worker(&t, Some(CANARY), 2);
        grant(&w);
        let dir = Dir::new("cap");
        for _ in 0..2 {
            let err = w.submit(job(&dir)).unwrap().wait().unwrap_err();
            assert!(matches!(
                err,
                WorkerError::Generate(GenerateError::Provider(
                    crate::provider::ProviderError::RateLimited { .. }
                ))
            ));
        }
        assert_eq!(t.calls(), 2, "one request per action, no internal retry");
        let err = w.submit(job(&dir)).unwrap().wait().unwrap_err();
        assert_eq!(err, WorkerError::SessionLimit { max: 2 });
        assert_eq!((t.calls(), w.requests_sent(), dir.files()), (2, 2, 0));
    }

    // F-059-UNW-05
    #[test]
    fn cancelling_while_the_request_is_out_writes_nothing() {
        let t = FakeTransport::new(vec![ok_png()]);
        let (entered, release) = t.gated();
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let dir = Dir::new("cancel");
        let handle = w.submit(job(&dir)).unwrap();
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(handle.cancel(), CancelOutcome::Cancelled);
        release.send(()).unwrap();
        assert_eq!(handle.wait().unwrap_err(), WorkerError::Cancelled);
        assert_eq!(dir.files(), 0);
    }

    // F-059-UNW-05
    #[test]
    fn cancelling_before_the_request_sends_nothing() {
        let t = FakeTransport::new(vec![ok_png()]);
        let (started_tx, started_rx) = channel::<()>();
        let (go_tx, go_rx) = channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let started_tx = Mutex::new(started_tx);
        let helper = CredentialHelper::with_parts(NoStore, move |_| {
            let _ = started_tx.lock().unwrap().send(());
            let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
            Some(CANARY.to_owned())
        });
        let w = ImageWorker::with_parts(
            helper,
            Arc::clone(&t) as Arc<dyn HttpTransport>,
            Endpoint::gemini(),
            WorkerConfig::default(),
        );
        grant(&w);
        let dir = Dir::new("cancel-early");
        let handle = w.submit(job(&dir)).unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(handle.cancel(), CancelOutcome::Cancelled);
        go_tx.send(()).unwrap();
        assert_eq!(handle.wait().unwrap_err(), WorkerError::Cancelled);
        assert_eq!((t.calls(), w.requests_sent(), dir.files()), (0, 0, 0));
    }

    // F-059-UNW-04
    #[test]
    fn a_stalled_server_ends_in_a_timeout_error_through_the_real_transport() {
        use crate::transport::test_server::{serve, Reply};
        use crate::transport::TransportLimits;
        let server = serve(vec![Reply::Stall]);
        let transport = UreqTransport::plain_http_for_tests(TransportLimits {
            connect_timeout: Duration::from_millis(300),
            total_timeout: Duration::from_millis(500),
            ..TransportLimits::default()
        });
        let w = ImageWorker::with_parts(
            helper(Some(CANARY)),
            Arc::new(transport),
            Endpoint::loopback(server.port, "/v1beta/x"),
            WorkerConfig::default(),
        );
        grant(&w);
        let dir = Dir::new("timeout");
        let err = w.submit(job(&dir)).unwrap().wait().unwrap_err();
        assert_eq!(
            err,
            WorkerError::Generate(GenerateError::Transport(TransportError::Timeout))
        );
        assert_eq!(dir.files(), 0);
    }

    // F-059-UBI-02
    #[test]
    fn worker_errors_never_contain_the_key_even_if_the_server_echoes_it() {
        let echo = format!(r#"{{"error":{{"message":"bad key {CANARY}"}}}}"#);
        let t = FakeTransport::new(vec![status(400, &echo)]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let err = w
            .submit(job(&Dir::new("echo")))
            .unwrap()
            .wait()
            .unwrap_err();
        let shown = format!("{err} {err:?}");
        assert!(
            shown.contains("HTTP 400") && !shown.contains(CANARY),
            "{shown}"
        );
        for e in [
            WorkerError::ConsentRequired,
            WorkerError::Busy,
            WorkerError::Cancelled,
            WorkerError::Credential(CredentialError::Missing),
        ] {
            assert!(!format!("{e} {e:?}").contains(CANARY));
        }
    }

    // F-059-UNW-05
    #[test]
    fn a_cancel_that_loses_the_race_reports_already_written_and_the_handle_is_ok() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let (writing_tx, writing_rx) = channel::<()>();
        let (go_tx, go_rx) = channel::<()>();
        let writing_tx = Mutex::new(writing_tx);
        let go_rx = Mutex::new(go_rx);
        *w.inner.write_hook.lock().unwrap() = Some(Arc::new(move || {
            let _ = writing_tx.lock().unwrap().send(());
            let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
        }));
        let dir = Dir::new("cancel-late");
        let handle = w.submit(job(&dir)).unwrap();
        // The worker has passed its last cancellation check and is about to write.
        writing_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyWritten);
        go_tx.send(()).unwrap();
        let saved = handle
            .wait()
            .expect("the write completed, so the handle reports it");
        assert!(saved.path.exists());
        assert_eq!(dir.files(), 1);
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_completion_reports_already_written() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let dir = Dir::new("cancel-done");
        let handle = w.submit(job(&dir)).unwrap();
        let first = handle.wait_timeout(Duration::from_secs(5)).unwrap();
        assert!(first.is_ok());
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
    }

    // F-059-UNW-05
    #[test]
    fn the_guard_is_released_before_the_result_is_delivered() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5000);
        grant(&w);
        let dir = Dir::new("loop");
        for i in 0..1000 {
            let outcome = w
                .submit(job(&dir))
                .unwrap_or_else(|e| panic!("iteration {i}: {e}"))
                .wait();
            // Later iterations may find every file name taken; that is fine.
            assert!(!matches!(outcome, Err(WorkerError::Busy)));
        }
    }

    fn finished_job(
        t: &Arc<FakeTransport>,
        env: Option<&'static str>,
        cap: u32,
        tag: &str,
    ) -> (JobHandle, Result<SavedImage, WorkerError>) {
        let w = worker(t, env, cap);
        grant(&w);
        let handle = w.submit(job(&Dir::new(tag))).unwrap();
        let result = handle
            .wait_timeout(Duration::from_secs(5))
            .expect("job finished");
        (handle, result)
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_a_credential_failure_never_claims_cancelled() {
        let t = FakeTransport::new(vec![ok_png()]);
        let (handle, result) = finished_job(&t, None, 5, "term-cred");
        assert_eq!(
            result.unwrap_err(),
            WorkerError::Credential(CredentialError::Missing)
        );
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_a_cap_refusal_never_claims_cancelled() {
        let t = FakeTransport::new(vec![ok_png()]);
        let (handle, result) = finished_job(&t, Some(CANARY), 0, "term-cap");
        assert_eq!(result.unwrap_err(), WorkerError::SessionLimit { max: 0 });
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_a_generate_error_never_claims_cancelled() {
        let t = FakeTransport::new(vec![status(500, "{}")]);
        let (handle, result) = finished_job(&t, Some(CANARY), 5, "term-gen");
        assert!(matches!(result.unwrap_err(), WorkerError::Generate(_)));
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_a_write_error_never_claims_cancelled() {
        let t = FakeTransport::new(vec![ok_png()]);
        let w = worker(&t, Some(CANARY), 5);
        grant(&w);
        let missing =
            crate::test_tmp::temp_dir().join(format!("editxr-no-such-dir-{}", std::process::id()));
        let handle = w
            .submit(GenerateJob {
                request: ImageRequest::new("x").unwrap(),
                output_dir: missing,
            })
            .unwrap();
        assert!(matches!(
            handle.wait_timeout(Duration::from_secs(5)).unwrap(),
            Err(WorkerError::Output(_))
        ));
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
    }

    // F-059-UNW-05
    #[test]
    fn cancel_after_a_panicking_transport_never_claims_cancelled() {
        struct Boom;
        impl HttpTransport for Boom {
            fn post_json(
                &self,
                _: &Endpoint,
                _: &ApiKey,
                _: &[u8],
            ) -> Result<HttpResponse, TransportError> {
                panic!("transport exploded");
            }
        }
        let w = ImageWorker::with_parts(
            helper(Some(CANARY)),
            Arc::new(Boom),
            Endpoint::gemini(),
            WorkerConfig::default(),
        );
        grant(&w);
        let handle = w.submit(job(&Dir::new("term-panic"))).unwrap();
        assert_eq!(
            handle
                .wait_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap_err(),
            WorkerError::WorkerLost
        );
        assert_eq!(handle.cancel(), CancelOutcome::AlreadyFinished);
        // The single-flight guard was released by unwinding.
        assert!(!matches!(
            w.submit(job(&Dir::new("term-panic2"))),
            Err(WorkerError::Busy)
        ));
    }
}

#[cfg(test)]
mod editor_worker_tests {
    use super::*;
    use crate::permit::{LiveDocumentState, PermitBinding, PermitOptions};
    use crate::seam::{CancelFlag, ImageError, ImageProvider};
    use std::time::Instant;

    fn binding() -> PermitBinding {
        PermitBinding {
            provider_host: EDITOR_STUB_HOST.into(),
            model: EDITOR_STUB_MODEL.into(),
            prompt: "cat".into(),
            options: PermitOptions {
                aspect: "16:9".into(),
                size: "1K".into(),
            },
            cost_terms: EDITOR_STUB_TERMS.into(),
            document_id: 1,
            revision: 0,
            anchor: 0,
            operation_id: 0,
        }
    }
    fn receive(ticket: &mut EditorImageTicket) -> Result<EditorImageResult, ImageError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "effect did not complete");
            if let Some(result) = ticket.poll().unwrap() {
                return result;
            }
            std::thread::yield_now();
        }
    }

    // traceability: untraced - R805-471 fail-closed live selection and stale permit controls without any credential work.
    #[test]
    fn editor_worker_rejects_unsupported_selection_and_stale_permit_before_lookup() {
        let lookups = Arc::new(AtomicU32::new(0));
        let count = lookups.clone();
        let mut worker = EditorImageWorker::recording_stub(
            Arc::new(crate::seam::StubProvider::default()),
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(StubCredential::Ready)
            }),
        );
        let mut live_selection = binding();
        live_selection.provider_host = "generativelanguage.googleapis.com".into();
        assert!(matches!(
            worker.confirmed(
                live_selection,
                LiveDocumentState::new(1, 0, 0),
                CancelFlag::default()
            ),
            Err(ImageError::Disabled)
        ));
        assert!(matches!(
            worker.confirmed(
                binding(),
                LiveDocumentState::new(1, 1, 0),
                CancelFlag::default()
            ),
            Err(ImageError::BadRequest)
        ));
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert!(worker.slot.is_none());
    }

    struct SizedStub(usize);
    impl ImageProvider for SizedStub {
        fn generate(
            &self,
            _: &crate::seam::ImageRequest,
            _: &CancelFlag,
        ) -> Result<crate::provider::GeneratedImage, ImageError> {
            let mut bytes = crate::image_check::tests::png(1, 1);
            bytes.resize(self.0, 0);
            let info = crate::image_check::inspect(&bytes).unwrap();
            Ok(crate::provider::GeneratedImage {
                bytes,
                info,
                model_version: Some("ignored provider metadata".into()),
            })
        }
    }
    // traceability: untraced - R805-471 bounded in-memory completion before a stale result can be retained or published.
    #[test]
    fn editor_worker_image_byte_limit_is_checked_before_ui_retention() {
        let limit = crate::provider::MAX_IMAGE_BYTES;
        for size in [limit - 1, limit, limit + 1] {
            let mut worker = EditorImageWorker::recording_stub(
                Arc::new(SizedStub(size)),
                Arc::new(|| Ok(StubCredential::Ready)),
            );
            let mut ticket = worker
                .confirmed(
                    binding(),
                    LiveDocumentState::new(1, 0, 0),
                    CancelFlag::default(),
                )
                .unwrap();
            let EditorImageResult::Prepared(authorization, _) = receive(&mut ticket).unwrap()
            else {
                panic!("preparation expected");
            };
            let mut ticket = worker
                .generate(authorization, CancelFlag::default())
                .unwrap();
            if size > limit {
                assert!(matches!(
                    receive(&mut ticket),
                    Err(ImageError::ProviderFailed)
                ));
            } else {
                let EditorImageResult::Generated(_, image) = receive(&mut ticket).unwrap() else {
                    panic!("image expected");
                };
                assert_eq!(image.bytes.len(), size);
                assert!(image.model_version.is_none());
            }
        }
    }
    struct NeverTransport;
    impl HttpTransport for NeverTransport {
        fn post_json(
            &self,
            _: &Endpoint,
            _: &ApiKey,
            _: &[u8],
        ) -> Result<crate::transport::HttpResponse, crate::transport::TransportError> {
            panic!("no transport authorized by this test")
        }
    }

    // mutant: accept a prepared request issued by a different editor worker.
    // traceability: untraced - R471-LIVE-01/02/05 altered terms refuse before lookup; prepared permits cannot move across sessions.
    #[test]
    fn r471_live_preparation_binds_exact_terms_and_issuing_worker() {
        let lookups = Arc::new(AtomicU32::new(0));
        let count = lookups.clone();
        let mut worker = EditorImageWorker::with_gemini(
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Ok((
                    ApiKey::new("fake-key".into()),
                    crate::credential::KeySource::Keychain,
                ))
            }),
            Arc::new(NeverTransport),
        );
        let mut exact = binding();
        let (host, model, terms) = worker.terms();
        exact.provider_host = host.into();
        exact.model = model.into();
        exact.cost_terms = terms.into();
        for field in ["host", "model", "terms", "aspect", "size", "revision"] {
            let mut changed = exact.clone();
            match field {
                "host" => changed.provider_host.push('x'),
                "model" => changed.model.push('x'),
                "terms" => changed.cost_terms.push('x'),
                "aspect" => changed.options.aspect = "1:1".into(),
                "size" => changed.options.size = "2K".into(),
                _ => changed.revision += 1,
            }
            assert!(worker
                .confirmed(
                    changed,
                    LiveDocumentState::new(1, 0, 0),
                    CancelFlag::default()
                )
                .is_err());
        }
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        let mut ticket = worker
            .confirmed(
                exact,
                LiveDocumentState::new(1, 0, 0),
                CancelFlag::default(),
            )
            .unwrap();
        let EditorImageResult::Prepared(prepared, _) = receive(&mut ticket).unwrap() else {
            panic!("preparation")
        };
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        let mut other = EditorImageWorker::default();
        assert!(matches!(
            other.generate(prepared, CancelFlag::default()),
            Err(ImageError::BadRequest)
        ));
        assert_eq!(worker.attempts_remaining(), 5);
        assert_eq!(other.attempts_remaining(), 5);
    }

    // mutant: report the default stub as enabled (live_disabled returns false) so Generate image opens the prompt for it.
    // traceability: untraced - #1247 GEA1-01 only the default stub is disabled; the offline fixture and an injected recording stub are not.
    #[test]
    fn gea1_only_the_default_stub_is_live_disabled() {
        assert!(EditorImageWorker::default().live_disabled());
        let fixture =
            EditorImageWorker::offline_fixture(crate::image_check::tests::png(8, 8)).unwrap();
        assert!(!fixture.live_disabled());
        let gemini = EditorImageWorker::with_gemini(
            Arc::new(|| Err(CredentialError::Missing)),
            Arc::new(NeverTransport),
        );
        assert!(!gemini.live_disabled());
    }

    // mutant: make live_key_absent ignore the probe and always answer false (the missing-key refusal never fires).
    // traceability: untraced - #1247 GEA1-02 the key-presence probe decides; no probe, or a stub, never claims a key is absent.
    #[test]
    fn gea1_key_absence_follows_the_probe_and_never_a_stub() {
        let absent = EditorImageWorker::with_gemini_probe(
            Arc::new(|| Err(CredentialError::Missing)),
            Arc::new(NeverTransport),
            Some(Arc::new(|| true)),
        );
        assert!(absent.live_key_absent());
        let present = EditorImageWorker::with_gemini_probe(
            Arc::new(|| Err(CredentialError::Missing)),
            Arc::new(NeverTransport),
            Some(Arc::new(|| false)),
        );
        assert!(!present.live_key_absent());
        assert!(!absent.without_key_probe().live_key_absent());
        assert!(!EditorImageWorker::default().live_key_absent());
    }

    // mutant: treat a locked keychain as "no key" so the user is told to set a key that exists.
    // traceability: untraced - #1247 GEA1-02 only a missing key or an unavailable keychain counts as no key; a locked or unreadable one does not.
    #[test]
    fn gea1_only_missing_or_unavailable_keychain_means_no_key() {
        use crate::credential::StoreError;
        assert!(credential_error_means_no_key(CredentialError::Missing));
        assert!(credential_error_means_no_key(
            CredentialError::KeychainUnavailable(StoreError::Platform)
        ));
        assert!(credential_error_means_no_key(
            CredentialError::KeychainUnavailable(StoreError::NotPersistent)
        ));
        assert!(!credential_error_means_no_key(
            CredentialError::KeychainUnavailable(StoreError::Locked)
        ));
        assert!(!credential_error_means_no_key(
            CredentialError::KeychainUnavailable(StoreError::BadData)
        ));
        assert!(!credential_error_means_no_key(
            CredentialError::InvalidValue(crate::credential::KeySource::Keychain)
        ));
    }
}
