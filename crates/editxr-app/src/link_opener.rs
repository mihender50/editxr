//! HTTP(S) OS-opener worker for F-039 / normative annex R-005, plus a separate typed entry point
//! for the owned local HTML preview artifact (R935-HTML-05, R935-HTML-10, #669).
//! One launch handshake per editor is admitted by `EditorApp`; observation lasts five
//! seconds. Long-lived applications are detached, never signalled. At most 16 workers
//! retain children for reaping until they exit. Standard streams are null. URLs are
//! argv/child-environment data, never interpolated into command source.
use editxr_core::WorkspaceTrust;
use editxr_fs::html_preview::PreviewTarget;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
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

const UNSUPPORTED_TARGET: &str = "Open Link blocked: unsupported target";
const FRAGMENT_ONLY: &str = "Open Link blocked: fragment-only link (not supported yet)";
const NO_DOCUMENT_PATH: &str = "Open Link blocked: no document path";
const FILE_NOT_FOUND: &str = "Open Link blocked: file not found";
const LEAVES_WORKSPACE: &str = "Open Link blocked: link leaves the workspace";
const NOT_REGULAR_FILE: &str = "Open Link blocked: not a regular file";

/// A character no Open Link target may carry, web URL or file link alike.
fn is_unsupported_char(c: char) -> bool {
    editxr_terminal::text_sizing::is_forbidden_osc66_char(c) || c.is_whitespace() || c == '\\'
}

pub(super) fn validate(url: &str, trust: WorkspaceTrust) -> Result<usize, &'static str> {
    if trust == WorkspaceTrust::Restricted {
        return Err("Open Link blocked: restricted trust");
    }
    if url.len() > MAX_URL_BYTES || url.chars().any(is_unsupported_char) {
        return Err(UNSUPPORTED_TARGET);
    }
    let lower = url.to_ascii_lowercase();
    let (scheme, rest) = if let Some(rest) = lower.strip_prefix("https://") {
        (0, rest)
    } else if let Some(rest) = lower.strip_prefix("http://") {
        (1, rest)
    } else {
        return Err(UNSUPPORTED_TARGET);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // Require the visible ASCII/punycode spelling of hostnames; raw Unicode
    // authorities can contain invisible marks that change the OS destination.
    if authority.is_empty() || !authority.is_ascii() || authority.contains('@') {
        return Err(UNSUPPORTED_TARGET);
    }
    Ok(scheme)
}

/// Whether `target` starts with a URI scheme (`^[A-Za-z][A-Za-z0-9+.-]*:`). This also covers
/// `mailto:`, `file:`, `javascript:` and a Windows drive spelling.
fn has_scheme(target: &str) -> bool {
    target.split_once(':').is_some_and(|(head, _)| {
        head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    })
}

/// Whether `target` is spelled as a relative file link (links-file1 rule 1): no scheme, no
/// leading `/` or `~`, not empty, within the byte cap, and free of every character
/// [`validate`] refuses. Syntax only: nothing is read from disk. [`validate`] refuses every
/// such target as unsupported, because it accepts only `http://` and `https://`.
pub(super) fn is_relative_file_link(target: &str) -> bool {
    !target.is_empty()
        && target.len() <= MAX_URL_BYTES
        && !target.starts_with(['/', '~'])
        && !has_scheme(target)
        && !target.chars().any(is_unsupported_char)
}

/// Decodes the percent escapes of a link path exactly once (links-file1 rule 3). `None` for a
/// malformed escape, an escaped `/` or `\`, an escaped control character (`%00` included) and
/// for a result that is not UTF-8.
fn percent_decode_once(text: &str) -> Option<String> {
    // Bounded: one byte per input byte at most, and the caller caps the input at MAX_URL_BYTES.
    let mut decoded = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let high = char::from(*tail.first()?).to_digit(16)?;
            let low = char::from(*tail.get(1)?).to_digit(16)?;
            let value = u8::try_from(high * 16 + low).ok()?;
            if matches!(value, b'/' | b'\\') {
                return None;
            }
            decoded.push(value);
            rest = tail.get(2..)?;
        } else {
            decoded.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(decoded)
        .ok()
        .filter(|path| !path.chars().any(char::is_control))
}

