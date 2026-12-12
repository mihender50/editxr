//! Bounded synchronous HTTP/1.1 loopback listener, security headers, and connection/fd caps.
//!
//! Enforces `F-060` (`ADR-042`, `A-02`, `A-03`, `A-04`, `A-08`, `A-09`, `A-21`, `A-22`, `A-25`).

use std::io::{self, Read as _, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use editxr_ipc::json::JsonValue;
use editxr_ipc::limits::Limits as JsonLimits;
use tungstenite::handshake::derive_accept_key;

use crate::assets;
use crate::session::{Clock, ClockSample, OsRandom, RandomSource, SessionService, SystemClock};
use crate::ws::{RawWebSocket, WsConfig};

/// Maximum allowed HTTP request header block size (8 KiB, `F-060-UNW-22`).
pub const MAX_HEADER_BYTES: usize = 8 * 1024;

/// Maximum time from TCP accept to complete HTTP header block (`10 s`, `F-060-UNW-23`).
pub const DEFAULT_HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum body size accepted by `POST /exchange` (`512` bytes, `F-060-UNW-53`).
pub const MAX_EXCHANGE_BODY_BYTES: usize = 512;

/// Maximum time allowed to read the `POST /exchange` body (`5 s`, `F-060-UNW-53`).
pub const DEFAULT_BODY_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum simultaneous pre-upgrade HTTP connections (`16`, `F-060-UNW-24`).
pub const MAX_PRE_UPGRADE_CONNECTIONS: usize = 16;

/// Maximum simultaneous upgraded-but-unauthenticated WebSocket connections (`2`, `F-060-UNW-43`).
pub const MAX_UPGRADED_UNAUTH_CONNECTIONS: usize = 2;

/// Maximum total simultaneous web connections in any state (`24`, `F-060-UNW-43`).
pub const MAX_TOTAL_WEB_CONNECTIONS: usize = 24;

/// Minimum free file descriptors reserved below `RLIMIT_NOFILE` soft limit (`32`, `F-060-UNW-43`).
pub const MIN_FREE_FD_RESERVE: u64 = 32;

/// Non-HTML Content-Security-Policy header value (`F-060-UBI-05`).
const NON_HTML_CSP: &str = "default-src 'none'; frame-ancestors 'none'";

/// Configurable timeouts for HTTP/1.1 reading and writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// Deadline from accept to complete header block (default 10 s).
    pub header_timeout: Duration,
    /// Deadline to read `POST /exchange` body (default 5 s).
    pub body_timeout: Duration,
    /// Socket write timeout for HTTP responses (default 5 s).
    pub write_timeout: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            header_timeout: DEFAULT_HEADER_TIMEOUT,
            body_timeout: DEFAULT_BODY_TIMEOUT,
            write_timeout: Duration::from_secs(5),
        }
    }
}

/// Probe for remaining file descriptor headroom below the process soft `RLIMIT_NOFILE`.
pub trait FdBudgetProbe: Send + Sync {
    /// Returns the number of free file descriptors remaining below the soft limit.
    fn free_fds(&self) -> u64;
}

/// Production Unix file-descriptor budget probe (`rustix::process::getrlimit` + `/dev/fd` or `/proc/self/fd`).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnixFdProbe;

impl FdBudgetProbe for UnixFdProbe {
    fn free_fds(&self) -> u64 {
        #[cfg(unix)]
        {
            let rlimit = rustix::process::getrlimit(rustix::process::Resource::Nofile);
            let Some(soft) = rlimit.current else {
                // Unlimited soft limit.
                return u64::MAX;
            };
            let open_fds = count_open_fds().unwrap_or(0);
            soft.saturating_sub(open_fds)
        }
        #[cfg(not(unix))]
        {
            0
        }
    }
}

#[cfg(unix)]
fn count_open_fds() -> Option<u64> {
    for dir in ["/dev/fd", "/proc/self/fd"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            let count = entries.count();
            return Some(u64::try_from(count).unwrap_or(u64::MAX));
        }
    }
    None
}

