//! HTTP(S) OS-opener worker for F-039 / normative annex R-005, plus a separate typed entry point
//! for the owned local HTML preview artifact (R935-HTML-05, R935-HTML-10, #669).
//! One launch handshake per editor is admitted by `EditorApp`; observation lasts five
//! seconds. Long-lived applications are detached, never signalled. At most 16 workers
//! retain children for reaping until they exit. Standard streams are null. URLs are
//! argv/child-environment data, never interpolated into command source.
use editxr_core::WorkspaceTrust;
use editxr_fs::html_preview::PreviewTarget;
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

pub(super) const MAX_URL_BYTES: usize = 8192;
const MAX_WORKERS: usize = 16;
static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);

struct WorkerSlot<'a>(&'a AtomicUsize);

impl<'a> WorkerSlot<'a> {
    fn acquire(active: &'a AtomicUsize) -> Result<Self, &'static str> {
        active
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                (count < MAX_WORKERS).then_some(count + 1)
            })
            .map(|_| Self(active))
            .map_err(|_| "Open Link busy: launcher capacity reached")
    }
}

impl Drop for WorkerSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) fn validate(url: &str, trust: WorkspaceTrust) -> Result<usize, &'static str> {
    if trust == WorkspaceTrust::Restricted {
        return Err("Open Link blocked: restricted trust");
    }
    if url.len() > MAX_URL_BYTES
        || url.chars().any(|c| {
            editxr_terminal::text_sizing::is_forbidden_osc66_char(c)
                || c.is_whitespace()
                || c == '\\'
        })
    {
        return Err("Open Link blocked: unsupported target");
    }
    let lower = url.to_ascii_lowercase();
    let (scheme, rest) = if let Some(rest) = lower.strip_prefix("https://") {
        (0, rest)
    } else if let Some(rest) = lower.strip_prefix("http://") {
        (1, rest)
    } else {
        return Err("Open Link blocked: unsupported target");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Require the visible ASCII/punycode spelling of hostnames; raw Unicode
    // authorities can contain invisible marks that change the OS destination.
    if authority.is_empty() || !authority.is_ascii() || authority.contains('@') {
        return Err("Open Link blocked: unsupported target");
    }
    Ok(scheme)
}

/// Fixed status texts of one opener flavour. Neither claims the handler rendered anything.
#[derive(Clone, Copy)]
struct Messages {
    unavailable: &'static str,
    unsuccessful: &'static str,
    unobservable: &'static str,
}

const LINK_MESSAGES: Messages = Messages {
    unavailable: "Open Link failed: opener unavailable",
    unsuccessful: "Open Link failed: opener exited unsuccessfully",
    unobservable: "Open Link failed: cannot observe opener",
};

const PREVIEW_MESSAGES: Messages = Messages {
    unavailable: "Preview failed: opener unavailable",
    unsuccessful: "Preview failed: opener exited unsuccessfully",
    unobservable: "Preview failed: cannot observe opener",
};

pub(super) struct Pending {
    receiver: Receiver<Result<(), &'static str>>,
    cancelled: Arc<AtomicBool>,
}

impl Pending {
    pub(super) fn start(url: &str, trust: WorkspaceTrust) -> Result<Self, &'static str> {
        validate(url, trust)?;
        Self::spawn(
            opener_command(std::env::consts::OS, url),
            LINK_MESSAGES,
            "Open Link failed: worker unavailable",
        )
    }

    /// Separate typed entry point for the owned local preview artifact. Ordinary Open Link
    /// validation is untouched: this accepts only a [`PreviewTarget`], which only the fs store can
    /// mint, and refuses a restricted workspace before spawning anything. `program` replaces the
    /// platform opener (tests inject a stub; production passes `None`).
    pub(super) fn start_preview(
        target: &PreviewTarget,
        trust: WorkspaceTrust,
        program: Option<OsString>,
    ) -> Result<Self, &'static str> {
        if trust == WorkspaceTrust::Restricted {
            return Err("Preview blocked: restricted trust");
        }
        let command = match program {
            Some(program) => {
                let mut command = Command::new(program);
                command.arg(target.path());
                command
            }
            None => preview_command(std::env::consts::OS, target.path()),
        };
        Self::spawn(
            command,
            PREVIEW_MESSAGES,
            "Preview failed: worker unavailable",
        )
    }

    fn spawn(
        command: Command,
        messages: Messages,
        unavailable: &'static str,
    ) -> Result<Self, &'static str> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let slot = WorkerSlot::acquire(&ACTIVE_WORKERS)?;
        // Dropping the JoinHandle detaches the worker. Editor shutdown must not
        // wait for, or terminate, an application launched in the foreground.
        let _worker = std::thread::Builder::new()
            .name("editxr-link-opener".into())
            .spawn(move || {
                let _slot = slot;
                open(command, messages, &worker_cancelled, &sender);
            })
            .map_err(|_| unavailable)?;
        Ok(Self {
            receiver,
            cancelled,
        })
    }

    pub(super) fn poll(&self) -> Option<Result<(), &'static str>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("Open Link failed: worker stopped")),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // End observation only; the detached worker reaps without signalling.
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn open(
    mut command: Command,
    messages: Messages,
    cancelled: &AtomicBool,
    sender: &mpsc::SyncSender<Result<(), &'static str>>,
) {
    // A foreground xdg-open/browser must also survive the editor's terminal
    // session ending. Its group must not be the terminal's foreground group.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        let _ = sender.send(Err(messages.unavailable));
        return;
    };
    let result = observe_launch(&mut child, cancelled, messages);
    let _ = sender.send(result);
    // Timeout is the end of our launch handshake, not an application lifetime
    // limit. Keep a bounded worker to reap it; never kill the opened process.
    let _ = child.wait();
}

