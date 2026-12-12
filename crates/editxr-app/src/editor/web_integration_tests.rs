//! `editxr-app` live web integration tests (`T-060-09`, `F-060`, `ADR-043`).
//!
//! Covers:
//! - `U2`: post-startup listener failure continues terminal editing and shows notice (`UNW-35`, `S-WEB-98`).
//! - Palette `Web: Show browser link`, `Web: Copy browser link`, `Web: End browser session` (`EVT-03`, `EVT-04`, `EVT-33`, `UBI-11`, `UBI-34`, `UNW-46`, `S-WEB-24..28`, `S-WEB-111`).
//! - Live `ClaudeDoctor` listener reporting (`STA-08`, `A-24`, `S-WEB-115`), status line client count + `(since HH:MM:SS)` (`STA-05`, `STA-09`), and startup-immutable `--trust` (`A-19`, `S-WEB-112`).
//! - Live bidirectional edit, undo/redo/save, coalesced `Help: Audit Trail` (`EVT-34`, `S-WEB-87`, `S-WEB-106`), tab-switch `closed` (`EVT-18`, `S-WEB-90`), and `< 2 s` clean shutdown (`EVT-26`, `EVT-27`).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use editxr_core::WorkspaceTrust;
use editxr_ipc::json::JsonValue;
use editxr_ipc::{AuditCategory, AuditEventInput};
use editxr_web::adapter::WebAuditEntry;
use editxr_web::http::bind_loopback_no_reuseaddr;
use editxr_web::session::{SessionService, WS_CLOSE_ENDED_BY_USER};

use super::EditorApp;
use crate::cli::OpenOptions;
use crate::clipboard::{ClipboardBackend, SENSITIVE_CLIPBOARD_UNAVAILABLE_MSG};
use crate::session::Session;
use crate::testutil::ScratchDir;
use crate::web_bridge::{WebBridge, WebHost, WebRuntimeHandle};

struct MockRuntime {
    addr: SocketAddr,
    running: Arc<AtomicBool>,
    audit: Vec<WebAuditEntry>,
}

impl WebRuntimeHandle for MockRuntime {
    fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    fn audit_snapshot(&self) -> Vec<WebAuditEntry> {
        self.audit.clone()
    }

    fn shutdown_boxed(self: Box<Self>) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn open_file_app(dir: &ScratchDir, name: &str, content: &[u8]) -> EditorApp {
    let path = dir.write(name, content);
    let (session, document) = Session::open(&path).expect("open scratch doc");
    let options = OpenOptions {
        path,
        readonly: false,
        line: None,
        workspace_root: Some(dir.path().to_path_buf()),
    };
    EditorApp::new_with_startup_inputs(session, &document, &options, None, None)
}

fn run_palette_query(app: &mut EditorApp, query: &str) {
    app.handle_key("ctrl+p");
    for ch in query.chars() {
        let s = ch.to_string();
        app.handle_key(&s);
    }
    app.handle_key("enter");
}

fn frame_lines_text(app: &mut EditorApp, width: u16, height: u16) -> String {
    let frame = app.render_frame(width, height);
    let mut out = String::new();
    for row in 0..height {
        for col in 0..width {
            if let Some(cell) = frame.cell(editxr_core::CellPosition { row, col }) {
                if cell.width > 0 {
                    out.push_str(&cell.glyph);
                }
            }
        }
        out.push('\n');
    }
    out
}

fn http_exchange(addr: SocketAddr, token: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).expect("connect loopback http");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set read timeout");
    let body = format!("{{\"token\":\"{token}\"}}");
    let req = format!(
        "POST /exchange HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Origin: http://{addr}\r\n\
         Sec-Fetch-Site: same-origin\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).expect("write exchange");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read exchange");
    let resp = String::from_utf8(raw).expect("utf8 exchange response");
    let status = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let body_text = resp.split("\r\n\r\n").nth(1).unwrap_or("").to_owned();
    (status, body_text)
}