/// Reason a connection or upgrade was refused by [`ConnectionTracker`] (`503`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapRefusal {
    /// Pre-upgrade connections reached [`MAX_PRE_UPGRADE_CONNECTIONS`] (`16`).
    PreUpgradeFull,
    /// Upgraded-unauthenticated sockets reached [`MAX_UPGRADED_UNAUTH_CONNECTIONS`] (`2`).
    UpgradedUnauthFull,
    /// Total web connections reached [`MAX_TOTAL_WEB_CONNECTIONS`] (`24`).
    TotalFull,
    /// Remaining file descriptors fell below [`MIN_FREE_FD_RESERVE`] (`32`).
    FdReserveLow,
}

/// Snapshot of current connection counts for diagnostics and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionCounts {
    /// Pre-upgrade HTTP connections currently open.
    pub pre_upgrade: usize,
    /// Upgraded WebSocket connections awaiting `auth`.
    pub upgraded_unauth: usize,
    /// Authenticated WebSocket connections.
    pub authenticated: usize,
    /// Total connections in all states.
    pub total: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeaseState {
    PreUpgrade,
    UpgradedUnauth,
    Authenticated,
    Released,
}

/// RAII lease tracking one web connection across pre-upgrade -> upgraded-unauth -> authenticated.
pub struct ConnectionLease {
    tracker: Arc<ConnectionTracker>,
    state: LeaseState,
}

impl ConnectionLease {
    /// Transitions this lease from pre-upgrade to upgraded-unauthenticated (`<= 2`).
    ///
    /// # Errors
    /// Returns [`CapRefusal::UpgradedUnauthFull`] if 2 upgraded-unauthenticated sockets are already open.
    pub fn promote_to_upgraded_unauth(&mut self) -> Result<(), CapRefusal> {
        if self.state != LeaseState::PreUpgrade {
            return Ok(());
        }
        let mut counts = self.tracker.lock_counts();
        if counts.upgraded_unauth >= MAX_UPGRADED_UNAUTH_CONNECTIONS {
            return Err(CapRefusal::UpgradedUnauthFull);
        }
        counts.pre_upgrade = counts.pre_upgrade.saturating_sub(1);
        counts.upgraded_unauth += 1;
        self.state = LeaseState::UpgradedUnauth;
        Ok(())
    }

    /// Transitions this lease from upgraded-unauthenticated to authenticated.
    pub fn promote_to_authenticated(&mut self) {
        if self.state != LeaseState::UpgradedUnauth {
            return;
        }
        let mut counts = self.tracker.lock_counts();
        counts.upgraded_unauth = counts.upgraded_unauth.saturating_sub(1);
        counts.authenticated += 1;
        self.state = LeaseState::Authenticated;
    }
}

impl Drop for ConnectionLease {
    fn drop(&mut self) {
        let mut counts = self.tracker.lock_counts();
        match self.state {
            LeaseState::PreUpgrade => {
                counts.pre_upgrade = counts.pre_upgrade.saturating_sub(1);
                counts.total = counts.total.saturating_sub(1);
            }
            LeaseState::UpgradedUnauth => {
                counts.upgraded_unauth = counts.upgraded_unauth.saturating_sub(1);
                counts.total = counts.total.saturating_sub(1);
            }
            LeaseState::Authenticated => {
                counts.authenticated = counts.authenticated.saturating_sub(1);
                counts.total = counts.total.saturating_sub(1);
            }
            LeaseState::Released => {}
        }
        self.state = LeaseState::Released;
    }
}

/// Thread-safe connection and file-descriptor cap enforcer (`F-060-UNW-24`, `F-060-UNW-43`).
pub struct ConnectionTracker {
    probe: Arc<dyn FdBudgetProbe>,
    counts: Mutex<ConnectionCounts>,
}

impl ConnectionTracker {
    /// Creates a tracker backed by [`UnixFdProbe`].
    pub fn new() -> Self {
        Self::with_probe(Arc::new(UnixFdProbe))
    }

    /// Creates a tracker with a custom file-descriptor headroom probe.
    pub fn with_probe(probe: Arc<dyn FdBudgetProbe>) -> Self {
        Self {
            probe,
            counts: Mutex::new(ConnectionCounts {
                pre_upgrade: 0,
                upgraded_unauth: 0,
                authenticated: 0,
                total: 0,
            }),
        }
    }

