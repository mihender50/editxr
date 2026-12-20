//! Bounded read-only Language Server Protocol (`stdio`) client (R935, #661).
//!
//! Spawns a user-configured language server directly over child-process pipes
//! without a shell, frames JSON-RPC 2.0 messages with bounded `Content-Length`
//! headers, synchronizes monotonic document revisions (`initialize`,
//! `initialized`, `didOpen`, `didChange`, `didClose`), collects revision-matched
//! sanitized `publishDiagnostics` entries, and serves bounded read-only `hover`
//! cards at the cursor without mutating reducer state.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use editxr_core::markdown_projection::next_cluster_boundary;
use editxr_core::ConfigSourceLayer;
use editxr_document::BufferRevision;
use editxr_ipc::json::JsonValue;

use crate::config_loader::{validate_lsp_server_spec, LspServerSpec, OpenConfig};

/// Maximum incoming or outgoing LSP JSON-RPC payload size in bytes (INV-011, R935-LSP-05).
pub const MAX_LSP_FRAME_BYTES: usize = 256 * 1024;
/// Maximum total header block bytes before `\r\n\r\n` (INV-011, R935-LSP-05).
pub const MAX_LSP_HEADER_BYTES: usize = 4096;
/// Maximum diagnostics retained per open document revision (INV-011, R935-LSP-03).
pub const MAX_LSP_DIAGNOSTICS: usize = 64;
/// Maximum sanitized diagnostic message byte length (INV-011, R935-LSP-03).
pub const MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES: usize = 256;
/// Maximum lines rendered in a read-only hover overlay card (INV-011, R935-LSP-04).
pub const MAX_LSP_HOVER_LINES: usize = 16;
/// Maximum total sanitized bytes retained for a hover card (INV-011, R935-LSP-04).
pub const MAX_LSP_HOVER_BYTES: usize = 2048;
/// Maximum incoming server frames drained in one editor poll pass (INV-011).
pub const MAX_LSP_MESSAGES_PER_POLL: usize = 16;
/// Bounded timeout for hover replies and child shutdown reaping (R935-LSP-06).
pub const LSP_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(150);
/// Bounded timeout for the initial `initialize` handshake response.
const LSP_INITIALIZE_TIMEOUT: Duration = Duration::from_secs(2);

// FLAKE-SWEEP4 test seam: how often the blocking bounded child wait (`shutdown_child`) ran on this
// thread. The editor poll path must never enter it (R950-LSP-F3); a test asserts an event count,
// not an elapsed time.
#[cfg(test)]
thread_local! {
    static SHUTDOWN_CHILD_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn shutdown_child_calls() -> usize {
    SHUTDOWN_CHILD_CALLS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn reset_shutdown_child_calls() {
    SHUTDOWN_CHILD_CALLS.with(|calls| calls.set(0));
}

/// Maximum definition targets retained in the picker (R935-LSP2, #666).
pub const MAX_LSP_DEFINITION_TARGETS: usize = 32;
/// Response deadline for one `textDocument/definition` request (R935-LSP2-05).
pub const LSP_DEFINITION_TIMEOUT: Duration = Duration::from_secs(2);
/// Maximum document symbols retained in the outline picker (R935-LSP3-03).
pub const MAX_LSP_SYMBOLS: usize = 64;
/// Number of symbol entries moved by Page Up and Page Down (R1063-661-LSPOPG-01/02).
pub const LSP_PICKER_PAGE_ROWS: usize = 8;
/// Maximum outline nesting depth; deeper symbols are dropped, not flattened (R935-LSP3-03).
pub const MAX_LSP_SYMBOL_DEPTH: usize = 4;
/// Maximum displayed graphemes per symbol name (R935-LSP3-03).
pub const MAX_LSP_SYMBOL_NAME_GRAPHEMES: usize = 64;
/// Maximum UTF-8 bytes per symbol name (R935-LSP3-03).
pub const MAX_LSP_SYMBOL_NAME_BYTES: usize = 256;
/// Response deadline for one `textDocument/documentSymbol` request (R935-LSP3-03).
pub const LSP_SYMBOLS_TIMEOUT: Duration = Duration::from_secs(2);
/// Fixed short ASCII tags for LSP `SymbolKind` 1..=26; anything else renders as `?`.
const LSP_SYMBOL_KIND_TAGS: [&str; 26] = [
    "file", "mod", "ns", "pkg", "class", "meth", "prop", "field", "ctor", "enum", "iface", "fn",
    "var", "const", "str", "num", "bool", "arr", "obj", "key", "null", "emem", "struct", "event",
    "op", "tparam",
];
/// Maximum bytes read from one selected definition target (R935-LSP2-03).
pub const MAX_LSP_PREVIEW_READ_BYTES: u64 = 1_048_576;
/// Maximum source lines shown in the definition preview (R935-LSP2-04).
pub const MAX_LSP_PREVIEW_LINES: usize = 11;
/// Maximum displayed characters per preview line (R935-LSP2-04).
pub const MAX_LSP_PREVIEW_LINE_CHARS: usize = 1024;
/// Maximum characters in a path label (R935-LSP2-04).
pub const MAX_LSP_PATH_LABEL_CHARS: usize = 4096;

pub(super) const CHANNEL_CAPACITY: usize = 64;
const MAX_SENT_LOG: usize = 64;
const MAX_LSP_UINTEGER: f64 = 2_147_483_647.0;

/// Why framing or decoding an LSP message failed (R935-LSP-05).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LspFrameError {
    /// Header block was malformed, missing `Content-Length`, or exceeded [`MAX_LSP_HEADER_BYTES`].
    MalformedHeader(String),
    /// Declared or actual frame length exceeded [`MAX_LSP_FRAME_BYTES`].
    OversizedFrame {
        /// Declared or observed payload byte length.
        len: usize,
        /// Configured maximum payload byte length.
        max: usize,
    },
    /// Underlying pipe or UTF-8 decode error.
    Io(String),
}

/// Sanitized, revision-matched diagnostic entry for the active document (R935-LSP-03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnostic {
    /// Zero-based start line in the document.
    pub line: usize,
    /// Zero-based UTF-8 byte column on `line`.
    pub col_utf8: usize,
    /// Zero-based UTF-16 code-unit column reported by the server.
    pub col_utf16: u32,
    /// LSP severity (`1` = Error, `2` = Warning, `3` = Information, `4` = Hint).
    pub severity: u8,
    /// Sanitized, bounded diagnostic message with terminal escapes stripped.
    pub message: String,
}

/// Sanitized, revision-matched read-only hover overlay card (R935-LSP-04).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspHoverCard {
    /// Document revision the hover card was requested and verified against.
    pub revision: BufferRevision,
    /// Zero-based document row where hover was requested.
    pub row: usize,
    /// Zero-based UTF-8 byte offset where hover was requested.
    pub col_utf8: usize,
    /// UTF-16 character column sent to the server.
    pub col_utf16: u32,
    /// Bounded, sanitized lines for the overlay dialog.
    pub lines: Vec<String>,
}

/// Validates a language server launch specification (R935-LSP-01).
///
/// # Errors
///
/// Returns a refusal reason if the specification violates R935-LSP-01.
pub fn validate_server_spec(spec: &LspServerSpec, source: ConfigSourceLayer) -> Result<(), String> {
    validate_lsp_server_spec(spec, source)
}

/// Maps a UTF-8 byte column within `line` to a zero-based UTF-16 code-unit offset (R935-LSP-04).
#[must_use]
pub fn utf8_byte_to_utf16_col(line: &str, utf8_byte_col: usize) -> u32 {
    let mut clamped = utf8_byte_col.min(line.len());
    while clamped > 0 && !line.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let units: usize = line[..clamped].chars().map(char::len_utf16).sum();
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// Maps a zero-based UTF-16 code-unit offset within `line` back to a UTF-8 byte offset (R935-LSP-03).
#[must_use]
pub fn utf16_col_to_utf8_byte(line: &str, utf16_col: u32) -> usize {
    let target = utf16_col as usize;
    let mut seen_utf16 = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        if seen_utf16 >= target {
            return byte_idx;
        }
        seen_utf16 = seen_utf16.saturating_add(ch.len_utf16());
    }
    line.len()
}

fn checked_utf16_col_to_utf8_byte(line: &str, utf16_col: u32) -> Option<usize> {
    let target = utf16_col as usize;
    let mut seen_utf16 = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        if seen_utf16 == target {
            return Some(byte_idx);
        }
        if seen_utf16 > target {
            return None;
        }
        seen_utf16 = seen_utf16.saturating_add(ch.len_utf16());
    }
    (seen_utf16 == target).then_some(line.len())
}

/// Checked UTF-16 to UTF-8 conversion for an outline jump: an exact code-unit boundary maps to
/// its byte offset; a column inside a surrogate pair or past the line clamps to a char boundary.
pub(super) fn checked_utf16_to_utf8_or_clamp(line: &str, utf16_col: u32) -> usize {
    checked_utf16_col_to_utf8_byte(line, utf16_col)
        .unwrap_or_else(|| utf16_col_to_utf8_byte(line, utf16_col))
}

fn parse_lsp_uinteger(val: Option<&JsonValue>) -> Option<u32> {
    let JsonValue::Number(n) = val? else {
        return None;
    };
    if !n.is_finite() || *n < 0.0 || *n > MAX_LSP_UINTEGER || n.fract() != 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(*n as u32)
}

/// Bidi embedding, override and isolate controls and marks (AUD-LSP-04): U+202A to U+202E,
/// U+2066 to U+2069, U+200E, U+200F and U+061C. Server text could use them to reorder what
/// the user sees, for example a path label.
fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
    )
}

/// Strips ANSI/OSC/APC/DCS escape sequences, replaces C0/C1 control characters and bidi
/// controls with a space, and bounds length after replacement (R935-LSP-03, R935-LSP-05,
/// AUD-LSP-04).
#[must_use]
pub fn sanitize_lsp_text(raw: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    let _ = chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']' | 'P' | '^' | '_') => {
                    let _ = chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            let _ = chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    let _ = chars.next();
                }
                None => {}
            }
            continue;
        }
        let clean = if ch.is_control() || is_bidi_control(ch) {
            ' '
        } else {
            ch
        };
        if out.len().saturating_add(clean.len_utf8()) > max_bytes {
            break;
        }
        out.push(clean);
    }
    out
}

/// Encodes a JSON-RPC payload with an LSP `Content-Length` header (R935-LSP-02).
///
/// # Errors
///
/// Returns [`LspFrameError::OversizedFrame`] if `json_body.len() > MAX_LSP_FRAME_BYTES`.
pub fn encode_lsp_frame(json_body: &str) -> Result<Vec<u8>, LspFrameError> {
    let len = json_body.len();
    if len > MAX_LSP_FRAME_BYTES {
        return Err(LspFrameError::OversizedFrame {
            len,
            max: MAX_LSP_FRAME_BYTES,
        });
    }
    Ok(format!("Content-Length: {len}\r\n\r\n{json_body}").into_bytes())
}

/// Reads one `Content-Length` framed JSON-RPC message from `reader` (R935-LSP-05).
///
/// # Errors
///
/// Returns [`LspFrameError`] if headers are malformed, exceed [`MAX_LSP_HEADER_BYTES`],
/// or declare a body exceeding [`MAX_LSP_FRAME_BYTES`].
pub fn read_lsp_frame<R: BufRead>(reader: &mut R) -> Result<Option<String>, LspFrameError> {
    let mut total_header_bytes = 0usize;
    let mut content_length: Option<usize> = None;
    let mut line_buf = Vec::new();

    loop {
        line_buf.clear();
        let n = reader
            .take((MAX_LSP_HEADER_BYTES + 2) as u64)
            .read_until(b'\n', &mut line_buf)
            .map_err(|e| LspFrameError::Io(e.to_string()))?;
        if n == 0 {
            if total_header_bytes == 0 {
                return Ok(None);
            }
            return Err(LspFrameError::MalformedHeader(
                "unexpected EOF inside LSP headers".to_owned(),
            ));
        }
        total_header_bytes = total_header_bytes.saturating_add(n);
        if total_header_bytes > MAX_LSP_HEADER_BYTES {
            return Err(LspFrameError::MalformedHeader(format!(
                "LSP header block exceeds {MAX_LSP_HEADER_BYTES} bytes"
            )));
        }
        let line_str = std::str::from_utf8(&line_buf)
            .map_err(|_| LspFrameError::MalformedHeader("non-UTF-8 LSP header".to_owned()))?;
        let Some(trimmed) = line_str
            .strip_suffix("\r\n")
            .filter(|line| !line.contains('\r'))
        else {
            return Err(LspFrameError::MalformedHeader(
                "LSP header line must end with exactly one CRLF".to_owned(),
            ));
        };
        if trimmed.is_empty() {
            break;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err(LspFrameError::MalformedHeader(
                "malformed LSP header line without ':'".to_owned(),
            ));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let trimmed_value = value.trim();
            if trimmed_value.is_empty() || !trimmed_value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(LspFrameError::MalformedHeader(
                    "invalid Content-Length integer".to_owned(),
                ));
            }
            let parsed = trimmed_value.parse::<usize>().map_err(|_| {
                LspFrameError::MalformedHeader("invalid Content-Length integer".to_owned())
            })?;
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err(LspFrameError::MalformedHeader(
                        "conflicting Content-Length headers".to_owned(),
                    ));
                }
            }
            content_length = Some(parsed);
        }
    }

    let Some(len) = content_length else {
        return Err(LspFrameError::MalformedHeader(
            "missing Content-Length header".to_owned(),
        ));
    };
    if len > MAX_LSP_FRAME_BYTES {
        return Err(LspFrameError::OversizedFrame {
            len,
            max: MAX_LSP_FRAME_BYTES,
        });
    }
    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .map_err(|e| LspFrameError::Io(e.to_string()))?;
    String::from_utf8(body)
        .map(Some)
        .map_err(|_| LspFrameError::Io("LSP payload is not valid UTF-8".to_owned()))
}

#[derive(Debug, Clone)]
pub(super) struct PendingHover {
    pub(super) request_id: u64,
    pub(super) uri: String,
    pub(super) revision: BufferRevision,
    pub(super) row: usize,
    pub(super) col_utf8: usize,
    pub(super) col_utf16: u32,
    pub(super) requested_at: Instant,
}

#[derive(Debug, Clone)]
pub(super) struct PendingDefinition {
    pub(super) request_id: u64,
    pub(super) uri: String,
    pub(super) revision: BufferRevision,
    pub(super) server_generation: u64,
    pub(super) document_generation: u64,
    pub(super) workspace_root: PathBuf,
    pub(super) doc_path: PathBuf,
    pub(super) requested_at: Instant,
}

/// One validated definition location from the server (R935-LSP2-02). Positions are UTF-16.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDefinitionTarget {
    /// Raw `file:` URI naming the target document.
    pub uri: String,
    /// Zero-based start line.
    pub start_line: u32,
    /// Zero-based UTF-16 start character.
    pub start_char: u32,
    /// Zero-based end line.
    pub end_line: u32,
    /// Zero-based UTF-16 end character.
    pub end_char: u32,
}

