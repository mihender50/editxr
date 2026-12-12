//! Collab wire protocol parser and serializer for `editxr-web` (`F-060`, `ADR-043`,
//! `D-INTERFACES.md` §4).
//!
//! Pure data and algorithms only: zero I/O, zero clocks, `#![forbid(unsafe_code)]`.

use std::fmt::{self, Write as _};

use editxr_core::client_text::{ClientChange, MAX_WEB_DOC_BYTES, MAX_WEB_PUSH_RANGES};
use editxr_core::command::WebCommandName;
use editxr_core::text_feed::{FeedEntry, FeedOrigin, ResetReason};
use editxr_ipc::json::{escape_string_into, JsonValue};
use editxr_ipc::limits::Limits;
use zeroize::Zeroizing;

use crate::ws::MAX_CLIENT_FRAME_BYTES;

/// JSON-RPC parse error (`F-060-UNW-29`, malformed JSON, >64 depth, lone surrogates).
pub const JSON_RPC_PARSE_ERROR: i64 = -32700;
/// JSON-RPC method not found (`F-060-UBI-14`, `F-060-UNW-30`, unknown type or command name).
pub const JSON_RPC_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC invalid params (`F-060-UNW-31`, schema or offset violation).
pub const JSON_RPC_INVALID_PARAMS: i64 = -32602;
/// JSON-RPC implementation-defined server error (`F-060-UNW-33`, `F-060-UNW-41`).
pub const JSON_RPC_SERVER_ERROR: i64 = -32000;

/// Application error: revision conflict or stale generation (`F-060-EVT-11`, `A-17`).
pub const ERR_REVISION_CONFLICT: i64 = 1001;
/// Application error: wrong bound document (`F-060-UBI-39`, `A-17`).
pub const ERR_WRONG_DOCUMENT: i64 = 1002;
/// Application error: browser write grant or capability denied (`F-060-STA-02`, `F-060-UBI-40`).
pub const ERR_CAPABILITY_DENIED: i64 = 1003;
/// Application error: conflict or recovery modal active (`F-060-STA-04`).
pub const ERR_MODAL_ACTIVE: i64 = 1005;
/// Application error: rate limit, range count, snapshot rate, or 1 MiB cap exceeded.
pub const ERR_LIMIT_EXCEEDED: i64 = 1006;
/// Application error: document is read-only (`F-060-STA-01`).
pub const ERR_READ_ONLY: i64 = 1007;

/// Largest unsigned integer represented exactly by JSON IEEE-754 `f64` (`2^53 - 1`).
pub const MAX_SAFE_JSON_INTEGER: u64 = 9_007_199_254_740_991;

/// Exact read-only notice when `--trust` was not passed at startup (`F-060-STA-07`, `A-19`).
pub const REASON_NO_TRUST: &str = "Read-only: start editxr with --trust";
/// Exact read-only notice when the document itself is read-only (`D-INTERFACES.md` §3).
pub const REASON_DOC_READ_ONLY: &str = "Read-only: document is read-only";
/// Exact `-32000` reason when the bounded writer queue is full (`F-060-UNW-41`).
pub const REASON_EDITOR_BUSY: &str = "editor busy";
/// Exact `closed` reason when 3 server resets occur within 10 s (`F-060-UNW-52`).
pub const REASON_UNSTABLE_SESSION: &str = "unstable session";
/// Exact `closed` reason when the bound document exceeds 1 MiB (`F-060-EVT-19`).
pub const REASON_DOC_OVER_1MIB: &str = "document over 1 MiB";

/// Validated incoming client-to-server WebSocket message (`F-060-UBI-14`).
#[derive(Clone, PartialEq, Eq)]
pub enum ClientMessage {
    /// First-frame session authentication carrying the in-memory session secret.
    Auth {
        /// Session secret in zeroizing storage (redacted in `Debug`).
        secret: Zeroizing<String>,
    },
    /// Pull updates after `revision`, or request a fresh snapshot (`F-060-EVT-09`, `F-060-EVT-31`).
    Pull {
        /// Last confirmed revision (required when `snapshot == false`).
        revision: Option<u64>,
        /// When `true`, requests a fresh `snapshot` payload counted under `UNW-45`.
        snapshot: bool,
    },
    /// Push one change set against `base_revision` (`F-060-EVT-08`).
    Push {
        /// Client's synced base revision.
        base_revision: u64,
        /// Server-assigned browser client identifier echoed back on confirmation.
        client_id: String,
        /// Ordered, disjoint UTF-16 LF change ranges.
        changes: Vec<ClientChange>,
    },
    /// Execute an editor-owned `undo`, `redo`, or `save` command at `base_revision` (`A-17`).
    Command {
        /// Allowed browser command (`Undo`, `Redo`, `Save`).
        name: WebCommandName,
        /// Client's synced base revision.
        base_revision: u64,
    },
}

