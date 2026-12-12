//! Bounded diagram render scheduling for `Effect::RenderDiagram` (F-012-EVT-01, F-012-UNW-01).
//!
//! Runs the pure `editxr-diagram` renderer on one fixed-lifetime worker thread (ADR-013
//! worker pattern) and waits at most [`DiagramConfig::timeout`] on the caller side so the
//! interactive loop never blocks without bound.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use editxr_diagram::preview::{
    DiagramConfig, DiagramError, DiagramLanguage, DiagramManager, PreviewState,
};

/// Identifies one in-flight diagram render job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiagramRenderJobId(pub u64);

/// Completion delivered on the UI thread after a worker render finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramRenderCompletion {
    /// Matching job id from [`DiagramRenderScheduler::try_submit`].
    pub job_id: DiagramRenderJobId,
    /// Rendered preview text or a bounded failure (timeout/rejection).
    pub result: Result<String, DiagramError>,
    /// Structured preview state (e.g. `RenderedImage` or `SourceWithHint`).
    pub preview_state: Option<PreviewState>,
}

/// Non-blocking scheduler: at most one in-flight render (F-012-EVT-01).
#[derive(Debug)]
pub struct DiagramRenderScheduler {
    next_job_id: u64,
    in_flight: u32,
    completion_queue: Arc<Mutex<VecDeque<DiagramRenderCompletion>>>,
}

impl Default for DiagramRenderScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagramRenderScheduler {
    /// Creates a scheduler with no in-flight work.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_job_id: 1,
            in_flight: 0,
            completion_queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Returns whether a render worker is currently running.
    #[must_use]
    pub fn has_in_flight(&self) -> bool {
        self.in_flight > 0
    }

    /// Starts a bounded worker render without blocking the caller.
    ///
    /// Returns `None` when a job is already in flight (single-flight policy).
    pub fn try_submit(&mut self, language: String, source: String) -> Option<DiagramRenderJobId> {
        if self.in_flight > 0 {
            return None;
        }
        let job_id = DiagramRenderJobId(self.next_job_id);
        self.next_job_id = self.next_job_id.saturating_add(1);
        self.in_flight = 1;

        let queue = Arc::clone(&self.completion_queue);
        if submit_async_job(language, source, job_id, queue).is_err() {
            self.in_flight = 0;
            return None;
        }
        Some(job_id)
    }

    /// Drains completed worker results since the last poll.
    pub fn drain_completions(&mut self) -> Vec<DiagramRenderCompletion> {
        let mut drained = Vec::new();
        if let Ok(mut q) = self.completion_queue.lock() {
            while let Some(item) = q.pop_front() {
                drained.push(item);
            }
        }
        if !drained.is_empty() {
            self.in_flight = 0;
        }
        drained
    }
}

enum JobCompletion {
    Sync(mpsc::Sender<Result<String, DiagramError>>),
    Async {
        job_id: DiagramRenderJobId,
        queue: Arc<Mutex<VecDeque<DiagramRenderCompletion>>>,
    },
}

struct DiagramJob {
    language: String,
    source: String,
    completion: JobCompletion,
}

struct DiagramWorker {
    job_tx: SyncSender<DiagramJob>,
}

static DIAGRAM_WORKER: OnceLock<DiagramWorker> = OnceLock::new();

#[allow(dead_code)]
static DIAGRAM_TEST_SERIAL: Mutex<()> = Mutex::new(());

/// Serializes integration tests that share the process-global diagram worker.
/// Test-only: integration tests share one process-global worker.
#[allow(dead_code)]
pub fn serial_diagram_worker_for_tests() -> std::sync::MutexGuard<'static, ()> {
    DIAGRAM_TEST_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn diagram_worker() -> &'static DiagramWorker {
    DIAGRAM_WORKER.get_or_init(|| {
        let (job_tx, job_rx) = mpsc::sync_channel(1);
        thread::spawn(move || diagram_worker_loop(&job_rx));
        DiagramWorker { job_tx }
    })
}