/// A request-bound, bounded definition result handed to the editor (R935-LSP2-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDefinitionResult {
    /// Revision the request was bound to.
    pub revision: BufferRevision,
    /// Canonical workspace root captured when the request was issued.
    pub workspace_root: PathBuf,
    /// Canonical path of the active file captured when the request was issued.
    pub doc_path: PathBuf,
    /// Targets in server order, at most [`MAX_LSP_DEFINITION_TARGETS`].
    pub targets: Vec<LspDefinitionTarget>,
}

#[derive(Debug, Clone)]
pub(super) struct PendingSymbols {
    pub(super) request_id: u64,
    pub(super) uri: String,
    pub(super) revision: BufferRevision,
    pub(super) server_generation: u64,
    pub(super) document_generation: u64,
    pub(super) line_count: usize,
    pub(super) requested_at: Instant,
}

/// One validated outline entry (R935-LSP3-03). Positions are UTF-16.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSymbolEntry {
    /// Sanitized name, at most 64 graphemes and 256 bytes.
    pub name: String,
    /// Fixed short tag for the symbol kind, or `?`.
    pub kind: &'static str,
    /// Nesting depth, 1 for a top-level symbol, at most [`MAX_LSP_SYMBOL_DEPTH`].
    pub depth: usize,
    /// Zero-based start line of the selection range.
    pub line: u32,
    /// Zero-based UTF-16 start character of the selection range.
    pub character: u32,
}

/// A request-bound, bounded outline handed to the editor (R935-LSP3-03).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspSymbolsResult {
    /// Revision the request was bound to.
    pub revision: BufferRevision,
    /// Entries in pre-order, at most [`MAX_LSP_SYMBOLS`].
    pub symbols: Vec<LspSymbolEntry>,
    /// Whether the server returned more valid symbols than were kept.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LspSessionState {
    Idle,
    Initializing {
        init_request_id: u64,
        started_at: Instant,
    },
    /// `InitializeResult` received but `initialized` is not yet enqueued; nothing may be sent before it.
    InitializedPending {
        since: Instant,
    },
    Ready,
    Failed,
}

impl LspSessionState {
    /// True until the `initialized` notification has been enqueued (R2-B1).
    fn is_handshaking(self) -> bool {
        matches!(
            self,
            Self::Initializing { .. } | Self::InitializedPending { .. }
        )
    }
}

#[derive(Debug, Clone)]
struct DesiredDocument {
    uri: String,
    language_id: String,
    revision: BufferRevision,
    text: String,
    opened_on_server: bool,
}

#[derive(Debug, Clone)]
struct PendingDocumentSync {
    uri: String,
    revision: BufferRevision,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LspSendError {
    Oversized,
    QueueFull,
    Disconnected,
}

/// Read-only stdio LSP client driver owned by [`super::EditorApp`].
pub struct LspClient {
    child: Option<Child>,
    /// Killed child awaiting a nonblocking reap on later polls (R950-LSP-F3).
    reaping: Option<Child>,
    pub(super) outbox: Option<SyncSender<Vec<u8>>>,
    inbox: Option<Receiver<Result<String, LspFrameError>>>,
    writer_failed: Option<Arc<AtomicBool>>,
    state: LspSessionState,
    desired_document: Option<DesiredDocument>,
    pending_sync: Option<PendingDocumentSync>,
    unsynced_revision: Option<BufferRevision>,
    pub(super) active_uri: Option<String>,
    /// URI for which `textDocument/didOpen` was sent and not yet closed (R950-LSP-F1).
    pub(super) opened_uri: Option<String>,
    /// `didClose` deferred by a full outbox; must precede any later `didOpen` (R950-LSP-F1).
    pending_close_uri: Option<String>,
    language_id: String,
    pub(super) last_synced_revision: Option<BufferRevision>,
    next_request_id: u64,
    pub(super) pending_hover: Option<PendingHover>,
    definition_supported: bool,
    server_generation: u64,
    document_generation: u64,
    pending_definition: Option<PendingDefinition>,
    definition_result: Option<LspDefinitionResult>,
    definition_timeout: Duration,
    symbols_supported: bool,
    pending_symbols: Option<PendingSymbols>,
    symbols_result: Option<LspSymbolsResult>,
    symbols_timeout: Duration,
    diagnostics_revision: Option<BufferRevision>,
    diagnostics: Vec<LspDiagnostic>,
    hover: Option<LspHoverCard>,
    last_status: Option<String>,
    sent_messages: Vec<String>,
}

impl std::fmt::Debug for LspClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspClient")
            .field("has_child", &self.child.is_some())
            .field("state", &self.state)
            .field("active_uri", &self.active_uri)
            .field("language_id", &self.language_id)
            .field("last_synced_revision", &self.last_synced_revision)
            .field("diagnostics_count", &self.diagnostics.len())
            .field("has_hover", &self.hover.is_some())
            .field("last_status", &self.last_status)
            .finish_non_exhaustive()
    }
}

impl Default for LspClient {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(clippy::cast_precision_loss)]
fn json_u64(value: u64) -> JsonValue {
    JsonValue::Number(value as f64)
}

#[allow(clippy::cast_precision_loss)]
fn json_usize(value: usize) -> JsonValue {
    JsonValue::Number(value as f64)
}

pub(super) fn file_uri_for(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");
    if !raw.starts_with('/') {
        encoded.push('/');
    }
    for byte in raw.as_bytes() {
        let b = if *byte == b'\\' { b'/' } else { *byte };
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            encoded.push(char::from(b));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded
}

fn percent_decode_uri(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' && idx + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (
                char::from(bytes[idx + 1]).to_digit(16),
                char::from(bytes[idx + 2]).to_digit(16),
            ) {
                #[allow(clippy::cast_possible_truncation)]
                out.push(((hi << 4) | lo) as u8);
                idx += 3;
                continue;
            }
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
#[path = "lsp_uri_identity_bytes_tests.rs"]
mod lsp_uri_identity_bytes_tests;

// URI identity compares decoded bytes: lossy UTF-8 would alias distinct server inputs.
// Invalid or incomplete percent triplets stay literal, matching the preview decoder.
fn percent_decode_identity_bytes(uri: &str) -> Vec<u8> {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' && idx + 2 < bytes.len() {
            let hex = |byte: u8| {
                char::from(byte)
                    .to_digit(16)
                    .and_then(|n| u8::try_from(n).ok())
            };
            if let (Some(hi), Some(lo)) = (hex(bytes[idx + 1]), hex(bytes[idx + 2])) {
                out.push((hi << 4) | lo);
                idx += 3;
                continue;
            }
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    out
}

fn uri_matches(a: &str, b: &str) -> bool {
    a == b || percent_decode_identity_bytes(a) == percent_decode_identity_bytes(b)
}

fn language_id_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => "rust",
        "toml" => "toml",
        "py" => "python",
        "js" => "javascript",
        "ts" => "typescript",
        "json" => "json",
        _ => "markdown",
    }
}

/// Fixed local notice for an envelope refused by `lsp_envelope_is_valid`; it never echoes server text.
const LSP_ENVELOPE_REJECTED: &str = "LSP rejected ambiguous JSON-RPC envelope";

/// R1086-661-LENV-01/02: the top-level JSON-RPC envelope is unambiguous. The root is an object; `jsonrpc` is exactly the string
/// "2.0"; none of the decoded routing keys jsonrpc/id/method/params/result/error repeats (escaped spellings decode to the same
/// key); a supplied `method` is a string and excludes `result`/`error`; a message without a method is a response with exactly one
/// of `result` and `error`. Unknown unique extension fields and everything nested stay opaque.
fn lsp_envelope_is_valid(parsed: &JsonValue) -> bool {
    let JsonValue::Object(fields) = parsed else {
        return false;
    };
    let mut seen = [false; 6];
    for (key, _) in fields {
        let slot = match key.as_str() {
            "jsonrpc" => 0,
            "id" => 1,
            "method" => 2,
            "params" => 3,
            "result" => 4,
            "error" => 5,
            _ => continue,
        };
        if std::mem::replace(&mut seen[slot], true) {
            return false;
        }
    }
    if !matches!(parsed.get("jsonrpc"), Some(JsonValue::String(version)) if version == "2.0") {
        return false;
    }
    let (has_method, has_result, has_error) = (seen[2], seen[4], seen[5]);
    if has_method {
        return matches!(parsed.get("method"), Some(JsonValue::String(_)))
            && !has_result
            && !has_error;
    }
    has_result != has_error
}

impl LspClient {
    /// Creates an unconfigured idle LSP client.
    #[must_use]
    pub fn new() -> Self {
        Self {
            child: None,
            reaping: None,
            outbox: None,
            inbox: None,
            writer_failed: None,
            state: LspSessionState::Idle,
            desired_document: None,
            pending_sync: None,
            unsynced_revision: None,
            active_uri: None,
            opened_uri: None,
            pending_close_uri: None,
            language_id: String::new(),
            last_synced_revision: None,
            next_request_id: 1,
            pending_hover: None,
            definition_supported: false,
            server_generation: 0,
            document_generation: 0,
            pending_definition: None,
            definition_result: None,
            definition_timeout: LSP_DEFINITION_TIMEOUT,
            symbols_supported: false,
            pending_symbols: None,
            symbols_result: None,
            symbols_timeout: LSP_SYMBOLS_TIMEOUT,
            diagnostics_revision: None,
            diagnostics: Vec::new(),
            hover: None,
            last_status: None,
            sent_messages: Vec::new(),
        }
    }