impl fmt::Debug for ClientMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth { .. } => f
                .debug_struct("Auth")
                .field("secret", &"[REDACTED]")
                .finish(),
            Self::Pull { revision, snapshot } => f
                .debug_struct("Pull")
                .field("revision", revision)
                .field("snapshot", snapshot)
                .finish(),
            Self::Push {
                base_revision,
                client_id,
                changes,
            } => f
                .debug_struct("Push")
                .field("base_revision", base_revision)
                .field("client_id", client_id)
                .field("changes_len", &changes.len())
                .finish(),
            Self::Command {
                name,
                base_revision,
            } => f
                .debug_struct("Command")
                .field("name", name)
                .field("base_revision", base_revision)
                .finish(),
        }
    }
}

/// Wire protocol parse or validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    /// Numeric JSON-RPC or editxr application error code.
    pub code: i64,
    /// Secret-free diagnostic reason string.
    pub reason: String,
}

impl ProtocolError {
    /// Constructs a [`ProtocolError`] from a code and static/owned reason.
    pub fn new(code: i64, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }
}

/// Full document snapshot payload shared by `snapshot` and `reset` wire messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotPayload {
    /// Document instance generation (`DocumentState::generation()`).
    pub generation: u64,
    /// Buffer revision corresponding to `text`.
    pub revision: u64,
    /// Whether the browser may submit writes (`cli_trust && !doc_read_only`).
    pub editable: bool,
    /// Optional read-only notice shown on the page when `!editable`.
    pub reason: Option<String>,
    /// Fresh server-assigned client identifier for `@codemirror/collab`.
    pub client_id: String,
    /// Full LF-normalized document text.
    pub text: String,
}

/// Outgoing server-to-client WebSocket message (`D-INTERFACES.md` §4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMessage {
    /// Full document snapshot (`auth` or `pull { snapshot: true }`).
    Snapshot(SnapshotPayload),
    /// Incremental committed entries (`pull`, `push` echo, or live feed).
    Updates {
        /// Newest revision covered by this message.
        revision: u64,
        /// Ordered committed entries.
        entries: Vec<FeedEntry>,
    },
    /// Server-initiated full reset carrying a fresh snapshot.
    Reset {
        /// Why the reset occurred.
        reason: ResetReason,
        /// Fresh snapshot replacing client state.
        snapshot: SnapshotPayload,
    },
    /// Terminal session close message sent before closing the socket.
    Closed {
        /// Human-readable reason shown to the user.
        reason: String,
    },
    /// Refusal or error reply.
    Error {
        /// Numeric error code.
        code: i64,
        /// Secret-free reason text.
        reason: String,
        /// Present on `1001` revision conflicts (`D-INTERFACES.md` §4).
        actual_revision: Option<u64>,
    },
}

/// Maps a [`ResetReason`] to its canonical wire string (`D-INTERFACES.md` §4).
pub const fn reset_reason_str(reason: ResetReason) -> &'static str {
    match reason {
        ResetReason::Reload => "reload",
        ResetReason::Replaced => "replaced",
        ResetReason::Recovered => "recovered",
        ResetReason::Overflow => "overflow",
        ResetReason::Behind => "behind",
        ResetReason::Divergence => "divergence",
        ResetReason::ReplyTimeout => "reply_timeout",
    }
}

/// Computes `(editable, reason)` from startup CLI `--trust` and document read-only state (`F-060-STA-07`, `A-19`).
pub fn compute_editable(cli_trust: bool, doc_read_only: bool) -> (bool, Option<String>) {
    if !cli_trust {
        (false, Some(REASON_NO_TRUST.to_owned()))
    } else if doc_read_only {
        (false, Some(REASON_DOC_READ_ONLY.to_owned()))
    } else {
        (true, None)
    }
}

