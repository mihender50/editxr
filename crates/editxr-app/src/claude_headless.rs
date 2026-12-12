//! Headless Claude task route (R1051-412, EX-412): run the provider as a bounded child and hand
//! its real completion to `ClaudeCodeAdapter::normalize_task_completion`.
//!
//! The route adds no provider argument, permission flag or environment variable: the provider's
//! own permission policy decides what it may do.

use std::io::{Read, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use editxr_ipc::claude::{
    ClaudeCodeAdapter, ClaudeDoctor, ClaudeMcpProfile, ClaudePermissionProfile,
    NormalizedTaskResult,
};
use editxr_ipc::json::JsonValue;
use editxr_ipc::service::InMemoryControlService;

/// Task id used when `--task-id` is not given.
pub const DEFAULT_TASK_ID: &str = "headless";
/// Timeout used when `--timeout-secs` is not given.
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
/// Largest accepted `--timeout-secs`.
pub const MAX_TIMEOUT_SECS: u64 = 3600;
/// Longest accepted task id in bytes.
pub const MAX_TASK_ID_BYTES: usize = 128;
/// Captured bytes allowed per output stream before the provider is killed.
pub const OUTPUT_LIMIT_BYTES: usize = 1024 * 1024;
/// Exit code of the route when the provider was killed at the timeout.
pub const EXIT_TIMEOUT: u8 = 124;
/// Exit code of the route when the provider was killed at the output limit.
pub const EXIT_OUTPUT_LIMIT: u8 = 125;
/// Exit code of the route when no provider executable was found.
pub const EXIT_NOT_FOUND: u8 = 127;
/// How long to wait for the output readers after the provider ended; a descendant that keeps a
/// pipe open cannot hold the route longer than this.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Captured bytes of one provider stream; the reader thread is detached on a stuck pipe.
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    finished: Arc<AtomicBool>,
}

fn capture(mut stream: impl Read + Send + 'static, overflow: Arc<AtomicBool>) -> Capture {
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let finished = Arc::new(AtomicBool::new(false));
    let (sink, done) = (Arc::clone(&bytes), Arc::clone(&finished));
    std::thread::spawn(move || {
        let mut chunk = [0_u8; 8192];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let Ok(mut held) = sink.lock() else { break };
                    held.extend_from_slice(&chunk[..n]);
                    if held.len() > OUTPUT_LIMIT_BYTES {
                        overflow.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            }
        }
        done.store(true, Ordering::SeqCst);
    });
    Capture { bytes, finished }
}

fn take(capture: &Capture, deadline: Instant) -> Vec<u8> {
    while !capture.finished.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    capture
        .bytes
        .lock()
        .map(|held| held.clone())
        .unwrap_or_default()
}

/// Why the route ended the provider itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Termination {
    Timeout,
    OutputLimit,
}

impl Termination {
    fn name(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::OutputLimit => "output_limit",
        }
    }

    fn exit(self) -> u8 {
        match self {
            Self::Timeout => EXIT_TIMEOUT,
            Self::OutputLimit => EXIT_OUTPUT_LIMIT,
        }
    }
}

/// Runs `integrations claude headless`: the provider with `args`, bounded by `timeout_secs`.
#[must_use]
pub fn run_headless(task_id: &str, timeout_secs: u64, args: &[String]) -> ExitCode {
    let Some(executable) = ClaudeDoctor::resolve_executable(std::path::Path::new("claude")) else {
        eprintln!("editxr: Claude executable not found on absolute PATH entries");
        return ExitCode::from(EXIT_NOT_FOUND);
    };
    let mut child = match Command::new(&executable)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            eprintln!("editxr: could not launch Claude: {err}");
            return ExitCode::from(match err.kind() {
                std::io::ErrorKind::NotFound => 127,
                std::io::ErrorKind::PermissionDenied => 126,
                _ => 1,
            });
        }
    };
    let overflow = Arc::new(AtomicBool::new(false));
    let out = child
        .stdout
        .take()
        .map(|s| capture(s, Arc::clone(&overflow)));
    let err = child
        .stderr
        .take()
        .map(|s| capture(s, Arc::clone(&overflow)));
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut termination = None;
    let status = loop {
        if overflow.load(Ordering::SeqCst) {
            termination = Some(Termination::OutputLimit);
        } else if Instant::now() >= deadline {
            termination = Some(Termination::Timeout);
        }
        if termination.is_some() {
            let _ = child.kill();
            break child.wait().ok();
        }
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    let grace = Instant::now() + DRAIN_GRACE;
    let stdout_bytes = out.as_ref().map(|c| take(c, grace)).unwrap_or_default();
    let stderr_bytes = err.as_ref().map(|c| take(c, grace)).unwrap_or_default();
    // The provider's own diagnostics (permission denials included) stay on standard error.
    let _ = std::io::stderr().write_all(&stderr_bytes);

    let exit_code = if termination.is_some() {
        None
    } else {
        status.and_then(|s| s.code())
    };
    let raw_output = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let structured = (!raw_output.trim().is_empty()).then(|| raw_output.trim().to_owned());
    let mut adapter = ClaudeCodeAdapter::new(
        executable,
        "headless",
        ClaudeMcpProfile::default_editxr("."),
        ClaudePermissionProfile::default(),
        Arc::new(RwLock::new(InMemoryControlService::new("", None))),
    );
    let result =
        adapter.normalize_task_completion(task_id, exit_code, raw_output, structured.as_deref());
    let (line, code) = render(&result, termination);
    println!("{line}");
    code
}

/// The one JSON result line and the route's exit code for a normalized completion.
fn render(result: &NormalizedTaskResult, termination: Option<Termination>) -> (String, ExitCode) {
    let line = JsonValue::Object(vec![
        ("task_id".into(), JsonValue::String(result.task_id.clone())),
        ("success".into(), JsonValue::Bool(result.success)),
        (
            "exit_code".into(),
            result
                .exit_code
                .map_or(JsonValue::Null, |c| JsonValue::Number(f64::from(c))),
        ),
        ("degraded".into(), JsonValue::Bool(result.is_degraded)),
        (
            "structured".into(),
            result.structured_data.clone().unwrap_or(JsonValue::Null),
        ),
        (
            "raw_output".into(),
            JsonValue::String(result.raw_output.clone()),
        ),
        (
            "termination".into(),
            termination.map_or(JsonValue::Null, |t| JsonValue::String(t.name().into())),
        ),
    ])
    .serialize();
    if result.success {
        return (line, ExitCode::SUCCESS);
    }
    if let Some(t) = termination {
        return (line, ExitCode::from(t.exit()));
    }
    let code = ExitCode::from(
        result
            .exit_code
            .and_then(|c| u8::try_from(c).ok())
            .filter(|c| *c != 0)
            .unwrap_or(1),
    );
    (line, code)
}
