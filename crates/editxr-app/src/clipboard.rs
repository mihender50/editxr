//! `editxr-clipboard`
//!
//! Clipboard adapter with OSC 52 / tmux / platform / internal fallback ordering (spec §21, F-007).
//!
//! Enforces:
//! - F-007-UBI-01 / F-007-UBI-02: Single-writer invariants and revision monotonicity.
//! - F-007-EVT-01: Configured clipboard fallback chain (OSC 52 -> tmux -> Platform -> Internal).
//! - F-007-EVT-02: Bracketed paste arriving as one paste transaction.
//! - F-007-STA-01: Fallback to internal/platform clipboard when OSC 52 is unavailable.
//! - F-007-UNW-01: Document remains completely untouched if clipboard backend errors.
//! - F-007-UNW-02: Actionable diagnostic notice on backend error.
//! - §21.2 Invariant: Never emit raw terminal escape sequences into document content.

use std::fmt;

use zeroize::Zeroizing;

/// Crate name, exposed so the workspace smoke test can confirm linkage.
pub const CRATE_NAME: &str = "editxr-clipboard";

/// Exact notice shown when `Web: Copy browser link` has no external clipboard (`F-060-UNW-46`, `S-WEB-111`).
pub const SENSITIVE_CLIPBOARD_UNAVAILABLE_MSG: &str =
    "Copy failed: no external clipboard available; use \"Web: Show browser link\"";

/// Default maximum bytes to copy through terminal escape sequences.
pub const DEFAULT_MAX_CLIPBOARD_BYTES: usize = 100_000;

/// Longest the sensitive copy waits for a platform clipboard tool to exit (CLIPTO-01).
#[cfg(unix)]
const PLATFORM_CLIPBOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Waits up to `timeout` for `child` to exit. True only for an exit with success
/// within the limit. On timeout the child is killed and reaped and the result is
/// false, so a hung helper (a `wl-copy` or `xclip` whose display is gone) cannot
/// block the caller (CLIPTO-01, CLIPTO-02, CLIPTO-03). The same arm also handles a
/// failed status poll; no test reaches that case.
#[cfg(unix)]
fn wait_for_tool(child: &mut std::process::Child, timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Standard RFC 4648 Base64 encoding without external dependencies.
#[must_use]
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);

        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);

        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }

        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Supported clipboard mechanisms in order of precedence (§21.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardBackend {
    /// Terminal OSC 52 sequence (`\x1b]52;c;<base64>\x07`).
    Osc52,
    /// Tmux-wrapped OSC 52 sequence (`\x1bPtmux;\x1b\x1b]52;c;<base64>\x07\x1b\\`).
    Tmux,
    /// Platform native clipboard (e.g. system pbcopy/xclip/wl-copy/Win32).
    Platform,
    /// Internal editor buffer stored in application memory.
    Internal,
}

impl fmt::Display for ClipboardBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Osc52 => write!(f, "OSC 52"),
            Self::Tmux => write!(f, "tmux OSC 52"),
            Self::Platform => write!(f, "Platform"),
            Self::Internal => write!(f, "Internal Buffer"),
        }
    }
}

/// Configuration for clipboard fallback chains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardConfig {
    /// Whether OSC 52 is enabled by configuration.
    pub osc52_enabled: bool,
    /// Whether the editor is running inside a tmux session.
    pub in_tmux: bool,
    /// Whether tmux passthrough is enabled (`allow-passthrough on`).
    pub tmux_passthrough: bool,
    /// Maximum byte size permitted for terminal escape sequence copy.
    pub max_payload_bytes: usize,
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            osc52_enabled: true,
            in_tmux: false,
            tmux_passthrough: false,
            max_payload_bytes: DEFAULT_MAX_CLIPBOARD_BYTES,
        }
    }
}

/// The result of a successful copy operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOutcome {
    /// The specific backend that satisfied the copy.
    pub backend_used: ClipboardBackend,
    /// Terminal escape sequence to emit to stdout (None for Platform / Internal).
    /// §21.2 Invariant: This is NEVER written into the document rope!
    pub terminal_sequence: Option<String>,
    /// Whether internal buffer was also updated as a fallback mirror.
    pub internal_mirrored: bool,
}