/// Environment variable naming an opt-in external Mermaid renderer: ONE absolute path to an
/// existing executable file, nothing else. No shell is involved; the path is passed to the
/// sandbox launcher as a program. Paths containing whitespace are rejected (the downstream
/// command string is split on whitespace and has no quoting). Anything that fails these checks
/// is ignored, the built-in renderer stays in use, and one notice is shown at startup.
pub const MERMAID_RENDERER_ENV: &str = "EDITXR_MERMAID_RENDERER";
/// Optional extra renderer arguments, split on whitespace with NO quoting or escaping, so an
/// argument cannot contain a space. `-i <in> -o <png>` is appended by the editor. Ignored unless
/// the renderer itself is valid. The renderer only ever runs inside the network-isolated sandbox;
/// with no working sandbox it is not executed and the preview shows a hint.
pub const MERMAID_RENDERER_ARGS_ENV: &str = "EDITXR_MERMAID_RENDERER_ARGS";
/// Environment variable overriding the BACKGROUND render timeout in milliseconds.
pub const MERMAID_TIMEOUT_ENV: &str = "EDITXR_MERMAID_TIMEOUT_MS";
const MIN_TIMEOUT_MS: u64 = 100;
const MAX_TIMEOUT_MS: u64 = 30_000;
/// The synchronous path (`render_diagram_bounded`, reached from `effect_executor::apply`, which
/// can run on the interactive thread) never waits longer than this, whatever the env says.
const SYNC_WAIT_CAP: Duration = Duration::from_millis(500);

/// Resolved scheduler settings: the worker's `DiagramConfig`, the synchronous wait bound and an
/// optional one-line notice about an ignored setting.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    config: DiagramConfig,
    sync_timeout: Duration,
    notice: Option<String>,
}

fn validate_renderer(raw: &str) -> Result<String, String> {
    let path = raw.trim();
    if path.is_empty() {
        return Err("EDITXR_MERMAID_RENDERER is empty; ignored".to_string());
    }
    if path.contains('\0') {
        return Err("EDITXR_MERMAID_RENDERER contains a NUL byte; ignored".to_string());
    }
    if path.chars().any(char::is_whitespace) {
        return Err(
            "EDITXR_MERMAID_RENDERER must be a single path without spaces (put arguments in EDITXR_MERMAID_RENDERER_ARGS); ignored"
                .to_string(),
        );
    }
    let p = std::path::Path::new(path);
    if !p.is_absolute() {
        return Err("EDITXR_MERMAID_RENDERER must be an absolute path; ignored".to_string());
    }
    let Ok(meta) = std::fs::metadata(p) else {
        return Err("EDITXR_MERMAID_RENDERER does not exist; ignored".to_string());
    };
    if !meta.is_file() {
        return Err("EDITXR_MERMAID_RENDERER is not a file; ignored".to_string());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err("EDITXR_MERMAID_RENDERER is not executable; ignored".to_string());
        }
    }
    Ok(path.to_string())
}