fn parse_safe_u64(val: &JsonValue) -> Option<u64> {
    val.as_u64().filter(|&n| n <= MAX_SAFE_JSON_INTEGER)
}

fn parse_u32(val: &JsonValue) -> Option<u32> {
    val.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn parse_auth(obj: &JsonValue) -> Result<ClientMessage, ProtocolError> {
    let secret = obj
        .get("secret")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "missing secret"))?;
    Ok(ClientMessage::Auth {
        secret: Zeroizing::new(secret.to_owned()),
    })
}

fn parse_pull(obj: &JsonValue) -> Result<ClientMessage, ProtocolError> {
    let snapshot = match obj.get("snapshot") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "snapshot must be bool"))?,
    };
    let revision =
        match obj.get("revision") {
            Some(v) => Some(parse_safe_u64(v).ok_or_else(|| {
                ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid pull revision")
            })?),
            None if snapshot => None,
            None => {
                return Err(ProtocolError::new(
                    JSON_RPC_INVALID_PARAMS,
                    "missing pull revision",
                ));
            }
        };
    Ok(ClientMessage::Pull { revision, snapshot })
}

fn parse_push(obj: &JsonValue) -> Result<ClientMessage, ProtocolError> {
    let base_revision = obj
        .get("base_revision")
        .and_then(parse_safe_u64)
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid base_revision"))?;
    let client_id = obj
        .get("client_id")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.bytes().any(|b| b < 0x20 || b == 0x7F))
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid client_id"))?
        .to_owned();
    let raw_changes = obj
        .get("changes")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "missing changes array"))?;
    if raw_changes.is_empty() {
        return Err(ProtocolError::new(
            JSON_RPC_INVALID_PARAMS,
            "changes must not be empty",
        ));
    }
    if raw_changes.len() > MAX_WEB_PUSH_RANGES {
        return Err(ProtocolError::new(
            ERR_LIMIT_EXCEEDED,
            "too many change ranges",
        ));
    }

    let mut changes = Vec::with_capacity(raw_changes.len());
    let mut total_insert_bytes = 0usize;
    let mut prev_to: Option<u32> = None;
    for item in raw_changes {
        let from = item
            .get("from")
            .and_then(parse_u32)
            .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid change.from"))?;
        let to = item
            .get("to")
            .and_then(parse_u32)
            .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid change.to"))?;
        let insert = item
            .get("insert")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid change.insert"))?;
        total_insert_bytes = total_insert_bytes.saturating_add(insert.len());
        if total_insert_bytes > MAX_WEB_DOC_BYTES {
            return Err(ProtocolError::new(
                ERR_LIMIT_EXCEEDED,
                "inserted text exceeds 1 MiB",
            ));
        }
        if from > to {
            return Err(ProtocolError::new(
                JSON_RPC_INVALID_PARAMS,
                "inverted change range",
            ));
        }
        if prev_to.is_some_and(|pt| from < pt) {
            return Err(ProtocolError::new(
                JSON_RPC_INVALID_PARAMS,
                "overlapping or unsorted change ranges",
            ));
        }
        prev_to = Some(to);
        changes.push(ClientChange {
            from,
            to,
            insert: insert.to_owned(),
        });
    }

    Ok(ClientMessage::Push {
        base_revision,
        client_id,
        changes,
    })
}

fn parse_command(obj: &JsonValue, cli_trust: bool) -> Result<ClientMessage, ProtocolError> {
    let raw_name = obj
        .get("name")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "missing command name"))?;
    let name = match raw_name {
        "undo" => WebCommandName::Undo,
        "redo" => WebCommandName::Redo,
        "save" => WebCommandName::Save,
        _ => {
            return Err(ProtocolError::new(
                JSON_RPC_METHOD_NOT_FOUND,
                "unsupported command",
            ));
        }
    };
    if !cli_trust {
        return Err(ProtocolError::new(ERR_CAPABILITY_DENIED, REASON_NO_TRUST));
    }
    let base_revision = obj
        .get("base_revision")
        .and_then(parse_safe_u64)
        .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "invalid base_revision"))?;
    Ok(ClientMessage::Command {
        name,
        base_revision,
    })
}

