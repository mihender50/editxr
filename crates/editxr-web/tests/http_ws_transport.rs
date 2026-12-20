//! Loopback HTTP/1.1, security-guard, connection-cap, and raw-frame WebSocket tests (`T-060-06`).

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use editxr_web::http::{
    bind_loopback_no_reuseaddr, CapRefusal, ConnectionTracker, FdBudgetProbe, HttpTimeouts,
    WebHttpServer, MAX_HEADER_BYTES, MAX_PRE_UPGRADE_CONNECTIONS, MAX_TOTAL_WEB_CONNECTIONS,
    MAX_UPGRADED_UNAUTH_CONNECTIONS, MIN_FREE_FD_RESERVE,
};
use editxr_web::session::{SessionService, SESSION_ACTIVE_CONFLICT_MESSAGE};
use editxr_web::ws::{
    tungstenite_websocket_config, WsCloseError, WsConfig, WsEvent, WS_CLOSE_MESSAGE_TOO_BIG,
    WS_CLOSE_POLICY_VIOLATION, WS_CLOSE_PROTOCOL_ERROR,
};

struct FixedFdProbe(AtomicU64);

impl FixedFdProbe {
    fn new(free: u64) -> Self {
        Self(AtomicU64::new(free))
    }

    fn set(&self, free: u64) {
        self.0.store(free, Ordering::SeqCst);
    }
}