/// Builds the settings from an injectable environment lookup, so tests never touch the process
/// environment. A bad renderer is ignored with a notice; an unparsable or non-UTF-8 timeout keeps
/// the default (also with a notice); a parsable timeout is clamped to 100..=30000 ms.
fn settings_from(get: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Settings {
    let mut config = DiagramConfig::default();
    let mut notice = None;
    if let Some(raw) = get(MERMAID_RENDERER_ENV) {
        match raw
            .to_str()
            .ok_or_else(|| "EDITXR_MERMAID_RENDERER is not valid UTF-8; ignored".to_string())
            .and_then(validate_renderer)
        {
            Ok(path) => {
                let mut cmd = path;
                if let Some(args) = get(MERMAID_RENDERER_ARGS_ENV) {
                    match args.to_str() {
                        Some(a) if !a.contains('\0') => {
                            for tok in a.split_whitespace() {
                                cmd.push(' ');
                                cmd.push_str(tok);
                            }
                        }
                        _ => {
                            notice = Some(
                                "EDITXR_MERMAID_RENDERER_ARGS is not valid text; ignored"
                                    .to_string(),
                            );
                        }
                    }
                }
                config.external_renderer = Some(cmd);
            }
            Err(msg) => notice = Some(msg),
        }
    }
    if let Some(raw) = get(MERMAID_TIMEOUT_ENV) {
        match raw.to_str().and_then(|t| t.trim().parse::<u64>().ok()) {
            Some(ms) => {
                config.timeout = Duration::from_millis(ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS));
            }
            None => {
                notice.get_or_insert_with(|| {
                    "EDITXR_MERMAID_TIMEOUT_MS is not a number; default kept".to_string()
                });
            }
        }
    }
    let sync_timeout = config.timeout.min(SYNC_WAIT_CAP);
    Settings {
        config,
        sync_timeout,
        notice,
    }
}

/// Settings resolved once from the process environment (so the worker and the sync path agree).
fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| settings_from(&|k| std::env::var_os(k)))
}

/// One-line notice when an `EDITXR_MERMAID_*` setting was ignored, for the editor to show once.
#[must_use]
pub fn renderer_config_notice() -> Option<&'static str> {
    settings().notice.as_deref()
}

fn manager_for(settings: &Settings) -> DiagramManager {
    DiagramManager::with_config(settings.config.clone())
}

fn diagram_worker_loop(job_rx: &Receiver<DiagramJob>) {
    let mut manager = manager_for(settings());
    while let Ok(job) = job_rx.recv() {
        let (result, preview_state) = render_on_worker(&mut manager, &job.language, &job.source);
        match job.completion {
            JobCompletion::Sync(tx) => {
                let _ = tx.send(result);
            }
            JobCompletion::Async { job_id, queue } => {
                if let Ok(mut q) = queue.lock() {
                    q.push_back(DiagramRenderCompletion {
                        job_id,
                        result,
                        preview_state,
                    });
                }
            }
        }
    }
}

fn render_on_worker(
    manager: &mut DiagramManager,
    language: &str,
    source: &str,
) -> (Result<String, DiagramError>, Option<PreviewState>) {
    let lang = DiagramLanguage::parse(language);
    if !lang.is_supported() {
        return (Err(DiagramError::Unavailable), None);
    }
    let state = manager.resolve_display(source, &lang, false);
    match state {
        PreviewState::Rendered(text) => (Ok(text), None),
        PreviewState::RenderedImage {
            ref fallback_text, ..
        } => (Ok(fallback_text.clone()), Some(state)),
        PreviewState::SourceWithHint { .. } => (Ok(String::new()), Some(state)),
        PreviewState::Error(err) => (Err(err), None),
        PreviewState::Pending { .. } | PreviewState::RawSource(_) => (
            Err(DiagramError::Rejected(
                "unexpected preview state from worker".to_string(),
            )),
            None,
        ),
    }
}

fn enqueue_job(job: DiagramJob) -> Result<(), DiagramError> {
    match diagram_worker().job_tx.try_send(job) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
            Err(DiagramError::Unavailable)
        }
    }
}

fn submit_async_job(
    language: String,
    source: String,
    job_id: DiagramRenderJobId,
    queue: Arc<Mutex<VecDeque<DiagramRenderCompletion>>>,
) -> Result<(), DiagramError> {
    enqueue_job(DiagramJob {
        language,
        source,
        completion: JobCompletion::Async { job_id, queue },
    })
}

/// Renders `source` for `language` off-thread with a bounded wait.
///
/// # Errors
///
/// Returns [`DiagramError`] when the language is unsupported, input is rejected,
/// bounds are exceeded, or the worker does not finish before the configured timeout.
pub fn render_diagram_bounded(language: &str, source: &str) -> Result<String, DiagramError> {
    render_with(settings(), language, source, enqueue_job)
}