/// Parses and validates a client-to-server JSON message enforcing the 4-type allow-list
/// and `F-060-UBI-29` trust-before-schema precedence.
///
/// # Errors
/// Returns [`ProtocolError`] (`-32700`, `-32601`, `1003`, `-32602`, or `1006`).
pub fn parse_client_message(raw: &str, cli_trust: bool) -> Result<ClientMessage, ProtocolError> {
    if raw.len() > MAX_CLIENT_FRAME_BYTES {
        return Err(ProtocolError::new(
            ERR_LIMIT_EXCEEDED,
            "message exceeds 1 MiB",
        ));
    }
    let val = JsonValue::parse_with_limits(raw, &Limits::default())
        .map_err(|_| ProtocolError::new(JSON_RPC_PARSE_ERROR, "invalid JSON"))?;
    if val.as_object().is_none() {
        return Err(ProtocolError::new(
            JSON_RPC_INVALID_PARAMS,
            "expected JSON object",
        ));
    }
    let msg_type = match val.get("type") {
        Some(v) => v
            .as_str()
            .ok_or_else(|| ProtocolError::new(JSON_RPC_INVALID_PARAMS, "type must be a string"))?,
        None if val.get("method").is_some() => {
            return Err(ProtocolError::new(
                JSON_RPC_METHOD_NOT_FOUND,
                "unsupported message type",
            ));
        }
        None => {
            return Err(ProtocolError::new(
                JSON_RPC_INVALID_PARAMS,
                "missing type field",
            ));
        }
    };

    match msg_type {
        "auth" => parse_auth(&val),
        "pull" => parse_pull(&val),
        "push" => {
            if !cli_trust {
                return Err(ProtocolError::new(ERR_CAPABILITY_DENIED, REASON_NO_TRUST));
            }
            parse_push(&val)
        }
        "command" => parse_command(&val, cli_trust),
        _ => Err(ProtocolError::new(
            JSON_RPC_METHOD_NOT_FOUND,
            "unsupported message type",
        )),
    }
}

fn write_snapshot_fields(snap: &SnapshotPayload, out: &mut String) {
    let _ = write!(
        out,
        "\"generation\":{},\"revision\":{},\"editable\":{},\"reason\":",
        snap.generation, snap.revision, snap.editable
    );
    match &snap.reason {
        Some(reason) => escape_string_into(reason, out),
        None => out.push_str("null"),
    }
    out.push_str(",\"client_id\":");
    escape_string_into(&snap.client_id, out);
    out.push_str(",\"text\":");
    escape_string_into(&snap.text, out);
}

fn write_changes_array(changes: &[ClientChange], out: &mut String) {
    out.push('[');
    for (idx, ch) in changes.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"from\":{},\"to\":{},\"insert\":", ch.from, ch.to);
        escape_string_into(&ch.insert, out);
        out.push('}');
    }
    out.push(']');
}

