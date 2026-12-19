//! Stdio MCP bridge attaching to a live editor Unix-domain socket (`editxr mcp --attach`, #1321).
//!
//! Relays newline-delimited UTF-8 JSON-RPC 2.0 on `stdin`/`stdout` to the 4-byte
//! big-endian length-framed live editor socket after authenticating with
//! `session.authenticate` using the mode-0600 `<socket stem>.tokens` file.
//! Stale-revision (`1001 REVISION_CONFLICT`) replies to `tools/call` are rewritten
//! into MCP `isError: true` tool results naming the expected and current revisions.
//! The raw tokens file bytes, their UTF-8 text, the extracted token, the
//! authentication request and its encoded frame are held in `Zeroizing` buffers.
//! The parse tree that `editxr_ipc::json::JsonValue` builds from the tokens file
//! is not zeroized (its `String` leaves live in `editxr-ipc`, which this bridge does
//! not change). Session tokens are never emitted to argv, `stdout`, `stderr`, or
//! logs.

use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;

use editxr_ipc::frame::{self, Decoder as FrameDecoder};
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits;
use editxr_ipc::ndjson::{self, LineDecoder};
use editxr_ipc::protocol::{mcp_tool_result, ApplicationErrorCode};
use zeroize::Zeroizing;

use crate::cli::McpAttachRole;

/// 1 MiB message bound enforced on both inbound NDJSON lines and socket replies (R7).
pub const MAX_BRIDGE_MESSAGE_BYTES: usize = 1024 * 1024;

#[cfg(unix)]
const MAX_TOKENS_FILE_BYTES: usize = 16 * 1024;
#[cfg(unix)]
const MAX_DISCOVERED_SOCKETS: usize = 256;
const MAX_DIAGNOSTIC_BYTES: usize = 480;
const AUTH_REQUEST_ID: &str = "mcp-attach-auth";
/// The reader's text for a clean EOF; `authenticate_session` maps it to its own wording.
const SOCKET_CLOSED: &str = "editor closed the IPC socket";

/// Limits configured for the stdio bridge: 1 MiB cap on both requests and replies (R7).
#[must_use]
pub fn bridge_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_request_bytes = MAX_BRIDGE_MESSAGE_BYTES;
    limits.max_response_bytes = MAX_BRIDGE_MESSAGE_BYTES;
    limits
}

/// Classification of one outbound client JSON-RPC line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutboundKind {
    /// Valid JSON-RPC 2.0 notification (`"id"` absent): forwarded, expects no reply (R5).
    Notification,
    /// `tools/call` request carrying an `"id"`, with optional `arguments.expected_revision` (R6).
    ToolsCall { expected_revision: Option<u64> },
    /// Any other request or malformed line: forwarded and expects one reply frame.
    StandardRequest,
}

/// Classifies an outbound line using the same notification rule as `editxr-ipc`'s
/// `ForwardingHandler` so the bridge never deadlocks waiting for a notification reply
/// and never drops replies to malformed lines.
fn classify_outbound_request(line: &str, limits: Limits) -> OutboundKind {
    let Ok(value) = JsonValue::parse_with_limits(line, &limits) else {
        return OutboundKind::StandardRequest;
    };
    if value.as_object().is_none() {
        return OutboundKind::StandardRequest;
    }
    let has_id = value.get("id").is_some();
    let is_v2 = value.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0");
    let method = value.get("method").and_then(JsonValue::as_str);

    if !has_id && is_v2 && method.is_some() {
        return OutboundKind::Notification;
    }
    if has_id && method == Some("tools/call") {
        let expected_revision = value
            .get("params")
            .and_then(|p| p.get("arguments"))
            .and_then(|a| a.get("expected_revision"))
            .and_then(JsonValue::as_u64);
        return OutboundKind::ToolsCall { expected_revision };
    }
    OutboundKind::StandardRequest
}

/// Rewrites a `tools/call` reply carrying application error `1001` (`REVISION_CONFLICT`)
/// into an MCP tool result with `isError: true` naming expected and actual revisions (R6).
/// Every other reply passes through unchanged.
#[must_use]
pub fn maybe_rewrite_revision_conflict(
    reply: &str,
    expected_from_request: Option<u64>,
    limits: Limits,
) -> String {
    let Ok(parsed) = JsonValue::parse_with_limits(reply, &limits) else {
        return reply.to_owned();
    };
    let Some(error) = parsed.get("error") else {
        return reply.to_owned();
    };
    let conflict_code = i64::from(ApplicationErrorCode::RevisionConflict as u16);
    if error.get("code").and_then(JsonValue::as_i64) != Some(conflict_code) {
        return reply.to_owned();
    }

    let data = error.get("data");
    let actual_revision = data
        .and_then(|d| d.get("actual_revision"))
        .and_then(JsonValue::as_u64)
        .or_else(|| error.get("actual_revision").and_then(JsonValue::as_u64));
    let expected_revision = data
        .and_then(|d| d.get("expected_revision"))
        .and_then(JsonValue::as_u64)
        .or_else(|| error.get("expected_revision").and_then(JsonValue::as_u64))
        .or(expected_from_request);

    let text = match (expected_revision, actual_revision) {
        (Some(expected), Some(actual)) => format!(
            "REVISION_CONFLICT: expected revision {expected}, but current revision is {actual}. Re-read the document and retry with expected_revision {actual}."
        ),
        (None, Some(actual)) => format!(
            "REVISION_CONFLICT: current revision is {actual}. Re-read the document and retry with expected_revision {actual}."
        ),
        (Some(expected), None) => format!(
            "REVISION_CONFLICT: expected revision {expected} is stale. Re-read the document to obtain the current revision and retry."
        ),
        (None, None) => {
            "REVISION_CONFLICT: document revision changed. Re-read the document to obtain the current revision and retry."
                .to_owned()
        }
    };

    mcp_tool_result(parsed.get("id"), &text, true)
}