    /// Whether an LSP session or active document URI is configured. A failed session's
    /// URI does not count, so it is inactive once its child is reaped (AUD-LSP-02).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.child.is_some()
            || self.reaping.is_some()
            || self.outbox.is_some()
            || (self.active_uri.is_some() && !matches!(self.state, LspSessionState::Failed))
            || !matches!(self.state, LspSessionState::Idle | LspSessionState::Failed)
    }

    /// Whether a document revision can be handed to this session at all (AUD-LSP-02): an
    /// inactive or failed session gets no document text.
    #[must_use]
    pub fn accepts_document_sync(&self) -> bool {
        self.is_active() && !matches!(self.state, LspSessionState::Failed)
    }

    /// Whether this session's server handles `path`'s language (AUD-LSP-01).
    #[must_use]
    pub fn serves_path(&self, path: &Path) -> bool {
        !self.language_id.is_empty()
            && (self.language_id == "*" || self.language_id == language_id_for_path(path))
    }

    /// Records `revision` as not synchronized without taking its text, because the
    /// document cannot fit one frame (AUD-LSP-02). Projections of older revisions are
    /// retired. Returns the status only when it is not already the current one.
    pub fn mark_document_unsynced(&mut self, revision: BufferRevision) -> Option<String> {
        self.retire_revision_projections();
        self.pending_sync = None;
        self.unsynced_revision = Some(revision);
        let status = format!("LSP: document exceeds {MAX_LSP_FRAME_BYTES} bytes; not synchronized");
        if self.last_status.as_deref() == Some(status.as_str()) {
            return None;
        }
        self.last_status = Some(status.clone());
        Some(status)
    }

    /// Diagnostics, hover, definition and outline belong to one revision.
    fn retire_revision_projections(&mut self) {
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.hover = None;
        self.pending_hover = None;
        self.retire_definition();
        self.retire_symbols();
    }

    /// Configures and optionally starts the stdio language server for `document_path` from `open_config`.
    pub fn configure_for_document(
        &mut self,
        open_config: &OpenConfig,
        document_path: Option<&Path>,
        revision: BufferRevision,
        text: &str,
    ) -> Option<String> {
        if let Some(first_refusal) = open_config.lsp_refusals.first() {
            let clean = sanitize_lsp_text(first_refusal, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES);
            self.last_status = Some(clean.clone());
            self.shutdown_child();
            return Some(clean);
        }
        let path = document_path?;
        let doc_lang = language_id_for_path(path);
        let spec = open_config
            .lsp_servers
            .iter()
            .find(|s| s.language_id == doc_lang || s.language_id == "*")?;
        self.start_server(spec, ConfigSourceLayer::User, path, revision, text)
            .err()
    }

    /// Starts a validated user-layer language server for `document_path` and sends `initialize`.
    ///
    /// # Errors
    ///
    /// Returns the refusal or spawn error message and records it in status.
    pub fn start_server(
        &mut self,
        spec: &LspServerSpec,
        source: ConfigSourceLayer,
        document_path: &Path,
        revision: BufferRevision,
        text: &str,
    ) -> Result<(), String> {
        self.shutdown_child();
        if let Err(reason) = validate_server_spec(spec, source) {
            let clean = sanitize_lsp_text(&reason, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES);
            self.last_status = Some(clean.clone());
            self.state = LspSessionState::Failed;
            return Err(clean);
        }

        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(|err| {
            let msg = sanitize_lsp_text(
                &format!("LSP spawn failed: {err}"),
                MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES,
            );
            self.last_status = Some(msg.clone());
            self.state = LspSessionState::Failed;
            msg
        })?;

        let stdin = child.stdin.take();
        let stdout = child.stdout.take();

        let writer_failed = Arc::new(AtomicBool::new(false));
        let (out_tx, out_rx) = mpsc::sync_channel::<Vec<u8>>(CHANNEL_CAPACITY);
        if let Some(mut child_in) = stdin {
            let writer_flag = Arc::clone(&writer_failed);
            std::thread::spawn(move || {
                while let Ok(frame) = out_rx.recv() {
                    if child_in.write_all(&frame).is_err() || child_in.flush().is_err() {
                        writer_flag.store(true, Ordering::SeqCst);
                        break;
                    }
                }
            });
        }

        let (in_tx, in_rx) = mpsc::sync_channel::<Result<String, LspFrameError>>(CHANNEL_CAPACITY);
        if let Some(child_out) = stdout {
            std::thread::spawn(move || {
                let mut reader = BufReader::new(child_out);
                loop {
                    match read_lsp_frame(&mut reader) {
                        Ok(Some(payload)) => {
                            if in_tx.send(Ok(payload)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(err) => {
                            let _ = in_tx.send(Err(err));
                            break;
                        }
                    }
                }
            });
        }

        let uri = file_uri_for(document_path);
        let root_uri = document_path
            .parent()
            .map_or_else(|| uri.clone(), file_uri_for);
        self.child = Some(child);
        self.outbox = Some(out_tx);
        self.inbox = Some(in_rx);
        self.writer_failed = Some(writer_failed);
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.hover = None;
        self.pending_hover = None;
        self.definition_supported = false;
        self.symbols_supported = false;
        self.server_generation = self.server_generation.saturating_add(1);
        self.retire_definition();
        self.retire_symbols();

        self.send_open_handshake(uri, root_uri, &spec.language_id, revision, text);
        Ok(())
    }

    pub(super) fn send_open_handshake(
        &mut self,
        uri: String,
        root_uri: String,
        language_id: &str,
        revision: BufferRevision,
        text: &str,
    ) {
        self.active_uri = Some(uri.clone());
        self.opened_uri = None;
        self.pending_close_uri = None;
        self.language_id.clone_from(&language_id.to_owned());
        self.last_synced_revision = None;
        self.unsynced_revision = None;
        self.pending_sync = None;
        self.desired_document = Some(DesiredDocument {
            uri,
            language_id: language_id.to_owned(),
            revision,
            text: text.to_owned(),
            opened_on_server: false,
        });

        let init_id = self.alloc_request_id();
        self.state = LspSessionState::Initializing {
            init_request_id: init_id,
            started_at: Instant::now(),
        };
        let init_msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            ("id".to_owned(), json_u64(init_id)),
            (
                "method".to_owned(),
                JsonValue::String("initialize".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![
                    (
                        "processId".to_owned(),
                        JsonValue::Number(f64::from(std::process::id())),
                    ),
                    ("rootUri".to_owned(), JsonValue::String(root_uri)),
                    (
                        "capabilities".to_owned(),
                        JsonValue::Object(vec![(
                            "textDocument".to_owned(),
                            JsonValue::Object(vec![
                                (
                                    "publishDiagnostics".to_owned(),
                                    JsonValue::Object(vec![(
                                        "versionSupport".to_owned(),
                                        JsonValue::Bool(true),
                                    )]),
                                ),
                                (
                                    "definition".to_owned(),
                                    JsonValue::Object(vec![(
                                        "linkSupport".to_owned(),
                                        JsonValue::Bool(true),
                                    )]),
                                ),
                                (
                                    "hover".to_owned(),
                                    JsonValue::Object(vec![(
                                        "contentFormat".to_owned(),
                                        JsonValue::Array(vec![
                                            JsonValue::String("plaintext".to_owned()),
                                            JsonValue::String("markdown".to_owned()),
                                        ]),
                                    )]),
                                ),
                            ]),
                        )]),
                    ),
                ]),
            ),
        ])
        .serialize();
        if self.send_json(&init_msg).is_err() {
            let reason = self
                .last_status
                .clone()
                .unwrap_or_else(|| "LSP initialize could not be sent".to_owned());
            self.fail_session(&reason);
        }
    }

    fn complete_open_after_initialize(&mut self) {
        let initialized_msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            (
                "method".to_owned(),
                JsonValue::String("initialized".to_owned()),
            ),
            ("params".to_owned(), JsonValue::Object(Vec::new())),
        ])
        .serialize();
        match self.send_json(&initialized_msg) {
            Ok(()) => {
                self.state = LspSessionState::Ready;
                self.try_flush_desired_open();
            }
            // Retained: `initialized` is retried from `poll` and nothing may overtake it.
            Err(LspSendError::QueueFull) => {}
            Err(LspSendError::Disconnected | LspSendError::Oversized) => {
                let reason = self
                    .last_status
                    .clone()
                    .unwrap_or_else(|| "LSP initialized could not be sent".to_owned());
                self.fail_session(&reason);
            }
        }
    }

    fn try_flush_desired_open(&mut self) {
        let Some(doc) = self.desired_document.clone() else {
            return;
        };
        if doc.opened_on_server {
            return;
        }
        // R950-LSP-F1: didClose(old) must reach the server before didOpen(new).
        if self.pending_close_uri.is_some() {
            self.try_flush_pending_close();
            if self.pending_close_uri.is_some() {
                self.unsynced_revision = Some(doc.revision);
                return;
            }
        }
        let did_open = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/didOpen".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![(
                    "textDocument".to_owned(),
                    JsonValue::Object(vec![
                        ("uri".to_owned(), JsonValue::String(doc.uri.clone())),
                        (
                            "languageId".to_owned(),
                            JsonValue::String(doc.language_id.clone()),
                        ),
                        ("version".to_owned(), json_u64(doc.revision.get())),
                        ("text".to_owned(), JsonValue::String(doc.text)),
                    ]),
                )]),
            ),
        ])
        .serialize();
        match self.send_json(&did_open) {
            Ok(()) => {
                if let Some(d) = &mut self.desired_document {
                    d.opened_on_server = true;
                }
                self.opened_uri = Some(doc.uri.clone());
                self.active_uri = Some(doc.uri);
                self.last_synced_revision = Some(doc.revision);
                self.unsynced_revision = None;
                self.pending_sync = None;
                self.document_generation = self.document_generation.saturating_add(1);
                self.retire_definition();
                self.retire_symbols();
            }
            Err(LspSendError::QueueFull) => {
                self.unsynced_revision = Some(doc.revision);
            }
            Err(LspSendError::Oversized | LspSendError::Disconnected) => {
                let reason = self
                    .last_status
                    .clone()
                    .unwrap_or_else(|| "LSP didOpen could not be sent".to_owned());
                self.fail_session(&reason);
                self.unsynced_revision = Some(doc.revision);
            }
        }
    }

    fn alloc_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1);
        id
    }

    fn send_json(&mut self, json_body: &str) -> Result<(), LspSendError> {
        let Ok(framed) = encode_lsp_frame(json_body) else {
            self.last_status = Some("LSP outgoing frame exceeded MAX_LSP_FRAME_BYTES".to_owned());
            return Err(LspSendError::Oversized);
        };
        if self
            .writer_failed
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            self.fail_session("LSP outgoing pipe closed");
            return Err(LspSendError::Disconnected);
        }
        if let Some(tx) = &self.outbox {
            match tx.try_send(framed) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    self.last_status =
                        Some("LSP outgoing queue full; synchronization deferred".to_owned());
                    return Err(LspSendError::QueueFull);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    self.fail_session("LSP outgoing pipe disconnected");
                    return Err(LspSendError::Disconnected);
                }
            }
        }
        if self.sent_messages.len() >= MAX_SENT_LOG {
            self.sent_messages.remove(0);
        }
        self.sent_messages.push(json_body.to_owned());
        Ok(())
    }

    // Fixture-only phase setup: own a directly spawned Child before any protocol clock exists.
    // Real poll/try_wait/Drop still own all lifecycle behavior; no Ready state is injected.
    #[cfg(all(test, unix))]
    pub(super) fn fixture_with_owned_child(child: Child) -> Self {
        let mut client = Self::new();
        client.child = Some(child);
        client
    }

    #[cfg(all(test, unix))]
    pub(super) fn fixture_owned_child_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Whether a live child language server process is currently running.
    #[must_use]
    pub fn has_child_process(&self) -> bool {
        self.child.is_some() || self.reaping.is_some()
    }

    /// Latest bounded diagnostic or refusal status message produced by the LSP client.
    #[must_use]
    pub fn last_status(&self) -> Option<&str> {
        self.last_status.as_deref()
    }

    /// Synchronizes a new document revision over stdio (`textDocument/didChange`) without blocking.
    pub fn notify_document_changed(
        &mut self,
        document_path: Option<&Path>,
        revision: BufferRevision,
        text: &str,
    ) {
        let targets_opened_uri = document_path
            .is_none_or(|p| self.opened_uri.as_deref() == Some(file_uri_for(p).as_str()));
        if self
            .last_synced_revision
            .is_some_and(|prev| revision <= prev)
            && targets_opened_uri
            && self.pending_sync.is_none()
            && self.unsynced_revision.is_none()
            && !self.state.is_handshaking()
        {
            return;
        }
        self.retire_revision_projections();

        if self.outbox.is_none()
            && self.active_uri.is_none()
            && matches!(self.state, LspSessionState::Idle)
        {
            return;
        }
        let Some(uri) = document_path
            .map(file_uri_for)
            .or_else(|| self.active_uri.clone())
        else {
            return;
        };
        if matches!(self.state, LspSessionState::Failed) {
            self.unsynced_revision = Some(revision);
            return;
        }
        if self.state.is_handshaking() {
            self.active_uri = Some(uri.clone());
            let lang = if self.language_id.is_empty() {
                document_path
                    .map_or("markdown", language_id_for_path)
                    .to_owned()
            } else {
                self.language_id.clone()
            };
            self.desired_document = Some(DesiredDocument {
                uri,
                language_id: lang,
                revision,
                text: text.to_owned(),
                opened_on_server: false,
            });
            return;
        }
        // R950-LSP-F1: didChange is only legal for the URI that was actually opened.
        if self.opened_uri.as_deref() != Some(uri.as_str()) {
            if let Some(old) = self.opened_uri.take() {
                self.last_synced_revision = None;
                self.pending_sync = None;
                self.send_did_close(old);
                if matches!(self.state, LspSessionState::Failed) {
                    self.unsynced_revision = Some(revision);
                    return;
                }
            }
            match &mut self.desired_document {
                Some(d) if !d.opened_on_server => {
                    d.uri.clone_from(&uri);
                    d.revision = revision;
                    text.clone_into(&mut d.text);
                }
                _ => {
                    let lang = if self.language_id.is_empty() {
                        document_path
                            .map_or("markdown", language_id_for_path)
                            .to_owned()
                    } else {
                        self.language_id.clone()
                    };
                    self.desired_document = Some(DesiredDocument {
                        uri,
                        language_id: lang,
                        revision,
                        text: text.to_owned(),
                        opened_on_server: false,
                    });
                }
            }
            self.try_flush_desired_open();
            return;
        }
        self.send_did_change_snapshot(uri, revision, text);
    }

    fn send_did_change_snapshot(&mut self, uri: String, revision: BufferRevision, text: &str) {
        let msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/didChange".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![
                    (
                        "textDocument".to_owned(),
                        JsonValue::Object(vec![
                            ("uri".to_owned(), JsonValue::String(uri.clone())),
                            ("version".to_owned(), json_u64(revision.get())),
                        ]),
                    ),
                    (
                        "contentChanges".to_owned(),
                        JsonValue::Array(vec![JsonValue::Object(vec![(
                            "text".to_owned(),
                            JsonValue::String(text.to_owned()),
                        )])]),
                    ),
                ]),
            ),
        ])
        .serialize();
        match self.send_json(&msg) {
            Ok(()) => {
                self.active_uri = Some(uri);
                self.last_synced_revision = Some(revision);
                self.pending_sync = None;
                self.unsynced_revision = None;
            }
            Err(LspSendError::QueueFull) => {
                self.unsynced_revision = Some(revision);
                if text.len() <= MAX_LSP_FRAME_BYTES {
                    self.pending_sync = Some(PendingDocumentSync {
                        uri,
                        revision,
                        text: text.to_owned(),
                    });
                }
            }
            Err(LspSendError::Oversized | LspSendError::Disconnected) => {
                self.pending_sync = None;
                self.unsynced_revision = Some(revision);
            }
        }
    }

    fn try_flush_pending_sync(&mut self) {
        if matches!(self.state, LspSessionState::InitializedPending { .. }) {
            self.complete_open_after_initialize();
            return;
        }
        self.try_flush_pending_close();
        if matches!(self.state, LspSessionState::Ready)
            && self
                .desired_document
                .as_ref()
                .is_some_and(|d| !d.opened_on_server)
        {
            self.try_flush_desired_open();
            return;
        }
        let Some(sync) = self.pending_sync.clone() else {
            return;
        };
        let msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/didChange".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![
                    (
                        "textDocument".to_owned(),
                        JsonValue::Object(vec![
                            ("uri".to_owned(), JsonValue::String(sync.uri.clone())),
                            ("version".to_owned(), json_u64(sync.revision.get())),
                        ]),
                    ),
                    (
                        "contentChanges".to_owned(),
                        JsonValue::Array(vec![JsonValue::Object(vec![(
                            "text".to_owned(),
                            JsonValue::String(sync.text),
                        )])]),
                    ),
                ]),
            ),
        ])
        .serialize();
        match self.send_json(&msg) {
            Ok(()) => {
                self.active_uri = Some(sync.uri);
                self.last_synced_revision = Some(sync.revision);
                self.pending_sync = None;
                self.unsynced_revision = None;
            }
            Err(LspSendError::QueueFull) => {}
            Err(LspSendError::Oversized | LspSendError::Disconnected) => {
                self.pending_sync = None;
            }
        }
    }

    /// Sends `textDocument/didClose` for the opened document and clears diagnostics/hover.
    pub fn notify_document_closed(&mut self, _document_path: Option<&Path>) {
        self.active_uri = None;
        // Only a URI that was really opened needs a didClose (R950-LSP-F1).
        let uri = self.opened_uri.take();
        self.last_synced_revision = None;
        self.unsynced_revision = None;
        self.pending_sync = None;
        self.desired_document = None;
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.hover = None;
        self.pending_hover = None;
        self.document_generation = self.document_generation.saturating_add(1);
        self.retire_definition();
        self.retire_symbols();
        let Some(uri) = uri else {
            return;
        };
        if self.state.is_handshaking() || matches!(self.state, LspSessionState::Failed) {
            return;
        }
        self.send_did_close(uri);
    }

    /// Sends `didClose`; a full outbox defers it so it still precedes any later `didOpen` (R950-LSP-F1).
    fn send_did_close(&mut self, uri: String) {
        self.try_flush_pending_close();
        if self.pending_close_uri.is_some() {
            // An earlier close is still queued; keep the newest identity pending.
            self.pending_close_uri = Some(uri);
            return;
        }
        match self.send_json(&did_close_message(&uri)) {
            Ok(()) | Err(LspSendError::Disconnected) => {}
            Err(LspSendError::QueueFull) => self.pending_close_uri = Some(uri),
            Err(LspSendError::Oversized) => {
                let reason = self
                    .last_status
                    .clone()
                    .unwrap_or_else(|| "LSP didClose could not be sent".to_owned());
                self.fail_session(&reason);
            }
        }
    }

    fn try_flush_pending_close(&mut self) {
        let Some(uri) = self.pending_close_uri.clone() else {
            return;
        };
        if !matches!(self.state, LspSessionState::Ready) {
            return;
        }
        match self.send_json(&did_close_message(&uri)) {
            Ok(()) => self.pending_close_uri = None,
            Err(LspSendError::QueueFull | LspSendError::Disconnected) => {}
            Err(LspSendError::Oversized) => {
                let reason = self
                    .last_status
                    .clone()
                    .unwrap_or_else(|| "LSP didClose could not be sent".to_owned());
                self.fail_session(&reason);
            }
        }
    }

    /// Requests a read-only `textDocument/hover` at `(cursor_row, cursor_col_utf8)` for `revision`.
    pub fn request_hover(
        &mut self,
        document_path: Option<&Path>,
        revision: BufferRevision,
        cursor_row: usize,
        cursor_col_utf8: usize,
        line_text: &str,
    ) -> Option<u64> {
        if self.state.is_handshaking() || matches!(self.state, LspSessionState::Failed) {
            self.last_status = Some("LSP hover unavailable: server not ready".to_owned());
            return None;
        }
        if self.unsynced_revision.is_some()
            || ((self.outbox.is_some() || matches!(self.state, LspSessionState::Ready))
                && self.last_synced_revision.is_some()
                && self.last_synced_revision != Some(revision))
        {
            self.last_status =
                Some("LSP hover unavailable: document revision not synchronized".to_owned());
            return None;
        }
        let uri = document_path
            .map(file_uri_for)
            .or_else(|| self.active_uri.clone())?;
        if (self.outbox.is_some() || matches!(self.state, LspSessionState::Ready))
            && self.opened_uri.as_deref() != Some(uri.as_str())
        {
            self.last_status = Some("LSP hover unavailable: document not opened".to_owned());
            return None;
        }
        let col_utf16 = utf8_byte_to_utf16_col(line_text, cursor_col_utf8);
        let request_id = self.alloc_request_id();
        let msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            ("id".to_owned(), json_u64(request_id)),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/hover".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![
                    (
                        "textDocument".to_owned(),
                        JsonValue::Object(vec![("uri".to_owned(), JsonValue::String(uri.clone()))]),
                    ),
                    (
                        "position".to_owned(),
                        JsonValue::Object(vec![
                            ("line".to_owned(), json_usize(cursor_row)),
                            (
                                "character".to_owned(),
                                JsonValue::Number(f64::from(col_utf16)),
                            ),
                        ]),
                    ),
                ]),
            ),
        ])
        .serialize();
        self.send_json(&msg).ok()?;
        self.pending_hover = Some(PendingHover {
            request_id,
            uri,
            revision,
            row: cursor_row,
            col_utf8: cursor_col_utf8,
            col_utf16,
            requested_at: Instant::now(),
        });
        Some(request_id)
    }

    /// Dismisses any visible or pending hover overlay request/card.
    pub fn dismiss_hover(&mut self) {
        self.hover = None;
        self.pending_hover = None;
        self.retire_definition();
        self.retire_symbols();
    }

    /// Retires any pending definition request and unclaimed result (R935-LSP2-05).
    fn retire_definition(&mut self) {
        self.pending_definition = None;
        self.definition_result = None;
    }

    /// Retires any pending outline request and unclaimed result (R935-LSP3-04).
    fn retire_symbols(&mut self) {
        self.pending_symbols = None;
        self.symbols_result = None;
    }

    /// Overrides the outline response deadline (injected by deterministic tests).
    #[cfg(test)]
    pub(super) fn set_symbols_timeout(&mut self, timeout: Duration) {
        self.symbols_timeout = timeout;
    }

    /// Whether an outline request is awaiting its response.
    #[must_use]
    pub fn has_pending_symbols(&self) -> bool {
        self.pending_symbols.is_some()
    }

    /// Takes the request-bound outline produced by the latest matching response.
    pub fn take_symbols_result(&mut self) -> Option<LspSymbolsResult> {
        self.symbols_result.take()
    }

    /// Requests read-only `textDocument/documentSymbol` for the synchronized document (R935-LSP3-01).
    ///
    /// # Errors
    ///
    /// Returns a bounded nonfatal status when the server is not ready, lacks
    /// `documentSymbolProvider`, the document is not synchronized, or a request is pending.
    pub fn request_symbols(
        &mut self,
        document_path: Option<&Path>,
        revision: BufferRevision,
        line_count: usize,
    ) -> Result<u64, String> {
        let refuse = |this: &mut Self, why: &str| -> Result<u64, String> {
            let msg = format!("LSP outline unavailable: {why}");
            this.last_status = Some(msg.clone());
            Err(msg)
        };
        if self.child.is_none()
            || self.state.is_handshaking()
            || matches!(self.state, LspSessionState::Failed | LspSessionState::Idle)
        {
            return refuse(self, "server not ready");
        }
        if !self.symbols_supported {
            return refuse(self, "server lacks document symbol support");
        }
        if self.pending_symbols.is_some() {
            return refuse(self, "request already pending");
        }
        if self.unsynced_revision.is_some() || self.last_synced_revision != Some(revision) {
            return refuse(self, "document revision not synchronized");
        }
        let Some(path) = document_path else {
            return refuse(self, "active document has no file path");
        };
        let uri = file_uri_for(path);
        if (self.outbox.is_some() || matches!(self.state, LspSessionState::Ready))
            && self.opened_uri.as_deref() != Some(uri.as_str())
        {
            return refuse(self, "document not opened");
        }
        self.symbols_result = None;
        let request_id = self.alloc_request_id();
        let msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            ("id".to_owned(), json_u64(request_id)),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/documentSymbol".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![(
                    "textDocument".to_owned(),
                    JsonValue::Object(vec![("uri".to_owned(), JsonValue::String(uri.clone()))]),
                )]),
            ),
        ])
        .serialize();
        if self.send_json(&msg).is_err() {
            return refuse(self, "request could not be sent");
        }
        self.pending_symbols = Some(PendingSymbols {
            request_id,
            uri,
            revision,
            server_generation: self.server_generation,
            document_generation: self.document_generation,
            line_count,
            requested_at: Instant::now(),
        });
        Ok(request_id)
    }

    /// Overrides the definition response deadline (injected by deterministic tests, R935-LSP2-05).
    #[cfg(test)]
    pub(super) fn set_definition_timeout(&mut self, timeout: Duration) {
        self.definition_timeout = timeout;
    }

    /// Whether a definition request is awaiting its response.
    #[must_use]
    pub fn has_pending_definition(&self) -> bool {
        self.pending_definition.is_some()
    }

    /// Test hook: installs an outline result as a matching response would.
    #[cfg(test)]
    pub(super) fn install_symbols_result_for_test(&mut self, result: LspSymbolsResult) {
        self.symbols_result = Some(result);
    }

    /// Test hook: installs a definition result as a matching response would.
    #[cfg(test)]
    pub(super) fn install_definition_result_for_test(&mut self, result: LspDefinitionResult) {
        self.definition_result = Some(result);
    }

    /// Takes the request-bound definition result produced by the latest matching response.
    pub fn take_definition_result(&mut self) -> Option<LspDefinitionResult> {
        self.definition_result.take()
    }

    /// Requests read-only `textDocument/definition` at `(cursor_row, cursor_col_utf8)` (R935-LSP2-01).
    ///
    /// # Errors
    ///
    /// Returns a bounded nonfatal status when the server is not ready, lacks definition support,
    /// the document is not synchronized, or the workspace boundary cannot be captured.
    pub fn request_definition(
        &mut self,
        document_path: Option<&Path>,
        workspace_root: Option<&Path>,
        revision: BufferRevision,
        cursor_row: usize,
        cursor_col_utf8: usize,
        line_text: &str,
    ) -> Result<u64, String> {
        let refuse = |this: &mut Self, why: &str| -> Result<u64, String> {
            let msg = format!("LSP definition unavailable: {why}");
            this.last_status = Some(msg.clone());
            Err(msg)
        };
        if self.child.is_none()
            || self.state.is_handshaking()
            || matches!(self.state, LspSessionState::Failed | LspSessionState::Idle)
        {
            return refuse(self, "server not ready");
        }
        if !self.definition_supported {
            return refuse(self, "server lacks definition support");
        }
        if self.unsynced_revision.is_some() || self.last_synced_revision != Some(revision) {
            return refuse(self, "document revision not synchronized");
        }
        let Some(path) = document_path else {
            return refuse(self, "active document has no file path");
        };
        let (root, doc_path) = match capture_workspace(workspace_root, path) {
            Ok(captured) => captured,
            Err(why) => return refuse(self, &why),
        };
        let uri = file_uri_for(path);
        if (self.outbox.is_some() || matches!(self.state, LspSessionState::Ready))
            && self.opened_uri.as_deref() != Some(uri.as_str())
        {
            return refuse(self, "document not opened");
        }
        let col_utf16 = utf8_byte_to_utf16_col(line_text, cursor_col_utf8);
        // A new request supersedes the pending identity; its late response is ignored.
        self.retire_definition();
        let request_id = self.alloc_request_id();
        let msg = JsonValue::Object(vec![
            ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
            ("id".to_owned(), json_u64(request_id)),
            (
                "method".to_owned(),
                JsonValue::String("textDocument/definition".to_owned()),
            ),
            (
                "params".to_owned(),
                JsonValue::Object(vec![
                    (
                        "textDocument".to_owned(),
                        JsonValue::Object(vec![("uri".to_owned(), JsonValue::String(uri.clone()))]),
                    ),
                    (
                        "position".to_owned(),
                        JsonValue::Object(vec![
                            ("line".to_owned(), json_usize(cursor_row)),
                            (
                                "character".to_owned(),
                                JsonValue::Number(f64::from(col_utf16)),
                            ),
                        ]),
                    ),
                ]),
            ),
        ])
        .serialize();
        if self.send_json(&msg).is_err() {
            return refuse(self, "request could not be sent");
        }
        self.pending_definition = Some(PendingDefinition {
            request_id,
            uri,
            revision,
            server_generation: self.server_generation,
            document_generation: self.document_generation,
            workspace_root: root,
            doc_path,
            requested_at: Instant::now(),
        });
        Ok(request_id)
    }

    /// Polls non-blocking incoming server frames, pending sync retries, child exit status, and hover timeouts.
    pub fn poll(
        &mut self,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
        line_lookup: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        let mut latest_notice = None;
        self.try_flush_pending_sync();

        let mut received = Vec::new();
        let mut channel_disconnected = false;
        if let Some(rx) = &self.inbox {
            for _ in 0..MAX_LSP_MESSAGES_PER_POLL {
                match rx.try_recv() {
                    Ok(item) => received.push(item),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        channel_disconnected = true;
                        break;
                    }
                }
            }
        }
        for item in received {
            match item {
                Ok(raw_json) => {
                    if let Some(status) = self.handle_incoming_json(
                        &raw_json,
                        document_path,
                        current_revision,
                        &line_lookup,
                    ) {
                        latest_notice = Some(status);
                    }
                }
                Err(err) => {
                    let status = match err {
                        LspFrameError::OversizedFrame { len, max } => {
                            format!("LSP rejected oversized frame ({len} > {max} bytes)")
                        }
                        LspFrameError::MalformedHeader(reason) => {
                            format!(
                                "LSP rejected malformed header: {}",
                                sanitize_lsp_text(&reason, 120)
                            )
                        }
                        LspFrameError::Io(reason) => {
                            format!("LSP transport error: {}", sanitize_lsp_text(&reason, 120))
                        }
                    };
                    self.last_status = Some(status.clone());
                    latest_notice = Some(status);
                }
            }
        }

        self.check_timeouts_and_child_status(channel_disconnected, &mut latest_notice);
        latest_notice
    }

    fn check_timeouts_and_child_status(
        &mut self,
        channel_disconnected: bool,
        latest_notice: &mut Option<String>,
    ) {
        if self
            .pending_hover
            .as_ref()
            .is_some_and(|p| p.requested_at.elapsed() >= LSP_SHUTDOWN_TIMEOUT)
        {
            self.pending_hover = None;
            let msg = "LSP hover request timed out".to_owned();
            self.last_status = Some(msg.clone());
            if latest_notice.is_none() {
                *latest_notice = Some(msg);
            }
        }

        if self
            .pending_definition
            .as_ref()
            .is_some_and(|p| p.requested_at.elapsed() >= self.definition_timeout)
        {
            self.pending_definition = None;
            let msg = "LSP definition request timed out".to_owned();
            self.last_status = Some(msg.clone());
            if latest_notice.is_none() {
                *latest_notice = Some(msg);
            }
        }

        if self
            .pending_symbols
            .as_ref()
            .is_some_and(|p| p.requested_at.elapsed() >= self.symbols_timeout)
        {
            self.pending_symbols = None;
            let msg = "LSP outline request timed out".to_owned();
            self.last_status = Some(msg.clone());
            if latest_notice.is_none() {
                *latest_notice = Some(msg);
            }
        }

        if let LspSessionState::Initializing {
            started_at: begun, ..
        }
        | LspSessionState::InitializedPending { since: begun } = self.state
        {
            if begun.elapsed() >= LSP_INITIALIZE_TIMEOUT {
                let msg = "LSP initialize timed out".to_owned();
                self.fail_session(&msg);
                if latest_notice.is_none() {
                    *latest_notice = Some(msg);
                }
            }
        }

        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                    let msg = "LSP server exited".to_owned();
                    self.fail_session(&msg);
                    if latest_notice.is_none() {
                        *latest_notice = Some(msg);
                    }
                }
                Ok(None) if channel_disconnected => {
                    let msg = "LSP server pipe closed".to_owned();
                    self.fail_session(&msg);
                    if latest_notice.is_none() {
                        *latest_notice = Some(msg);
                    }
                }
                Ok(None) => {}
            }
        }

        // R950-LSP-F2: a dead writer pipe is terminal even if no further send happens.
        if !matches!(self.state, LspSessionState::Failed)
            && self
                .writer_failed
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            let msg = "LSP outgoing pipe closed".to_owned();
            self.fail_session(&msg);
            if latest_notice.is_none() {
                *latest_notice = Some(msg);
            }
        }
        self.advance_reaping();
    }

    /// Feeds one raw JSON-RPC message from the language server (used by both the pipe reader and deterministic tests).
    pub fn handle_incoming_json(
        &mut self,
        raw_json: &str,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
        line_lookup: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        if raw_json.len() > MAX_LSP_FRAME_BYTES {
            let msg = format!(
                "LSP rejected oversized frame ({} > {MAX_LSP_FRAME_BYTES} bytes)",
                raw_json.len()
            );
            self.last_status = Some(msg.clone());
            return Some(msg);
        }
        let Ok(parsed) = JsonValue::parse(raw_json) else {
            let msg = "LSP rejected malformed JSON-RPC payload".to_owned();
            self.last_status = Some(msg.clone());
            return Some(msg);
        };

        if !lsp_envelope_is_valid(&parsed) {
            // R1086-661-LENV: nothing below runs: no pending identity is consumed, no projection changes, no reply is sent.
            self.last_status = Some(LSP_ENVELOPE_REJECTED.to_owned());
            return Some(LSP_ENVELOPE_REJECTED.to_owned());
        }

        if let Some(method) = parsed.get("method").and_then(JsonValue::as_str) {
            // A publishDiagnostics message that carries an id is a server REQUEST (it expects a reply), not a notification.
            if method == "textDocument/publishDiagnostics" && parsed.get("id").is_none() {
                return self.handle_publish_diagnostics(
                    &parsed,
                    document_path,
                    current_revision,
                    line_lookup,
                );
            }
            // A server notification has no id: nothing to refuse and nothing to report
            // ($/progress, window/logMessage); the status line is left alone (AUD-LSP-03).
            let req_id = parsed.get("id").cloned()?;
            // Any server-initiated request or mutation (including workspace/applyEdit or workspace/executeCommand)
            // is strictly refused in this read-only client (R935-LSP-05).
            let err_reply = JsonValue::Object(vec![
                ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
                ("id".to_owned(), req_id),
                (
                    "error".to_owned(),
                    JsonValue::Object(vec![
                        ("code".to_owned(), JsonValue::Number(-32601.0)),
                        (
                            "message".to_owned(),
                            JsonValue::String(
                                "read-only LSP client refuses server-initiated request".to_owned(),
                            ),
                        ),
                    ]),
                ),
            ])
            .serialize();
            let _ = self.send_json(&err_reply);
            let safe_method = sanitize_lsp_text(method, 64);
            let refusal = format!("LSP refused server-initiated {safe_method} (read-only client)");
            self.last_status = Some(refusal.clone());
            return Some(refusal);
        }

        if let Some(resp_id) = parsed.get("id").and_then(JsonValue::as_u64) {
            return self.handle_jsonrpc_response(resp_id, &parsed, document_path, current_revision);
        }
        None
    }

    fn handle_jsonrpc_response(
        &mut self,
        resp_id: u64,
        parsed: &JsonValue,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
    ) -> Option<String> {
        if let LspSessionState::Initializing {
            init_request_id, ..
        } = self.state
        {
            if resp_id == init_request_id {
                if let Some(err_obj) = parsed.get("error") {
                    let raw_err = err_obj
                        .get("message")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("server returned error");
                    let msg = format!("LSP initialize failed: {}", sanitize_lsp_text(raw_err, 120));
                    self.fail_session(&msg);
                    return Some(msg);
                }
                if parsed.get("result").is_some() {
                    self.definition_supported = parsed
                        .get("result")
                        .and_then(|r| r.get("capabilities"))
                        .and_then(|c| c.get("definitionProvider"))
                        .is_some_and(|p| match p {
                            JsonValue::Bool(b) => *b,
                            JsonValue::Object(_) => true,
                            _ => false,
                        });
                    self.symbols_supported = parsed
                        .get("result")
                        .and_then(|r| r.get("capabilities"))
                        .and_then(|c| c.get("documentSymbolProvider"))
                        .is_some_and(|p| match p {
                            JsonValue::Bool(b) => *b,
                            JsonValue::Object(_) => true,
                            _ => false,
                        });
                    self.state = LspSessionState::InitializedPending {
                        since: Instant::now(),
                    };
                    self.complete_open_after_initialize();
                    return None;
                }
            }
            return None;
        }

        if self
            .pending_definition
            .as_ref()
            .is_some_and(|p| p.request_id == resp_id)
        {
            return self.handle_definition_response(parsed, document_path, current_revision);
        }

        if self
            .pending_symbols
            .as_ref()
            .is_some_and(|p| p.request_id == resp_id)
        {
            return self.handle_symbols_response(parsed, document_path, current_revision);
        }

        if let Some(pending) = &self.pending_hover {
            if pending.request_id == resp_id {
                let pending = self.pending_hover.take()?;
                if self.unsynced_revision.is_some() {
                    return None;
                }
                let expected_uri = document_path
                    .map(file_uri_for)
                    .or_else(|| self.active_uri.clone());
                if pending.revision != current_revision
                    || !expected_uri
                        .as_deref()
                        .is_some_and(|exp| uri_matches(exp, &pending.uri))
                {
                    return None;
                }
                if let Some(result) = parsed.get("result") {
                    let lines = extract_hover_lines(result);
                    if !lines.is_empty() {
                        self.hover = Some(LspHoverCard {
                            revision: current_revision,
                            row: pending.row,
                            col_utf8: pending.col_utf8,
                            col_utf16: pending.col_utf16,
                            lines,
                        });
                    }
                }
            }
        }
        None
    }

    fn handle_definition_response(
        &mut self,
        parsed: &JsonValue,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
    ) -> Option<String> {
        let pending = self.pending_definition.take()?;
        // Join the response to its request identity; anything superseded is dropped silently.
        let expected_uri = document_path
            .map(file_uri_for)
            .or_else(|| self.active_uri.clone());
        if pending.server_generation != self.server_generation
            || pending.document_generation != self.document_generation
            || pending.revision != current_revision
            || self.unsynced_revision.is_some()
            || self.last_synced_revision != Some(pending.revision)
            || !expected_uri
                .as_deref()
                .is_some_and(|exp| uri_matches(exp, &pending.uri))
        {
            return None;
        }
        let notice = if let Some(err) = parsed.get("error") {
            let raw = err
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("server returned error");
            format!("LSP definition failed: {}", sanitize_lsp_text(raw, 120))
        } else {
            match parse_definition_result(parsed.get("result")) {
                Ok(targets) if targets.is_empty() => "LSP: no definition found".to_owned(),
                Ok(targets) => {
                    let msg = format!("LSP: {} definition target(s)", targets.len());
                    self.definition_result = Some(LspDefinitionResult {
                        revision: pending.revision,
                        workspace_root: pending.workspace_root,
                        doc_path: pending.doc_path,
                        targets,
                    });
                    msg
                }
                Err(why) => format!("LSP definition refused: {why}"),
            }
        };
        self.last_status = Some(notice.clone());
        Some(notice)
    }

    fn handle_symbols_response(
        &mut self,
        parsed: &JsonValue,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
    ) -> Option<String> {
        let pending = self.pending_symbols.take()?;
        // Join the response to its request identity; anything superseded is dropped silently.
        let expected_uri = document_path
            .map(file_uri_for)
            .or_else(|| self.active_uri.clone());
        if pending.server_generation != self.server_generation
            || pending.document_generation != self.document_generation
            || pending.revision != current_revision
            || self.unsynced_revision.is_some()
            || self.last_synced_revision != Some(pending.revision)
            || !expected_uri
                .as_deref()
                .is_some_and(|exp| uri_matches(exp, &pending.uri))
        {
            return None;
        }
        let notice = if let Some(err) = parsed.get("error") {
            let raw = err
                .get("message")
                .and_then(JsonValue::as_str)
                .unwrap_or("server returned error");
            format!("LSP outline failed: {}", sanitize_lsp_text(raw, 120))
        } else {
            match parse_document_symbols(parsed.get("result"), &pending.uri, pending.line_count) {
                Ok((symbols, _)) if symbols.is_empty() => "LSP: no symbols found".to_owned(),
                Ok((symbols, truncated)) => {
                    let msg = format!("LSP: {} symbol(s)", symbols.len());
                    self.symbols_result = Some(LspSymbolsResult {
                        revision: pending.revision,
                        symbols,
                        truncated,
                    });
                    msg
                }
                Err(why) => format!("LSP outline refused: {why}"),
            }
        };
        self.last_status = Some(notice.clone());
        Some(notice)
    }

    fn handle_publish_diagnostics(
        &mut self,
        parsed: &JsonValue,
        document_path: Option<&Path>,
        current_revision: BufferRevision,
        line_lookup: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        if self.state.is_handshaking()
            || matches!(self.state, LspSessionState::Failed)
            || self.unsynced_revision == Some(current_revision)
        {
            return None;
        }
        let params = parsed.get("params")?;
        // Refuse ambiguous consumed fields before selecting any value or publishing state.
        let JsonValue::Object(fields) = params else {
            return None;
        };
        let mut seen = 0_u8;
        for (key, _) in fields {
            let bit = match key.as_str() {
                "uri" => 1,
                "version" => 2,
                "diagnostics" => 4,
                _ => 0,
            };
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
        }
        let uri = params.get("uri").and_then(JsonValue::as_str)?;
        let expected_uri = document_path
            .map(file_uri_for)
            .or_else(|| self.active_uri.clone())?;
        if !uri_matches(uri, &expected_uri) {
            return None;
        }
        let version = parse_lsp_uinteger(params.get("version")).map(u64::from)?;
        if version != current_revision.get() {
            return None;
        }
        let items = params.get("diagnostics").and_then(JsonValue::as_array)?;
        let mut out = Vec::with_capacity(items.len().min(MAX_LSP_DIAGNOSTICS));
        let mut line_cache = PublishLineCache::new(&line_lookup);
        for item in items {
            if out.len() >= MAX_LSP_DIAGNOSTICS {
                break;
            }
            if let Some(diag) = try_diagnostic_from_publish_item(item, &mut line_cache) {
                out.push(diag);
            }
        }
        self.diagnostics = out;
        self.diagnostics_revision = Some(current_revision);
        let summary = if let Some(first) = self.diagnostics.first() {
            let msg = format!(
                "LSP ({} diag): L{}: {}",
                self.diagnostics.len(),
                first.line.saturating_add(1),
                first.message
            );
            sanitize_lsp_text(&msg, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES)
        } else {
            "LSP: 0 diagnostics".to_owned()
        };
        self.last_status = Some(summary.clone());
        Some(summary)
    }

    /// Feeds one raw wire frame (`Content-Length: ...\r\n\r\n...`) into the client.
    pub fn handle_incoming_wire_frame(
        &mut self,
        wire_bytes: &[u8],
        document_path: Option<&Path>,
        current_revision: BufferRevision,
        line_lookup: impl Fn(usize) -> Option<String>,
    ) -> Option<String> {
        let mut cursor = Cursor::new(wire_bytes);
        match read_lsp_frame(&mut cursor) {
            Ok(Some(json_body)) => {
                self.handle_incoming_json(&json_body, document_path, current_revision, line_lookup)
            }
            Ok(None) => None,
            Err(LspFrameError::OversizedFrame { len, max }) => {
                let msg = format!("LSP rejected oversized frame ({len} > {max} bytes)");
                self.last_status = Some(msg.clone());
                Some(msg)
            }
            Err(LspFrameError::MalformedHeader(reason)) => {
                let msg = format!(
                    "LSP rejected malformed header: {}",
                    sanitize_lsp_text(&reason, 120)
                );
                self.last_status = Some(msg.clone());
                Some(msg)
            }
            Err(LspFrameError::Io(reason)) => {
                let msg = format!(
                    "LSP rejected unreadable frame: {}",
                    sanitize_lsp_text(&reason, 120)
                );
                self.last_status = Some(msg.clone());
                Some(msg)
            }
        }
    }

    /// Current revision-matched diagnostics for `current_revision`.
    #[must_use]
    pub fn diagnostics(&self, current_revision: BufferRevision) -> &[LspDiagnostic] {
        if self.diagnostics_revision == Some(current_revision)
            && self.unsynced_revision != Some(current_revision)
        {
            &self.diagnostics
        } else {
            &[]
        }
    }

    /// Injects revision-matched diagnostics directly in unit tests without spawning a server.
    #[cfg(test)]
    pub(super) fn inject_diagnostics_for_test(
        &mut self,
        revision: BufferRevision,
        diagnostics: Vec<LspDiagnostic>,
    ) {
        self.diagnostics_revision = Some(revision);
        self.diagnostics = diagnostics
            .into_iter()
            .take(MAX_LSP_DIAGNOSTICS)
            .map(|mut d| {
                d.message = sanitize_lsp_text(&d.message, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES);
                d
            })
            .collect();
    }

    /// Active revision-matched hover overlay card for `current_revision`.
    #[must_use]
    pub fn active_hover(&self, current_revision: BufferRevision) -> Option<&LspHoverCard> {
        if self.unsynced_revision == Some(current_revision) {
            return None;
        }
        self.hover
            .as_ref()
            .filter(|card| card.revision == current_revision)
    }

    /// Sent JSON-RPC messages recorded for inspection / outgoing verification.
    #[must_use]
    pub fn sent_messages(&self) -> &[String] {
        &self.sent_messages
    }

    /// Compact status bar tag when diagnostics are present for `current_revision`.
    #[must_use]
    pub fn status_tag(&self, current_revision: BufferRevision) -> Option<String> {
        let active = self.diagnostics(current_revision);
        if active.is_empty() {
            None
        } else {
            Some(format!("LSP:{}", active.len()))
        }
    }

    /// Single terminal-failure transition (R950-LSP-F2): clears all synchronization and
    /// projection state, closes the outgoing pipe and starts child teardown without blocking.
    fn fail_session(&mut self, reason: &str) {
        self.state = LspSessionState::Failed;
        self.pending_close_uri = None;
        self.desired_document = None;
        self.opened_uri = None;
        self.pending_sync = None;
        self.last_synced_revision = None;
        self.pending_hover = None;
        self.retire_definition();
        self.retire_symbols();
        self.hover = None;
        self.diagnostics.clear();
        self.diagnostics_revision = None;
        self.outbox = None;
        self.inbox = None;
        self.writer_failed = None;
        self.last_status = Some(reason.to_owned());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            if matches!(child.try_wait(), Ok(None)) {
                self.reaping = Some(child);
            }
        }
    }

    /// Nonblocking reap of a killed child; called from every `poll` (R950-LSP-F3).
    fn advance_reaping(&mut self) {
        if let Some(child) = self.reaping.as_mut() {
            if !matches!(child.try_wait(), Ok(None)) {
                self.reaping = None;
            }
        }
    }

    fn shutdown_child(&mut self) {
        #[cfg(test)]
        SHUTDOWN_CHILD_CALLS.with(|calls| calls.set(calls.get() + 1));
        self.outbox = None;
        self.inbox = None;
        self.writer_failed = None;
        if let Some(mut child) = self.reaping.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + LSP_SHUTDOWN_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = child.kill();
                        let reap_deadline = Instant::now() + LSP_SHUTDOWN_TIMEOUT;
                        while Instant::now() < reap_deadline {
                            if !matches!(child.try_wait(), Ok(None)) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        return;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.shutdown_child();
    }
}