/// Serializes a [`ServerMessage`] to compact JSON matching `D-INTERFACES.md` §4.
pub fn serialize_server_message(msg: &ServerMessage) -> String {
    let mut out = String::new();
    match msg {
        ServerMessage::Snapshot(snap) => {
            out.push_str("{\"type\":\"snapshot\",");
            write_snapshot_fields(snap, &mut out);
            out.push('}');
        }
        ServerMessage::Updates { revision, entries } => {
            let _ = write!(
                out,
                "{{\"type\":\"updates\",\"revision\":{revision},\"entries\":["
            );
            for (idx, entry) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let _ = write!(
                    out,
                    "{{\"revision\":{},\"origin_client_id\":",
                    entry.revision
                );
                match &entry.origin {
                    FeedOrigin::Web(cid) => escape_string_into(&cid.0, &mut out),
                    FeedOrigin::Terminal
                    | FeedOrigin::Agent(_)
                    | FeedOrigin::Undo
                    | FeedOrigin::Redo
                    | FeedOrigin::Other => out.push_str("null"),
                }
                out.push_str(",\"changes\":");
                write_changes_array(&entry.changes, &mut out);
                out.push('}');
            }
            out.push_str("]}");
        }
        ServerMessage::Reset { reason, snapshot } => {
            out.push_str("{\"type\":\"reset\",\"reason\":");
            escape_string_into(reset_reason_str(*reason), &mut out);
            out.push_str(",\"snapshot\":{");
            write_snapshot_fields(snapshot, &mut out);
            out.push_str("}}");
        }
        ServerMessage::Closed { reason } => {
            out.push_str("{\"type\":\"closed\",\"reason\":");
            escape_string_into(reason, &mut out);
            out.push('}');
        }
        ServerMessage::Error {
            code,
            reason,
            actual_revision,
        } => {
            let _ = write!(out, "{{\"type\":\"error\",\"code\":{code},\"reason\":");
            escape_string_into(reason, &mut out);
            if let Some(rev) = actual_revision {
                let _ = write!(out, ",\"actual_revision\":{rev}");
            }
            out.push('}');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_core::text_feed::FeedOrigin;
    use editxr_document::ClientId;
    use editxr_ipc::json::JsonValue;

    // traceability: F-060 - F-060-UBI-14/UNW-29/UNW-30/UNW-31 wire parser allow-list, surrogate pairs, lone surrogates, depth > 64, and command quit refusal
    // mutant: M4 allow command "quit" or accept unknown message type instead of -32601
    #[test]
    fn parse_allow_list_surrogates_and_rejects_bad_json_and_quit_command() {
        // Valid auth redacts secret in Debug (F-060-UBI-11).
        let auth =
            parse_client_message(r#"{"type":"auth","secret":"SUPER_SECRET_TOKEN_XYZ"}"#, true)
                .expect("valid auth");
        assert!(!format!("{auth:?}").contains("SUPER_SECRET_TOKEN_XYZ"));

        // Valid pull (revision mode and snapshot:true mode with/without revision).
        assert_eq!(
            parse_client_message(r#"{"type":"pull","revision":17}"#, false).unwrap(),
            ClientMessage::Pull {
                revision: Some(17),
                snapshot: false,
            }
        );
        assert_eq!(
            parse_client_message(r#"{"type":"pull","snapshot":true}"#, false).unwrap(),
            ClientMessage::Pull {
                revision: None,
                snapshot: true,
            }
        );
        assert_eq!(
            parse_client_message(r#"{"type":"pull","revision":0,"snapshot":true}"#, false).unwrap(),
            ClientMessage::Pull {
                revision: Some(0),
                snapshot: true,
            }
        );

        // Valid push with escaped UTF-16 surrogate pair decodes cleanly to emoji (UBI-31, A-12).
        let push = parse_client_message(
            r#"{"type":"push","base_revision":3,"client_id":"cid-1","changes":[{"from":0,"to":0,"insert":"\ud83d\ude00"}]}"#,
            true,
        )
        .expect("valid push with surrogate pair");
        assert_eq!(
            push,
            ClientMessage::Push {
                base_revision: 3,
                client_id: "cid-1".into(),
                changes: vec![ClientChange {
                    from: 0,
                    to: 0,
                    insert: "😀".into(),
                }],
            }
        );

        // Valid commands undo/redo/save require base_revision (A-17).
        for (raw_name, expected) in [
            ("undo", WebCommandName::Undo),
            ("redo", WebCommandName::Redo),
            ("save", WebCommandName::Save),
        ] {
            let msg = format!(r#"{{"type":"command","name":"{raw_name}","base_revision":5}}"#);
            assert_eq!(
                parse_client_message(&msg, true).unwrap(),
                ClientMessage::Command {
                    name: expected,
                    base_revision: 5,
                }
            );
        }

        // Invalid JSON, lone surrogates, and >64 nesting -> -32700 (UNW-29, S-WEB-73).
        for bad in [
            "{not json",
            r#"{"type":"push","base_revision":0,"client_id":"c","changes":[{"from":0,"to":0,"insert":"\ud800"}]}"#,
            r#"{"type":"push","base_revision":0,"client_id":"c","changes":[{"from":0,"to":0,"insert":"\udc00"}]}"#,
        ] {
            let err = parse_client_message(bad, true).unwrap_err();
            assert_eq!(err.code, JSON_RPC_PARSE_ERROR, "input: {bad}");
        }
        let deep = format!("{}null{}", r#"{"a":"#.repeat(65), "}".repeat(65));
        assert_eq!(
            parse_client_message(&deep, true).unwrap_err().code,
            JSON_RPC_PARSE_ERROR
        );

        // Unknown types, JSON-RPC agent methods, and command "quit" -> -32601 (UBI-14, UNW-30, S-WEB-72, M4).
        for disallowed in [
            r#"{"type":"agent.delegate"}"#,
            r#"{"jsonrpc":"2.0","method":"agent.delegate","id":1}"#,
            r#"{"jsonrpc":"2.0","method":"document_propose_transaction","id":2}"#,
            r#"{"jsonrpc":"2.0","method":"a2a.delegate_task","id":3}"#,
            r#"{"type":"command","name":"quit","base_revision":0}"#,
        ] {
            let err = parse_client_message(disallowed, true).unwrap_err();
            assert_eq!(err.code, JSON_RPC_METHOD_NOT_FOUND, "input: {disallowed}");
        }
        assert_eq!(
            parse_client_message(
                r#"{"type":"command","name":"quit","base_revision":0}"#,
                false
            )
            .unwrap_err()
            .code,
            JSON_RPC_METHOD_NOT_FOUND
        );
    }

    // traceability: F-060 - F-060-UBI-29/STA-02/UNW-27/UNW-31/UNW-32 trust-before-schema check order and push limit refusals
    // mutant: check schema/limits before cli_trust grant or allow >256 ranges
    #[test]
    fn parse_enforces_trust_before_schema_and_push_limits() {
        // Without --trust, push and undo/redo/save refuse 1003 BEFORE schema/limit validation (UBI-29).
        let err = parse_client_message(r#"{"type":"push","changes":[]}"#, false).unwrap_err();
        assert_eq!(err.code, ERR_CAPABILITY_DENIED);
        assert_eq!(err.reason, REASON_NO_TRUST);

        let err = parse_client_message(r#"{"type":"command","name":"save"}"#, false).unwrap_err();
        assert_eq!(err.code, ERR_CAPABILITY_DENIED);
        assert_eq!(err.reason, REASON_NO_TRUST);

        // With --trust, >256 ranges -> 1006 (UNW-27, S-WEB-93).
        let mut ranges = String::from("[");
        for i in 0..257u32 {
            if i > 0 {
                ranges.push(',');
            }
            let _ = write!(ranges, r#"{{"from":{i},"to":{i},"insert":"a"}}"#);
        }
        ranges.push(']');
        let too_many =
            format!(r#"{{"type":"push","base_revision":0,"client_id":"c","changes":{ranges}}}"#);
        assert_eq!(
            parse_client_message(&too_many, true).unwrap_err().code,
            ERR_LIMIT_EXCEEDED
        );

        // Overlapping / inverted / empty ranges -> -32602 (UNW-31).
        for bad in [
            r#"{"type":"push","base_revision":0,"client_id":"c","changes":[]}"#,
            r#"{"type":"push","base_revision":0,"client_id":"c","changes":[{"from":5,"to":2,"insert":"x"}]}"#,
            r#"{"type":"push","base_revision":0,"client_id":"c","changes":[{"from":0,"to":3,"insert":"a"},{"from":2,"to":4,"insert":"b"}]}"#,
            r#"{"type":"command","name":"undo"}"#,
        ] {
            assert_eq!(
                parse_client_message(bad, true).unwrap_err().code,
                JSON_RPC_INVALID_PARAMS,
                "input: {bad}"
            );
        }
    }

    // traceability: F-060 - F-060-EVT-07/EVT-09/STA-07/UBI-22 wire serializer for snapshot and updates with Web-only origin_client_id
    // mutant: omit origin_client_id for Web origin or leak non-Web origin
    #[test]
    fn serialize_snapshot_and_updates_matches_wire_contract() {
        assert_eq!(compute_editable(true, false), (true, None));
        assert_eq!(
            compute_editable(false, false),
            (false, Some(REASON_NO_TRUST.to_owned()))
        );
        assert_eq!(
            compute_editable(true, true),
            (false, Some(REASON_DOC_READ_ONLY.to_owned()))
        );
        assert_eq!(
            compute_editable(false, true),
            (false, Some(REASON_NO_TRUST.to_owned()))
        );

        let snap = SnapshotPayload {
            generation: 3,
            revision: 17,
            editable: true,
            reason: None,
            client_id: "cid-fresh".into(),
            text: "hello\nworld".into(),
        };
        let parsed = JsonValue::parse(&serialize_server_message(&ServerMessage::Snapshot(snap)))
            .expect("valid snapshot json");
        assert_eq!(
            parsed.get("type").and_then(JsonValue::as_str),
            Some("snapshot")
        );
        assert_eq!(
            parsed.get("generation").and_then(JsonValue::as_u64),
            Some(3)
        );
        assert_eq!(parsed.get("revision").and_then(JsonValue::as_u64), Some(17));
        assert_eq!(
            parsed.get("editable").and_then(JsonValue::as_bool),
            Some(true)
        );
        assert_eq!(parsed.get("reason"), Some(&JsonValue::Null));
        assert_eq!(
            parsed.get("client_id").and_then(JsonValue::as_str),
            Some("cid-fresh")
        );
        assert_eq!(
            parsed.get("text").and_then(JsonValue::as_str),
            Some("hello\nworld")
        );

        let updates_json = serialize_server_message(&ServerMessage::Updates {
            revision: 19,
            entries: vec![
                FeedEntry {
                    revision: 18,
                    origin: FeedOrigin::Web(ClientId("cid-fresh".into())),
                    changes: vec![ClientChange {
                        from: 0,
                        to: 0,
                        insert: "a".into(),
                    }],
                },
                FeedEntry {
                    revision: 19,
                    origin: FeedOrigin::Terminal,
                    changes: vec![ClientChange {
                        from: 1,
                        to: 1,
                        insert: "b".into(),
                    }],
                },
            ],
        });
        let parsed_u = JsonValue::parse(&updates_json).expect("valid updates json");
        let entries = parsed_u
            .get("entries")
            .and_then(JsonValue::as_array)
            .expect("entries array");
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0]
                .get("origin_client_id")
                .and_then(JsonValue::as_str),
            Some("cid-fresh")
        );
        assert_eq!(entries[1].get("origin_client_id"), Some(&JsonValue::Null));
    }

    // traceability: F-060 - F-060-EVT-11/EVT-17/EVT-18/UNW-52 wire serializer for reset, error actual_revision, and closed messages
    // mutant: omit actual_revision on 1001 or mismatch reset reason string
    #[test]
    fn serialize_reset_error_and_closed_matches_wire_contract() {
        let snap = SnapshotPayload {
            generation: 3,
            revision: 17,
            editable: true,
            reason: None,
            client_id: "cid-fresh".into(),
            text: "hello\nworld".into(),
        };
        let parsed_r = JsonValue::parse(&serialize_server_message(&ServerMessage::Reset {
            reason: ResetReason::Behind,
            snapshot: snap,
        }))
        .expect("valid reset json");
        assert_eq!(
            parsed_r.get("type").and_then(JsonValue::as_str),
            Some("reset")
        );
        assert_eq!(
            parsed_r.get("reason").and_then(JsonValue::as_str),
            Some("behind")
        );
        assert_eq!(
            parsed_r
                .get("snapshot")
                .and_then(|s| s.get("revision"))
                .and_then(JsonValue::as_u64),
            Some(17)
        );

        let parsed_e = JsonValue::parse(&serialize_server_message(&ServerMessage::Error {
            code: ERR_REVISION_CONFLICT,
            reason: "revision mismatch".into(),
            actual_revision: Some(21),
        }))
        .expect("valid error json");
        assert_eq!(parsed_e.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert_eq!(
            parsed_e.get("actual_revision").and_then(JsonValue::as_u64),
            Some(21)
        );

        let parsed_c = JsonValue::parse(&serialize_server_message(&ServerMessage::Closed {
            reason: REASON_UNSTABLE_SESSION.into(),
        }))
        .expect("valid closed json");
        assert_eq!(
            parsed_c.get("type").and_then(JsonValue::as_str),
            Some("closed")
        );
        assert_eq!(
            parsed_c.get("reason").and_then(JsonValue::as_str),
            Some(REASON_UNSTABLE_SESSION)
        );
    }
}