/// Incremental reader for 4-byte length-prefixed UTF-8 frames bounded by `Limits`.
struct SocketFrameReader {
    decoder: FrameDecoder,
    buf: [u8; 8192],
    pos: usize,
    len: usize,
}

impl SocketFrameReader {
    fn new(limits: Limits) -> Self {
        Self {
            decoder: FrameDecoder::new(limits),
            buf: [0_u8; 8192],
            pos: 0,
            len: 0,
        }
    }

    fn read_frame<R: Read>(&mut self, reader: &mut R) -> Result<String, String> {
        loop {
            if self.pos < self.len {
                let mut slice = &self.buf[self.pos..self.len];
                let before = slice.len();
                let decoded = self
                    .decoder
                    .next_frame(&mut slice)
                    .map_err(|err| format!("invalid editor socket frame: {err}"))?;
                self.pos += before - slice.len();
                if self.pos == self.len {
                    self.pos = 0;
                    self.len = 0;
                }
                if let Some(frame) = decoded {
                    return Ok(frame);
                }
            }
            match reader.read(&mut self.buf) {
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
                Ok(0) => return Err(SOCKET_CLOSED.to_owned()),
                Ok(n) => {
                    self.pos = 0;
                    self.len = n;
                }
                Err(err) => return Err(format!("editor socket read failed: {err}")),
            }
        }
    }
}