fn observe_launch(
    child: &mut std::process::Child,
    cancelled: &AtomicBool,
    messages: Messages,
) -> Result<(), &'static str> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(messages.unsuccessful)
                };
            }
            Ok(None) if Instant::now() < deadline && !cancelled.load(Ordering::Relaxed) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => return Ok(()),
            Err(_) => return Err(messages.unobservable),
        }
    }
}

fn opener_command(os: &str, url: &str) -> Command {
    if os == "windows" {
        // Start-Process returns after the OS handoff. The constant script owns
        // exit status; the URL is data and is never interpolated into script.
        // https://learn.microsoft.com/powershell/module/microsoft.powershell.management/start-process?view=powershell-5.1
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "try { Start-Process -FilePath $env:EDITXR_OPEN_URL -ErrorAction Stop; exit 0 } catch { exit 1 }"]);
        command.env("EDITXR_OPEN_URL", url);
        command
    } else {
        let mut command = Command::new(if os == "macos" { "open" } else { "xdg-open" });
        command.arg(url);
        command
    }
}

/// Opener for the owned local preview file. The path is argv/child-environment data only.
fn preview_command(os: &str, path: &std::path::Path) -> Command {
    if os == "windows" {
        let mut command = Command::new("powershell.exe");
        command.args(["-NoProfile", "-NonInteractive", "-Command",
            "try { Start-Process -FilePath $env:EDITXR_OPEN_URL -ErrorAction Stop; exit 0 } catch { exit 1 }"]);
        command.env("EDITXR_OPEN_URL", path);
        command
    } else {
        let mut command = Command::new(if os == "macos" { "open" } else { "xdg-open" });
        command.arg(path);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    // traceability: F-039-UNW-01 - detached child reapers have a finite, released admission budget.
    #[test]
    fn open_link_reaper_capacity_is_bounded_and_released() {
        let active = AtomicUsize::new(0);
        let mut slots = Vec::new();
        for count in 1..=MAX_WORKERS {
            slots.push(WorkerSlot::acquire(&active).unwrap());
            assert_eq!(active.load(Ordering::Relaxed), count);
        }
        assert!(WorkerSlot::acquire(&active).is_err());
        drop(slots.pop());
        assert_eq!(active.load(Ordering::Relaxed), MAX_WORKERS - 1);
        slots.push(WorkerSlot::acquire(&active).unwrap());
        assert_eq!(active.load(Ordering::Relaxed), MAX_WORKERS);
        drop(slots);
        assert_eq!(active.load(Ordering::Relaxed), 0);
    }

    // traceability: F-039-UNW-01 - Windows launch status is controlled and the URL is data, not script.
    #[test]
    fn windows_opener_uses_a_controlled_launcher_and_separate_url_data() {
        let url = "https://example.com/a?x=1&y=\"quoted\";$x";
        let command = opener_command("windows", url);
        assert_eq!(command.get_program(), OsStr::new("powershell.exe"));
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(args.iter().any(|a| a == "-NoProfile"));
        assert!(args.iter().any(|a| a == "-NonInteractive"));
        let script = args.last().unwrap();
        assert!(script.contains("Start-Process -FilePath $env:EDITXR_OPEN_URL"));
        assert!(script.contains("-ErrorAction Stop"));
        assert!(script.contains("exit 0") && script.contains("catch") && script.contains("exit 1"));
        assert!(!args.iter().any(|a| a.contains(url)));
        assert_eq!(
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new("EDITXR_OPEN_URL"))
                .unwrap()
                .1,
            Some(OsStr::new(url))
        );
    }
}