fn ws_connect_raw(addr: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(addr).expect("connect loopback ws");
    stream
        .set_read_timeout(Some(Duration::from_millis(50)))
        .expect("set ws read timeout");
    let req = format!(
        "GET /ws HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Origin: http://{addr}\r\n\
         Sec-Fetch-Site: same-origin\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\
         Sec-WebSocket-Version: 13\r\n\
         \r\n"
    );
    stream.write_all(req.as_bytes()).expect("write ws upgrade");
    let mut buf = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let mut byte = [0u8; 1];
        match stream.read(&mut byte) {
            Ok(1) => {
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Ok(0) => panic!("unexpected EOF during ws upgrade"),
            Ok(_) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => panic!("ws upgrade read error: {e}"),
        }
    }
    let header = String::from_utf8(buf).expect("utf8 ws upgrade header");
    assert!(
        header.starts_with("HTTP/1.1 101"),
        "expected 101 upgrade, got: {header}"
    );
    stream
}

fn ws_send_masked_text(stream: &mut TcpStream, text: &str) {
    let payload = text.as_bytes();
    let mask = [0x12u8, 0x34, 0x56, 0x78];
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x81); // FIN + Text
    if let Ok(len_u8) = u8::try_from(payload.len()) {
        if len_u8 < 126 {
            frame.push(0x80 | len_u8);
        } else {
            frame.push(0x80 | 0x7e);
            frame.extend_from_slice(&u16::from(len_u8).to_be_bytes());
        }
    } else if let Ok(len_u16) = u16::try_from(payload.len()) {
        frame.push(0x80 | 0x7e);
        frame.extend_from_slice(&len_u16.to_be_bytes());
    } else {
        frame.push(0x80 | 0x7f);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i % 4]);
    }
    stream.write_all(&frame).expect("write masked text frame");
}

enum WsFrame {
    Text(String),
    Close(u16),
}

fn read_exact_driving(app: &mut EditorApp, stream: &mut TcpStream, dst: &mut [u8]) -> bool {
    let mut filled = 0;
    let deadline = Instant::now() + Duration::from_secs(4);
    while filled < dst.len() {
        app.drain_web_requests();
        app.poll_web_bridge();
        match stream.read(&mut dst[filled..]) {
            Ok(0) => return false,
            Ok(n) => filled += n,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                assert!(
                    Instant::now() < deadline,
                    "timed out reading ws frame (filled {filled}/{})",
                    dst.len()
                );
            }
            Err(e) => panic!("ws read error: {e}"),
        }
    }
    true
}

fn ws_recv_driving(app: &mut EditorApp, stream: &mut TcpStream) -> WsFrame {
    let mut hdr = [0u8; 2];
    assert!(
        read_exact_driving(app, stream, &mut hdr),
        "unexpected EOF reading ws frame header"
    );
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    assert!(!masked, "server ws frame must not be masked");
    let len_code = hdr[1] & 0x7f;
    let len = match len_code.cmp(&126) {
        std::cmp::Ordering::Less => usize::from(len_code),
        std::cmp::Ordering::Equal => {
            let mut ext = [0u8; 2];
            assert!(read_exact_driving(app, stream, &mut ext));
            usize::from(u16::from_be_bytes(ext))
        }
        std::cmp::Ordering::Greater => {
            let mut ext = [0u8; 8];
            assert!(read_exact_driving(app, stream, &mut ext));
            usize::try_from(u64::from_be_bytes(ext)).expect("ws frame length")
        }
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        assert!(read_exact_driving(app, stream, &mut payload));
    }
    match opcode {
        0x1 => WsFrame::Text(String::from_utf8(payload).expect("utf8 ws text")),
        0x8 => {
            let code = if payload.len() >= 2 {
                u16::from_be_bytes([payload[0], payload[1]])
            } else {
                1005
            };
            WsFrame::Close(code)
        }
        other => panic!("unexpected ws opcode {other}"),
    }
}

fn extract_json_str(raw: &str, key: &str) -> Option<String> {
    let parsed = JsonValue::parse(raw).ok()?;
    parsed
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
}

fn extract_json_i64(raw: &str, key: &str) -> Option<i64> {
    let parsed = JsonValue::parse(raw).ok()?;
    parsed.get(key).and_then(JsonValue::as_i64)
}