fn did_close_message(uri: &str) -> String {
    JsonValue::Object(vec![
        ("jsonrpc".to_owned(), JsonValue::String("2.0".to_owned())),
        (
            "method".to_owned(),
            JsonValue::String("textDocument/didClose".to_owned()),
        ),
        (
            "params".to_owned(),
            JsonValue::Object(vec![(
                "textDocument".to_owned(),
                JsonValue::Object(vec![("uri".to_owned(), JsonValue::String(uri.to_owned()))]),
            )]),
        ),
    ])
    .serialize()
}

enum HoverEscState {
    Ground,
    Esc,
    Csi,
    StrBody,
    StrEsc,
}

fn sanitize_hover_multiline_lines(raw_text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current_line = String::new();
    let mut total_bytes = 0usize;
    let mut has_open_line = false;
    let mut line_truncated = false;
    let mut state = HoverEscState::Ground;
    let mut chars = raw_text.chars().peekable();

    while let Some(ch) = chars.next() {
        let mut emit_line_break = false;
        match state {
            HoverEscState::Ground => match ch {
                '\x1b' => state = HoverEscState::Esc,
                '\r' if chars.peek() == Some(&'\n') => {
                    let _ = chars.next();
                    emit_line_break = true;
                }
                '\n' => emit_line_break = true,
                _ => {
                    has_open_line = true;
                    let clean = if ch.is_control() || is_bidi_control(ch) {
                        ' '
                    } else {
                        ch
                    };
                    if !line_truncated
                        && total_bytes.saturating_add(clean.len_utf8()) <= MAX_LSP_HOVER_BYTES
                    {
                        total_bytes = total_bytes.saturating_add(clean.len_utf8());
                        current_line.push(clean);
                    } else {
                        line_truncated = true;
                    }
                }
            },
            HoverEscState::Esc => match ch {
                '[' => state = HoverEscState::Csi,
                ']' | 'P' | '^' | '_' => state = HoverEscState::StrBody,
                '\x1b' => {}
                '\r' if chars.peek() == Some(&'\n') => {
                    let _ = chars.next();
                    state = HoverEscState::Ground;
                    emit_line_break = true;
                }
                '\n' => {
                    state = HoverEscState::Ground;
                    emit_line_break = true;
                }
                _ => state = HoverEscState::Ground,
            },
            HoverEscState::Csi => {
                if ch == '\x1b' {
                    state = HoverEscState::Esc;
                } else if ('@'..='~').contains(&ch) {
                    state = HoverEscState::Ground;
                }
            }
            HoverEscState::StrBody => {
                if ch == '\x07' {
                    state = HoverEscState::Ground;
                } else if ch == '\x1b' {
                    state = HoverEscState::StrEsc;
                }
            }
            HoverEscState::StrEsc => {
                if matches!(ch, '\\' | '\x07') {
                    state = HoverEscState::Ground;
                } else if ch != '\x1b' {
                    state = HoverEscState::StrBody;
                }
            }
        }

        if emit_line_break {
            if lines.len() < MAX_LSP_HOVER_LINES {
                lines.push(std::mem::take(&mut current_line));
            }
            has_open_line = false;
            line_truncated = false;
            if lines.len() >= MAX_LSP_HOVER_LINES || total_bytes >= MAX_LSP_HOVER_BYTES {
                break;
            }
        }
    }

    if has_open_line && lines.len() < MAX_LSP_HOVER_LINES {
        lines.push(current_line);
    }
    lines
}