    fn lock_counts(&self) -> std::sync::MutexGuard<'_, ConnectionCounts> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Attempts to reserve a pre-upgrade connection slot.
    ///
    /// # Errors
    /// Returns [`CapRefusal`] (`503`) if any cap or the fd reserve is exceeded.
    pub fn try_acquire_pre_upgrade(self: &Arc<Self>) -> Result<ConnectionLease, CapRefusal> {
        if self.probe.free_fds() < MIN_FREE_FD_RESERVE {
            return Err(CapRefusal::FdReserveLow);
        }
        let mut counts = self.lock_counts();
        if counts.total >= MAX_TOTAL_WEB_CONNECTIONS {
            return Err(CapRefusal::TotalFull);
        }
        if counts.pre_upgrade >= MAX_PRE_UPGRADE_CONNECTIONS {
            return Err(CapRefusal::PreUpgradeFull);
        }
        counts.pre_upgrade += 1;
        counts.total += 1;
        Ok(ConnectionLease {
            tracker: Arc::clone(self),
            state: LeaseState::PreUpgrade,
        })
    }

    /// Returns the current connection counts across all states.
    pub fn counts(&self) -> ConnectionCounts {
        *self.lock_counts()
    }
}

impl Default for ConnectionTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Binds `127.0.0.1:<port>` WITHOUT setting `SO_REUSEADDR` (`F-060-UBI-01`, `F-060-UNW-15`, `A-25.5`).
///
/// # Errors
/// Returns [`io::Error`] if binding fails (e.g. `AddrInUse`) or platform is non-Unix.
pub fn bind_loopback_no_reuseaddr(port: u16) -> io::Result<TcpListener> {
    #[cfg(unix)]
    {
        use rustix::net::{bind, listen, socket, AddressFamily, SocketType};

        let fd = socket(AddressFamily::INET, SocketType::STREAM, None).map_err(io::Error::from)?;
        let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        bind(&fd, &addr).map_err(io::Error::from)?;
        listen(&fd, 64).map_err(io::Error::from)?;
        Ok(TcpListener::from(fd))
    }
    #[cfg(not(unix))]
    {
        let _ = port;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "loopback web listener is Unix-only",
        ))
    }
}

/// Upgraded WebSocket connection handed off from [`WebHttpServer`] to the protocol handler.
pub struct UpgradedConnection {
    /// Raw-frame WebSocket stream.
    pub ws: RawWebSocket,
    /// RAII connection lease (currently in `upgraded_unauth` state).
    pub lease: ConnectionLease,
    /// Clock sample captured at upgrade for the `5 s` auth deadline (`F-060-UNW-06`).
    pub upgraded_at: ClockSample,
}

/// Running loopback HTTP/1.1 + WebSocket upgrade server handle.
pub struct WebHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl WebHttpServer {
    /// Starts the loopback HTTP/1.1 server on `listener` and invokes `on_upgrade` for each upgraded `/ws` socket.
    ///
    /// # Errors
    /// Returns [`io::Error`] if querying `local_addr` or spawning the accept thread fails.
    pub fn start<R, C, F>(
        listener: TcpListener,
        session: Arc<SessionService<R, C>>,
        tracker: Arc<ConnectionTracker>,
        http_timeouts: HttpTimeouts,
        ws_config: WsConfig,
        on_upgrade: F,
    ) -> io::Result<Self>
    where
        R: RandomSource + 'static,
        C: Clock + 'static,
        F: Fn(UpgradedConnection) + Send + Sync + 'static,
    {
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let on_upgrade = Arc::new(on_upgrade);
        let port = addr.port();

        let handle = thread::Builder::new()
            .name("editxr-web-accept".to_string())
            .spawn(move || {
                accept_loop(
                    &listener,
                    port,
                    &stop_bg,
                    &session,
                    &tracker,
                    http_timeouts,
                    ws_config,
                    &on_upgrade,
                );
            })?;

        Ok(Self {
            addr,
            stop,
            accept_thread: Some(handle),
        })
    }

    /// Starts the loopback HTTP/1.1 server with default `OsRandom` and `SystemClock`.
    ///
    /// # Errors
    /// Returns [`io::Error`] on bind/spawn failure.
    pub fn start_default<F>(
        port: u16,
        session: Arc<SessionService<OsRandom, SystemClock>>,
        on_upgrade: F,
    ) -> io::Result<Self>
    where
        F: Fn(UpgradedConnection) + Send + Sync + 'static,
    {
        let listener = bind_loopback_no_reuseaddr(port)?;
        Self::start(
            listener,
            session,
            Arc::new(ConnectionTracker::new()),
            HttpTimeouts::default(),
            WsConfig::default(),
            on_upgrade,
        )
    }