/// What the canonicalizer handed to [`resolve_file_link`] reports for one existing path.
pub(super) struct CanonicalPath {
    /// The path with every symlink followed.
    pub(super) path: PathBuf,
    /// Whether it names a regular file (not a directory, device or FIFO).
    pub(super) regular_file: bool,
}

/// The production canonicalizer for [`resolve_file_link`].
pub(super) fn canonical_path(path: &Path) -> io::Result<CanonicalPath> {
    let path = std::fs::canonicalize(path)?;
    let regular_file = std::fs::metadata(&path)?.is_file();
    Ok(CanonicalPath { path, regular_file })
}

/// Resolves a relative file link to the canonical path of an existing regular file inside
/// the workspace (links-file1). `document` is the real path of the document that holds the
/// link, `root` the workspace root (the document's own directory when `None`). The only I/O
/// is `canonicalize`, which tests replace. The error is the notification to show.
pub(super) fn resolve_file_link(
    target: &str,
    document: Option<&Path>,
    root: Option<&Path>,
    canonicalize: impl Fn(&Path) -> io::Result<CanonicalPath>,
) -> Result<PathBuf, &'static str> {
    if !is_relative_file_link(target) {
        return Err(UNSUPPORTED_TARGET);
    }
    if target.starts_with('#') {
        return Err(FRAGMENT_ONLY);
    }
    // The fragment and the query are cut off before decoding, so an escaped `#` or `?`
    // stays part of the file name.
    let file_part = target.split(['#', '?']).next().unwrap_or_default();
    let relative = percent_decode_once(file_part)
        .filter(|path| !path.is_empty())
        .ok_or(UNSUPPORTED_TARGET)?;
    let directory = document.and_then(Path::parent).ok_or(NO_DOCUMENT_PATH)?;
    let found = canonicalize(&directory.join(relative)).map_err(|_| FILE_NOT_FOUND)?;
    let root = canonicalize(root.unwrap_or(directory)).map_err(|_| LEAVES_WORKSPACE)?;
    if !found.path.starts_with(&root.path) {
        return Err(LEAVES_WORKSPACE);
    }
    if !found.regular_file {
        return Err(NOT_REGULAR_FILE);
    }
    Ok(found.path)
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

    /// A canonicalizer over a fixed table: `(asked path, canonical path, regular file)`.
    /// Every other path is not found. `asked` records each path it was given.
    fn table_canonicalizer<'a>(
        table: &'a [(&'a str, &'a str, bool)],
        asked: &'a std::cell::RefCell<Vec<PathBuf>>,
    ) -> impl Fn(&Path) -> io::Result<CanonicalPath> + 'a {
        move |path| {
            asked.borrow_mut().push(path.to_path_buf());
            table
                .iter()
                .find(|(from, _, _)| Path::new(from) == path)
                .map(|(_, to, regular_file)| CanonicalPath {
                    path: PathBuf::from(to),
                    regular_file: *regular_file,
                })
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn resolve_in(
        table: &[(&str, &str, bool)],
        target: &str,
        document: Option<&str>,
        root: Option<&str>,
    ) -> (Result<PathBuf, &'static str>, Vec<PathBuf>) {
        let asked = std::cell::RefCell::new(Vec::new());
        let result = resolve_file_link(
            target,
            document.map(Path::new),
            root.map(Path::new),
            table_canonicalizer(table, &asked),
        );
        (result, asked.into_inner())
    }

    // traceability: untraced - links-file1 R4/R8 rule 1 (#1327) post-v1, outside the v1 feature manifest.
    // mutant: drop `&& !has_scheme(target)` from is_relative_file_link; "mailto:x@y" is accepted as a file link.
    #[test]
    fn file_link_rule_1_accepts_only_relative_spellings() {
        for target in [
            "other.md",
            "./sub/other.md#sec",
            "../other.md",
            "Notes%20Two.md",
            "#sec",
            "?v=1",
            "caf\u{e9}.md",
            "sub/a:b.md",
            "1a:b.md",
            ".hidden:x",
        ] {
            assert!(is_relative_file_link(target), "{target}");
        }
        for target in [
            "",
            "mailto:x@y",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "h+t.t-p:x",
            "C:x.md",
            "C:\\x.md",
            "//example.com/x.md",
            "/etc/hosts",
            "~/x.md",
            "~",
            "a b.md",
            "a\tb.md",
            "a\u{a0}b.md",
            "a\\b.md",
            "a\u{7}b.md",
            "a\u{200b}b.md",
            "https://example.com/",
        ] {
            assert!(!is_relative_file_link(target), "{target:?}");
            assert_eq!(
                resolve_in(&[], target, Some("/ws/a.md"), None),
                (Err(UNSUPPORTED_TARGET), Vec::new()),
                "{target:?}: refused before any lookup"
            );
        }
    }

    // traceability: untraced - links-file1 R4 byte cap (#1327) post-v1, outside the v1 feature manifest.
    // mutant: change `target.len() <= MAX_URL_BYTES` to `<` in is_relative_file_link; the target of exactly MAX_URL_BYTES is refused.
    #[test]
    fn file_link_byte_cap_boundary_max_and_max_plus_one() {
        let at_cap = "a".repeat(MAX_URL_BYTES);
        let over_cap = "a".repeat(MAX_URL_BYTES + 1);
        assert!(is_relative_file_link(&"a".repeat(MAX_URL_BYTES - 1)));
        assert!(is_relative_file_link(&at_cap));
        assert!(!is_relative_file_link(&over_cap));
        let joined = format!("/ws/{at_cap}");
        let table = [
            (joined.as_str(), joined.as_str(), true),
            ("/ws", "/ws", false),
        ];
        assert_eq!(
            resolve_in(&table, &at_cap, Some("/ws/a.md"), None).0,
            Ok(PathBuf::from(&joined))
        );
        assert_eq!(
            resolve_in(&table, &over_cap, Some("/ws/a.md"), None),
            (Err(UNSUPPORTED_TARGET), Vec::new())
        );
    }

    // traceability: untraced - links-file1 R4/R8 rule 3 (#1327) post-v1, outside the v1 feature manifest.
    // mutant: delete the `matches!(value, b'/' | b'\\')` refusal in percent_decode_once; "a%2Fb.md" decodes to "a/b.md".
    #[test]
    fn file_link_percent_escapes_decode_once_and_refuse_unsafe_bytes() {
        for (text, decoded) in [
            ("plain.md", "plain.md"),
            ("Notes%20Two.md", "Notes Two.md"),
            ("a%2520b.md", "a%20b.md"),
            ("caf%C3%A9.md", "caf\u{e9}.md"),
            ("caf%c3%a9.md", "caf\u{e9}.md"),
            ("a%23b%3Fc.md", "a#b?c.md"),
            ("%2e%2e/x.md", "../x.md"),
            ("", ""),
        ] {
            assert_eq!(
                percent_decode_once(text).as_deref(),
                Some(decoded),
                "{text}"
            );
        }
        for text in [
            "a%2Fb.md",
            "a%2fb.md",
            "a%5Cb.md",
            "a%5cb.md",
            "a%00b.md",
            "a%0Ab.md",
            "a%7Fb.md",
            "a%C2%85b.md",
            "a%zzb.md",
            "a%2",
            "a%",
            "a%+fb.md",
            "a%ffb.md",
            "a%C3.md",
        ] {
            assert_eq!(percent_decode_once(text), None, "{text}");
            assert_eq!(
                resolve_in(&[], text, Some("/ws/a.md"), None),
                (Err(UNSUPPORTED_TARGET), Vec::new()),
                "{text}: refused before any lookup"
            );
        }
    }

    // traceability: untraced - links-file1 R1/R5/R8 rules 2 and 4 (#1327) post-v1, outside the v1 feature manifest.
    // mutant: split on '#' only in resolve_file_link; "other.md?v=1" asks for "/ws/other.md?v=1" and reports file not found.
    #[test]
    fn file_link_lookup_cuts_fragment_and_query_and_joins_the_document_directory() {
        let table = [
            ("/ws/other.md", "/ws/other.md", true),
            ("/ws/./sub/other.md", "/ws/sub/other.md", true),
            ("/ws/Notes Two.md", "/ws/Notes Two.md", true),
            ("/ws/a#b.md", "/ws/a#b.md", true),
            ("/ws", "/ws", false),
        ];
        for (target, asked_for, found) in [
            ("other.md", "/ws/other.md", "/ws/other.md"),
            ("other.md#sec", "/ws/other.md", "/ws/other.md"),
            ("other.md?v=1", "/ws/other.md", "/ws/other.md"),
            ("other.md?v=1#sec", "/ws/other.md", "/ws/other.md"),
            ("other.md#sec?v=1", "/ws/other.md", "/ws/other.md"),
            (
                "./sub/other.md#sec",
                "/ws/./sub/other.md",
                "/ws/sub/other.md",
            ),
            ("Notes%20Two.md", "/ws/Notes Two.md", "/ws/Notes Two.md"),
            ("a%23b.md#sec", "/ws/a#b.md", "/ws/a#b.md"),
        ] {
            let (result, asked) = resolve_in(&table, target, Some("/ws/a.md"), None);
            assert_eq!(result, Ok(PathBuf::from(found)), "{target}");
            assert_eq!(
                asked,
                [PathBuf::from(asked_for), PathBuf::from("/ws")],
                "{target}: the file, then the root"
            );
        }
    }

    // traceability: untraced - links-file1 R3/R5/R8 refusal reasons (#1327) post-v1, outside the v1 feature manifest.
    // mutant: delete the `!found.path.starts_with(&root.path)` refusal in resolve_file_link; the symlink-out and parent rows return Ok.
    #[test]
    fn file_link_refusals_name_their_reason_in_a_fixed_order() {
        let table = [
            ("/ws/other.md", "/ws/other.md", true),
            ("/ws/sub", "/ws/sub", false),
            ("/ws/escape.md", "/outside/secret.md", true),
            ("/ws/../outside.md", "/outside.md", true),
            ("/ws/twin.md", "/ws2/twin.md", true),
            ("/ws/sub/../other.md", "/ws/other.md", true),
            ("/ws/out-dir", "/outside", false),
            ("/ws", "/ws", false),
            ("/ws/sub", "/ws/sub", false),
            ("/link", "/ws", false),
        ];
        for (target, document, root, expected) in [
            ("other.md", Some("/ws/a.md"), None, Ok("/ws/other.md")),
            (
                "other.md",
                Some("/ws/a.md"),
                Some("/link"),
                Ok("/ws/other.md"),
            ),
            (
                "../other.md",
                Some("/ws/sub/a.md"),
                Some("/ws"),
                Ok("/ws/other.md"),
            ),
            (
                "../other.md",
                Some("/ws/sub/a.md"),
                None,
                Err(LEAVES_WORKSPACE),
            ),
            (
                "../outside.md",
                Some("/ws/a.md"),
                None,
                Err(LEAVES_WORKSPACE),
            ),
            ("escape.md", Some("/ws/a.md"), None, Err(LEAVES_WORKSPACE)),
            ("twin.md", Some("/ws/a.md"), None, Err(LEAVES_WORKSPACE)),
            ("out-dir", Some("/ws/a.md"), None, Err(LEAVES_WORKSPACE)),
            (
                "other.md",
                Some("/ws/a.md"),
                Some("/gone"),
                Err(LEAVES_WORKSPACE),
            ),
            ("missing.md", Some("/ws/a.md"), None, Err(FILE_NOT_FOUND)),
            (
                "missing.md",
                Some("/ws/a.md"),
                Some("/gone"),
                Err(FILE_NOT_FOUND),
            ),
            ("sub", Some("/ws/a.md"), None, Err(NOT_REGULAR_FILE)),
            ("other.md", None, None, Err(NO_DOCUMENT_PATH)),
            ("other.md", None, Some("/ws"), Err(NO_DOCUMENT_PATH)),
            ("other.md", Some("/"), None, Err(NO_DOCUMENT_PATH)),
            ("#sec", Some("/ws/a.md"), None, Err(FRAGMENT_ONLY)),
            ("#", Some("/ws/a.md"), None, Err(FRAGMENT_ONLY)),
            ("#sec", None, None, Err(FRAGMENT_ONLY)),
            ("?v=1", Some("/ws/a.md"), None, Err(UNSUPPORTED_TARGET)),
            ("mailto:x@y", None, None, Err(UNSUPPORTED_TARGET)),
        ] {
            let (result, asked) = resolve_in(&table, target, document, root);
            assert_eq!(
                result,
                expected.map(PathBuf::from),
                "{target} from {document:?} under {root:?}"
            );
            if matches!(
                expected,
                Err(NO_DOCUMENT_PATH | FRAGMENT_ONLY | UNSUPPORTED_TARGET)
            ) {
                assert!(asked.is_empty(), "{target}: looked up {asked:?}");
            }
        }
        assert_eq!(
            [
                UNSUPPORTED_TARGET,
                FRAGMENT_ONLY,
                NO_DOCUMENT_PATH,
                FILE_NOT_FOUND,
                LEAVES_WORKSPACE,
                NOT_REGULAR_FILE,
            ],
            [
                "Open Link blocked: unsupported target",
                "Open Link blocked: fragment-only link (not supported yet)",
                "Open Link blocked: no document path",
                "Open Link blocked: file not found",
                "Open Link blocked: link leaves the workspace",
                "Open Link blocked: not a regular file",
            ]
        );
    }

    // traceability: untraced - links-file1 R7 (#1327) post-v1, outside the v1 feature manifest.
    // mutant: accept a target without an http(s) prefix in validate (`else { (0, lower.as_str()) }`); "other.md" returns Ok(0).
    #[test]
    fn validate_still_refuses_every_file_link_spelling_and_keeps_its_url_rules() {
        for target in ["other.md", "./sub/other.md#sec", "#sec", "Notes%20Two.md"] {
            assert!(is_relative_file_link(target));
            assert_eq!(
                validate(target, WorkspaceTrust::Trusted),
                Err(UNSUPPORTED_TARGET)
            );
            assert_eq!(
                validate(target, WorkspaceTrust::Restricted),
                Err("Open Link blocked: restricted trust")
            );
        }
        assert_eq!(
            validate("https://example.com/x", WorkspaceTrust::Trusted),
            Ok(0)
        );
        assert_eq!(
            validate("HTTP://example.com/x", WorkspaceTrust::Trusted),
            Ok(1)
        );
        for url in [
            "ftp://example.com/",
            "https://user@example.com/",
            "https:///x",
            "https://example.com/a b",
            "https://example.com/a\\b",
            "https://ex\u{e4}mple.com/",
        ] {
            assert_eq!(
                validate(url, WorkspaceTrust::Trusted),
                Err(UNSUPPORTED_TARGET),
                "{url}"
            );
            assert!(!is_relative_file_link(url), "{url}");
        }
    }
}