impl FdBudgetProbe for FixedFdProbe {
    fn free_fds(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct ParsedHttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl ParsedHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body_str(&self) -> &str {
        std::str::from_utf8(&self.body).expect("utf-8 body")
    }
}

fn send_raw_http(addr: SocketAddr, raw: &[u8]) -> ParsedHttpResponse {
    let mut stream = TcpStream::connect(addr).expect("connect loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");
    stream.write_all(raw).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    parse_http_response(&buf)
}

fn parse_http_response(raw: &[u8]) -> ParsedHttpResponse {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response has header terminator");
    let head = std::str::from_utf8(&raw[..split]).expect("utf8 head");
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    ParsedHttpResponse {
        status,
        headers,
        body: raw[split + 4..].to_vec(),
    }
}

fn assert_common_security_headers(resp: &ParsedHttpResponse, expect_close: bool) {
    assert_eq!(resp.header("Cache-Control"), Some("no-store"));
    assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(resp.header("Referrer-Policy"), Some("no-referrer"));
    assert_eq!(
        resp.header("Cross-Origin-Opener-Policy"),
        Some("same-origin")
    );
    assert_eq!(
        resp.header("Cross-Origin-Resource-Policy"),
        Some("same-origin")
    );
    assert_eq!(resp.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(
        resp.header("Permissions-Policy"),
        Some("camera=(), microphone=(), geolocation=()")
    );
    if expect_close {
        assert_eq!(resp.header("Connection"), Some("close"));
    }
}

fn ws_upgrade_request(port: u16, extra_headers: &str) -> String {
    format!(
        "GET /ws HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Origin: http://127.0.0.1:{port}\r\n\
         Upgrade: websocket\r\n\
         Connection: keep-alive, Upgrade\r\n\
         Sec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\
         Sec-WebSocket-Version: 13\r\n\
         {extra_headers}\r\n"
    )
}

fn build_client_frame(fin: bool, opcode: u8, mask: Option<[u8; 4]>, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let b0 = (if fin { 0x80 } else { 0x00 }) | (opcode & 0x0F);
    out.push(b0);
    let mask_bit = if mask.is_some() { 0x80 } else { 0x00 };
    if payload.len() <= 125 {
        #[allow(clippy::cast_possible_truncation)]
        out.push(mask_bit | (payload.len() as u8));
    } else if payload.len() <= 65535 {
        out.push(mask_bit | 0x7E);
        #[allow(clippy::cast_possible_truncation)]
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 0x7F);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    if let Some(key) = mask {
        out.extend_from_slice(&key);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ key[i & 3]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    out
}

fn read_server_close_code(stream: &mut TcpStream) -> u16 {
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).expect("read close frame");
    assert!(n >= 4, "expected close frame >= 4 bytes, got {n}");
    assert_eq!(buf[0] & 0x0F, 0x08, "expected close opcode 0x8");
    let len = usize::from(buf[1] & 0x7F);
    assert!(len >= 2, "close frame must contain 2-byte status code");
    u16::from_be_bytes([buf[2], buf[3]])
}

// traceability: F-060 - F-060-UBI-01 and F-060-UNW-15 loopback bind uses 127.0.0.1 without SO_REUSEADDR (A-25.5)
// mutant: bind with SO_REUSEADDR enabled or bind 0.0.0.0
#[test]
fn loopback_bind_uses_ipv4_localhost_without_so_reuseaddr_and_refuses_busy_port() {
    let listener = bind_loopback_no_reuseaddr(0).expect("bind ephemeral 127.0.0.1");
    let addr = listener.local_addr().expect("local_addr");
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(addr.port(), 0);

    #[cfg(unix)]
    {
        let reuse = rustix::net::sockopt::socket_reuseaddr(&listener).expect("query SO_REUSEADDR");
        assert!(!reuse, "SO_REUSEADDR must be disabled (A-25.5)");
    }

    let err = bind_loopback_no_reuseaddr(addr.port()).expect_err("busy port must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
}

// traceability: F-060 - F-060-UNW-01 Host check accepts only exact 127.0.0.1:<port> and rejects localhost/foreign/duplicate Host with 403 (A-08)
// mutant: M1 allow Host: localhost:<port>
#[test]
fn host_guard_accepts_only_exact_ipv4_loopback_and_rejects_localhost_and_foreign_hosts() {
    let session = Arc::new(SessionService::new());
    let server = WebHttpServer::start_default(0, session, |_| {}).expect("start server");
    let addr = server.local_addr();
    let port = addr.port();

    let ok = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(ok.status, 200);
    assert_common_security_headers(&ok, true);

    let bad_requests = [
        format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: LOCALHOST:{port}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: evil.example:{port}\r\n\r\n"),
        "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_string(),
        "GET / HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n".to_string(),
        format!("GET / HTTP/1.1\r\nHost: 0.0.0.0:{port}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: [::1]:{port}\r\n\r\n"),
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET http://evil.example/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    ];
    for req in bad_requests {
        let resp = send_raw_http(addr, req.as_bytes());
        assert_eq!(resp.status, 403, "expected 403 for {req:?}");
        assert_common_security_headers(&resp, true);
    }

    server.shutdown();
}

// traceability: F-060 - F-060-UNW-02..05 and F-060-UNW-47 Origin, Sec-Fetch-Site (none on GET / only), and Content-Type on /exchange (A-02, A-21)
// mutant: M2 reject Sec-Fetch-Site: none on GET /; M4 omit Origin requirement on POST /exchange
#[test]
fn origin_sec_fetch_site_and_exchange_content_type_guards_enforce_exact_matrix() {
    let session = Arc::new(SessionService::new());
    let tok = session.mint_token().expect("mint");
    let server = WebHttpServer::start_default(0, Arc::clone(&session), |_| {}).expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    // GET / allows Sec-Fetch-Site: none and same-origin, rejects cross-site and same-site (A-02).
    for allowed in ["none", "same-origin"] {
        let resp = send_raw_http(
            addr,
            format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: {allowed}\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(
            resp.status, 200,
            "GET / must allow Sec-Fetch-Site: {allowed}"
        );
    }
    for denied in ["cross-site", "same-site"] {
        let resp = send_raw_http(
            addr,
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: {denied}\r\n\r\n")
                .as_bytes(),
        );
        assert_eq!(
            resp.status, 403,
            "GET / must reject Sec-Fetch-Site: {denied}"
        );
    }

    // Non-root paths MUST reject Sec-Fetch-Site: none (A-02).
    for path in ["/app.js", "/app.css"] {
        let resp = send_raw_http(
            addr,
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: none\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(resp.status, 403, "{path} must reject Sec-Fetch-Site: none");
    }

    // POST /exchange requires mandatory Origin (A-21) and Content-Type: application/json (UNW-47).
    let body = format!("{{\"token\":\"{}\"}}", tok.as_str());
    let no_origin = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    assert_eq!(
        no_origin.status, 403,
        "POST /exchange without Origin must return 403"
    );

    let bad_ct = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    assert_eq!(
        bad_ct.status, 415,
        "POST /exchange with text/plain must return 415"
    );

    let ok_exch = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    assert_eq!(ok_exch.status, 200);
    assert!(ok_exch.header("Set-Cookie").is_none());
    assert!(ok_exch.body_str().contains("\"secret\":\""));
    assert_common_security_headers(&ok_exch, true);

    // Reusing the same token returns 401 with clean body (no token/secret).
    let replay = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .as_bytes(),
    );
    assert_eq!(replay.status, 401);
    assert!(!replay.body_str().contains(tok.as_str()));
    server.shutdown();
}

// traceability: F-060 - F-060-UNW-02 and F-060-UNW-03 WebSocket upgrade refuses missing or wrong Origin with 403
// mutant: accept WebSocket upgrade without Origin or with localhost Origin
#[test]
fn ws_upgrade_refuses_missing_or_mismatched_origin_with_403() {
    let session = Arc::new(SessionService::new());
    let server = WebHttpServer::start_default(0, session, |_| {}).expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    let ws_no_origin = send_raw_http(
        addr,
        format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(ws_no_origin.status, 403);

    let ws_bad_origin = send_raw_http(
        addr,
        format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://localhost:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(ws_bad_origin.status, 403);

    server.shutdown();
}

// traceability: F-060 - F-060-UBI-02..06, F-060-UBI-33, F-060-UNW-25, F-060-UNW-26 paths, methods, headers, and per-response CSP nonces
// mutant: reuse CSP nonce across HTML responses or serve unlisted path
#[test]
fn fixed_paths_methods_security_headers_and_fresh_html_csp_nonces() {
    let session = Arc::new(SessionService::new());
    let server = WebHttpServer::start_default(0, session, |_| {}).expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    let h1 = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    let h2 = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(h1.status, 200);
    assert_eq!(h2.status, 200);
    assert_eq!(h1.header("Content-Type"), Some("text/html; charset=utf-8"));

    let csp1 = h1.header("Content-Security-Policy").expect("html csp 1");
    let csp2 = h2.header("Content-Security-Policy").expect("html csp 2");
    assert_ne!(csp1, csp2, "per-response CSP nonces must differ");
    assert!(csp1.contains("form-action 'none'"));
    assert!(csp1.contains(&format!("connect-src 'self' ws://127.0.0.1:{port}")));
    assert!(!csp1.contains("localhost"));

    // Nonce in header matches <meta name="csp-nonce" content="...">.
    let nonce_start = csp1.find("'nonce-").expect("nonce prefix") + "'nonce-".len();
    let nonce_end = csp1[nonce_start..].find('\'').expect("nonce end") + nonce_start;
    let nonce = &csp1[nonce_start..nonce_end];
    assert!(h1
        .body_str()
        .contains(&format!("<meta name=\"csp-nonce\" content=\"{nonce}\">")));

    // Static assets have charset=utf-8 and non-HTML CSP.
    let js = send_raw_http(
        addr,
        format!("GET /app.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(js.status, 200);
    assert_eq!(
        js.header("Content-Type"),
        Some("application/javascript; charset=utf-8")
    );
    assert_eq!(
        js.header("Content-Security-Policy"),
        Some("default-src 'none'; frame-ancestors 'none'")
    );

    let css = send_raw_http(
        addr,
        format!("GET /app.css HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(css.status, 200);
    assert_eq!(css.header("Content-Type"), Some("text/css; charset=utf-8"));

    // Unlisted paths & query strings -> 404.
    for path in [
        "/doc.md",
        "/../../etc/passwd",
        "/%2e%2e/etc/passwd",
        "/?t=abc",
        "/app.js?v=1",
    ] {
        let resp = send_raw_http(
            addr,
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
        );
        assert_eq!(resp.status, 404, "expected 404 for {path}");
        assert_common_security_headers(&resp, true);
    }

    // Wrong methods -> 405.
    for req in [
        format!("POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("PUT /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("DELETE / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("GET /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
        format!("POST /app.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"),
    ] {
        let resp = send_raw_http(addr, req.as_bytes());
        assert_eq!(resp.status, 405, "expected 405 for {req:?}");
        assert_common_security_headers(&resp, true);
    }

    server.shutdown();
}

fn assert_non_html_security_headers(resp: &ParsedHttpResponse, expect_close: bool) {
    assert_common_security_headers(resp, expect_close);
    assert_eq!(
        resp.header("Content-Security-Policy"),
        Some("default-src 'none'; frame-ancestors 'none'"),
        "non-HTML response must carry exact locked-down CSP"
    );
}

fn assert_upgrade_connection_headers(resp: &ParsedHttpResponse) {
    let upgrade = resp.header("Upgrade").expect("101 Upgrade header present");
    assert!(
        upgrade
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("websocket")),
        "Upgrade header {upgrade:?} missing required token \"websocket\""
    );
    let conn = resp
        .header("Connection")
        .expect("101 Connection header present");
    assert!(
        conn.split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("upgrade")),
        "Connection header {conn:?} missing required token \"upgrade\""
    );
    assert!(
        !conn
            .split(',')
            .any(|part| part.trim().eq_ignore_ascii_case("close")),
        "101 Connection header {conn:?} must not force close"
    );
}

fn assert_panics_with(f: impl FnOnce() + std::panic::UnwindSafe, expected_substring: &str) {
    let payload = std::panic::catch_unwind(f).expect_err("negative control must panic");
    let msg = if let Some(s) = payload.downcast_ref::<String>() {
        s.as_str()
    } else if let Some(s) = payload.downcast_ref::<&str>() {
        s
    } else {
        "<non-string panic>"
    };
    assert!(
        msg.contains(expected_substring),
        "panic message {msg:?} did not contain {expected_substring:?}"
    );
}

fn response_without_header(resp: &ParsedHttpResponse, omit_name: &str) -> ParsedHttpResponse {
    ParsedHttpResponse {
        status: resp.status,
        headers: resp
            .headers
            .iter()
            .filter(|(name, _)| !name.eq_ignore_ascii_case(omit_name))
            .cloned()
            .collect(),
        body: resp.body.clone(),
    }
}

fn response_with_header(
    resp: &ParsedHttpResponse,
    target_name: &str,
    replacement_value: &str,
) -> ParsedHttpResponse {
    ParsedHttpResponse {
        status: resp.status,
        headers: resp
            .headers
            .iter()
            .map(|(name, value)| {
                if name.eq_ignore_ascii_case(target_name) {
                    (name.clone(), replacement_value.to_string())
                } else {
                    (name.clone(), value.clone())
                }
            })
            .collect(),
        body: resp.body.clone(),
    }
}

fn assert_non_html_negative_controls(resp: &ParsedHttpResponse, expect_close: bool) {
    let missing_referrer = response_without_header(resp, "Referrer-Policy");
    assert_panics_with(
        || assert_non_html_security_headers(&missing_referrer, expect_close),
        "no-referrer",
    );

    let permissive_csp = response_with_header(resp, "Content-Security-Policy", "default-src *");
    assert_panics_with(
        || assert_non_html_security_headers(&permissive_csp, expect_close),
        "non-HTML response must carry exact locked-down CSP",
    );
}

fn assert_upgrade_negative_controls(resp: &ParsedHttpResponse) {
    let missing_upgrade = response_without_header(resp, "Upgrade");
    assert_panics_with(
        || assert_upgrade_connection_headers(&missing_upgrade),
        "101 Upgrade header present",
    );

    let closed_only = response_with_header(resp, "Connection", "close");
    assert_panics_with(
        || assert_upgrade_connection_headers(&closed_only),
        "missing required token \"upgrade\"",
    );

    let upgrade_and_close = response_with_header(resp, "Connection", "Upgrade, close");
    assert_panics_with(
        || assert_upgrade_connection_headers(&upgrade_and_close),
        "must not force close",
    );
}

// traceability: untraced - additional F-060-UBI-05 asset/upgrade header witness; slice #1350 forbids manifest changes
// mutant: pass a test-local asset copy missing Referrer-Policy or carrying permissive CSP directly to the live oracle
#[test]
fn cx_web_asset_and_upgrade_security_headers() {
    let session = Arc::new(SessionService::new());
    let server = WebHttpServer::start_default(0, session, |_| {}).expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    for path in ["/app.js", "/app.css"] {
        let resp = send_raw_http(
            addr,
            format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
        );
        assert_eq!(resp.status, 200, "expected 200 for {path}");
        assert_non_html_security_headers(&resp, true);
        assert_non_html_negative_controls(&resp, true);
    }

    let (stream, resp) = upgrade_ws_stream(addr, port, "");
    assert_eq!(resp.status, 101);
    assert_non_html_security_headers(&resp, false);
    assert_upgrade_connection_headers(&resp);
    assert_non_html_negative_controls(&resp, false);
    assert_upgrade_negative_controls(&resp);

    drop(stream);
    server.shutdown();
}

// traceability: F-060 - F-060-UNW-20, F-060-UNW-22, F-060-UNW-23, F-060-UNW-48, F-060-UNW-50, F-060-UNW-53 strict HTTP/1.1 framing and upgrade errors
// mutant: accept HTTP/1.0, >8 KiB headers, Transfer-Encoding, or invalid WS version
#[test]
fn strict_http11_framing_rejects_oversize_slow_headers_bad_version_te_folding_and_bad_ws_headers() {
    let session = Arc::new(SessionService::new());
    let listener = bind_loopback_no_reuseaddr(0).expect("bind");
    let timeouts = HttpTimeouts {
        header_timeout: Duration::from_millis(150),
        body_timeout: Duration::from_millis(150),
        write_timeout: Duration::from_secs(2),
    };
    let server = WebHttpServer::start(
        listener,
        session,
        Arc::new(ConnectionTracker::new()),
        timeouts,
        WsConfig::default(),
        |_| {},
    )
    .expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    // HTTP/1.0 -> 505 (UNW-50).
    let http10 = send_raw_http(
        addr,
        format!("GET / HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(http10.status, 505);

    // > 8 KiB headers -> 431 (UNW-22).
    let big_val = "a".repeat(MAX_HEADER_BYTES + 1);
    let over8k = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Pad: {big_val}\r\n\r\n").as_bytes(),
    );
    assert_eq!(over8k.status, 431);

    // Transfer-Encoding -> 400 (UNW-53).
    let te = send_raw_http(
        addr,
        format!("POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\n\r\n")
            .as_bytes(),
    );
    assert_eq!(te.status, 400);

    // Obsolete line folding -> 400 (UNW-53).
    let fold = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n continued\r\n\r\n").as_bytes(),
    );
    assert_eq!(fold.status, 400);

    // /exchange body > 512 bytes -> 413 (UNW-53).
    let big_body = "x".repeat(513);
    let over512 = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 513\r\n\r\n{big_body}"
        )
        .as_bytes(),
    );
    assert_eq!(over512.status, 413);

    // Slow /exchange body timeout -> 408 (UNW-53).
    let slow_body = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{{"
        )
        .as_bytes(),
    );
    assert_eq!(slow_body.status, 408);

    // Slow incomplete headers -> closed within header_timeout (UNW-23).
    {
        let start = Instant::now();
        let mut s = TcpStream::connect(addr).expect("connect slow");
        s.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        s.write_all(b"GET / HTTP/1.1\r\n").expect("write partial");
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).unwrap_or(0);
        assert_eq!(n, 0, "slow incomplete header should close cleanly");
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    // Wrong Sec-WebSocket-Version -> 426 (UNW-20).
    let bad_ver = send_raw_http(
        addr,
        format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 8\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(bad_ver.status, 426);

    // Bad Sec-WebSocket-Key (not 16 decoded bytes) and missing Upgrade token -> 400 (UNW-48).
    let bad_key = send_raw_http(
        addr,
        format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: c2hvcnQ=\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(bad_key.status, 400);

    let bad_conn = send_raw_http(
        addr,
        format!(
            "GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: keep-alive\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(bad_conn.status, 400);

    server.shutdown();
}

// traceability: F-060 - F-060-UNW-24 and F-060-UNW-43 pre-upgrade (16), upgraded-unauth (2), total (24), and fd-reserve (32) caps (A-03)
// mutant: M5 remove upgraded-unauth cap of 2
#[test]
fn connection_tracker_enforces_pre_upgrade_upgraded_unauth_total_and_fd_reserve_caps() {
    let probe = Arc::new(FixedFdProbe::new(MIN_FREE_FD_RESERVE));
    let tracker = Arc::new(ConnectionTracker::with_probe(
        Arc::clone(&probe) as Arc<dyn FdBudgetProbe>
    ));

    // Exact fd reserve boundary (32 passes, 31 fails with FdReserveLow).
    let first = tracker.try_acquire_pre_upgrade().expect("32 free fds ok");
    probe.set(MIN_FREE_FD_RESERVE - 1);
    assert_eq!(
        tracker.try_acquire_pre_upgrade().err(),
        Some(CapRefusal::FdReserveLow)
    );
    drop(first);

    // Pre-upgrade cap of 16; 17th fails PreUpgradeFull.
    probe.set(1024);
    let mut pre = Vec::new();
    for _ in 0..MAX_PRE_UPGRADE_CONNECTIONS {
        pre.push(tracker.try_acquire_pre_upgrade().expect("pre-upgrade slot"));
    }
    assert_eq!(
        tracker.try_acquire_pre_upgrade().err(),
        Some(CapRefusal::PreUpgradeFull)
    );

    // Promoting 2 connections frees 2 pre-upgrade slots and fills upgraded_unauth (cap = 2).
    let mut up1 = pre.pop().expect("pop 1");
    let mut up2 = pre.pop().expect("pop 2");
    up1.promote_to_upgraded_unauth().expect("up1");
    up2.promote_to_upgraded_unauth().expect("up2");

    // 3rd promotion MUST fail with UpgradedUnauthFull (M5 mutant target!).
    let mut up3 = pre.pop().expect("pop 3");
    assert_eq!(
        up3.promote_to_upgraded_unauth(),
        Err(CapRefusal::UpgradedUnauthFull)
    );
    drop(up3);

    // Upgraded sockets do NOT count against pre_upgrade: we can now hold 16 pre_upgrade + 2 upgraded_unauth.
    while pre.len() < MAX_PRE_UPGRADE_CONNECTIONS {
        pre.push(tracker.try_acquire_pre_upgrade().expect("refill pre"));
    }
    assert_eq!(tracker.counts().pre_upgrade, MAX_PRE_UPGRADE_CONNECTIONS);
    assert_eq!(
        tracker.counts().upgraded_unauth,
        MAX_UPGRADED_UNAUTH_CONNECTIONS
    );

    // Promote up1/up2 to authenticated and fill up to MAX_TOTAL_WEB_CONNECTIONS (24).
    up1.promote_to_authenticated();
    up2.promote_to_authenticated();
    let mut auths = vec![up1, up2];
    while tracker.counts().total < MAX_TOTAL_WEB_CONNECTIONS {
        let mut l = pre.pop().expect("pop");
        l.promote_to_upgraded_unauth().expect("promote");
        l.promote_to_authenticated();
        auths.push(l);
        pre.push(tracker.try_acquire_pre_upgrade().expect("refill"));
    }
    assert_eq!(tracker.counts().total, MAX_TOTAL_WEB_CONNECTIONS);
    // Drop one pre to ensure we hit TotalFull instead of PreUpgradeFull if needed,
    // or verify total cap directly when pre < 16.
    drop(pre.pop());
    let mut extra = tracker.try_acquire_pre_upgrade().expect("24th total");
    extra.promote_to_upgraded_unauth().expect("promote 24th");
    assert_eq!(
        tracker.try_acquire_pre_upgrade().err(),
        Some(CapRefusal::TotalFull)
    );

    drop(extra);
    drop(pre);
    drop(auths);
    assert_eq!(tracker.counts().total, 0);
}

fn upgrade_ws_stream(addr: SocketAddr, port: u16, extra: &str) -> (TcpStream, ParsedHttpResponse) {
    let mut stream = TcpStream::connect(addr).expect("connect ws");
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .expect("timeout");
    stream
        .write_all(ws_upgrade_request(port, extra).as_bytes())
        .expect("write upgrade");
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).expect("read upgrade resp");
        assert_eq!(n, 1, "eof during upgrade response");
        buf.push(byte[0]);
    }
    let resp = parse_http_response(&buf);
    (stream, resp)
}

type EventLog = Arc<Mutex<Vec<Result<WsEvent, WsCloseError>>>>;

fn spawn_echo_ws_server(ws_config: WsConfig) -> (WebHttpServer, EventLog) {
    let session = Arc::new(SessionService::new());
    let events: EventLog = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let listener = bind_loopback_no_reuseaddr(0).expect("bind");
    let server = WebHttpServer::start(
        listener,
        session,
        Arc::new(ConnectionTracker::new()),
        HttpTimeouts::default(),
        ws_config,
        move |mut conn| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match conn.ws.read_next_event(Duration::from_millis(25)) {
                    Ok(WsEvent::Idle) if Instant::now() < deadline => {}
                    other => {
                        if let Ok(WsEvent::Text(ref txt)) = other {
                            let _ = conn.ws.send_text(txt);
                        }
                        events_cb.lock().expect("events lock").push(other);
                        break;
                    }
                }
            }
        },
    )
    .expect("start");
    (server, events)
}

// traceability: F-060 - F-060-UBI-30, F-060-UNW-18, F-060-UNW-19 raw-frame WS rejects fragmented, binary, unmasked, and >1 MiB frames (A-22)
// mutant: M3 use WebSocket::read reassembling fragmented frames instead of immediate 1002
#[test]
fn raw_ws_upgrade_negotiates_no_extensions_and_rejects_bad_frames_oversize_and_pong_timeout() {
    let cfg = tungstenite_websocket_config();
    assert_eq!(cfg.max_frame_size, Some(1_048_576));
    assert_eq!(cfg.max_message_size, Some(1_048_576));
    assert_eq!(cfg.max_write_buffer_size, 4 * 1_048_576);
    assert!(!cfg.accept_unmasked_frames);

    let (server, _events) = spawn_echo_ws_server(WsConfig::default());
    let addr = server.local_addr();
    let port = addr.port();

    // 1. Upgrade offers permessage-deflate + subprotocol -> server negotiates NEITHER (UBI-30).
    {
        let (mut s, resp) = upgrade_ws_stream(
            addr,
            port,
            "Sec-WebSocket-Extensions: permessage-deflate\r\nSec-WebSocket-Protocol: chat\r\n",
        );
        assert_eq!(resp.status, 101);
        assert!(resp.header("Sec-WebSocket-Extensions").is_none());
        assert!(resp.header("Sec-WebSocket-Protocol").is_none());
        assert!(resp.header("Sec-WebSocket-Accept").is_some());

        let frame = build_client_frame(true, 0x1, Some([1, 2, 3, 4]), b"hello");
        s.write_all(&frame).expect("write text");
        let mut reply = [0u8; 64];
        let n = s.read(&mut reply).expect("read echo");
        assert!(n >= 7);
        assert_eq!(&reply[2..7], b"hello");
    }

    // 2. Fragmented frame (FIN=0) MUST immediately close 1002 BEFORE any continuation frame (A-22, M3!).
    {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        let frag = build_client_frame(false, 0x1, Some([5, 6, 7, 8]), b"part1");
        s.write_all(&frag).expect("write fragmented frame");
        assert_eq!(read_server_close_code(&mut s), WS_CLOSE_PROTOCOL_ERROR);
    }

    // 3. Binary and unmasked frames MUST close 1002 (UNW-19).
    {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        s.write_all(&build_client_frame(
            true,
            0x2,
            Some([9, 8, 7, 6]),
            b"\x00\x01",
        ))
        .expect("write binary frame");
        assert_eq!(read_server_close_code(&mut s), WS_CLOSE_PROTOCOL_ERROR);
    }
    {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        s.write_all(&build_client_frame(true, 0x1, None, b"plain"))
            .expect("write unmasked frame");
        assert_eq!(read_server_close_code(&mut s), WS_CLOSE_PROTOCOL_ERROR);
    }

    // 4. Frame header announcing > 1 MiB (followed by only 64 bytes) MUST close 1009 immediately (UNW-18).
    {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        let mut oversize = Vec::new();
        oversize.push(0x81);
        oversize.push(0x80 | 0x7F);
        oversize.extend_from_slice(&(1_048_577u64).to_be_bytes());
        oversize.extend_from_slice(&[1, 2, 3, 4]);
        oversize.extend_from_slice(&[0u8; 64]);
        s.write_all(&oversize).expect("write oversize header");
        assert_eq!(read_server_close_code(&mut s), WS_CLOSE_MESSAGE_TOO_BIG);
    }

    assert_eq!(
        SESSION_ACTIVE_CONFLICT_MESSAGE,
        "Another browser session is active. Run \"Web: End browser session\" in the editor."
    );
    server.shutdown();
}

// traceability: F-060 - F-060-UNW-21 dead client that fails to answer ping is closed with 1008
// mutant: disable pong timeout check so dead client stays connected
#[test]
fn raw_ws_closes_dead_client_that_never_answers_ping() {
    let ws_config = WsConfig {
        ping_interval: Duration::from_millis(80),
        pong_timeout: Duration::from_millis(80),
        write_timeout: Duration::from_secs(2),
        ..WsConfig::default()
    };
    let (server, _events) = spawn_echo_ws_server(ws_config);
    let addr = server.local_addr();
    let port = addr.port();

    let start = Instant::now();
    let (mut s, resp) = upgrade_ws_stream(addr, port, "");
    assert_eq!(resp.status, 101);
    let mut buf = [0u8; 64];
    let mut saw_close = None;
    while start.elapsed() < Duration::from_secs(1) {
        let n = s.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        let mut idx = 0;
        while idx + 2 <= n {
            let op = buf[idx] & 0x0F;
            let len = usize::from(buf[idx + 1] & 0x7F);
            if op == 0x08 && len >= 2 && idx + 4 <= n {
                saw_close = Some(u16::from_be_bytes([buf[idx + 2], buf[idx + 3]]));
                break;
            }
            idx += 2 + len;
        }
        if saw_close.is_some() {
            break;
        }
    }
    assert_eq!(saw_close, Some(WS_CLOSE_POLICY_VIOLATION));
    assert!(start.elapsed() < Duration::from_millis(800));
    server.shutdown();
}

/// Reads one unmasked final server text frame (7-bit payload length <= 125 bytes) and returns its payload.
fn read_server_text_frame(stream: &mut TcpStream) -> Vec<u8> {
    let mut header = [0u8; 2];
    stream
        .read_exact(&mut header)
        .expect("read text frame header");
    assert_eq!(
        header[0], 0x81,
        "expected final text frame (FIN=1, opcode=0x1)"
    );
    assert_eq!(header[1] & 0x80, 0, "server frames must be unmasked");
    let len = usize::from(header[1] & 0x7F);
    assert!(
        len <= 125,
        "expected 7-bit payload length <= 125, got {len}"
    );
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .expect("read text frame payload");
    payload
}

fn read_server_close_payload(stream: &mut TcpStream) -> (u16, String) {
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    let mut header = [0u8; 2];
    stream
        .read_exact(&mut header)
        .expect("read close frame header");
    assert_eq!(
        header[0], 0x88,
        "expected final close frame without RSV bits"
    );
    assert_eq!(header[1] & 0x80, 0, "server frames must be unmasked");
    let len = usize::from(header[1] & 0x7F);
    assert!(
        (2..=125).contains(&len),
        "close payload must contain a status code and fit a control frame, got {len}"
    );
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .expect("read complete close frame payload");
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    let reason = String::from_utf8(payload[2..].to_vec()).expect("UTF-8 close reason");
    (code, reason)
}

// traceability: F-060 - F-060-UNW-44 and WCR-P3-01 outbound cap closes 1008 with reason "slow client"
// mutant: change only the outbound cap close reason to "wrong reason" (WCR-P3-01); remove the `text.len() > self.config.max_server_message_bytes` guard in RawWebSocket::send_text (TRWS-01), or tighten `>` to `>=` so 64-byte exact-cap echo fails (TRWS-02)
#[test]
fn raw_ws_outbound_message_above_cap_closes_1008_and_at_or_below_cap_echoes() {
    let ws_config = WsConfig {
        max_server_message_bytes: 64,
        ..WsConfig::default()
    };
    let (server, _events) = spawn_echo_ws_server(ws_config);
    let addr = server.local_addr();
    let port = addr.port();

    // TRWS-01: 100 bytes and exact limit+1 (65 bytes) exceed the 64-byte outbound cap:
    // server must close 1008 with the exact reason "slow client".
    for len in [100usize, 65] {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        let text = "b".repeat(len);
        s.write_all(&build_client_frame(
            true,
            0x1,
            Some([5, 6, 7, 8]),
            text.as_bytes(),
        ))
        .expect("write oversized text frame");
        let (code, reason) = read_server_close_payload(&mut s);
        assert_eq!(
            code, WS_CLOSE_POLICY_VIOLATION,
            "outbound {len}-byte text exceeds 64-byte cap and must close 1008"
        );
        assert_eq!(
            reason, "slow client",
            "outbound {len}-byte text above cap must carry the exact close reason"
        );
    }

    // TRWS-02: 32 bytes (under cap) and 64 bytes (exact cap) echo intact on fresh connections.
    for len in [32usize, 64] {
        let (mut s, resp) = upgrade_ws_stream(addr, port, "");
        assert_eq!(resp.status, 101);
        let text = "a".repeat(len);
        s.write_all(&build_client_frame(
            true,
            0x1,
            Some([1, 2, 3, 4]),
            text.as_bytes(),
        ))
        .expect("write allowed text frame");
        assert_eq!(
            read_server_text_frame(&mut s),
            text.as_bytes(),
            "outbound {len}-byte text is at or below 64-byte cap and must echo intact"
        );
    }

    server.shutdown();
}

// traceability: F-060 - F-060-UNW-24, F-060-UNW-43, and F-060-UNW-53 live 503 pre-upgrade/upgraded-unauth caps and duplicate Origin/Content-Length 400
// mutant: omit 503 response when pre-upgrade cap (16) or upgraded-unauth cap (2) is reached
#[test]
fn live_server_returns_503_on_pre_upgrade_and_upgraded_unauth_caps_and_400_on_duplicate_headers() {
    let session = Arc::new(SessionService::new());
    let listener = bind_loopback_no_reuseaddr(0).expect("bind");
    let timeouts = HttpTimeouts {
        header_timeout: Duration::from_secs(2),
        body_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
    };
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let hold_rx = Arc::new(Mutex::new(hold_rx));
    let server = WebHttpServer::start(
        listener,
        session,
        Arc::new(ConnectionTracker::new()),
        timeouts,
        WsConfig::default(),
        move |_conn| {
            // Hold upgraded-unauth socket lease until signaled.
            let _ = hold_rx
                .lock()
                .expect("hold lock")
                .recv_timeout(Duration::from_secs(3));
        },
    )
    .expect("start");
    let addr = server.local_addr();
    let port = addr.port();

    // Duplicate Origin and duplicate Content-Length -> 400 (UNW-53).
    let dup_origin = send_raw_http(
        addr,
        format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(dup_origin.status, 400);

    let dup_cl = send_raw_http(
        addr,
        format!(
            "POST /exchange HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{{}}"
        )
        .as_bytes(),
    );
    assert_eq!(dup_cl.status, 400);

    // 16 silent pre-upgrade connections -> 17th gets HTTP 503 (UNW-24).
    let mut silent = Vec::new();
    for _ in 0..MAX_PRE_UPGRADE_CONNECTIONS {
        let s = TcpStream::connect(addr).expect("connect silent");
        silent.push(s);
    }
    // Give accept loop a moment to accept all 16 sockets.
    std::thread::sleep(Duration::from_millis(80));
    let seventeenth = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(seventeenth.status, 503);

    // Close all 16 silent sockets and verify recovery to 200.
    drop(silent);
    std::thread::sleep(Duration::from_millis(80));
    let recovered = send_raw_http(
        addr,
        format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(recovered.status, 200);

    // 2 upgraded-unauth sockets -> 3rd upgrade returns HTTP 503 (UNW-43).
    let mut upgraded = Vec::new();
    for _ in 0..MAX_UPGRADED_UNAUTH_CONNECTIONS {
        let mut s = TcpStream::connect(addr).expect("connect ws");
        s.set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        s.write_all(ws_upgrade_request(port, "").as_bytes())
            .expect("write ws");
        let mut buf = Vec::new();
        let mut b = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            let n = s.read(&mut b).expect("read 101");
            assert_eq!(n, 1);
            buf.push(b[0]);
        }
        assert_eq!(parse_http_response(&buf).status, 101);
        upgraded.push(s);
    }
    let third = send_raw_http(addr, ws_upgrade_request(port, "").as_bytes());
    assert_eq!(third.status, 503);

    drop(hold_tx);
    drop(upgraded);
    server.shutdown();
}