    /// Returns the bound `127.0.0.1:<port>` address.
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals shutdown and joins the accept thread.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WebHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.accept_thread.take() {
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn accept_loop<R, C, F>(
    listener: &TcpListener,
    port: u16,
    stop: &Arc<AtomicBool>,
    session: &Arc<SessionService<R, C>>,
    tracker: &Arc<ConnectionTracker>,
    http_timeouts: HttpTimeouts,
    ws_config: WsConfig,
    on_upgrade: &Arc<F>,
) where
    R: RandomSource + 'static,
    C: Clock + 'static,
    F: Fn(UpgradedConnection) + Send + Sync + 'static,
{
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                if stop.load(Ordering::SeqCst) {
                    let _ = stream.shutdown(Shutdown::Both);
                    break;
                }
                let _ = stream.set_nonblocking(false);
                let Ok(lease) = tracker.try_acquire_pre_upgrade() else {
                    let _ = write_simple_response(
                        &mut stream,
                        503,
                        "Service Unavailable",
                        "Service Unavailable",
                        &[],
                        http_timeouts.write_timeout,
                    );
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                };

                let session = Arc::clone(session);
                let on_upgrade = Arc::clone(on_upgrade);
                let spawn_res = thread::Builder::new()
                    .name("editxr-web-conn".to_string())
                    .spawn(move || {
                        handle_connection(
                            stream,
                            port,
                            lease,
                            &session,
                            http_timeouts,
                            ws_config,
                            on_upgrade.as_ref(),
                        );
                    });
                if spawn_res.is_err() {
                    // Lease drops automatically here, freeing the connection slot.
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                // Back off on transient accept errors such as EMFILE (A-03).
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

struct ParsedRequest {
    method: String,
    target: String,
    host_count: usize,
    host: Option<String>,
    origin: Option<String>,
    sec_fetch_site: Option<String>,
    content_type: Option<String>,
    content_length: Option<String>,
    upgrade: Option<String>,
    connection_tokens: Vec<String>,
    ws_key: Option<String>,
    ws_version: Option<String>,
}

enum HeadReadError {
    Timeout,
    TooLarge,
    Io,
}

fn read_header_block(
    stream: &mut TcpStream,
    timeout: Duration,
) -> Result<(Vec<u8>, Vec<u8>), HeadReadError> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head_end = pos + 4;
            if head_end > MAX_HEADER_BYTES {
                return Err(HeadReadError::TooLarge);
            }
            let leftover = buf.split_off(head_end);
            return Ok((buf, leftover));
        }

        if buf.len() > MAX_HEADER_BYTES {
            return Err(HeadReadError::TooLarge);
        }

        let now = Instant::now();
        if now >= deadline {
            return Err(HeadReadError::Timeout);
        }
        let remaining = deadline.saturating_duration_since(now);
        let _ = stream.set_read_timeout(Some(remaining));

        let max_read = (MAX_HEADER_BYTES + 1)
            .saturating_sub(buf.len())
            .min(chunk.len());
        match stream.read(&mut chunk[..max_read]) {
            Ok(0) => return Err(HeadReadError::Io),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(HeadReadError::Timeout);
            }
            Err(_) => return Err(HeadReadError::Io),
        }
    }
}

enum ParseReject {
    BadRequest,
    HttpVersionNotSupported,
}