/// Whether an object repeats a decoded field that hover extraction consumes (`contents` or
/// `value`). Other repeated names stay opaque.
fn hover_consumed_field_repeats(val: &JsonValue, key: &str) -> bool {
    let JsonValue::Object(fields) = val else {
        return false;
    };
    fields
        .iter()
        .filter(|(name, _)| name == key)
        .nth(1)
        .is_some()
}

fn extract_hover_lines(result: &JsonValue) -> Vec<String> {
    // An ambiguous consumed field gives no lines, so no card is published (#661).
    if hover_consumed_field_repeats(result, "contents") {
        return Vec::new();
    }
    let Some(contents) = result.get("contents") else {
        return Vec::new();
    };
    if let Some(s) = contents.as_str() {
        return sanitize_hover_multiline_lines(s);
    }
    if hover_consumed_field_repeats(contents, "value") {
        return Vec::new();
    }
    if let Some(val) = contents.get("value").and_then(JsonValue::as_str) {
        return sanitize_hover_multiline_lines(val);
    }
    let Some(arr) = contents.as_array() else {
        return Vec::new();
    };
    let considered = arr.iter().take(MAX_LSP_HOVER_LINES);
    if considered
        .clone()
        .any(|item| hover_consumed_field_repeats(item, "value"))
    {
        return Vec::new();
    }
    let joined = considered
        .filter_map(|item| {
            item.as_str()
                .or_else(|| item.get("value").and_then(JsonValue::as_str))
        })
        .collect::<Vec<_>>()
        .join("\n");
    sanitize_hover_multiline_lines(&joined)
}