fn render_with(
    settings: &Settings,
    language: &str,
    source: &str,
    enqueue: impl FnOnce(DiagramJob) -> Result<(), DiagramError>,
) -> Result<String, DiagramError> {
    let (tx, rx) = mpsc::channel();
    enqueue(DiagramJob {
        language: language.to_string(),
        source: source.to_string(),
        completion: JobCompletion::Sync(tx),
    })?;

    let timeout = settings.sync_timeout;
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(DiagramError::Timeout(timeout)),
        Err(RecvTimeoutError::Disconnected) => Err(DiagramError::Unavailable),
    }
}

/// Limitation: a real `mmdc` run usually exceeds the 500 ms sync bound, so the sync path (only
/// `effect_executor::apply`; the editor itself uses the async scheduler) reports `Timeout` for it,
/// and the worker still finishes the abandoned job (std mpsc cannot tell it was abandoned).
///
/// The synchronous render bound: `min(configured timeout, 500 ms)`. This is what
/// `render_diagram_bounded` waits and therefore what a caller on the interactive thread can be
/// blocked for. The (possibly longer) `EDITXR_MERMAID_TIMEOUT_MS` applies only to the background
/// worker's renderer invocation.
#[must_use]
pub fn default_render_timeout() -> Duration {
    settings().sync_timeout
}