fn parse_request_head(head_bytes: &[u8]) -> Result<ParsedRequest, ParseReject> {
    let head_str = std::str::from_utf8(head_bytes).map_err(|_| ParseReject::BadRequest)?;
    let trimmed = head_str
        .strip_suffix("\r\n\r\n")
        .ok_or(ParseReject::BadRequest)?;
    let mut lines = trimmed.split("\r\n");
    let request_line = lines.next().ok_or(ParseReject::BadRequest)?;

    let mut parts = request_line.split(' ');
    let method = parts.next().ok_or(ParseReject::BadRequest)?;
    let target = parts.next().ok_or(ParseReject::BadRequest)?;
    let version = parts.next().ok_or(ParseReject::BadRequest)?;
    if parts.next().is_some() || method.is_empty() || target.is_empty() {
        return Err(ParseReject::BadRequest);
    }
    if !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(ParseReject::BadRequest);
    }
    if version != "HTTP/1.1" {
        return Err(ParseReject::HttpVersionNotSupported);
    }

    let mut req = ParsedRequest {
        method: method.to_string(),
        target: target.to_string(),
        host_count: 0,
        host: None,
        origin: None,
        sec_fetch_site: None,
        content_type: None,
        content_length: None,
        upgrade: None,
        connection_tokens: Vec::new(),
        ws_key: None,
        ws_version: None,
    };

    for line in lines {
        // Reject obsolete header line folding (UNW-53).
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(ParseReject::BadRequest);
        }
        let Some((raw_name, raw_val)) = line.split_once(':') else {
            return Err(ParseReject::BadRequest);
        };
        if raw_name.is_empty() || !raw_name.bytes().all(is_header_token_byte) {
            return Err(ParseReject::BadRequest);
        }
        let value = raw_val.trim();
        if value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7F) {
            return Err(ParseReject::BadRequest);
        }

        if raw_name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(ParseReject::BadRequest);
        } else if raw_name.eq_ignore_ascii_case("host") {
            req.host_count += 1;
            req.host = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("origin") {
            if req.origin.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.origin = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("sec-fetch-site") {
            if req.sec_fetch_site.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.sec_fetch_site = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("content-type") {
            if req.content_type.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.content_type = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("content-length") {
            if req.content_length.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.content_length = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("upgrade") {
            if req.upgrade.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.upgrade = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("connection") {
            for tok in value.split(',') {
                let t = tok.trim();
                if !t.is_empty() {
                    req.connection_tokens.push(t.to_ascii_lowercase());
                }
            }
        } else if raw_name.eq_ignore_ascii_case("sec-websocket-key") {
            if req.ws_key.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.ws_key = Some(value.to_string());
        } else if raw_name.eq_ignore_ascii_case("sec-websocket-version") {
            if req.ws_version.is_some() {
                return Err(ParseReject::BadRequest);
            }
            req.ws_version = Some(value.to_string());
        }
    }

    Ok(req)
}

const fn is_header_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_valid_host(req: &ParsedRequest, expected_host: &str) -> bool {
    req.host_count == 1 && req.host.as_deref() == Some(expected_host)
}

fn is_valid_json_content_type(ct: &str) -> bool {
    let mut parts = ct.split(';');
    let Some(media) = parts.next() else {
        return false;
    };
    if !media.trim().eq_ignore_ascii_case("application/json") {
        return false;
    }
    for param in parts {
        let trimmed = param.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return false;
        };
        let v_clean = v.trim().trim_matches('"');
        if !k.trim().eq_ignore_ascii_case("charset") || !v_clean.eq_ignore_ascii_case("utf-8") {
            return false;
        }
    }
    true
}

fn read_exact_body_with_deadline(
    stream: &mut TcpStream,
    leftover: Vec<u8>,
    content_length: usize,
    timeout: Duration,
) -> Result<Vec<u8>, u16> {
    let mut body = leftover;
    if body.len() >= content_length {
        body.truncate(content_length);
        return Ok(body);
    }

    let deadline = Instant::now() + timeout;
    let mut chunk = [0u8; 512];
    while body.len() < content_length {
        let now = Instant::now();
        if now >= deadline {
            return Err(408);
        }
        let _ = stream.set_read_timeout(Some(deadline.saturating_duration_since(now)));
        let need = (content_length - body.len()).min(chunk.len());
        match stream.read(&mut chunk[..need]) {
            Ok(0) => return Err(400),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                return Err(408);
            }
            Err(_) => return Err(400),
        }
    }
    Ok(body)
}

fn check_origin_and_fetch_site(req: &ParsedRequest, expected_origin: &str) -> bool {
    let needs_mandatory_origin = (req.target == "/ws" && req.method == "GET")
        || (req.target == "/exchange" && req.method == "POST");
    if needs_mandatory_origin {
        if req.origin.as_deref() != Some(expected_origin) {
            return false;
        }
    } else if let Some(ref origin) = req.origin {
        if origin != expected_origin {
            return false;
        }
    }

    if let Some(ref sfs) = req.sec_fetch_site {
        let sfs_ok = if req.method == "GET" && req.target == "/" {
            sfs == "same-origin" || sfs == "none"
        } else {
            sfs == "same-origin"
        };
        if !sfs_ok {
            return false;
        }
    }
    true
}

fn serve_static_asset<R: RandomSource, C: Clock>(
    stream: &mut TcpStream,
    port: u16,
    req: &ParsedRequest,
    session: &SessionService<R, C>,
    timeouts: HttpTimeouts,
) {
    if req.method != "GET" {
        let _ = write_simple_response(
            stream,
            405,
            "Method Not Allowed",
            "Method Not Allowed",
            &[("Allow", "GET")],
            timeouts.write_timeout,
        );
        return;
    }

    match req.target.as_str() {
        "/" => {
            let Ok(nonce) = session.mint_csp_nonce() else {
                let _ = write_simple_response(
                    stream,
                    500,
                    "Internal Server Error",
                    "Internal Server Error",
                    &[],
                    timeouts.write_timeout,
                );
                return;
            };
            let html = assets::render_index_html(&nonce);
            let csp = format!(
                "default-src 'none'; script-src 'self'; style-src 'self' 'nonce-{nonce}'; \
                 connect-src 'self' ws://127.0.0.1:{port}; img-src 'self' data:; \
                 base-uri 'none'; form-action 'none'; object-src 'none'; worker-src 'none'; \
                 frame-ancestors 'none'"
            );
            let _ = write_http_response(
                stream,
                200,
                "OK",
                "text/html; charset=utf-8",
                &csp,
                &[],
                html.as_bytes(),
                timeouts.write_timeout,
            );
        }
        "/app.js" => {
            let _ = write_http_response(
                stream,
                200,
                "OK",
                "application/javascript; charset=utf-8",
                NON_HTML_CSP,
                &[],
                assets::APP_JS_BYTES,
                timeouts.write_timeout,
            );
        }
        "/app.css" => {
            let _ = write_http_response(
                stream,
                200,
                "OK",
                "text/css; charset=utf-8",
                NON_HTML_CSP,
                &[],
                assets::APP_CSS_BYTES,
                timeouts.write_timeout,
            );
        }
        _ => {}
    }
}

fn read_and_validate_request(
    stream: &mut TcpStream,
    port: u16,
    timeouts: HttpTimeouts,
) -> Option<(ParsedRequest, Vec<u8>)> {
    let (head_bytes, leftover) = match read_header_block(stream, timeouts.header_timeout) {
        Ok(pair) => pair,
        Err(HeadReadError::TooLarge) => {
            let _ = write_simple_response(
                stream,
                431,
                "Request Header Fields Too Large",
                "Request Header Fields Too Large",
                &[],
                timeouts.write_timeout,
            );
            return None;
        }
        Err(HeadReadError::Timeout | HeadReadError::Io) => {
            let _ = stream.shutdown(Shutdown::Both);
            return None;
        }
    };

    let req = match parse_request_head(&head_bytes) {
        Ok(req) => req,
        Err(ParseReject::HttpVersionNotSupported) => {
            let _ = write_simple_response(
                stream,
                505,
                "HTTP Version Not Supported",
                "HTTP Version Not Supported",
                &[],
                timeouts.write_timeout,
            );
            return None;
        }
        Err(ParseReject::BadRequest) => {
            let _ = write_simple_response(
                stream,
                400,
                "Bad Request",
                "Bad Request",
                &[],
                timeouts.write_timeout,
            );
            return None;
        }
    };

    let expected_host = format!("127.0.0.1:{port}");
    let expected_origin = format!("http://{expected_host}");

    // 1. Target form vs Host check (UBI-27, UNW-01, A-08, S-WEB-30).
    if req.target.starts_with("http://") || req.target.starts_with("https://") {
        let _ = write_simple_response(
            stream,
            403,
            "Forbidden",
            "Forbidden",
            &[],
            timeouts.write_timeout,
        );
        return None;
    }
    if !req.target.starts_with('/') {
        let _ = write_simple_response(
            stream,
            400,
            "Bad Request",
            "Bad Request",
            &[],
            timeouts.write_timeout,
        );
        return None;
    }
    if !is_valid_host(&req, &expected_host) {
        let _ = write_simple_response(
            stream,
            403,
            "Forbidden",
            "Forbidden",
            &[],
            timeouts.write_timeout,
        );
        return None;
    }

    // 2. Origin and Sec-Fetch-Site check (UBI-27, UNW-02..05, A-02, A-21).
    if !check_origin_and_fetch_site(&req, &expected_origin) {
        let _ = write_simple_response(
            stream,
            403,
            "Forbidden",
            "Forbidden",
            &[],
            timeouts.write_timeout,
        );
        return None;
    }

    Some((req, leftover))
}

fn handle_connection<R, C, F>(
    mut stream: TcpStream,
    port: u16,
    mut lease: ConnectionLease,
    session: &SessionService<R, C>,
    timeouts: HttpTimeouts,
    ws_config: WsConfig,
    on_upgrade: &F,
) where
    R: RandomSource,
    C: Clock,
    F: Fn(UpgradedConnection),
{
    let Some((req, leftover)) = read_and_validate_request(&mut stream, port, timeouts) else {
        return;
    };

    // 3. Fixed 5-path table & allowed methods (UBI-03, UNW-25, UNW-26, UNW-53).
    match req.target.as_str() {
        "/" | "/app.js" | "/app.css" => {
            serve_static_asset(&mut stream, port, &req, session, timeouts);
        }
        "/exchange" => {
            handle_exchange(&mut stream, &req, leftover, session, timeouts);
        }
        "/ws" => {
            if req.method != "GET" {
                let _ = write_simple_response(
                    &mut stream,
                    405,
                    "Method Not Allowed",
                    "Method Not Allowed",
                    &[("Allow", "GET")],
                    timeouts.write_timeout,
                );
                return;
            }
            handle_ws_upgrade(
                stream, &req, leftover, &mut lease, timeouts, ws_config, on_upgrade,
            );
        }
        _ => {
            let _ = write_simple_response(
                &mut stream,
                404,
                "Not Found",
                "Not Found",
                &[],
                timeouts.write_timeout,
            );
        }
    }
}

fn parse_exchange_token(
    stream: &mut TcpStream,
    req: &ParsedRequest,
    leftover: Vec<u8>,
    timeouts: HttpTimeouts,
) -> Result<String, (u16, &'static str)> {
    let ct = req
        .content_type
        .as_deref()
        .ok_or((415, "Unsupported Media Type"))?;
    if !is_valid_json_content_type(ct) {
        return Err((415, "Unsupported Media Type"));
    }

    let cl_str = req.content_length.as_deref().ok_or((400, "Bad Request"))?;
    if cl_str.is_empty() || !cl_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err((400, "Bad Request"));
    }
    let content_len = cl_str
        .parse::<usize>()
        .map_err(|_| (413, "Payload Too Large"))?;
    if content_len > MAX_EXCHANGE_BODY_BYTES {
        return Err((413, "Payload Too Large"));
    }

    let body = read_exact_body_with_deadline(stream, leftover, content_len, timeouts.body_timeout)
        .map_err(|code| {
            if code == 408 {
                (408, "Request Timeout")
            } else {
                (400, "Bad Request")
            }
        })?;
    let body_str = std::str::from_utf8(&body).map_err(|_| (400, "Bad Request"))?;
    let parsed = JsonValue::parse_with_limits(body_str, &JsonLimits::default())
        .map_err(|_| (400, "Bad Request"))?;
    let token = parsed
        .get("token")
        .and_then(JsonValue::as_str)
        .ok_or((400, "Bad Request"))?;
    Ok(token.to_string())
}

fn handle_exchange<R: RandomSource, C: Clock>(
    stream: &mut TcpStream,
    req: &ParsedRequest,
    leftover: Vec<u8>,
    session: &SessionService<R, C>,
    timeouts: HttpTimeouts,
) {
    if req.method != "POST" {
        let _ = write_simple_response(
            stream,
            405,
            "Method Not Allowed",
            "Method Not Allowed",
            &[("Allow", "POST")],
            timeouts.write_timeout,
        );
        return;
    }

    let token = match parse_exchange_token(stream, req, leftover, timeouts) {
        Ok(token) => token,
        Err((status, reason)) => {
            let _ =
                write_simple_response(stream, status, reason, reason, &[], timeouts.write_timeout);
            return;
        }
    };

    match session.exchange(&token) {
        Ok(secret) => {
            let json_body = format!("{{\"secret\":\"{}\"}}", secret.as_str());
            let _ = write_http_response(
                stream,
                200,
                "OK",
                "application/json; charset=utf-8",
                NON_HTML_CSP,
                &[],
                json_body.as_bytes(),
                timeouts.write_timeout,
            );
        }
        Err(err) => {
            let reason = match err.status_code() {
                401 => "Unauthorized",
                409 => "Conflict",
                429 => "Too Many Requests",
                _ => "Internal Server Error",
            };
            let _ = write_simple_response(
                stream,
                err.status_code(),
                reason,
                err.response_body(),
                &[],
                timeouts.write_timeout,
            );
        }
    }
}

fn handle_ws_upgrade<F: Fn(UpgradedConnection)>(
    mut stream: TcpStream,
    req: &ParsedRequest,
    leftover: Vec<u8>,
    lease: &mut ConnectionLease,
    timeouts: HttpTimeouts,
    ws_config: WsConfig,
    on_upgrade: &F,
) {
    // Sec-WebSocket-Version must be 13 -> else 426 (UNW-20).
    if req.ws_version.as_deref() != Some("13") {
        let _ = write_simple_response(
            &mut stream,
            426,
            "Upgrade Required",
            "Upgrade Required",
            &[("Sec-WebSocket-Version", "13")],
            timeouts.write_timeout,
        );
        return;
    }

    // Upgrade: websocket, Connection contains upgrade, valid 16-byte Sec-WebSocket-Key -> else 400 (UNW-48).
    let has_upgrade_ws = req
        .upgrade
        .as_deref()
        .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    let has_conn_upgrade = req.connection_tokens.iter().any(|t| t == "upgrade");
    let valid_key = req.ws_key.as_deref().and_then(|key| {
        let decoded = STANDARD.decode(key.as_bytes()).ok()?;
        (decoded.len() == 16).then_some(key)
    });

    let Some(ws_key) = valid_key.filter(|_| has_upgrade_ws && has_conn_upgrade) else {
        let _ = write_simple_response(
            &mut stream,
            400,
            "Bad Request",
            "Bad Request",
            &[],
            timeouts.write_timeout,
        );
        return;
    };

    if lease.promote_to_upgraded_unauth().is_err() {
        let _ = write_simple_response(
            &mut stream,
            503,
            "Service Unavailable",
            "Service Unavailable",
            &[],
            timeouts.write_timeout,
        );
        return;
    }

    let accept = derive_accept_key(ws_key.as_bytes());
    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         X-Frame-Options: DENY\r\n\
         Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
         Content-Security-Policy: {NON_HTML_CSP}\r\n\r\n"
    );

    let _ = stream.set_write_timeout(Some(timeouts.write_timeout));
    if stream.write_all(response.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let upgraded_at = SystemClock.now();
    // Move ownership of a placeholder lease? Swap via ConnectionLease:
    // Actually take the lease by moving it into UpgradedConnection directly.
    let ws = RawWebSocket::from_upgraded(stream, leftover, ws_config);
    // Replace lease in caller with a released placeholder so Drop does not double-decrement.
    let handed_lease = ConnectionLease {
        tracker: Arc::clone(&lease.tracker),
        state: lease.state,
    };
    lease.state = LeaseState::Released;

    on_upgrade(UpgradedConnection {
        ws,
        lease: handed_lease,
        upgraded_at,
    });
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
    extra_headers: &[(&str, &str)],
    write_timeout: Duration,
) -> io::Result<()> {
    write_http_response(
        stream,
        status,
        reason,
        "text/plain; charset=utf-8",
        NON_HTML_CSP,
        extra_headers,
        body.as_bytes(),
        write_timeout,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    csp: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    write_timeout: Duration,
) -> io::Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         X-Frame-Options: DENY\r\n\
         Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
         Content-Security-Policy: {csp}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        header.push_str(k);
        header.push_str(": ");
        header.push_str(v);
        header.push_str("\r\n");
    }
    header.push_str("\r\n");

    let _ = stream.set_write_timeout(Some(write_timeout));
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