// Coordinate routing keys are compared after JSON decoding. Unknown fields stay opaque.
fn unique_lsp_coordinate_field<'a>(val: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    let JsonValue::Object(fields) = val else {
        return None;
    };
    let mut matches = fields.iter().filter(|(name, _)| name == key);
    let (_, value) = matches.next()?;
    matches.next().is_none().then_some(value)
}

/// Whether a diagnostic item repeats a decoded consumed name (`range`, `severity` or `message`).
/// Unknown names stay opaque, repeated or not.
fn diagnostic_item_repeats_consumed_field(item: &JsonValue) -> bool {
    let JsonValue::Object(fields) = item else {
        return false;
    };
    let mut seen = 0_u8;
    for (key, _) in fields {
        let bit = match key.as_str() {
            "range" => 1,
            "severity" => 2,
            "message" => 4,
            _ => 0,
        };
        if seen & bit != 0 {
            return true;
        }
        seen |= bit;
    }
    false
}

const SPARSE_SURROGATE_LIMIT: usize = 4_096;

#[cfg(test)]
std::thread_local! {
    static PUBLISH_LINE_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PUBLISH_LINE_BYTES_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn reset_publish_line_scans() {
    PUBLISH_LINE_SCANS.with(|c| c.set(0));
    PUBLISH_LINE_BYTES_SCANNED.with(|c| c.set(0));
}

#[cfg(test)]
fn publish_line_scans() -> usize {
    PUBLISH_LINE_SCANS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn publish_line_bytes_scanned() -> usize {
    PUBLISH_LINE_BYTES_SCANNED.with(std::cell::Cell::get)
}

#[cfg(test)]
fn record_publish_line_scan() {
    PUBLISH_LINE_SCANS.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(not(test))]
fn record_publish_line_scan() {}

#[cfg(test)]
fn record_publish_line_bytes(bytes: usize) {
    PUBLISH_LINE_BYTES_SCANNED.with(|c| c.set(c.get().saturating_add(bytes)));
}

#[cfg(not(test))]
fn record_publish_line_bytes(_bytes: usize) {}

enum SurrogateInteriors {
    Sparse(Vec<u32>),
    Bitset(Vec<u64>),
}

impl SurrogateInteriors {
    fn is_interior(&self, col_utf16: u32) -> bool {
        match self {
            Self::Sparse(offsets) => offsets.binary_search(&col_utf16).is_ok(),
            Self::Bitset(bits) => {
                let idx = col_utf16 as usize;
                bits.get(idx / 64)
                    .is_some_and(|&word| (word & (1_u64 << (idx % 64))) != 0)
            }
        }
    }
}

enum CachedPublishLine {
    Missing,
    Ascii {
        len: usize,
    },
    Unicode {
        utf16_len: usize,
        byte_len: usize,
        surrogates: SurrogateInteriors,
    },
}

impl CachedPublishLine {
    fn is_valid_utf16_boundary(&self, col_utf16: u32) -> bool {
        let target = col_utf16 as usize;
        match self {
            Self::Missing => false,
            Self::Ascii { len } => target <= *len,
            Self::Unicode {
                utf16_len,
                surrogates,
                ..
            } => target <= *utf16_len && !surrogates.is_interior(col_utf16),
        }
    }
}

fn record_surrogate_interior(
    interior: usize,
    sparse: &mut Vec<u32>,
    bitset: &mut Option<Vec<u64>>,
) {
    if let Some(bits) = bitset.as_mut() {
        set_surrogate_bit(bits, interior);
    } else if sparse.len() < SPARSE_SURROGATE_LIMIT {
        if let Ok(offset) = u32::try_from(interior) {
            sparse.push(offset);
        }
    } else {
        let mut bits = vec![0_u64; (interior / 64).saturating_add(1)];
        for &prev in sparse.iter() {
            set_surrogate_bit(&mut bits, prev as usize);
        }
        sparse.clear();
        set_surrogate_bit(&mut bits, interior);
        *bitset = Some(bits);
    }
}

struct PartialLineScan {
    next_byte: usize,
    seen_utf16: usize,
    saw_non_ascii: bool,
    sparse: Vec<u32>,
    bitset: Option<Vec<u64>>,
}

impl PartialLineScan {
    fn new() -> Self {
        Self {
            next_byte: 0,
            seen_utf16: 0,
            saw_non_ascii: false,
            sparse: Vec::new(),
            bitset: None,
        }
    }

    fn advance_to_boundary(
        mut self,
        line: &str,
        target: usize,
    ) -> Result<(usize, StartLineScan), CachedPublishLine> {
        let bytes = line.as_bytes();
        let mut passed_without_match = self.seen_utf16 > target;

        if !self.saw_non_ascii {
            let limit = if passed_without_match {
                bytes.len()
            } else {
                self.next_byte
                    .saturating_add(target.saturating_sub(self.seen_utf16))
                    .min(bytes.len())
            };
            let slice = &bytes[self.next_byte..limit];
            if let Some(rel_non_ascii) = slice.iter().position(|b| !b.is_ascii()) {
                record_publish_line_bytes(rel_non_ascii);
                self.next_byte = self.next_byte.saturating_add(rel_non_ascii);
                self.seen_utf16 = self.seen_utf16.saturating_add(rel_non_ascii);
                self.saw_non_ascii = true;
            } else {
                record_publish_line_bytes(slice.len());
                self.next_byte = limit;
                self.seen_utf16 = self.seen_utf16.saturating_add(slice.len());
                if !passed_without_match
                    && self.seen_utf16 == target
                    && self.next_byte < bytes.len()
                {
                    return Ok((self.next_byte, StartLineScan::Prefix(self)));
                }
                if self.next_byte == bytes.len() {
                    let cached = CachedPublishLine::Ascii { len: bytes.len() };
                    return if !passed_without_match && self.seen_utf16 == target {
                        Ok((bytes.len(), StartLineScan::Complete(cached)))
                    } else {
                        Err(cached)
                    };
                }
            }
        }

        let base = self.next_byte;
        for (rel_byte, ch) in line[base..].char_indices() {
            let byte_idx = base.saturating_add(rel_byte);
            if !passed_without_match && self.seen_utf16 == target {
                record_publish_line_bytes(byte_idx.saturating_sub(base));
                self.next_byte = byte_idx;
                return Ok((byte_idx, StartLineScan::Prefix(self)));
            }
            let units = ch.len_utf16();
            if units == 2 {
                record_surrogate_interior(
                    self.seen_utf16.saturating_add(1),
                    &mut self.sparse,
                    &mut self.bitset,
                );
            }
            self.seen_utf16 = self.seen_utf16.saturating_add(units);
            if self.seen_utf16 > target && !passed_without_match {
                passed_without_match = true;
            }
        }
        record_publish_line_bytes(bytes.len().saturating_sub(base));
        let seen_utf16 = self.seen_utf16;
        let cached = self.into_cached(bytes.len());
        if !passed_without_match && seen_utf16 == target {
            Ok((bytes.len(), StartLineScan::Complete(cached)))
        } else {
            Err(cached)
        }
    }

    fn finish(mut self, line: &str) -> CachedPublishLine {
        let bytes = line.as_bytes();
        if !self.saw_non_ascii {
            let tail = &bytes[self.next_byte..];
            if let Some(rel_non_ascii) = tail.iter().position(|b| !b.is_ascii()) {
                record_publish_line_bytes(rel_non_ascii);
                self.next_byte = self.next_byte.saturating_add(rel_non_ascii);
                self.seen_utf16 = self.seen_utf16.saturating_add(rel_non_ascii);
                self.saw_non_ascii = true;
            } else {
                record_publish_line_bytes(tail.len());
                return CachedPublishLine::Ascii { len: bytes.len() };
            }
        }
        let base = self.next_byte;
        for ch in line[base..].chars() {
            let units = ch.len_utf16();
            if units == 2 {
                record_surrogate_interior(
                    self.seen_utf16.saturating_add(1),
                    &mut self.sparse,
                    &mut self.bitset,
                );
            }
            self.seen_utf16 = self.seen_utf16.saturating_add(units);
        }
        record_publish_line_bytes(bytes.len().saturating_sub(base));
        self.into_cached(bytes.len())
    }

    fn into_cached(self, byte_len: usize) -> CachedPublishLine {
        let surrogates = match self.bitset {
            Some(bits) => SurrogateInteriors::Bitset(bits),
            None => SurrogateInteriors::Sparse(self.sparse),
        };
        CachedPublishLine::Unicode {
            utf16_len: self.seen_utf16,
            byte_len,
            surrogates,
        }
    }
}

/// Resumable single-pass scan state for a cold line (R1089B-01).
///
/// Combines ASCII-prefix detection with UTF-16 boundary scanning under one cursor
/// (`next_byte`) so no byte of a cold line is ever traversed twice, whether the line
/// is pure ASCII, starts with a long ASCII prefix before a trailing astral character,
/// or is dropped on malformed/reversed/same-line/cross-line `range.end`.
enum StartLineScan {
    Complete(CachedPublishLine),
    Prefix(PartialLineScan),
}

impl StartLineScan {
    /// Single-pass UTF-16 boundary check: returns `Ok((utf8_byte, resumable_scan))` when
    /// valid, or `Err(CachedPublishLine)` built in the same scan when invalid.
    fn scan_start(line: &str, col_utf16: u32) -> Result<(usize, Self), CachedPublishLine> {
        record_publish_line_scan();
        PartialLineScan::new().advance_to_boundary(line, col_utf16 as usize)
    }

    /// Validates a same-line `end_col >= start_col` by resuming from the existing scan
    /// without re-scanning the already-visited prefix or recording another line scan.
    fn check_same_line_end(self, line: &str, end_col: u32) -> Result<(), CachedPublishLine> {
        match self {
            Self::Complete(cached) => {
                if cached.is_valid_utf16_boundary(end_col) {
                    Ok(())
                } else {
                    Err(cached)
                }
            }
            Self::Prefix(partial) => partial
                .advance_to_boundary(line, end_col as usize)
                .map(|_| ()),
        }
    }

    /// Completes the cached line metadata by scanning only the unvisited suffix.
    fn finish_cache(self, line: &str) -> CachedPublishLine {
        match self {
            Self::Complete(cached) => cached,
            Self::Prefix(partial) => partial.finish(line),
        }
    }
}

fn set_surrogate_bit(bits: &mut Vec<u64>, index: usize) {
    let word = index / 64;
    if bits.len() <= word {
        bits.resize(word.saturating_add(1), 0);
    }
    bits[word] |= 1_u64 << (index % 64);
}

/// Frame-local line-boundary cache for `LspClient::handle_publish_diagnostics` (R1089B-01).
///
/// Populated lazily whenever a diagnostic is dropped, guaranteeing at most one lookup/scan
/// per distinct dropped line across arbitrarily many dropped entries while keeping retained
/// lookups bounded by `2 * MAX_LSP_DIAGNOSTICS` and preserving existing per-retained lookup counts.
struct PublishLineCache<'a, F: Fn(usize) -> Option<String>> {
    line_lookup: &'a F,
    entries: HashMap<usize, CachedPublishLine>,
}

impl<'a, F: Fn(usize) -> Option<String>> PublishLineCache<'a, F> {
    fn new(line_lookup: &'a F) -> Self {
        Self {
            line_lookup,
            entries: HashMap::new(),
        }
    }

    fn get(&self, line: usize) -> Option<&CachedPublishLine> {
        self.entries.get(&line)
    }

    fn insert_missing(&mut self, line: usize) {
        self.entries.insert(line, CachedPublishLine::Missing);
    }

    fn insert_cached(&mut self, line: usize, entry: CachedPublishLine) {
        self.entries.insert(line, entry);
    }

    fn resolve_retained_utf8_col(&self, line: usize, col_utf16: u32) -> Option<usize> {
        match self.entries.get(&line)? {
            CachedPublishLine::Missing => None,
            CachedPublishLine::Ascii { len } => {
                let target = col_utf16 as usize;
                (target <= *len).then_some(target)
            }
            CachedPublishLine::Unicode {
                utf16_len,
                byte_len,
                ..
            } => {
                let target = col_utf16 as usize;
                if target == 0 {
                    return Some(0);
                }
                if target == *utf16_len {
                    return Some(*byte_len);
                }
                let text = (self.line_lookup)(line)?;
                record_publish_line_scan();
                let resolved = checked_utf16_col_to_utf8_byte(&text, col_utf16);
                record_publish_line_bytes(resolved.unwrap_or(text.len()));
                resolved
            }
        }
    }
}

fn validate_publish_range_end<F: Fn(usize) -> Option<String>>(
    range: Option<&JsonValue>,
    start_line_u32: u32,
    start_col_utf16: u32,
    fetched_start: Option<(String, StartLineScan)>,
    line_cache: &mut PublishLineCache<'_, F>,
) -> bool {
    let start_row = start_line_u32 as usize;
    let Some((end_line, end_col)) =
        parse_lsp_position(range.and_then(|r| unique_lsp_coordinate_field(r, "end")))
    else {
        if let Some((text, scan)) = fetched_start {
            line_cache.insert_cached(start_row, scan.finish_cache(&text));
        }
        return false;
    };
    if (start_line_u32, start_col_utf16) > (end_line, end_col) {
        if let Some((text, scan)) = fetched_start {
            line_cache.insert_cached(start_row, scan.finish_cache(&text));
        }
        return false;
    }
    let end_row = end_line as usize;
    if end_row == start_row {
        if let Some((text, scan)) = fetched_start {
            return match scan.check_same_line_end(&text, end_col) {
                Ok(()) => true,
                Err(cached) => {
                    line_cache.insert_cached(start_row, cached);
                    false
                }
            };
        }
        return line_cache
            .get(end_row)
            .is_some_and(|cached| cached.is_valid_utf16_boundary(end_col));
    }
    let end_ok = if let Some(cached_end) = line_cache.get(end_row) {
        cached_end.is_valid_utf16_boundary(end_col)
    } else if let Some(end_text) = (line_cache.line_lookup)(end_row) {
        match StartLineScan::scan_start(&end_text, end_col) {
            Ok(_) => true,
            Err(cached) => {
                line_cache.insert_cached(end_row, cached);
                false
            }
        }
    } else {
        line_cache.insert_missing(end_row);
        false
    };
    if !end_ok {
        if let Some((text, scan)) = fetched_start {
            line_cache.insert_cached(start_row, scan.finish_cache(&text));
        }
    }
    end_ok
}

/// Skip items that repeat a consumed name before any lookup or first-value read.
fn try_diagnostic_from_publish_item<F: Fn(usize) -> Option<String>>(
    item: &JsonValue,
    line_cache: &mut PublishLineCache<'_, F>,
) -> Option<LspDiagnostic> {
    if diagnostic_item_repeats_consumed_field(item) {
        return None;
    }
    let range = item.get("range");
    let start = range.and_then(|r| r.get("start"));
    let line_u32 = parse_lsp_uinteger(start.and_then(|s| s.get("line")))?;
    let col_utf16 = parse_lsp_uinteger(start.and_then(|s| s.get("character")))?;
    let line = line_u32 as usize;

    let mut fetched_start: Option<(String, StartLineScan)> = None;
    let start_col_utf8: Option<usize> = if let Some(cached) = line_cache.get(line) {
        if !cached.is_valid_utf16_boundary(col_utf16) {
            return None;
        }
        None
    } else {
        let Some(text) = (line_cache.line_lookup)(line) else {
            line_cache.insert_missing(line);
            return None;
        };
        match StartLineScan::scan_start(&text, col_utf16) {
            Ok((byte_col, scan)) => {
                fetched_start = Some((text, scan));
                Some(byte_col)
            }
            Err(cached) => {
                line_cache.insert_cached(line, cached);
                return None;
            }
        }
    };

    if range.and_then(|r| r.get("end")).is_some()
        && !validate_publish_range_end(range, line_u32, col_utf16, fetched_start, line_cache)
    {
        return None;
    }

    let col_utf8 = match start_col_utf8 {
        Some(col) => col,
        None => line_cache.resolve_retained_utf8_col(line, col_utf16)?,
    };
    let severity = u8::try_from(
        parse_lsp_uinteger(item.get("severity"))
            .unwrap_or(1)
            .clamp(1, 4),
    )
    .unwrap_or(1);
    let raw_msg = item
        .get("message")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let message = sanitize_lsp_text(raw_msg, MAX_LSP_DIAGNOSTIC_MESSAGE_BYTES);
    Some(LspDiagnostic {
        line,
        col_utf8,
        col_utf16,
        severity,
        message,
    })
}

fn parse_lsp_position(val: Option<&JsonValue>) -> Option<(u32, u32)> {
    let val = val?;
    Some((
        parse_lsp_uinteger(unique_lsp_coordinate_field(val, "line"))?,
        parse_lsp_uinteger(unique_lsp_coordinate_field(val, "character"))?,
    ))
}

fn parse_lsp_range(val: Option<&JsonValue>) -> Option<((u32, u32), (u32, u32))> {
    let val = val?;
    let start = parse_lsp_position(unique_lsp_coordinate_field(val, "start"))?;
    let end = parse_lsp_position(unique_lsp_coordinate_field(val, "end"))?;
    (start <= end).then_some((start, end))
}

fn parse_definition_entry(entry: &JsonValue) -> Result<LspDefinitionTarget, String> {
    let (uri, range) = if let Some(target_uri) = entry.get("targetUri") {
        // LocationLink: the selection range must lie inside the target range.
        let uri = target_uri.as_str();
        let full = parse_lsp_range(entry.get("targetRange"));
        let sel = parse_lsp_range(entry.get("targetSelectionRange"));
        match (uri, full, sel) {
            (Some(uri), Some(full), Some(sel)) if sel.0 >= full.0 && sel.1 <= full.1 => (uri, sel),
            _ => return Err("malformed LocationLink".to_owned()),
        }
    } else {
        match (
            entry.get("uri").and_then(JsonValue::as_str),
            parse_lsp_range(entry.get("range")),
        ) {
            (Some(uri), Some(range)) => (uri, range),
            _ => return Err("malformed Location".to_owned()),
        }
    };
    if uri.chars().count() > MAX_LSP_PATH_LABEL_CHARS {
        return Err("target URI exceeds the path label limit".to_owned());
    }
    Ok(LspDefinitionTarget {
        uri: uri.to_owned(),
        start_line: range.0 .0,
        start_char: range.0 .1,
        end_line: range.1 .0,
        end_char: range.1 .1,
    })
}

/// Normalizes a `textDocument/definition` result into a bounded target list (R935-LSP2-02).
/// Equal URI strings and selected ranges appear once, in first-occurrence order (PV-LSPDEDUP).
///
/// # Errors
///
/// Returns a bounded reason for malformed entries, reversed ranges, link selections outside their
/// target range, or more than [`MAX_LSP_DEFINITION_TARGETS`] entries.
pub fn parse_definition_result(
    result: Option<&JsonValue>,
) -> Result<Vec<LspDefinitionTarget>, String> {
    match result {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(JsonValue::Array(items)) => {
            if items.len() > MAX_LSP_DEFINITION_TARGETS {
                return Err(format!(
                    "size limit: more than {MAX_LSP_DEFINITION_TARGETS} targets"
                ));
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                // Validate even duplicate-looking entries before comparing the normalized target.
                // The raw bound above keeps this stable, exact-value scan small.
                let target = parse_definition_entry(item)?;
                if !out.contains(&target) {
                    out.push(target);
                }
            }
            Ok(out)
        }
        Some(obj @ JsonValue::Object(_)) if obj.get("uri").is_some() => {
            Ok(vec![parse_definition_entry(obj)?])
        }
        Some(_) => Err("unsupported result shape".to_owned()),
    }
}

/// Captures the canonical workspace root and active file, requiring containment (R935-LSP2-03).
///
/// # Errors
///
/// Returns a bounded reason when either path cannot be canonicalized or the file escapes the root.
pub fn capture_workspace(
    explicit_root: Option<&Path>,
    document_path: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let doc = document_path
        .canonicalize()
        .map_err(|_| "active file cannot be resolved".to_owned())?;
    let root_src = match explicit_root {
        Some(root) => root.to_path_buf(),
        None => doc
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "active file has no parent directory".to_owned())?,
    };
    let root = root_src
        .canonicalize()
        .map_err(|_| "workspace root cannot be resolved".to_owned())?;
    if !doc.starts_with(&root) {
        return Err("active file is outside the workspace root".to_owned());
    }
    Ok((root, doc))
}