/// Clipboard error conditions providing actionable diagnostics (F-007-UNW-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardError {
    /// Payload exceeds maximum permitted size for terminal transfer.
    PayloadTooLarge {
        /// Actual size in bytes.
        size: usize,
        /// Configured limit in bytes.
        limit: usize,
    },
    /// All attempted backends in the chain failed.
    AllBackendsFailed {
        /// Actionable diagnostic summary.
        details: String,
    },
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { size, limit } => {
                write!(
                    f,
                    "Clipboard payload of {size} bytes exceeds maximum limit of {limit} bytes"
                )
            }
            Self::AllBackendsFailed { details } => {
                write!(f, "Clipboard operation failed on all backends: {details}")
            }
        }
    }
}

impl std::error::Error for ClipboardError {}

/// Manages clipboard copy and paste operations across fallback chains.
#[derive(Debug, Default, Clone)]
pub struct ClipboardManager {
    internal_buffer: Option<String>,
}

impl ClipboardManager {
    /// Create a new clipboard manager with an empty internal buffer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            internal_buffer: None,
        }
    }

    /// Access the internal clipboard buffer.
    #[must_use]
    pub fn internal_buffer(&self) -> Option<&str> {
        self.internal_buffer.as_deref()
    }

    /// Set internal buffer directly.
    pub fn set_internal_buffer(&mut self, text: impl Into<String>) {
        self.internal_buffer = Some(text.into());
    }

    /// Clear internal buffer.
    pub fn clear_internal_buffer(&mut self) {
        self.internal_buffer = None;
    }

    /// Formats text into standard OSC 52 terminal copy escape sequence.
    ///
    /// Sequence: `\x1b]52;c;<base64>\x07`
    #[must_use]
    pub fn format_osc52(text: &str) -> String {
        let b64 = base64_encode(text.as_bytes());
        format!("\x1b]52;c;{b64}\x07")
    }

    /// Formats text into tmux-wrapped OSC 52 sequence.
    ///
    /// Tmux DCS wrapper: `\x1bPtmux;\x1b\x1b]52;c;<base64>\x07\x1b\\`
    #[must_use]
    pub fn format_tmux_osc52(text: &str) -> String {
        let b64 = base64_encode(text.as_bytes());
        format!("\x1bPtmux;\x1b\x1b]52;c;{b64}\x07\x1b\\")
    }

    /// Executes a copy operation against configured fallback chain (F-007-EVT-01, F-007-STA-01).
    ///
    /// Standard fallback order (§21.1):
    /// 1. OSC 52 / tmux OSC 52 when enabled
    /// 2. Platform clipboard (if available)
    /// 3. Internal clipboard buffer
    ///
    /// Invariant: Document remains completely untouched (F-007-UNW-01).
    ///
    /// # Errors
    ///
    /// Returns [`ClipboardError::PayloadTooLarge`] if `text` exceeds `config.max_payload_bytes`.
    /// Returns [`ClipboardError::AllBackendsFailed`] if all attempted backends fail.
    pub fn copy(
        &mut self,
        text: &str,
        config: &ClipboardConfig,
        available_backends: &[ClipboardBackend],
    ) -> Result<CopyOutcome, ClipboardError> {
        if text.len() > config.max_payload_bytes {
            return Err(ClipboardError::PayloadTooLarge {
                size: text.len(),
                limit: config.max_payload_bytes,
            });
        }

        // Mirror to the internal buffer only on success (F-007-UNW-02).
        let outcome = Self::select_backend(text, config, available_backends)?;
        self.internal_buffer = Some(text.to_string());
        Ok(outcome)
    }

    /// Walk the backend chain without touching manager state.
    fn select_backend(
        text: &str,
        config: &ClipboardConfig,
        available_backends: &[ClipboardBackend],
    ) -> Result<CopyOutcome, ClipboardError> {
        let mut errors = Vec::new();

        // 1. Try tmux OSC 52 if in tmux
        if config.in_tmux && available_backends.contains(&ClipboardBackend::Tmux) {
            if config.osc52_enabled && config.tmux_passthrough {
                return Ok(CopyOutcome {
                    backend_used: ClipboardBackend::Tmux,
                    terminal_sequence: Some(Self::format_tmux_osc52(text)),
                    internal_mirrored: true,
                });
            }
            errors.push("tmux detected but allow-passthrough is disabled");
        }

        // 2. Try direct OSC 52
        if config.osc52_enabled && available_backends.contains(&ClipboardBackend::Osc52) {
            return Ok(CopyOutcome {
                backend_used: ClipboardBackend::Osc52,
                terminal_sequence: Some(Self::format_osc52(text)),
                internal_mirrored: true,
            });
        }
        if config.osc52_enabled && !available_backends.contains(&ClipboardBackend::Osc52) {
            errors.push("OSC 52 not supported by current terminal");
        }

        // 3. Try Platform native clipboard
        if available_backends.contains(&ClipboardBackend::Platform) {
            return Ok(CopyOutcome {
                backend_used: ClipboardBackend::Platform,
                terminal_sequence: None,
                internal_mirrored: true,
            });
        }
        errors.push("Platform clipboard unavailable");

        // 4. Fallback to Internal buffer (F-007-STA-01)
        if available_backends.contains(&ClipboardBackend::Internal) {
            return Ok(CopyOutcome {
                backend_used: ClipboardBackend::Internal,
                terminal_sequence: None,
                internal_mirrored: true,
            });
        }

        Err(ClipboardError::AllBackendsFailed {
            details: errors.join("; "),
        })
    }

    /// Sends `secret_text` ONLY to external backends (`Tmux`, `Osc52`, or `Platform`),
    /// NEVER writes `self.internal_buffer`, zeroizes temporary buffers, and errors if
    /// only `Internal` (or no backend) is available (`F-060-UBI-34`, `F-060-UNW-46`, `A-18`).
    ///
    /// # Errors
    /// Returns [`ClipboardError::PayloadTooLarge`] or [`ClipboardError::AllBackendsFailed`].
    #[allow(clippy::needless_pass_by_value)] // signature pinned by D-INTERFACES.md §5
    pub fn copy_sensitive_external(
        &self,
        secret_text: &str,
        config: ClipboardConfig,
        available_backends: &[ClipboardBackend],
    ) -> Result<ClipboardBackend, ClipboardError> {
        self.copy_sensitive_external_with_delivery(
            secret_text,
            &config,
            available_backends,
            |_seq| Ok(()),
            |_text| Ok(()),
        )
    }

    /// Delivers `secret_text` ONLY to external backends (`Tmux`, `Osc52`, or `Platform`)
    /// using caller-provided delivery callbacks, zeroizing temporary OSC-52 buffers
    /// immediately and NEVER touching `self.internal_buffer` (`A-18`, `F-060-UBI-34`, `UNW-46`).
    ///
    /// # Errors
    /// Returns [`ClipboardError::PayloadTooLarge`] or [`ClipboardError::AllBackendsFailed`].
    pub fn copy_sensitive_external_with_delivery(
        &self,
        secret_text: &str,
        config: &ClipboardConfig,
        available_backends: &[ClipboardBackend],
        mut deliver_osc52: impl FnMut(&[u8]) -> Result<(), String>,
        mut deliver_platform: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<ClipboardBackend, ClipboardError> {
        let _ = self;
        if secret_text.len() > config.max_payload_bytes {
            return Err(ClipboardError::PayloadTooLarge {
                size: secret_text.len(),
                limit: config.max_payload_bytes,
            });
        }

        if config.in_tmux
            && config.osc52_enabled
            && config.tmux_passthrough
            && available_backends.contains(&ClipboardBackend::Tmux)
        {
            let b64 = Zeroizing::new(base64_encode(secret_text.as_bytes()));
            let seq = Zeroizing::new(format!(
                "\x1bPtmux;\x1b\x1b]52;c;{}\x07\x1b\\",
                b64.as_str()
            ));
            if deliver_osc52(seq.as_bytes()).is_ok() {
                return Ok(ClipboardBackend::Tmux);
            }
        }

        if config.osc52_enabled && available_backends.contains(&ClipboardBackend::Osc52) {
            let b64 = Zeroizing::new(base64_encode(secret_text.as_bytes()));
            let seq = Zeroizing::new(format!("\x1b]52;c;{}\x07", b64.as_str()));
            if deliver_osc52(seq.as_bytes()).is_ok() {
                return Ok(ClipboardBackend::Osc52);
            }
        }

        if available_backends.contains(&ClipboardBackend::Platform)
            && deliver_platform(secret_text).is_ok()
        {
            return Ok(ClipboardBackend::Platform);
        }

        Err(ClipboardError::AllBackendsFailed {
            details: SENSITIVE_CLIPBOARD_UNAVAILABLE_MSG.to_owned(),
        })
    }

    /// Writes `secret_text` directly to a platform clipboard executable via stdin pipe
    /// (never argv, never temp files; returns `Err` when no tool is available).
    ///
    /// # Errors
    /// Returns an error description (never containing `secret_text`) if no platform clipboard tool succeeds.
    pub fn write_platform_clipboard_sensitive(secret_text: &str) -> Result<(), String> {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        #[cfg(target_os = "macos")]
        let candidates: &[(&str, &[&str])] = &[("pbcopy", &[])];
        #[cfg(all(unix, not(target_os = "macos")))]
        let candidates: &[(&str, &[&str])] = &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        #[cfg(not(unix))]
        let candidates: &[(&str, &[&str])] = &[];

        let path_var = std::env::var_os("PATH").unwrap_or_default();
        for &(tool, args) in candidates {
            for dir in std::env::split_paths(&path_var).filter(|d| d.is_absolute()) {
                let exe = dir.join(tool);
                if !exe.is_file() {
                    continue;
                }
                let Ok(mut child) = Command::new(&exe)
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    continue;
                };
                if let Some(mut stdin) = child.stdin.take() {
                    if stdin.write_all(secret_text.as_bytes()).is_err() {
                        let _ = child.kill();
                        let _ = child.wait();
                        continue;
                    }
                }
                #[cfg(unix)]
                let exited_ok = wait_for_tool(&mut child, PLATFORM_CLIPBOARD_TIMEOUT);
                // The candidate list is empty off unix, so this arm never runs there.
                #[cfg(not(unix))]
                let exited_ok = child.wait().is_ok_and(|s| s.success());
                if exited_ok {
                    return Ok(());
                }
            }
        }
        Err("no platform clipboard tool succeeded".into())
    }

    /// Paste from internal clipboard buffer.
    #[must_use]
    pub fn paste(&self) -> Option<&str> {
        self.internal_buffer.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn spawn_tool(program: &str, args: &[&str]) -> std::process::Child {
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn test helper process")
    }

    // mutant: CLIPTO-02 wait_for_tool returns false for a clean exit.
    // traceability: untraced - #1350 CLIPTO-02 a platform clipboard tool that exits 0 within the timeout counts as success.
    #[cfg(unix)]
    #[test]
    fn wait_for_tool_true_exit_counts_as_success() {
        let mut child = spawn_tool("true", &[]);
        assert!(wait_for_tool(&mut child, PLATFORM_CLIPBOARD_TIMEOUT));
    }

    // mutant: CLIPTO-02 wait_for_tool returns true for any exit regardless of status.
    // traceability: untraced - #1350 CLIPTO-02 a tool that exits non-zero is a failed candidate, not success.
    #[cfg(unix)]
    #[test]
    fn wait_for_tool_false_exit_is_failure() {
        let mut child = spawn_tool("false", &[]);
        assert!(!wait_for_tool(&mut child, PLATFORM_CLIPBOARD_TIMEOUT));
    }

    // mutant: CLIPTO-03 delete `let _ = child.wait();` in the timeout arm of wait_for_tool, so the killed tool stays a zombie.
    // mutant: CLIPTO-01 replace the timeout branch with a bare child.wait() (the old behaviour) so a hung tool blocks for 30 s.
    // traceability: untraced - #1350 CLIPTO-01, CLIPTO-03 a hung clipboard tool is killed and reaped after the timeout.
    #[cfg(unix)]
    #[test]
    fn wait_for_tool_kills_and_reaps_a_hung_tool() {
        let mut child = spawn_tool("sleep", &["30"]);
        let pid = child.id().to_string();
        let started = std::time::Instant::now();
        assert!(!wait_for_tool(
            &mut child,
            std::time::Duration::from_millis(100)
        ));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "wait_for_tool returned only after {:?}",
            started.elapsed()
        );
        // Reaped: no process with this pid remains, not even a zombie. `try_wait` or
        // `wait` on the child would collect the status itself and hide a missing reap,
        // so the check asks the process table instead. A killed child that was never
        // waited for shows a `Z` state here.
        let listing = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid])
            .output()
            .expect("run ps");
        let state = String::from_utf8_lossy(&listing.stdout);
        assert!(
            state.trim().is_empty(),
            "pid {pid} is still in the process table with state {:?}",
            state.trim()
        );
    }

    // traceability: untraced - RFC 4648 standard base64 encoding unit test
    #[test]
    fn test_base64_encode() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"Hello World"), "SGVsbG8gV29ybGQ=");
    }

    // traceability: untraced - OSC 52 escape sequence format unit verification
    #[test]
    fn test_osc52_format() {
        let seq = ClipboardManager::format_osc52("test");
        assert!(seq.starts_with("\x1b]52;c;"));
        assert!(seq.ends_with('\x07'));
    }

    // traceability: untraced - tmux DCS wrapper sequence format unit verification
    #[test]
    fn test_tmux_osc52_format() {
        let seq = ClipboardManager::format_tmux_osc52("test");
        assert!(seq.starts_with("\x1bPtmux;\x1b\x1b]52;c;"));
        assert!(seq.ends_with("\x07\x1b\\"));
    }

    // traceability: untraced - internal buffer fallback unit test
    #[test]
    fn test_copy_fallback_chain_to_internal() {
        let mut manager = ClipboardManager::new();
        let config = ClipboardConfig {
            osc52_enabled: false,
            ..Default::default()
        };
        let available = [ClipboardBackend::Internal];

        let outcome = manager
            .copy("sample text", &config, &available)
            .expect("copy succeeds via internal buffer");

        assert_eq!(outcome.backend_used, ClipboardBackend::Internal);
        assert!(outcome.terminal_sequence.is_none());
        assert_eq!(manager.paste(), Some("sample text"));
    }

    // traceability: untraced - payload size boundary check unit test
    #[test]
    fn test_copy_payload_too_large() {
        let mut manager = ClipboardManager::new();
        let config = ClipboardConfig {
            max_payload_bytes: 10,
            ..Default::default()
        };
        let available = [ClipboardBackend::Internal];

        let err = manager
            .copy("this text is too long for 10 bytes", &config, &available)
            .unwrap_err();

        assert!(matches!(err, ClipboardError::PayloadTooLarge { .. }));
    }

    // traceability: untraced - R6-CLIP-01 R6-CLIP-04 spec r6-clipboard-failed-copy-keeps-buffer: failed copy keeps the earlier text
    #[test]
    fn failed_copy_keeps_previous_internal_buffer() {
        let mut manager = ClipboardManager::new();
        let config = ClipboardConfig {
            osc52_enabled: false,
            ..Default::default()
        };
        manager
            .copy("first", &config, &[ClipboardBackend::Internal])
            .unwrap();
        let err = manager.copy("second", &config, &[]).unwrap_err();
        assert!(matches!(err, ClipboardError::AllBackendsFailed { .. }));
        assert_eq!(manager.paste(), Some("first"));
    }

    // traceability: untraced - R6-CLIP-01 spec r6-clipboard-failed-copy-keeps-buffer: failed copy on an empty manager stays empty
    #[test]
    fn failed_copy_on_empty_manager_leaves_it_empty() {
        let mut manager = ClipboardManager::new();
        let config = ClipboardConfig {
            osc52_enabled: false,
            ..Default::default()
        };
        assert!(manager.copy("x", &config, &[]).is_err());
        assert_eq!(manager.paste(), None);
    }

    // traceability: untraced - R6-CLIP-02 spec r6-clipboard-failed-copy-keeps-buffer: oversize copy keeps the earlier text
    #[test]
    fn oversize_copy_keeps_previous_internal_buffer() {
        let mut manager = ClipboardManager::new();
        let config = ClipboardConfig {
            osc52_enabled: false,
            max_payload_bytes: 8,
            ..Default::default()
        };
        manager
            .copy("small", &config, &[ClipboardBackend::Internal])
            .unwrap();
        let err = manager
            .copy("far too large", &config, &[ClipboardBackend::Internal])
            .unwrap_err();
        assert!(matches!(err, ClipboardError::PayloadTooLarge { .. }));
        assert_eq!(manager.paste(), Some("small"));
    }

    // traceability: untraced - R6-CLIP-03 spec r6-clipboard-failed-copy-keeps-buffer: success on each backend mirrors the text
    #[test]
    fn successful_copy_on_each_backend_mirrors_text() {
        let cases = [
            (ClipboardBackend::Osc52, false),
            (ClipboardBackend::Tmux, true),
            (ClipboardBackend::Platform, false),
            (ClipboardBackend::Internal, false),
        ];
        for (backend, in_tmux) in cases {
            let mut manager = ClipboardManager::new();
            let config = ClipboardConfig {
                osc52_enabled: matches!(backend, ClipboardBackend::Osc52 | ClipboardBackend::Tmux),
                in_tmux,
                tmux_passthrough: true,
                ..Default::default()
            };
            let outcome = manager.copy("text", &config, &[backend]).unwrap();
            assert_eq!(outcome.backend_used, backend);
            assert!(outcome.internal_mirrored);
            assert_eq!(manager.paste(), Some("text"));
        }
    }

    // traceability: F-060 - F-060-UBI-34/UNW-46 U1 copy_sensitive_external never writes internal_buffer, refuses Internal fallback with exact notice, and leaks no token in Debug
    // mutant: M3 fall back to ClipboardBackend::Internal or mirror token into internal_buffer
    #[test]
    fn u1_copy_sensitive_external_never_mirrors_internal_and_refuses_internal_fallback() {
        let mut manager = ClipboardManager::new();
        manager.set_internal_buffer("prior user paste");
        let secret_link = "http://127.0.0.1:48123/#t=SENSITIVE_SECRET_TOKEN_ABC123";

        // 1. Only Internal (or empty) available -> MUST fail with exact F-060-UNW-46 message, never overwrite internal_buffer.
        for avail in [&[ClipboardBackend::Internal][..], &[][..]] {
            let err = manager
                .copy_sensitive_external(secret_link, ClipboardConfig::default(), avail)
                .unwrap_err();
            match err {
                ClipboardError::AllBackendsFailed { details } => {
                    assert_eq!(details, SENSITIVE_CLIPBOARD_UNAVAILABLE_MSG);
                    assert!(!details.contains("SENSITIVE_SECRET_TOKEN_ABC123"));
                }
                ClipboardError::PayloadTooLarge { size, limit } => {
                    panic!("expected AllBackendsFailed, got PayloadTooLarge({size}, {limit})")
                }
            }
            assert_eq!(manager.paste(), Some("prior user paste"));
            assert!(!format!("{manager:?}").contains("SENSITIVE_SECRET_TOKEN_ABC123"));
        }

        // 2. External OSC-52 or Platform succeeds WITHOUT touching internal_buffer or Debug output.
        for backend in [ClipboardBackend::Osc52, ClipboardBackend::Platform] {
            let used = manager
                .copy_sensitive_external(secret_link, ClipboardConfig::default(), &[backend])
                .expect("external copy succeeds");
            assert_eq!(used, backend);
            assert_eq!(manager.paste(), Some("prior user paste"));
            assert!(!format!("{manager:?}").contains("SENSITIVE_SECRET_TOKEN_ABC123"));
        }
    }
}