fn extract_json_bool(raw: &str, key: &str) -> Option<bool> {
    let parsed = JsonValue::parse(raw).ok()?;
    match parsed.get(key) {
        Some(JsonValue::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn decode_osc52_payload(osc52: &[u8]) -> String {
    let s = std::str::from_utf8(osc52).expect("utf8 osc52");
    let b64 = s
        .strip_prefix("\x1b]52;c;")
        .and_then(|rest| rest.strip_suffix('\x07'))
        .expect("standard osc52 wrapper");
    let mut out = Vec::new();
    let table = |c: u8| -> u8 {
        match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    for chunk in b64.as_bytes().chunks(4) {
        let v0 = table(chunk[0]);
        let v1 = table(chunk[1]);
        out.push((v0 << 2) | (v1 >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let v2 = table(chunk[2]);
            out.push((v1 << 4) | (v2 >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let v3 = table(chunk[3]);
                out.push((v2 << 6) | v3);
            }
        }
    }
    String::from_utf8(out).expect("utf8 decoded osc52 link")
}

// traceability: F-060 - F-060-UNW-35 / S-WEB-98 U2 listener-failure resilience
// mutant: quit the editor or omit the status notice when WebRuntimeHandle::is_running flips to false
#[test]
fn u2_listener_failure_continues_terminal_editing_and_notifies() {
    let dir = ScratchDir::new("web-u2-failure");
    let mut app = open_file_app(&dir, "note.md", b"hello\n");
    let running = Arc::new(AtomicBool::new(true));
    let session = Arc::new(SessionService::new());
    let (mut bridge, _feed_rx) = WebBridge::new();
    let _ = bridge.attach(&mut app.editor_state).expect("attach bridge");
    let (_ipc_tx, ipc_rx) = mpsc::sync_channel(4);
    let addr: SocketAddr = "127.0.0.1:48123".parse().expect("loopback addr");
    let host = WebHost::from_parts(
        Box::new(MockRuntime {
            addr,
            running: Arc::clone(&running),
            audit: Vec::new(),
        }),
        session,
        bridge,
        ipc_rx,
    );
    app.attach_web_host(host);
    assert!(
        app.status_line(120).0.contains("web: on, 0 clients"),
        "expected web status while running"
    );

    // Simulate post-startup listener failure.
    running.store(false, Ordering::SeqCst);
    app.poll_web_bridge();

    assert!(
        !app.should_quit(),
        "listener failure must never quit the editor"
    );
    assert_eq!(
        app.notification.as_deref(),
        Some("Web listener stopped; terminal editing continues")
    );
    assert!(
        !app.status_line(120).0.contains("web: on,"),
        "status line must clear active web indicator after listener stops"
    );
    assert_eq!(app.web_listener_addr(), None);

    // Terminal editing continues normally after listener failure.
    app.handle_key("x");
    app.handle_key("y");
    let bytes = app.editor_state.document.rope().to_bytes();
    assert_eq!(bytes, b"xyhello\n");
    app.shutdown_web();
}

// traceability: F-060 - F-060-EVT-03, EVT-04, EVT-33, UBI-11, UBI-34, UNW-46 / S-WEB-24..28, S-WEB-111
// mutant: log or mirror the browser link token in clipboard internal buffer or allow Internal fallback
#[test]
#[allow(clippy::too_many_lines)]
fn web_palette_show_copy_end_session_and_zero_leak() {
    let dir = ScratchDir::new("web-palette");
    let mut app = open_file_app(&dir, "doc.md", b"alpha\n");
    // Seed an existing audit record and internal clipboard to prove neither is clobbered.
    app.audit_manager.record_event(AuditEventInput {
        timestamp_secs: 1,
        category: AuditCategory::SecurityAudit,
        agent_id: None,
        workspace_id: "ws-prior",
        buffer_revision: Some(0),
        action: "prior.audit",
        details: "kept-intact",
    });
    app.clipboard.set_internal_buffer("user-paste-kept");

    let listener = bind_loopback_no_reuseaddr(0).expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let session = Arc::new(SessionService::new());
    let first_token = session.mint_token().expect("first token");
    app.attach_web(listener, Arc::clone(&session), true)
        .expect("attach web");

    // 1. Web: Show browser link mints fresh token, kills first token, shows unlogged redacted modal.
    run_palette_query(&mut app, "Web: Show browser link");
    let modal_dbg = format!("{:?}", app.web_link_modal);
    assert!(modal_dbg.contains("REDACTED"), "modal Debug must redact");
    let frame = frame_lines_text(&mut app, 100, 24);
    let prefix = format!("http://{addr}/#t=");
    let link_start = frame
        .find(&prefix)
        .expect("modal frame must display fresh link");
    let shown_token: String = frame[link_start + prefix.len()..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    assert_eq!(shown_token.len(), 22);
    assert_ne!(shown_token, first_token.as_str());
    assert!(!modal_dbg.contains(&shown_token));
    assert!(!app.status_line(120).0.contains(&shown_token));
    assert!(!app.audit_report_text().contains(&shown_token));
    assert_eq!(
        http_exchange(addr, &first_token).0,
        401,
        "prior unused token must be invalidated by Show link"
    );

    // Dismiss modal on Esc -> zeroizes and clears modal.
    app.handle_key("esc");
    assert!(app.web_link_modal.is_none());

    // 2. Web: Copy browser link refuses Internal-only fallback with exact UNW-46 message.
    app.test_sensitive_clipboard_backends = Some(vec![ClipboardBackend::Internal]);
    run_palette_query(&mut app, "Web: Copy browser link");
    assert_eq!(
        app.notification.as_deref(),
        Some(SENSITIVE_CLIPBOARD_UNAVAILABLE_MSG)
    );
    assert!(app.take_sensitive_terminal_bytes().is_empty());
    assert_eq!(app.clipboard.paste(), Some("user-paste-kept"));

    // 3. Web: Copy browser link succeeds via OSC-52 without touching internal_buffer or status text.
    app.test_sensitive_clipboard_backends = Some(vec![ClipboardBackend::Osc52]);
    run_palette_query(&mut app, "Web: Copy browser link");
    assert_eq!(
        app.notification.as_deref(),
        Some("Browser link copied to clipboard")
    );
    assert_eq!(app.clipboard.paste(), Some("user-paste-kept"));
    let queued = app.take_sensitive_terminal_bytes();
    assert_eq!(queued.len(), 1);
    let copied_link = decode_osc52_payload(&queued[0]);
    let copied_token = copied_link
        .strip_prefix(&prefix)
        .expect("copied link prefix")
        .to_owned();
    assert_eq!(copied_token.len(), 22);
    assert!(!app.status_line(120).0.contains(&copied_token));

    // 4. Exchange copied token, authenticate WS, verify status bar (since HH:MM:SS), then End session -> 4002.
    let (status, body) = http_exchange(addr, &copied_token);
    assert_eq!(status, 200, "copied token must exchange once: {body}");
    let secret = extract_json_str(&body, "secret").expect("secret field");
    let mut ws = ws_connect_raw(addr);
    ws_send_masked_text(
        &mut ws,
        &format!("{{\"type\":\"auth\",\"secret\":\"{secret}\"}}"),
    );
    let WsFrame::Text(snap) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected snapshot frame");
    };
    assert_eq!(extract_json_str(&snap, "type").as_deref(), Some("snapshot"));

    let status_bar = app.status_line(120).0;
    assert!(
        status_bar.contains("web: on, 1 clients (since "),
        "status bar missing connected client + since timestamp: {status_bar}"
    );
    assert!(!status_bar.contains(&secret));
    assert!(!status_bar.contains(&copied_token));

    run_palette_query(&mut app, "Web: End browser session");
    assert_eq!(app.notification.as_deref(), Some("Browser session ended"));
    let WsFrame::Close(close_code) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected close frame 4002 after Web: End browser session");
    };
    assert_eq!(close_code, WS_CLOSE_ENDED_BY_USER);

    // Wait briefly for coordinator to record SessionEnded audit entry.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if app.audit_report_text().contains("web:session_ended") {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let audit = app.audit_report_text();
    assert!(
        audit.contains("prior.audit: kept-intact"),
        "prior audit preserved: {audit}"
    );
    assert!(
        audit.contains("web:session_started"),
        "missing session_started: {audit}"
    );
    assert!(
        audit.contains("web:session_ended"),
        "missing session_ended: {audit}"
    );
    assert!(!audit.contains(&secret));
    assert!(!audit.contains(&copied_token));

    app.shutdown_web();
}

// traceability: F-060 - F-060-STA-02, STA-08, EVT-26, EVT-27, EVT-34 / S-WEB-87, S-WEB-112, S-WEB-115
// mutant: omit live listener address from ClaudeDoctor or allow interactive trust prompt to enable browser writes
#[test]
fn web_live_doctor_and_startup_immutable_trust_a19() {
    let dir = ScratchDir::new("web-trust-doctor");
    std::fs::create_dir_all(dir.path().join(".editxr")).expect("create .editxr");
    dir.write(".editxr/config.toml", b"tab_width = 6\n");
    let mut app = open_file_app(&dir, "restricted.md", b"immutable\n");

    let listener = bind_loopback_no_reuseaddr(0).expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let session = Arc::new(SessionService::new());
    let token = session.mint_token().expect("mint token");
    // Startup without --trust => cli_trust = false (immutable for session lifetime, A-19).
    app.attach_web(listener, Arc::clone(&session), false)
        .expect("attach web");

    // Accept the interactive workspace trust prompt mid-session (S-WEB-112).
    assert!(app.trust_prompt_active());
    app.handle_key("y");
    assert_eq!(app.link_trust, WorkspaceTrust::Trusted);

    // ClaudeDoctor & System Doctor both report active loopback listener address (S-WEB-115).
    let claude_report = app.diagnose_claude();
    let net_check = claude_report
        .checks
        .iter()
        .find(|c| c.name == "no_accidental_network_exposure")
        .expect("network exposure check");
    assert!(net_check.passed);
    assert!(
        net_check.detail.contains(&addr.to_string()),
        "ClaudeDoctor must name live listener {addr}: {}",
        net_check.detail
    );
    app.run_doctor();
    assert!(
        app.doctor_report
            .as_deref()
            .is_some_and(|r| r.contains(&addr.to_string())),
        "System Doctor overlay must include live listener {addr}"
    );
    app.handle_key("esc");

    // Connect browser and attempt push: MUST remain read-only (editable=false, push -> 1003).
    let (status, body) = http_exchange(addr, &token);
    assert_eq!(status, 200);
    let secret = extract_json_str(&body, "secret").expect("secret");
    let mut ws = ws_connect_raw(addr);
    ws_send_masked_text(
        &mut ws,
        &format!("{{\"type\":\"auth\",\"secret\":\"{secret}\"}}"),
    );
    let WsFrame::Text(snap) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected snapshot");
    };
    assert_eq!(
        extract_json_bool(&snap, "editable"),
        Some(false),
        "browser must stay read-only after interactive trust elevation: {snap}"
    );

    for _ in 0..3 {
        ws_send_masked_text(
            &mut ws,
            "{\"type\":\"push\",\"base_revision\":0,\"client_id\":\"b1\",\"changes\":[{\"from\":0,\"to\":0,\"insert\":\"X\"}]}",
        );
        let WsFrame::Text(err) = ws_recv_driving(&mut app, &mut ws) else {
            panic!("expected 1003 error");
        };
        assert_eq!(extract_json_i64(&err, "code"), Some(1003));
    }
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"immutable\n");

    let audit = app.audit_report_text();
    assert!(
        audit.contains("web:write_refused: code=1003 count=3"),
        "expected coalesced 1003 audit count=3: {audit}"
    );

    // Clean shutdown within 2 s closes listener and leaves zero files (EVT-26, EVT-27).
    let started = Instant::now();
    app.shutdown_web();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown exceeded 2 s budget"
    );
    assert!(
        TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err(),
        "listener must be closed after shutdown_web"
    );
}

// traceability: F-060 - F-060-EVT-07, EVT-10, EVT-14..16, EVT-18, EVT-34 / S-WEB-90, S-WEB-106
// mutant: drop browser save WriteFile effect or skip WebBridge tab-switch Closed notification
#[test]
fn web_live_trusted_edit_commands_save_and_tab_switch_close() {
    let dir = ScratchDir::new("web-trusted-live");
    let mut app = open_file_app(&dir, "live.md", b"hello\n");
    let file_path = dir.path().join("live.md");

    let listener = bind_loopback_no_reuseaddr(0).expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let session = Arc::new(SessionService::new());
    let token = session.mint_token().expect("mint token");
    app.attach_web(listener, Arc::clone(&session), true)
        .expect("attach web");

    let (status, body) = http_exchange(addr, &token);
    assert_eq!(status, 200);
    let secret = extract_json_str(&body, "secret").expect("secret");
    let mut ws = ws_connect_raw(addr);
    ws_send_masked_text(
        &mut ws,
        &format!("{{\"type\":\"auth\",\"secret\":\"{secret}\"}}"),
    );
    let WsFrame::Text(snap) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected snapshot");
    };
    assert_eq!(extract_json_bool(&snap, "editable"), Some(true));

    // Push browser edit -> commits into canonical rope and echoes updates.
    ws_send_masked_text(
        &mut ws,
        "{\"type\":\"push\",\"base_revision\":0,\"client_id\":\"c1\",\"changes\":[{\"from\":5,\"to\":5,\"insert\":\" world\"}]}",
    );
    let WsFrame::Text(upd) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected updates echo");
    };
    assert_eq!(extract_json_str(&upd, "type").as_deref(), Some("updates"));
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"hello world\n"
    );

    // Browser undo -> reverts rope.
    ws_send_masked_text(
        &mut ws,
        "{\"type\":\"command\",\"name\":\"undo\",\"base_revision\":1}",
    );
    let WsFrame::Text(undo_upd) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected undo updates");
    };
    assert_eq!(
        extract_json_str(&undo_upd, "type").as_deref(),
        Some("updates")
    );
    assert_eq!(app.editor_state.document.rope().to_bytes(), b"hello\n");

    // Browser redo -> restores rope.
    ws_send_masked_text(
        &mut ws,
        "{\"type\":\"command\",\"name\":\"redo\",\"base_revision\":2}",
    );
    let WsFrame::Text(redo_upd) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected redo updates");
    };
    assert_eq!(
        extract_json_str(&redo_upd, "type").as_deref(),
        Some("updates")
    );
    assert_eq!(
        app.editor_state.document.rope().to_bytes(),
        b"hello world\n"
    );

    // Browser save -> writes canonical rope to disk via save worker!
    ws_send_masked_text(
        &mut ws,
        "{\"type\":\"command\",\"name\":\"save\",\"base_revision\":3}",
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_web_requests();
        app.drain_file_work_for(Duration::from_millis(50));
        if std::fs::read(&file_path).ok().as_deref() == Some(b"hello world\n".as_slice()) {
            break;
        }
    }
    assert_eq!(
        std::fs::read(&file_path).expect("read saved file"),
        b"hello world\n"
    );

    let audit = app.audit_report_text();
    for expected in [
        "web:session_started",
        "web:command_undo",
        "web:command_redo",
        "web:command_save",
    ] {
        assert!(
            audit.contains(expected),
            "missing {expected} in audit: {audit}"
        );
    }

    // Opening a new tab switches the active DocumentKey -> sends closed ("tab switched").
    app.new_untitled_tab();
    app.poll_web_bridge();
    let WsFrame::Text(closed) = ws_recv_driving(&mut app, &mut ws) else {
        panic!("expected closed frame on tab switch");
    };
    assert_eq!(extract_json_str(&closed, "type").as_deref(), Some("closed"));
    assert_eq!(
        extract_json_str(&closed, "reason").as_deref(),
        Some("tab switched")
    );

    app.shutdown_web();
}