#[cfg(all(test, unix))]
mod config_env_tests {
    use super::*;
    use std::ffi::OsString;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(*v))
        }
    }

    fn exe() -> String {
        // Space-free, absolute, executable on every unix host (the checkout path may contain spaces).
        "/bin/sh".to_string()
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn unset_variables_keep_the_builtin_defaults() {
        let s = settings_from(&env(&[]));
        assert_eq!(s.config, DiagramConfig::default());
        assert_eq!(s.config.timeout, Duration::from_millis(500));
        assert!(s.notice.is_none());
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn a_valid_absolute_executable_enables_the_renderer_with_split_args() {
        let e = exe();
        let s = settings_from(&env(&[
            (MERMAID_RENDERER_ENV, &e),
            (MERMAID_RENDERER_ARGS_ENV, "  -b   transparent "),
        ]));
        assert_eq!(
            s.config.external_renderer,
            Some(format!("{e} -b transparent"))
        );
        assert!(s.notice.is_none());
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn unsafe_renderer_values_are_ignored_with_a_notice() {
        let dir = "/tmp".to_string();
        let cases: Vec<(String, &str)> = vec![
            (String::new(), "empty"),
            ("   ".to_string(), "empty"),
            ("mmdc".to_string(), "absolute"),
            ("./evil".to_string(), "absolute"),
            ("/no/such/renderer-474".to_string(), "does not exist"),
            (dir, "not a file"),
            ("/a\0b".to_string(), "NUL"),
            (format!("{} -b x", exe()), "without spaces"),
            (
                concat!("/Users", "/John Doe/bin/mmdc").to_string(),
                "without spaces",
            ),
        ];
        for (value, needle) in cases {
            let s = settings_from(&env(&[(MERMAID_RENDERER_ENV, &value)]));
            assert!(s.config.external_renderer.is_none(), "accepted {value:?}");
            let n = s.notice.unwrap_or_default();
            assert!(
                n.contains(needle),
                "{value:?}: notice {n:?} lacks {needle:?}"
            );
        }
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn a_non_executable_file_is_ignored() {
        let dir = std::path::PathBuf::from("/tmp")
            .join(format!("editxr-474-noexec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let f = dir.join("renderer");
        std::fs::write(&f, b"x").expect("write");
        let s = settings_from(&env(&[(MERMAID_RENDERER_ENV, f.to_str().expect("utf-8"))]));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(s.config.external_renderer.is_none());
        assert!(s.notice.unwrap_or_default().contains("not executable"));
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn args_are_ignored_without_a_valid_renderer() {
        let s = settings_from(&env(&[(MERMAID_RENDERER_ARGS_ENV, "--evil")]));
        assert!(s.config.external_renderer.is_none());
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn timeout_is_clamped_garbage_keeps_default_with_notice() {
        let ms = |t: &str| settings_from(&env(&[(MERMAID_TIMEOUT_ENV, t)]));
        assert_eq!(ms("5000").config.timeout, Duration::from_secs(5));
        assert_eq!(
            ms("1").config.timeout,
            Duration::from_millis(MIN_TIMEOUT_MS)
        );
        assert_eq!(
            ms("99999999").config.timeout,
            Duration::from_millis(MAX_TIMEOUT_MS)
        );
        let bad = ms("abc");
        assert_eq!(bad.config.timeout, DiagramConfig::default().timeout);
        assert!(bad.notice.is_some());
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn sync_wait_is_capped_at_500ms_while_the_worker_keeps_the_long_timeout() {
        let long = settings_from(&env(&[(MERMAID_TIMEOUT_ENV, "20000")]));
        assert_eq!(long.config.timeout, Duration::from_secs(20));
        assert_eq!(long.sync_timeout, Duration::from_millis(500));
        let short = settings_from(&env(&[(MERMAID_TIMEOUT_ENV, "200")]));
        assert_eq!(short.sync_timeout, Duration::from_millis(200));
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn worker_manager_is_built_from_the_settings() {
        let e = exe();
        let s = settings_from(&env(&[
            (MERMAID_RENDERER_ENV, &e),
            (MERMAID_TIMEOUT_ENV, "7000"),
        ]));
        let m = manager_for(&s);
        assert_eq!(m.config().external_renderer.as_deref(), Some(e.as_str()));
        assert_eq!(m.config().timeout, Duration::from_secs(7));
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn sync_render_waits_the_settings_sync_timeout_not_the_default() {
        let s = settings_from(&env(&[(MERMAID_TIMEOUT_ENV, "150")]));
        // Keep the job (and its reply sender) alive but never answer: only the bound ends this.
        let mut held = None;
        let r = render_with(&s, "mermaid", "graph TD\nA-->B", |job| {
            held = Some(job);
            Ok(())
        });
        assert_eq!(r, Err(DiagramError::Timeout(Duration::from_millis(150))));
        drop(held);
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn default_render_timeout_agrees_with_the_sync_bound() {
        assert_eq!(default_render_timeout(), settings().sync_timeout);
    }

    // traceability: untraced - env-config plumbing for opt-in renderer (#474), no spec requirement id
    #[test]
    fn only_one_notice_when_multiple_settings_are_bad() {
        // Test that settings_from keeps the FIRST notice when multiple settings are invalid
        // The order of checking in settings_from is: RENDERER first, then TIMEOUT
        // So renderer notice should win when both are bad
        let s = settings_from(&|k| match k {
            MERMAID_RENDERER_ENV => Some("/not/executable".into()),
            MERMAID_TIMEOUT_ENV => Some("not-a-number".into()),
            _ => None,
        });
        assert!(s.config.external_renderer.is_none());
        assert_eq!(s.config.timeout, DiagramConfig::default().timeout);
        // The renderer notice should be the one kept (checked first)
        let notice = s.notice.expect("expected a notice when renderer is bad");
        assert_eq!(
            notice, "EDITXR_MERMAID_RENDERER does not exist; ignored",
            "renderer notice should win because it's checked first"
        );

        // Now test the reverse: only timeout is bad (renderer not set)
        let s2 = settings_from(&|k| match k {
            MERMAID_TIMEOUT_ENV => Some("not-a-number".into()),
            _ => None,
        });
        assert!(s2.config.external_renderer.is_none());
        let notice2 = s2.notice.expect("expected a notice when timeout is bad");
        assert_eq!(
            notice2,
            "EDITXR_MERMAID_TIMEOUT_MS is not a number; default kept"
        );
    }
}