fn write_all_retry<W: Write>(writer: &mut W, mut bytes: &[u8]) -> Result<(), std::io::Error> {
    while !bytes.is_empty() {
        match writer.write(bytes) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "short write",
                ));
            }
            Ok(n) => bytes = &bytes[n..],
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    loop {
        match writer.flush() {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// Appends `value` as a JSON string literal into `out`, keeping secrets inside the caller's
/// `Zeroizing<String>` buffer. Bounded by `MAX_BRIDGE_MESSAGE_BYTES`.
fn push_escaped_json_string(out: &mut String, value: &str) {
    let limit = MAX_BRIDGE_MESSAGE_BYTES;
    if out.len() >= limit {
        return;
    }
    out.push('"');
    for ch in value.chars() {
        if out.len() >= limit {
            break;
        }
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                let _ = std::fmt::Write::write_fmt(out, format_args!("\\u{code:04x}"));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Sends `session.authenticate` as the first frame and verifies the socket granted `role` (R3, R4).
fn authenticate_session<S: Read + Write>(
    stream: &mut S,
    frame_reader: &mut SocketFrameReader,
    role: McpAttachRole,
    token: &Zeroizing<String>,
    limits: Limits,
) -> Result<(), String> {
    let mut payload = Zeroizing::new(String::with_capacity(96 + token.len()));
    payload.push_str("{\"jsonrpc\":\"2.0\",\"id\":\"");
    payload.push_str(AUTH_REQUEST_ID);
    payload.push_str("\",\"method\":\"session.authenticate\",\"params\":{\"role\":\"");
    payload.push_str(role.as_str());
    payload.push_str("\",\"token\":");
    push_escaped_json_string(&mut payload, token.as_str());
    payload.push_str("}}");

    let encoded = Zeroizing::new(
        frame::encode(&payload, limits)
            .map_err(|_| "authentication frame exceeds protocol limit".to_owned())?,
    );
    drop(payload);

    write_all_retry(stream, &encoded)
        .map_err(|_| "failed to send authentication frame to editor socket".to_owned())?;
    drop(encoded);

    // Keep the reader's cause (an oversized declared length, a non-UTF-8 payload, a read
    // error) instead of reporting every failure as a closed socket. Those texts carry
    // lengths and offsets only, never frame bytes, so the token cannot reach the message.
    let reply_raw = frame_reader.read_frame(stream).map_err(|cause| {
        if cause == SOCKET_CLOSED {
            "editor closed the IPC socket during authentication".to_owned()
        } else {
            format!("{cause} (during authentication)")
        }
    })?;
    let reply = JsonValue::parse_with_limits(&reply_raw, &limits)
        .map_err(|_| "editor returned invalid authentication reply".to_owned())?;
    if reply.get("error").is_some() {
        return Err("editor refused session authentication".to_owned());
    }
    let granted = reply
        .get("result")
        .and_then(|r| r.get("role"))
        .and_then(JsonValue::as_str);
    if granted != Some(role.as_str()) {
        return Err(format!(
            "editor did not grant requested role `{}`",
            role.as_str()
        ));
    }
    Ok(())
}

/// Relays NDJSON lines from `reader` to the length-framed `socket` and writes compact
/// single-line replies to `writer` until `reader` reaches clean EOF or any error occurs.
fn relay_stdio_to_socket<R: Read, W: Write, S: Read + Write>(
    mut reader: R,
    mut writer: W,
    socket: &mut S,
    frame_reader: &mut SocketFrameReader,
    limits: Limits,
) -> Result<(), String> {
    let mut line_decoder = LineDecoder::new(limits);
    let mut chunk = [0_u8; 8192];

    loop {
        match reader.read(&mut chunk) {
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(0) => {
                line_decoder
                    .finish_eof()
                    .map_err(|err| format!("MCP stdio framing error: {err}"))?;
                writer
                    .flush()
                    .map_err(|err| format!("failed to flush MCP stdout: {err}"))?;
                return Ok(());
            }
            Ok(n) => {
                let mut slice = &chunk[..n];
                while let Some(line) = line_decoder
                    .next_line(&mut slice)
                    .map_err(|err| format!("MCP stdio framing error: {err}"))?
                {
                    relay_one_line(&line, socket, frame_reader, &mut writer, limits)?;
                }
            }
            Err(err) => return Err(format!("failed to read MCP stdin: {err}")),
        }
    }
}

fn relay_one_line<W: Write, S: Read + Write>(
    line: &str,
    socket: &mut S,
    frame_reader: &mut SocketFrameReader,
    writer: &mut W,
    limits: Limits,
) -> Result<(), String> {
    let kind = classify_outbound_request(line, limits);
    let framed =
        frame::encode(line, limits).map_err(|err| format!("outbound frame error: {err}"))?;
    write_all_retry(socket, &framed)
        .map_err(|_| "editor closed the IPC socket while sending request".to_owned())?;

    if matches!(kind, OutboundKind::Notification) {
        return Ok(());
    }

    let reply = frame_reader.read_frame(socket)?;
    let outgoing = match kind {
        OutboundKind::ToolsCall { expected_revision } => {
            maybe_rewrite_revision_conflict(&reply, expected_revision, limits)
        }
        OutboundKind::StandardRequest | OutboundKind::Notification => reply,
    };
    let encoded_line = ndjson::encode_line(&outgoing, limits)
        .map_err(|err| format!("editor reply exceeds MCP line contract: {err}"))?;
    write_all_retry(writer, &encoded_line)
        .map_err(|err| format!("failed to write MCP stdout: {err}"))
}

fn diagnostic(message: &str) -> ExitCode {
    let mut clean = String::new();
    for ch in message.chars().filter(|c| !c.is_control()) {
        if clean.len() + ch.len_utf8() > MAX_DIAGNOSTIC_BYTES {
            break;
        }
        clean.push(ch);
    }
    eprintln!("editxr: {clean}");
    ExitCode::from(1)
}

#[cfg(unix)]
fn parse_xdg_socket_pid(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".sock")?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse::<u32>().ok()
}

#[cfg(unix)]
fn parse_tmp_socket_pid(name: &str, uid: u32) -> Option<u32> {
    let prefix = format!("editxr.{uid}.");
    let rest = name.strip_prefix(&prefix)?;
    let stem = rest.strip_suffix(".sock")?;
    if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse::<u32>().ok()
}

#[cfg(unix)]
mod unix_bridge {
    use std::fs::{self, OpenOptions};
    use std::io::Read;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::ExitCode;

    use editxr_ipc::json::JsonValue;
    use zeroize::Zeroizing;

    use super::{
        authenticate_session, bridge_limits, diagnostic, parse_tmp_socket_pid,
        parse_xdg_socket_pid, relay_stdio_to_socket, SocketFrameReader, MAX_DISCOVERED_SOCKETS,
        MAX_TOKENS_FILE_BYTES,
    };
    use crate::cli::McpAttachRole;

    fn current_uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    fn connect_explicit_socket(path: &Path, uid: u32) -> Result<(PathBuf, UnixStream), String> {
        let meta = fs::symlink_metadata(path)
            .map_err(|err| format!("cannot inspect editxr socket `{}`: {err}", path.display()))?;
        if !meta.file_type().is_socket() {
            return Err(format!(
                "socket path `{}` is not a Unix domain socket",
                path.display()
            ));
        }
        if meta.uid() != uid {
            return Err(format!(
                "socket `{}` is not owned by the current user",
                path.display()
            ));
        }
        let stream = UnixStream::connect(path).map_err(|err| {
            format!(
                "cannot connect to editxr socket `{}`: {err}",
                path.display()
            )
        })?;
        Ok((path.to_path_buf(), stream))
    }

    fn discover_live_socket(uid: u32) -> Result<(PathBuf, UnixStream), String> {
        let xdg = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty());
        let (search_dir, is_xdg) = match xdg {
            Some(dir) => (PathBuf::from(dir).join("editxr"), true),
            None => (PathBuf::from("/tmp"), false),
        };
        discover_live_socket_in(&search_dir, is_xdg, uid)
    }

    pub(super) fn discover_live_socket_in(
        search_dir: &Path,
        is_xdg: bool,
        uid: u32,
    ) -> Result<(PathBuf, UnixStream), String> {
        let entries = match fs::read_dir(search_dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(format!(
                    "no live editxr socket found in {}",
                    search_dir.display()
                ));
            }
            Err(err) => {
                return Err(format!(
                    "cannot scan socket directory `{}`: {err}",
                    search_dir.display()
                ));
            }
        };

        let mut live: Vec<(u32, PathBuf, UnixStream)> = Vec::new();
        for entry in entries.flatten() {
            if live.len() >= MAX_DISCOVERED_SOCKETS {
                break;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let pid = if is_xdg {
                parse_xdg_socket_pid(name)
            } else {
                parse_tmp_socket_pid(name, uid)
            };
            let Some(pid) = pid else {
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.file_type().is_socket() || meta.uid() != uid {
                continue;
            }
            if let Ok(stream) = UnixStream::connect(&path) {
                live.push((pid, path, stream));
            }
        }

        live.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        match live.len() {
            0 => Err(format!(
                "no live editxr socket found in {}",
                search_dir.display()
            )),
            1 => {
                let (_, path, stream) = live.remove(0);
                Ok((path, stream))
            }
            _ => {
                let pids: Vec<String> = live.iter().map(|(pid, _, _)| pid.to_string()).collect();
                drop(live);
                Err(format!(
                    "multiple live editxr sockets found (pids: {}); pass --socket <path> to select one",
                    pids.join(", ")
                ))
            }
        }
    }

    fn read_session_token(
        socket_path: &Path,
        uid: u32,
        role: McpAttachRole,
    ) -> Result<Zeroizing<String>, String> {
        let tokens_path = socket_path.with_extension("tokens");
        if tokens_path == socket_path {
            return Err("cannot derive tokens file path for socket".to_owned());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&tokens_path)
            .map_err(|_| {
                "cannot open tokens file beside socket (missing, unreadable, or symlink)".to_owned()
            })?;
        let meta = file
            .metadata()
            .map_err(|_| "cannot inspect tokens file metadata".to_owned())?;
        if !meta.is_file() {
            return Err("tokens path beside socket is not a regular file".to_owned());
        }
        if meta.uid() != uid {
            return Err("tokens file beside socket is not owned by the current user".to_owned());
        }
        if (meta.mode() & 0o7777) != 0o600 {
            return Err("tokens file beside socket must have mode 0600".to_owned());
        }

        let mut raw = Zeroizing::new(Vec::new());
        let cap = (MAX_TOKENS_FILE_BYTES + 1) as u64;
        file.take(cap)
            .read_to_end(&mut raw)
            .map_err(|_| "failed to read tokens file beside socket".to_owned())?;
        if raw.len() > MAX_TOKENS_FILE_BYTES {
            return Err("tokens file beside socket exceeds size limit".to_owned());
        }

        let text = Zeroizing::new(
            String::from_utf8(std::mem::take(&mut *raw))
                .map_err(|_| "tokens file beside socket is not valid UTF-8".to_owned())?,
        );
        // The raw bytes, text, and extracted token use Zeroizing wrappers, which
        // zeroize the buffers they own on drop. JsonValue creates ordinary String
        // copies of parsed credentials; those parser-owned allocations are not
        // zeroized. drop(parsed) releases the tree but does not guarantee a secure wipe.
        let parsed = JsonValue::parse_with_limits(text.trim(), &bridge_limits())
            .map_err(|_| "tokens file beside socket is not valid JSON".to_owned())?;
        let token_str = parsed
            .get(role.as_str())
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                format!(
                    "tokens file beside socket is missing credential for role `{}`",
                    role.as_str()
                )
            })?;
        let token = Zeroizing::new(token_str.to_owned());
        drop(parsed);
        drop(text);
        Ok(token)
    }

    pub fn run(socket: Option<&Path>, role: McpAttachRole) -> ExitCode {
        let uid = current_uid();
        let (socket_path, mut stream) = match socket {
            Some(path) => match connect_explicit_socket(path, uid) {
                Ok(pair) => pair,
                Err(err) => return diagnostic(&err),
            },
            None => match discover_live_socket(uid) {
                Ok(pair) => pair,
                Err(err) => return diagnostic(&err),
            },
        };

        let token = match read_session_token(&socket_path, uid, role) {
            Ok(token) => token,
            Err(err) => return diagnostic(&err),
        };

        let limits = bridge_limits();
        let mut frame_reader = SocketFrameReader::new(limits);
        if let Err(err) = authenticate_session(&mut stream, &mut frame_reader, role, &token, limits)
        {
            drop(token);
            return diagnostic(&err);
        }
        drop(token);

        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        match relay_stdio_to_socket(
            stdin.lock(),
            stdout.lock(),
            &mut stream,
            &mut frame_reader,
            limits,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => diagnostic(&err),
        }
    }

    #[cfg(test)]
    mod uid_mismatch_tests {
        use super::{connect_explicit_socket, discover_live_socket_in, read_session_token};
        use crate::cli::McpAttachRole;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::path::PathBuf;

        const SECRET: &str = "tok-secret-1321-uid";

        fn real_uid() -> u32 {
            super::current_uid()
        }

        /// A uid that is not the owner of anything this test creates.
        fn other_uid() -> u32 {
            real_uid().wrapping_add(1)
        }

        fn scratch(name: &str) -> PathBuf {
            let dir = PathBuf::from(format!("/tmp/exmcp-uid-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");
            dir
        }

        // mutant: delete the `meta.uid() != uid` refusal in connect_explicit_socket.
        // traceability: untraced #1321 P3 6f70382c4a76 - MCA-P3-02 explicit socket owner check
        #[test]
        fn connect_explicit_socket_refuses_a_socket_owned_by_another_uid() {
            let dir = scratch("explicit");
            let path = dir.join("editxr.sock");
            let _listener = UnixListener::bind(&path).expect("bind");

            let refused = connect_explicit_socket(&path, other_uid())
                .expect_err("a socket owned by a different uid must be refused");
            assert!(
                refused.contains("not owned by the current user"),
                "{refused}"
            );

            let (found, _stream) =
                connect_explicit_socket(&path, real_uid()).expect("the owner is accepted");
            assert_eq!(found, path);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // mutant: delete the `|| meta.uid() != uid` condition in discover_live_socket_in.
        // traceability: untraced #1321 P3 6f70382c4a76 - MCA-P3-02 discovery owner check
        #[test]
        fn discovery_skips_a_live_socket_owned_by_another_uid() {
            let dir = scratch("discover");
            let path = dir.join("4242.sock");
            let _listener = UnixListener::bind(&path).expect("bind");

            // The XDG name carries no uid, so only the owner check can reject it.
            let refused = discover_live_socket_in(&dir, true, other_uid())
                .expect_err("a socket owned by a different uid must not be discovered");
            assert!(refused.contains("no live editxr socket found"), "{refused}");

            let (found, _stream) = discover_live_socket_in(&dir, true, real_uid())
                .expect("the owner's socket is discovered");
            assert_eq!(found, path);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // mutant: delete the `meta.uid() != uid` refusal in read_session_token.
        // traceability: untraced #1321 P3 6f70382c4a76 - MCA-P3-02 tokens file owner check
        #[test]
        fn read_session_token_refuses_a_tokens_file_owned_by_another_uid() {
            let dir = scratch("tokens");
            let socket = dir.join("editxr.sock");
            let tokens = socket.with_extension("tokens");
            std::fs::write(&tokens, format!("{{\"reviewer\":\"{SECRET}\"}}")).expect("write");
            std::fs::set_permissions(&tokens, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");

            let refused = read_session_token(&socket, other_uid(), McpAttachRole::Reviewer)
                .expect_err("a tokens file owned by a different uid must be refused");
            assert!(
                refused.contains("not owned by the current user"),
                "{refused}"
            );
            assert!(
                !refused.contains(SECRET),
                "the refusal must not leak the token"
            );

            let token = read_session_token(&socket, real_uid(), McpAttachRole::Reviewer)
                .expect("the owner's tokens file is read");
            assert_eq!(token.as_str(), SECRET);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

/// Runs `editxr mcp --attach [--socket PATH] [--role reviewer|proposer|editor]`.
#[must_use]
pub fn run_mcp_attach(socket: Option<&Path>, role: McpAttachRole) -> ExitCode {
    #[cfg(unix)]
    {
        unix_bridge::run(socket, role)
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, role);
        diagnostic("mcp --attach is supported on Unix only")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bridge_limits, classify_outbound_request, maybe_rewrite_revision_conflict,
        push_escaped_json_string, OutboundKind, MAX_BRIDGE_MESSAGE_BYTES,
    };
    use editxr_ipc::json::JsonValue;

    // mutant: classify id-less notification as StandardRequest or treat malformed JSON as Notification
    // traceability: untraced #1321 - R5 notification vs tools/call vs standard request classification
    #[test]
    fn outbound_classification_matches_listener_notification_rules() {
        let limits = bridge_limits();
        assert_eq!(
            classify_outbound_request(
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                limits
            ),
            OutboundKind::Notification
        );
        assert_eq!(
            classify_outbound_request(
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"document_apply_transaction","arguments":{"expected_revision":3}}}"#,
                limits
            ),
            OutboundKind::ToolsCall {
                expected_revision: Some(3)
            }
        );
        assert_eq!(
            classify_outbound_request(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, limits),
            OutboundKind::StandardRequest
        );
        // Malformed JSON and missing jsonrpc elicit error frames from the listener, never notifications.
        assert_eq!(
            classify_outbound_request("not-json", limits),
            OutboundKind::StandardRequest
        );
        assert_eq!(
            classify_outbound_request(r#"{"method":"notifications/initialized"}"#, limits),
            OutboundKind::StandardRequest
        );
    }

    // mutant: return reply unchanged on 1001 or rewrite non-1001 errors
    // traceability: untraced #1321 - R6 rewrite handles both data.* and top-level actual_revision shapes, passes non-1001 through
    #[test]
    fn revision_conflict_rewrite_handles_both_shapes_and_passes_others_through() {
        let limits = bridge_limits();

        let data_shape = r#"{"jsonrpc":"2.0","id":5,"error":{"code":1001,"message":"REVISION_CONFLICT","data":{"expected_revision":3,"actual_revision":7}}}"#;
        let rewritten = maybe_rewrite_revision_conflict(data_shape, None, limits);
        let parsed = JsonValue::parse(&rewritten).expect("json");
        assert_eq!(
            parsed
                .get("result")
                .and_then(|r| r.get("isError"))
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        let text = parsed
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonValue::as_array)
            .and_then(|a| a.first())
            .and_then(|c| c.get("text"))
            .and_then(JsonValue::as_str)
            .expect("text");
        assert!(text.contains("expected revision 3") && text.contains("current revision is 7"));

        let reducer_shape = r#"{"jsonrpc":"2.0","id":6,"error":{"code":1001,"message":"REVISION_CONFLICT","actual_revision":7}}"#;
        let rewritten_red = maybe_rewrite_revision_conflict(reducer_shape, Some(3), limits);
        assert!(rewritten_red.contains("expected revision 3"));
        assert!(rewritten_red.contains("current revision is 7"));
        assert!(rewritten_red.contains("\"isError\":true"));

        let cap_denied =
            r#"{"jsonrpc":"2.0","id":7,"error":{"code":1003,"message":"CAPABILITY_DENIED"}}"#;
        assert_eq!(
            maybe_rewrite_revision_conflict(cap_denied, Some(3), limits),
            cap_denied
        );
    }

    // mutant: leave max_response_bytes at 4 MiB or raise max_request_bytes above 1 MiB
    // traceability: untraced #1321 - R7 bridge_limits caps both request and response at 1 MiB (N and N+1)
    #[test]
    fn bridge_limits_bound_both_directions_at_one_mib() {
        let limits = bridge_limits();
        assert_eq!(limits.max_request_bytes, MAX_BRIDGE_MESSAGE_BYTES);
        assert_eq!(limits.max_response_bytes, MAX_BRIDGE_MESSAGE_BYTES);

        let exact = "x".repeat(MAX_BRIDGE_MESSAGE_BYTES);
        let over = "x".repeat(MAX_BRIDGE_MESSAGE_BYTES + 1);
        assert!(editxr_ipc::frame::encode(&exact, limits).is_ok());
        assert!(editxr_ipc::frame::encode(&over, limits).is_err());
        assert!(editxr_ipc::ndjson::encode_line(&exact, limits).is_ok());
        assert!(editxr_ipc::ndjson::encode_line(&over, limits).is_err());
    }

    // mutant: omit quote or backslash escaping in push_escaped_json_string
    // traceability: untraced #1321 - R3 R4 JSON string escaping for token serialization
    #[test]
    fn json_string_escape_handles_quotes_backslashes_and_controls() {
        let mut out = String::new();
        push_escaped_json_string(&mut out, "a\"b\\c\n\x01");
        assert_eq!(out, "\"a\\\"b\\\\c\\n\\u0001\"");
    }

    #[cfg(unix)]
    // mutant: accept non-digit socket names or wrong uid prefix in /tmp socket parser
    // traceability: untraced #1321 - R2 socket filename pid parsing
    #[test]
    fn unix_socket_name_parsers_require_numeric_pid() {
        use super::{parse_tmp_socket_pid, parse_xdg_socket_pid};
        assert_eq!(parse_xdg_socket_pid("12345.sock"), Some(12345));
        assert_eq!(parse_xdg_socket_pid(".sock"), None);
        assert_eq!(parse_xdg_socket_pid("abc.sock"), None);
        assert_eq!(parse_xdg_socket_pid("12345.tokens"), None);

        assert_eq!(
            parse_tmp_socket_pid("editxr.501.12345.sock", 501),
            Some(12345)
        );
        assert_eq!(parse_tmp_socket_pid("editxr.502.12345.sock", 501), None);
        assert_eq!(parse_tmp_socket_pid("editxr.501.abc.sock", 501), None);
    }

    #[cfg(unix)]
    // mutant: (1) mechanism RED: clone stale UnixListener fd before drop in old test shape -> fails with multiple live sockets 9001, 9003; (2) production mutant: skip connect-failure check in discover_live_socket_in so stale path is accepted -> fails with multiple live sockets 9001, 9003
    // traceability: untraced #253 #1321 - FMA-01..03 /tmp fallback discovery skips a dead stale socket regardless of fd inheritance and refuses two live owned sockets
    #[test]
    fn tmp_fallback_discovery_selects_single_live_owned_socket_and_skips_stale() {
        use super::unix_bridge::discover_live_socket_in;
        use std::os::unix::fs::FileTypeExt as _;
        use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};

        let uid = rustix::process::getuid().as_raw();
        let dir = std::path::PathBuf::from(format!("/tmp/exmcp-unit-{}-{uid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // Stale socket inode on disk that never enters SOCK_STREAM listen() state.
        // Unlike UnixListener::bind + drop, a SOCK_DGRAM bind cannot accept stream
        // connects on Linux or macOS even if a parallel test's child process holds
        // an inherited fd (e.g. fork-before-exec on Linux or socket()+FIOCLEX on macOS; FMA-03).
        let stale_path = dir.join(format!("editxr.{uid}.9001.sock"));
        let stale = UnixDatagram::bind(&stale_path).expect("bind stale");
        let inherited_clone = stale.try_clone().expect("clone stale fd");
        drop(stale);
        assert!(
            std::fs::symlink_metadata(&stale_path)
                .expect("stale metadata")
                .file_type()
                .is_socket(),
            "stale path must remain a socket inode on disk"
        );
        assert!(
            UnixStream::connect(&stale_path).is_err(),
            "stale socket must refuse stream connect even while cloned fd is alive"
        );

        // Unrelated uid socket name should be ignored.
        let other_uid = uid.saturating_add(1);
        let other_path = dir.join(format!("editxr.{other_uid}.9002.sock"));
        let _other = UnixListener::bind(&other_path).expect("bind other");

        // Single live socket for current uid.
        let live_path = dir.join(format!("editxr.{uid}.9003.sock"));
        let _live = UnixListener::bind(&live_path).expect("bind live");

        // FMA-03: discovery skips the stale entry even while a duplicate of its fd is alive.
        let (found_path, _stream_with_clone) =
            discover_live_socket_in(&dir, false, uid).expect("discover single live with clone");
        assert_eq!(found_path, live_path);

        // FMA-01: after the duplicate fd is also closed, connecting to the stale socket fails
        // and discovery still returns only the live owned socket.
        drop(inherited_clone);
        UnixStream::connect(&stale_path).expect_err("dropped stale must refuse connect");
        let (found_path, _stream) =
            discover_live_socket_in(&dir, false, uid).expect("discover single live");
        assert_eq!(found_path, live_path);

        // FMA-02: two live owned sockets still trigger the multiple-sockets refusal naming both pids.
        let second_live_path = dir.join(format!("editxr.{uid}.9004.sock"));
        let _second_live = UnixListener::bind(&second_live_path).expect("bind second live");
        let multi_err = discover_live_socket_in(&dir, false, uid)
            .expect_err("two live owned sockets must be refused");
        assert!(
            multi_err.contains("multiple live editxr sockets found")
                && multi_err.contains("9003")
                && multi_err.contains("9004"),
            "expected multiple-sockets refusal naming 9003 and 9004, got: {multi_err}"
        );
        assert!(
            !multi_err.contains("9001") && !multi_err.contains("9002"),
            "refusal must not name stale (9001) or other-uid (9002) sockets: {multi_err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // mutant: delete the `live.len() >= MAX_DISCOVERED_SOCKETS` early break in discover_live_socket_in.
    // traceability: untraced #253 - discovery stops at MAX_DISCOVERED_SOCKETS live sockets (reviewer P3 da53eb1f16ed)
    #[cfg(unix)]
    #[test]
    fn xdg_discovery_stops_at_the_socket_cap() {
        use super::unix_bridge::discover_live_socket_in;
        use super::MAX_DISCOVERED_SOCKETS;
        use std::os::unix::net::UnixListener;

        const LISTENERS: usize = 16;

        // Discovery holds one connected stream per live socket, so it needs fd headroom.
        let limit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        if limit.current.is_some_and(|current| current < 4096) {
            let current = limit.maximum.map_or(4096, |max| max.min(4096));
            let _ = rustix::process::setrlimit(
                rustix::process::Resource::Nofile,
                rustix::process::Rlimit {
                    current: Some(current),
                    maximum: limit.maximum,
                },
            );
        }

        let uid = rustix::process::getuid().as_raw();
        let dir = std::path::PathBuf::from(format!("/tmp/exmcp-cap-{}-{uid}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // A few real listeners; every other socket name is a hard link to one of their socket
        // inodes, so a connect to any name reaches a listener. Spreading the names over several
        // listeners keeps each accept queue under its backlog, so no accept thread is needed.
        let name = |i: usize| dir.join(format!("{}.sock", 10_000 + i));
        let listeners: Vec<UnixListener> = (0..LISTENERS)
            .map(|i| UnixListener::bind(name(i)).expect("bind"))
            .collect();

        let listed_pids = |err: &str| -> usize {
            err.split("(pids: ")
                .nth(1)
                .and_then(|rest| rest.split(')').next())
                .expect("a multiple-sockets refusal lists pids")
                .split(", ")
                .count()
        };

        // Exactly at the cap and one past it: every live socket is listed up to the cap, no more.
        for total in [MAX_DISCOVERED_SOCKETS, MAX_DISCOVERED_SOCKETS + 1] {
            for i in LISTENERS..total {
                let link = name(i);
                if !link.exists() {
                    std::fs::hard_link(name(i % LISTENERS), &link).expect("link");
                }
            }
            let err = discover_live_socket_in(&dir, true, uid)
                .expect_err("many live owned sockets must be refused");
            assert!(err.contains("multiple live editxr sockets found"), "{err}");
            assert_eq!(
                listed_pids(&err),
                MAX_DISCOVERED_SOCKETS,
                "{total} live sockets on disk: discovery must stop at the cap"
            );
        }

        drop(listeners);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // mutant: make Interrupted terminal in SocketFrameReader::read_frame; separately clear
    // self.pos/self.len before returning a decoded frame, discarding the buffered second frame.
    // traceability: untraced #1321 - SFB-P3-01 adapter read interruptions and buffered trailing frame; no feature mapping
    #[test]
    fn socket_frame_reader_retries_interrupted_reads_and_retains_trailing_frame() {
        use super::SocketFrameReader;
        use editxr_ipc::frame;
        use std::io::{self, Read};

        struct ScriptedRead {
            steps: std::vec::IntoIter<io::Result<Vec<u8>>>,
            calls: usize,
        }
        impl Read for ScriptedRead {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.calls += 1;
                assert!(self.calls <= 7, "scripted read-call budget exceeded");
                let bytes = self.steps.next().unwrap_or(Ok(Vec::new()))?;
                assert!(bytes.len() <= buf.len(), "script chunk exceeds read buffer");
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
        }

        let limits = bridge_limits();
        let first_payload = "é猫!";
        let second_payload = "🦀ß?";
        let first = frame::encode(first_payload, limits).expect("encode first");
        let second = frame::encode(second_payload, limits).expect("encode second");
        let mut tail = first[7..].to_vec();
        tail.extend(second);
        let mut source = ScriptedRead {
            steps: vec![
                Err(io::Error::from(io::ErrorKind::Interrupted)),
                Ok(first[..2].to_vec()),
                Ok(first[2..5].to_vec()),
                Err(io::Error::from(io::ErrorKind::Interrupted)),
                Ok(first[5..7].to_vec()),
                Ok(tail),
            ]
            .into_iter(),
            calls: 0,
        };
        let mut reader = SocketFrameReader::new(limits);
        assert_eq!(
            reader.read_frame(&mut source),
            Ok(first_payload.to_owned()),
            "interrupted fragmented reads must preserve the first UTF-8 payload"
        );
        let calls_after_first = source.calls;
        assert_eq!(
            calls_after_first, 6,
            "first frame must consume the full script"
        );
        let second_reply = reader.read_frame(&mut source);
        assert_eq!(
            source.calls, calls_after_first,
            "buffered second frame must not perform another underlying read"
        );
        assert_eq!(second_reply, Ok(second_payload.to_owned()));

        let mut eof_reader = SocketFrameReader::new(limits);
        assert_eq!(
            eof_reader.read_frame(&mut io::empty()),
            Err("editor closed the IPC socket".to_owned()),
            "ordinary EOF must still report the existing closed-socket error"
        );
    }
    // mutant: emit CR/tab verbatim in its dedicated arm, or NUL verbatim in the C0 arm
    // traceability: untraced #1321 - TJC-P3-01 pins exact control escapes and printable Unicode without changing the feature manifest
    #[test]
    fn json_string_escape_preserves_control_literals_and_unicode() {
        for (input, expected) in [
            ("\0", r#""\u0000""#),
            ("\u{0008}", r#""\u0008""#),
            ("\u{000c}", r#""\u000c""#),
            ("\r", r#""\r""#),
            ("\t", r#""\t""#),
            ("\u{001f}", r#""\u001f""#),
            ("café 東京 🦀", "\"café 東京 🦀\""),
        ] {
            let mut out = String::new();
            push_escaped_json_string(&mut out, input);
            assert_eq!(out, expected, "JSON literal for {input:?}");
        }
    }

    // mutant: make Interrupted terminal in either write/flush arm, or omit byte-slice advancement.
    // traceability: untraced #1321 - WRC-P3-01 bounded scripted retry, progress and error controls.
    #[test]
    fn write_retry_controls_preserve_bytes_and_terminal_errors() {
        use std::collections::VecDeque;
        use std::io::{Error, ErrorKind, Write};
        struct Script {
            writes: VecDeque<Result<usize, ErrorKind>>,
            flushes: VecDeque<Result<(), ErrorKind>>,
            bytes: Vec<u8>,
            flush_calls: usize,
        }
        impl Script {
            fn new(
                writes: Vec<Result<usize, ErrorKind>>,
                flushes: Vec<Result<(), ErrorKind>>,
            ) -> Self {
                Self {
                    writes: writes.into(),
                    flushes: flushes.into(),
                    bytes: Vec::new(),
                    flush_calls: 0,
                }
            }
        }
        impl Write for Script {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let n = self
                    .writes
                    .pop_front()
                    .expect("bounded write call budget")
                    .map_err(Error::from)?;
                assert!(
                    n <= bytes.len(),
                    "scripted write cannot exceed remaining bytes"
                );
                self.bytes.extend_from_slice(&bytes[..n]);
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.flush_calls += 1;
                self.flushes
                    .pop_front()
                    .expect("bounded flush call budget")
                    .map_err(Error::from)
            }
        }
        let payload = b"abcdef";
        let mut retry = Script::new(
            vec![Err(ErrorKind::Interrupted), Ok(1), Ok(2), Ok(3)],
            vec![Err(ErrorKind::Interrupted), Ok(())],
        );
        super::write_all_retry(&mut retry, payload)
            .expect("interrupted writes and flush must retry");
        assert_eq!(
            retry.bytes, payload,
            "partial writes must advance without duplication or omission"
        );
        assert!(retry.writes.is_empty(), "all scripted write steps consumed");
        assert!(retry.flushes.is_empty(), "both flush steps consumed");
        assert_eq!(
            retry.flush_calls, 2,
            "Interrupted flush retries exactly once"
        );

        for kind in [ErrorKind::WriteZero, ErrorKind::PermissionDenied] {
            let step = if kind == ErrorKind::WriteZero {
                Ok(0)
            } else {
                Err(kind)
            };
            let mut failed = Script::new(vec![step], vec![]);
            assert_eq!(
                super::write_all_retry(&mut failed, payload)
                    .unwrap_err()
                    .kind(),
                kind
            );
            assert_eq!(
                failed.flush_calls, 0,
                "terminal write failure must not flush"
            );
            assert!(failed.bytes.is_empty());
            assert!(failed.writes.is_empty());
        }
        let mut failed_flush = Script::new(vec![Ok(6)], vec![Err(ErrorKind::BrokenPipe)]);
        assert_eq!(
            super::write_all_retry(&mut failed_flush, payload)
                .unwrap_err()
                .kind(),
            ErrorKind::BrokenPipe
        );
        assert_eq!(failed_flush.bytes, payload);
        assert_eq!(
            failed_flush.flush_calls, 1,
            "terminal flush error must not retry"
        );
        assert!(failed_flush.writes.is_empty());
        assert!(failed_flush.flushes.is_empty());
    }

    /// A scripted socket: `input` is what the editor "sends", `written` records
    /// what the bridge wrote to it.
    struct ScriptedSocket {
        input: std::io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl ScriptedSocket {
        fn replying(bytes: Vec<u8>) -> Self {
            Self {
                input: std::io::Cursor::new(bytes),
                written: Vec::new(),
            }
        }
    }

    impl std::io::Read for ScriptedSocket {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.input.read(buf)
        }
    }

    impl std::io::Write for ScriptedSocket {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    const SECRET: &str = "tok-secret-1321-p3";

    /// Runs `authenticate_session` against a scripted editor reply and returns
    /// the error message, asserting the failure is closed (an `Err`) and that the
    /// message does not repeat the session token.
    fn authentication_error_for(reply: Vec<u8>) -> String {
        use super::{authenticate_session, SocketFrameReader};
        use crate::cli::McpAttachRole;
        let limits = bridge_limits();
        let mut socket = ScriptedSocket::replying(reply);
        let mut reader = SocketFrameReader::new(limits);
        let token = zeroize::Zeroizing::new(SECRET.to_owned());
        let err = authenticate_session(
            &mut socket,
            &mut reader,
            McpAttachRole::Reviewer,
            &token,
            limits,
        )
        .expect_err("a broken authentication reply must fail closed");
        assert!(
            !err.contains(SECRET),
            "the error must not repeat the session token: {err}"
        );
        assert!(
            String::from_utf8_lossy(&socket.written).contains(SECRET),
            "precondition: the request did carry the token to the editor"
        );
        err
    }

    // mutant: map the read_frame error in authenticate_session back to the fixed "editor closed the IPC socket during authentication" text (the |_| closure).
    // traceability: untraced #1321 P3 3c3b543bc9cd - MCA-P3-01 authentication names the frame error cause
    #[test]
    fn authentication_reports_an_oversized_or_non_utf8_reply_as_such_and_a_closed_socket_as_closed()
    {
        // The header declares one byte more than the bridge's 1 MiB bound.
        let too_large = u32::try_from(MAX_BRIDGE_MESSAGE_BYTES + 1)
            .expect("fits in u32")
            .to_be_bytes()
            .to_vec();
        let err = authentication_error_for(too_large);
        assert!(
            err.contains("frame header declares") && err.contains("limit is"),
            "names the oversize cause: {err}"
        );
        assert!(
            !err.contains("closed the IPC socket"),
            "an oversize reply is not a closed socket: {err}"
        );

        // A complete frame whose payload is not UTF-8.
        let mut not_utf8 = 2_u32.to_be_bytes().to_vec();
        not_utf8.extend_from_slice(&[0xff, 0xfe]);
        let err = authentication_error_for(not_utf8);
        assert!(
            err.contains("not valid UTF-8"),
            "names the non-UTF-8 cause: {err}"
        );
        assert!(
            !err.contains("closed the IPC socket"),
            "a non-UTF-8 reply is not a closed socket: {err}"
        );

        // Both messages say they happened during authentication.
        assert!(err.contains("authentication"), "{err}");

        // A genuinely closed socket keeps its existing text.
        assert_eq!(
            authentication_error_for(Vec::new()),
            "editor closed the IPC socket during authentication"
        );
        // So does a header cut short by EOF (the reader sees EOF, not a frame error).
        assert_eq!(
            authentication_error_for(vec![0, 0]),
            "editor closed the IPC socket during authentication"
        );
    }
}