fn strict_percent_decode(raw: &str) -> Option<Vec<u8>> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%' {
            let hi = char::from(*bytes.get(idx + 1)?).to_digit(16)?;
            let lo = char::from(*bytes.get(idx + 2)?).to_digit(16)?;
            #[allow(clippy::cast_possible_truncation)]
            out.push(((hi << 4) | lo) as u8);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    Some(out)
}

/// Resolves a definition target URI to a canonical regular file inside `workspace_root`
/// without reading its content (R935-LSP2-03).
///
/// # Errors
///
/// Refuses non-`file:` schemes, remote authorities, NULs, undecodable paths, missing targets,
/// non-regular files, and anything whose canonical path leaves `workspace_root`.
pub fn resolve_definition_target(uri: &str, workspace_root: &Path) -> Result<PathBuf, String> {
    let Some(rest) = uri.strip_prefix("file://") else {
        return Err("target is not a local file: URI".to_owned());
    };
    if !rest.starts_with('/') {
        return Err("target has a remote authority".to_owned());
    }
    if rest.contains(['?', '#']) {
        return Err("target URI has a query or fragment".to_owned());
    }
    let decoded =
        strict_percent_decode(rest).ok_or_else(|| "target URI is malformed".to_owned())?;
    if decoded.contains(&0) {
        return Err("target path contains NUL".to_owned());
    }
    let text = String::from_utf8(decoded).map_err(|_| "target path is not UTF-8".to_owned())?;
    let canonical = Path::new(&text)
        .canonicalize()
        .map_err(|_| "target file is missing".to_owned())?;
    if !canonical.starts_with(workspace_root) {
        return Err("target is outside the workspace".to_owned());
    }
    let meta = std::fs::metadata(&canonical).map_err(|_| "target file is missing".to_owned())?;
    if !meta.is_file() {
        return Err("target is not a regular file".to_owned());
    }
    Ok(canonical)
}

/// Reads at most [`MAX_LSP_PREVIEW_READ_BYTES`] from `path`, refusing larger files (R935-LSP2-03).
///
/// # Errors
///
/// Returns a size-limit notice for oversize files and a bounded reason for I/O errors.
pub fn read_target_bounded(path: &Path) -> Result<Vec<u8>, String> {
    // On Unix the open must not wait for a FIFO peer: a regular path replaced by a FIFO after
    // `resolve_definition_target` would otherwise block the synchronous preview in `open`.
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| "target file cannot be read".to_owned())?;
    // The type check is on the acquired descriptor, so no path swap can slip between check and read.
    let metadata = file
        .metadata()
        .map_err(|_| "target file cannot be read".to_owned())?;
    if !metadata.is_file() {
        return Err("target is not a regular file".to_owned());
    }
    let len = metadata.len();
    if len > MAX_LSP_PREVIEW_READ_BYTES {
        return Err(format!(
            "size limit: target exceeds {MAX_LSP_PREVIEW_READ_BYTES} bytes"
        ));
    }
    #[cfg(test)]
    lsp_preview_regular_file_tests::before_read(&file);
    let mut buf = Vec::new();
    file.take(MAX_LSP_PREVIEW_READ_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "target file cannot be read".to_owned())?;
    if buf.len() as u64 > MAX_LSP_PREVIEW_READ_BYTES {
        return Err(format!(
            "size limit: target exceeds {MAX_LSP_PREVIEW_READ_BYTES} bytes"
        ));
    }
    Ok(buf)
}

/// Builds the bounded, sanitized preview lines for `target` from `bytes` (R935-LSP2-03, R935-LSP2-04).
///
/// # Errors
///
/// Refuses non-UTF-8 content and any line or UTF-16 position outside the bytes, including
/// positions inside a surrogate pair.
pub fn build_preview_lines(
    bytes: &[u8],
    target: &LspDefinitionTarget,
) -> Result<Vec<String>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "target is not UTF-8 text".to_owned())?;
    if (target.start_line, target.start_char) > (target.end_line, target.end_char) {
        return Err("target range is reversed".to_owned());
    }
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let check = |line: u32, ch: u32| -> Result<(), String> {
        let l = lines
            .get(line as usize)
            .ok_or_else(|| "target range is outside the file".to_owned())?;
        checked_utf16_col_to_utf8_byte(l, ch)
            .map(|_| ())
            .ok_or_else(|| "target range is outside the line".to_owned())
    };
    check(target.start_line, target.start_char)?;
    check(target.end_line, target.end_char)?;
    let first = target.start_line as usize;
    let mut out = Vec::new();
    for (offset, raw) in lines
        .iter()
        .skip(first)
        .take(MAX_LSP_PREVIEW_LINES)
        .enumerate()
    {
        let clean = sanitize_lsp_text(raw, MAX_LSP_PREVIEW_LINE_CHARS * 4);
        let shown: String = clean.chars().take(MAX_LSP_PREVIEW_LINE_CHARS).collect();
        out.push(format!("{:>5} | {shown}", first + offset + 1));
    }
    Ok(out)
}

/// Sanitized, bounded path label for a target (R935-LSP2-04).
#[must_use]
pub fn definition_label(target: &LspDefinitionTarget) -> String {
    let decoded = percent_decode_uri(target.uri.strip_prefix("file://").unwrap_or(&target.uri));
    let clean = sanitize_lsp_text(&decoded, MAX_LSP_PATH_LABEL_CHARS * 4);
    let shown: String = clean.chars().take(MAX_LSP_PATH_LABEL_CHARS).collect();
    format!(
        "L{}:C{} {shown}",
        u64::from(target.start_line) + 1,
        u64::from(target.start_char) + 1
    )
}

/// Read-only picker and preview overlay state for `lsp.definition` (R935-LSP2-04).
///
/// Holds presentation data only; it is never a second document of record.
#[derive(Debug, Clone)]
pub struct LspDefinitionOverlay {
    result: LspDefinitionResult,
    selected: usize,
    preview_lines: Vec<String>,
    preview_source: Option<&'static str>,
    notice: Option<String>,
}

impl LspDefinitionOverlay {
    /// Creates the picker for `result`.
    #[must_use]
    pub fn new(result: LspDefinitionResult) -> Self {
        Self {
            result,
            selected: 0,
            preview_lines: Vec::new(),
            preview_source: None,
            notice: None,
        }
    }

    /// Document revision the overlay was opened against.
    #[must_use]
    pub fn revision(&self) -> BufferRevision {
        self.result.revision
    }

    /// Targets in server order.
    #[must_use]
    pub fn targets(&self) -> &[LspDefinitionTarget] {
        &self.result.targets
    }

    /// Highlighted target index.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Current preview body lines (empty until a target is selected).
    #[must_use]
    pub fn preview_lines(&self) -> &[String] {
        &self.preview_lines
    }

    /// Moves the highlight; clears nothing in the editor.
    pub fn move_selection(&mut self, down: bool) {
        let last = self.result.targets.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(1).min(last)
        } else {
            self.selected.saturating_sub(1)
        };
    }

    /// Selects the first definition target (`0`); clears nothing in the editor (R1062-661-LSPDEF-01).
    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    /// Selects the last definition target (`targets.len().saturating_sub(1)`); clears nothing in the editor (R1062-661-LSPDEF-02).
    pub fn select_last(&mut self) {
        self.selected = self.result.targets.len().saturating_sub(1);
    }

    /// Moves the highlight by one page without wrapping or loading a preview.
    pub fn move_page(&mut self, down: bool) {
        let last = self.result.targets.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(LSP_PICKER_PAGE_ROWS).min(last)
        } else {
            self.selected.saturating_sub(LSP_PICKER_PAGE_ROWS)
        };
    }

    /// Loads the highlighted target's preview; `buffer_bytes` supplies the captured current buffer.
    ///
    /// Returns the bounded unavailable reason on refusal. Never writes a file or touches a Session.
    ///
    /// # Errors
    ///
    /// Returns the bounded reason the preview is unavailable.
    pub fn select(&mut self, buffer_bytes: impl FnOnce() -> Vec<u8>) -> Result<(), String> {
        self.preview_lines.clear();
        self.preview_source = None;
        self.notice = None;
        let outcome = self.load_selected(buffer_bytes);
        match outcome {
            Ok((lines, source)) => {
                self.preview_lines = lines;
                self.preview_source = Some(source);
                Ok(())
            }
            Err(why) => {
                let msg = format!("LSP definition unavailable: {why}");
                self.notice = Some(msg.clone());
                Err(msg)
            }
        }
    }

    fn load_selected(
        &self,
        buffer_bytes: impl FnOnce() -> Vec<u8>,
    ) -> Result<(Vec<String>, &'static str), String> {
        let target = self
            .result
            .targets
            .get(self.selected)
            .ok_or_else(|| "no target selected".to_owned())?;
        let path = resolve_definition_target(&target.uri, &self.result.workspace_root)?;
        let (bytes, source) = if path == self.result.doc_path {
            let bytes = buffer_bytes();
            if bytes.len() as u64 > MAX_LSP_PREVIEW_READ_BYTES {
                return Err(format!(
                    "size limit: target exceeds {MAX_LSP_PREVIEW_READ_BYTES} bytes"
                ));
            }
            (bytes, "current buffer")
        } else {
            (read_target_bounded(&path)?, "on-disk snapshot")
        };
        Ok((build_preview_lines(&bytes, target)?, source))
    }

    /// Dialog lines: picker rows, then the preview or an unavailable notice.
    #[must_use]
    pub fn render_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "LSP: Preview Definition ({} target(s))  Up/Down select, Enter preview, Esc close",
            self.result.targets.len()
        )];
        for (idx, target) in self.result.targets.iter().enumerate() {
            let cursor = if idx == self.selected { ">" } else { " " };
            out.push(format!("{cursor} {}", definition_label(target)));
        }
        if let Some(source) = self.preview_source {
            out.push(format!("Preview ({source}, read-only)"));
            out.extend(self.preview_lines.iter().cloned());
        }
        if let Some(notice) = &self.notice {
            out.push(sanitize_lsp_text(notice, 240));
        }
        out
    }

    /// Dialog lines that fit `capacity` rows, with the index of the selected row among them
    /// (AUD-SURFACE-03). The title row stays when there is room; the target list scrolls so
    /// the selection is always drawn; when the preview exists it takes the rows the unselected
    /// targets give up instead of being clipped away.
    #[must_use]
    pub fn render_window(&self, capacity: usize) -> (Vec<String>, usize) {
        let full = self.render_lines();
        let targets = self.result.targets.len();
        if capacity == 0 {
            return (Vec::new(), 0);
        }
        if full.len() <= capacity {
            return (full, self.selected.saturating_add(1));
        }
        let selected_row =
            |idx: usize| full.get(idx.saturating_add(1)).cloned().unwrap_or_default();
        if capacity == 1 || targets == 0 {
            // No room for the title: the selected target alone.
            return (
                vec![selected_row(self.selected.min(targets.saturating_sub(1)))],
                0,
            );
        }
        let tail = &full[1 + targets..];
        let remaining = capacity - 1;
        let list_cap = if tail.is_empty() {
            remaining
        } else {
            remaining.saturating_sub(tail.len()).clamp(1, remaining)
        }
        .min(targets);
        let selected = self.selected.min(targets - 1);
        let start = if selected >= list_cap {
            selected + 1 - list_cap
        } else {
            0
        };
        let mut out = vec![full[0].clone()];
        out.extend(full[1 + start..1 + start + list_cap].iter().cloned());
        let selected_line = 1 + (selected - start);
        let tail_room = remaining - list_cap;
        out.extend(tail.iter().take(tail_room).cloned());
        (out, selected_line)
    }
}

/// Clips `raw` to [`MAX_LSP_SYMBOL_NAME_GRAPHEMES`] graphemes and [`MAX_LSP_SYMBOL_NAME_BYTES`]
/// bytes without splitting a grapheme (R935-LSP3-03).
fn clip_symbol_name(raw: &str) -> String {
    let clean = sanitize_lsp_text(raw, MAX_LSP_FRAME_BYTES.min(4 * MAX_LSP_SYMBOL_NAME_BYTES));
    let mut end = 0usize;
    let mut graphemes = 0usize;
    while end < clean.len() && graphemes < MAX_LSP_SYMBOL_NAME_GRAPHEMES {
        let next = next_cluster_boundary(&clean, end);
        if next <= end || next > MAX_LSP_SYMBOL_NAME_BYTES {
            break;
        }
        end = next;
        graphemes += 1;
    }
    clean[..end].to_owned()
}

fn symbol_kind_tag(kind: Option<&JsonValue>) -> &'static str {
    parse_lsp_uinteger(kind)
        .and_then(|k| usize::try_from(k).ok())
        .and_then(|k| k.checked_sub(1))
        .and_then(|k| LSP_SYMBOL_KIND_TAGS.get(k).copied())
        .unwrap_or("?")
}

// SED-01/02: inspect only consumed decoded names; extension payloads stay opaque.
fn unique_symbol_fields(value: &JsonValue, names: &[&str]) -> bool {
    let JsonValue::Object(fields) = value else {
        return false;
    };
    names
        .iter()
        .all(|key| fields.iter().filter(|(name, _)| name == key).count() <= 1)
}

struct SymbolWalk<'a> {
    doc_uri: &'a str,
    line_count: usize,
    out: Vec<LspSymbolEntry>,
    truncated: bool,
}

impl SymbolWalk<'_> {
    /// Stores one entry; returns false once the cap is hit so callers stop scanning.
    fn push(
        &mut self,
        name: &JsonValue,
        kind: Option<&JsonValue>,
        depth: usize,
        pos: (u32, u32),
    ) -> bool {
        if usize::try_from(pos.0).map_or(true, |line| line >= self.line_count) {
            return true;
        }
        let Some(raw) = name.as_str() else {
            return true;
        };
        let name = clip_symbol_name(raw);
        if name.trim().is_empty() {
            return true;
        }
        if self.out.len() >= MAX_LSP_SYMBOLS {
            self.truncated = true;
            return false;
        }
        self.out.push(LspSymbolEntry {
            name,
            kind: symbol_kind_tag(kind),
            depth,
            line: pos.0,
            character: pos.1,
        });
        true
    }

    /// Pre-order walk of one entry of either result shape; false means stop.
    fn visit(&mut self, entry: &JsonValue, depth: usize) -> bool {
        if depth > MAX_LSP_SYMBOL_DEPTH || !matches!(entry, JsonValue::Object(_)) {
            return true;
        }
        if !unique_symbol_fields(
            entry,
            &[
                "name",
                "kind",
                "location",
                "range",
                "selectionRange",
                "children",
            ],
        ) {
            return true;
        }
        if let Some(location) = entry.get("location") {
            if !unique_symbol_fields(location, &["uri", "range"]) {
                return true;
            }
            // SymbolInformation: foreign documents are dropped.
            let same_doc = location
                .get("uri")
                .and_then(JsonValue::as_str)
                .is_some_and(|u| uri_matches(u, self.doc_uri));
            let Some(((line, character), _)) = parse_lsp_range(location.get("range")) else {
                return true;
            };
            if !same_doc {
                return true;
            }
            return entry
                .get("name")
                .is_none_or(|name| self.push(name, entry.get("kind"), 1, (line, character)));
        }
        let Some((sel @ (line, character), sel_end)) = parse_lsp_range(entry.get("selectionRange"))
        else {
            return true;
        };
        if let Some(range) = entry.get("range") {
            let Some((full_start, full_end)) = parse_lsp_range(Some(range)) else {
                return true;
            };
            if sel < full_start || sel_end > full_end {
                return true;
            }
        }
        if let Some(name) = entry.get("name") {
            if !self.push(name, entry.get("kind"), depth, (line, character)) {
                return false;
            }
        }
        if let Some(JsonValue::Array(children)) = entry.get("children") {
            for child in children {
                if !self.visit(child, depth + 1) {
                    return false;
                }
            }
        }
        true
    }
}

/// Normalizes a `textDocument/documentSymbol` result (either `DocumentSymbol[]` or
/// `SymbolInformation[]`) into at most [`MAX_LSP_SYMBOLS`] pre-order entries (R935-LSP3-03).
///
/// Returns the entries and whether more valid symbols existed than were kept.
///
/// # Errors
///
/// Returns a bounded reason when the result is neither null nor an array.
pub fn parse_document_symbols(
    result: Option<&JsonValue>,
    doc_uri: &str,
    line_count: usize,
) -> Result<(Vec<LspSymbolEntry>, bool), String> {
    let items = match result {
        None | Some(JsonValue::Null) => return Ok((Vec::new(), false)),
        Some(JsonValue::Array(items)) => items,
        Some(_) => return Err("unsupported result shape".to_owned()),
    };
    let mut walk = SymbolWalk {
        doc_uri,
        line_count,
        out: Vec::new(),
        truncated: false,
    };
    for item in items {
        if !walk.visit(item, 1) {
            break;
        }
    }
    Ok((walk.out, walk.truncated))
}

/// Read-only picker overlay state for `lsp.document_symbols` (R935-LSP3-03).
///
/// Holds presentation data only; it is never a second document of record.
#[derive(Debug, Clone)]
pub struct LspSymbolsOverlay {
    result: LspSymbolsResult,
    selected: usize,
}

impl LspSymbolsOverlay {
    /// Creates the picker for `result`.
    #[must_use]
    pub fn new(result: LspSymbolsResult) -> Self {
        Self {
            result,
            selected: 0,
        }
    }

    /// Document revision the overlay was opened against.
    #[must_use]
    pub fn revision(&self) -> BufferRevision {
        self.result.revision
    }

    /// Entries in pre-order.
    #[must_use]
    pub fn symbols(&self) -> &[LspSymbolEntry] {
        &self.result.symbols
    }

    /// Highlighted entry index.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The highlighted entry, if any.
    #[must_use]
    pub fn selected_symbol(&self) -> Option<&LspSymbolEntry> {
        self.result.symbols.get(self.selected)
    }

    /// Moves the highlight; the truncation line is never selectable.
    pub fn move_selection(&mut self, down: bool) {
        let last = self.result.symbols.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(1).min(last)
        } else {
            self.selected.saturating_sub(1)
        };
    }

    /// Moves the highlight by one page, clamping to symbol entries without wrapping.
    pub fn move_page(&mut self, down: bool) {
        let last = self.result.symbols.len().saturating_sub(1);
        self.selected = if down {
            self.selected.saturating_add(LSP_PICKER_PAGE_ROWS).min(last)
        } else {
            self.selected.saturating_sub(LSP_PICKER_PAGE_ROWS)
        };
    }

    /// Selects the first symbol entry (R1062-661-LSPOUT-01).
    pub fn select_first(&mut self) {
        self.selected = 0;
    }

    /// Selects the last symbol entry; the truncation line is never selectable (R1062-661-LSPOUT-02).
    pub fn select_last(&mut self) {
        self.selected = self.result.symbols.len().saturating_sub(1);
    }

    /// Dialog lines: a header, one row per entry, then a non-selectable truncation line.
    #[must_use]
    pub fn render_lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "LSP: Document Outline ({} symbol(s))  Up/Down select, Enter jump, Esc close",
            self.result.symbols.len()
        )];
        for (idx, sym) in self.result.symbols.iter().enumerate() {
            let cursor = if idx == self.selected { ">" } else { " " };
            let indent = "  ".repeat(sym.depth.saturating_sub(1));
            out.push(format!(
                "{cursor} {indent}[{}] {}  L{}",
                sym.kind,
                sym.name,
                u64::from(sym.line) + 1
            ));
        }
        if self.result.truncated {
            out.push("  truncated".to_owned());
        }
        out
    }
}

#[cfg(test)]
#[path = "lsp_coordinate_duplicate_keys_tests.rs"]
mod lsp_coordinate_duplicate_keys_tests;
#[cfg(test)]
#[path = "lsp_preview_reversed_range_tests.rs"]
mod lsp_preview_reversed_range_tests;

#[cfg(test)]
#[path = "lsp_frame_crlf_tests.rs"]
mod lsp_frame_crlf_tests;
#[cfg(test)]
#[path = "lsp_preview_regular_file_tests.rs"]
mod lsp_preview_regular_file_tests;

#[cfg(test)]
#[path = "lsp_diagnostic_params_duplicate_fields_tests.rs"]
mod lsp_diagnostic_params_duplicate_fields_tests;

#[cfg(test)]
#[path = "lsp_diagnostic_entry_duplicate_fields_tests.rs"]
mod lsp_diagnostic_entry_duplicate_fields_tests;

#[cfg(test)]
#[path = "lsp_diagnostic_range_end_tests.rs"]
mod lsp_diagnostic_range_end_tests;
#[cfg(test)]
#[path = "lsp_symbol_range_containment_tests.rs"]
mod lsp_symbol_range_containment_tests;

#[cfg(test)]
#[path = "lsp_envelope_validation_tests.rs"]
mod lsp_envelope_validation_tests;

#[cfg(test)]
#[path = "lsp_diagnostic_valid_cap_tests.rs"]
mod lsp_diagnostic_valid_cap_tests;

#[cfg(test)]
#[path = "lsp_content_length_decimal_tests.rs"]
mod lsp_content_length_decimal_tests;

#[cfg(test)]
#[path = "lsp_symbol_entry_duplicate_fields_tests.rs"]
mod lsp_symbol_entry_duplicate_fields_tests;

#[cfg(test)]
#[path = "lsp_hover_multiline_escape_tests.rs"]
mod lsp_hover_multiline_escape_tests;

#[cfg(test)]
#[path = "lsp_hover_duplicate_content_tests.rs"]
mod lsp_hover_duplicate_content_tests;
