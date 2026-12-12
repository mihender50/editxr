//! Ephemeral credential and session lifecycle service for F-060 browser editing.
//!
//! Enforces:
//! - 128-bit OS CSPRNG tokens, session secrets, and CSP nonces (`F-060-UBI-07`, `F-060-UBI-08`)
//! - Distinct session secret != token (`F-060-UBI-09`)
//! - Constant-time byte-wise comparison (`F-060-UBI-10`)
//! - Redacted diagnostics and zero secret leakage (`F-060-UBI-11`)
//! - Explicit in-place zeroization on revocation/consume/expiry (`F-060-UBI-12`)
//! - Single active session secret across the process (`F-060-UBI-41`)
//! - Atomic single-lock `/exchange` with active-socket 409 check (`F-060-EVT-05`, `F-060-UNW-38`)
//! - Sleep-aware `max(monotonic, wall_clock)` expiry (`F-060-UNW-08`, `F-060-UNW-09`)
//! - Failed-attempt throttling with valid-secret exemption (`F-060-UNW-10`)
//! - Same-secret socket replacement (`4000`, `F-060-EVT-32`) and explicit end (`4002`, `F-060-EVT-33`)

use std::collections::VecDeque;
use std::fmt;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use zeroize::{Zeroize as _, Zeroizing};

/// Byte length of every one-time token, session secret, and CSP nonce (128 bits).
pub const SECRET_LEN_BYTES: usize = 16;

/// Encoded length of a 16-byte secret in canonical unpadded URL-safe base64.
const ENCODED_SECRET_LEN: usize = 22;

/// Maximum unused lifetime of a one-time link token (10 minutes).
pub const TOKEN_TTL: Duration = Duration::from_secs(10 * 60);

/// Maximum lifetime of an issued session secret (8 hours).
pub const SECRET_TTL: Duration = Duration::from_secs(8 * 60 * 60);

/// Maximum time after WebSocket upgrade before a valid `auth` message must arrive (5 seconds).
pub const AUTH_DEADLINE: Duration = Duration::from_secs(5);

/// Sliding window for counting failed `/exchange` and `auth` attempts (1 minute).
pub const FAILED_ATTEMPT_WINDOW: Duration = Duration::from_secs(60);

/// Maximum failed attempts permitted within [`FAILED_ATTEMPT_WINDOW`] before throttling.
/// Attempts 1..=10 return 401/4401; attempt 11 returns 429/4429 (`S-WEB-20`).
pub const MAX_FAILED_ATTEMPTS_PER_MINUTE: usize = 10;

/// WebSocket close code when an older socket is replaced by a reconnect with the same secret.
pub const WS_CLOSE_REPLACED: u16 = 4000;

/// WebSocket close code when the user runs `Web: End browser session`.
pub const WS_CLOSE_ENDED_BY_USER: u16 = 4002;

/// WebSocket close code for missing/invalid/expired auth or 5 s auth deadline expiry.
pub const WS_CLOSE_UNAUTHORIZED: u16 = 4401;

/// WebSocket close code when failed auth attempts exceed the per-minute limit.
pub const WS_CLOSE_RATE_LIMITED: u16 = 4429;

/// Exact HTTP 409 response body when a second session attempts `/exchange` while a socket is open.
pub const SESSION_ACTIVE_CONFLICT_MESSAGE: &str =
    "Another browser session is active. Run \"Web: End browser session\" in the editor.";

/// Bounded history of recently closed sockets so replaced/ended sockets read their exact close code.
const MAX_CLOSED_SOCKET_RECORDS: usize = 16;

/// Bounded retry cap when ensuring a minted session secret differs from its consumed token.
const MAX_DISTINCT_SECRET_ATTEMPTS: usize = 8;

/// Simultaneous monotonic and wall-clock reading for sleep-aware expiry checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockSample {
    /// Monotonic instant unaffected by backwards wall-clock jumps.
    pub mono: Instant,
    /// Wall-clock timestamp that advances across host sleep/suspend.
    pub wall: SystemTime,
}

/// Clock source abstraction for deterministic expiry, rate-limit, and reply-timeout testing.
pub trait Clock: Send + Sync {
    /// Returns the current monotonic and wall-clock pair.
    fn now(&self) -> ClockSample;

    /// Waits on `rx` until a message arrives, all senders disconnect, or this clock reaches
    /// `deadline`.
    ///
    /// # Errors
    /// Returns [`RecvTimeoutError::Timeout`] if `deadline` is reached before a value arrives,
    /// or [`RecvTimeoutError::Disconnected`] if the channel disconnects first.
    fn recv_until<T>(&self, rx: &Receiver<T>, deadline: Instant) -> Result<T, RecvTimeoutError> {
        let remaining = deadline.saturating_duration_since(self.now().mono);
        if remaining.is_zero() {
            return Err(RecvTimeoutError::Timeout);
        }
        rx.recv_timeout(remaining)
    }
}

/// Production clock backed by `Instant::now()` and `SystemTime::now()`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> ClockSample {
        ClockSample {
            mono: Instant::now(),
            wall: SystemTime::now(),
        }
    }
}

/// Error returned when the operating-system random source fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RandomError {
    /// Reading from the OS CSPRNG failed.
    OsRngFailed,
    /// Platform is not Unix (F-060 is Unix-only).
    UnsupportedPlatform,
}

impl fmt::Display for RandomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OsRngFailed => f.write_str("OS random source failed"),
            Self::UnsupportedPlatform => {
                f.write_str("OS random source unsupported on this platform")
            }
        }
    }
}

impl std::error::Error for RandomError {}

/// Cryptographic random byte source abstraction.
pub trait RandomSource: Send + Sync {
    /// Fills `dest` with cryptographically secure random bytes.
    ///
    /// # Errors
    /// Returns [`RandomError`] if the OS random source cannot supply all requested bytes.
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError>;
}

/// Operating-system CSPRNG backed by `/dev/urandom` on Unix (`F-060-UBI-07`).
#[derive(Debug, Default, Clone, Copy)]
pub struct OsRandom;

impl RandomSource for OsRandom {
    fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError> {
        #[cfg(unix)]
        {
            use std::fs::File;
            use std::io::Read as _;

            let mut file = File::open("/dev/urandom").map_err(|_| RandomError::OsRngFailed)?;
            file.read_exact(dest).map_err(|_| RandomError::OsRngFailed)
        }
        #[cfg(not(unix))]
        {
            let _ = dest;
            Err(RandomError::UnsupportedPlatform)
        }
    }
}

/// Monotonic identifier for an authenticated WebSocket connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SocketId(u64);

impl SocketId {
    /// Returns the numeric identifier for logging/diagnostics (never secret material).
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Non-secret status snapshot for the editor status line (`F-060-STA-05`, `F-060-STA-09`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SocketStatus {
    /// Active authenticated client count (`0` or `1`).
    pub active_clients: usize,
    /// Wall-clock timestamp when the currently active socket authenticated, if any.
    pub session_started_at: Option<SystemTime>,
}

/// Prior socket displaced by a reconnect presenting the current valid session secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplacedSocket {
    /// Identifier of the displaced socket.
    pub socket_id: SocketId,
    /// WebSocket close code (`4000`) to send to the displaced socket.
    pub close_code: u16,
}

/// Successful WebSocket `auth` outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthSuccess {
    /// Assigned identifier for the newly authenticated socket.
    pub socket_id: SocketId,
    /// Older socket that must be closed with `4000`, if this was a same-secret reconnect.
    pub replaced_socket: Option<ReplacedSocket>,
    /// Wall-clock start timestamp for the status-line indicator.
    pub session_started_at: SystemTime,
}

/// Outcome of `Web: End browser session` (`F-060-EVT-33`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndSessionOutcome {
    /// Identifier of the active socket that must be closed, if one was connected.
    pub closed_socket: Option<SocketId>,
    /// WebSocket close code (`4002`).
    pub close_code: u16,
}

/// Refusal reasons from `POST /exchange`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExchangeError {
    /// Token missing, malformed, unknown, already consumed, or expired (`401`).
    Unauthorized,
    /// An authenticated WebSocket session is already active (`409`).
    SessionActive,
    /// Failed-attempt rate limit exceeded (`429`).
    RateLimited,
    /// Operating-system CSPRNG failure (`500`).
    RandomFailure,
}

impl ExchangeError {
    /// Returns the HTTP status code for this refusal.
    pub const fn status_code(self) -> u16 {
        match self {
            Self::Unauthorized => 401,
            Self::SessionActive => 409,
            Self::RateLimited => 429,
            Self::RandomFailure => 500,
        }
    }

    /// Returns a static, secret-free response body (`F-060-UBI-28`, `F-060-UNW-38`).
    pub const fn response_body(self) -> &'static str {
        match self {
            Self::Unauthorized => "Unauthorized",
            Self::SessionActive => SESSION_ACTIVE_CONFLICT_MESSAGE,
            Self::RateLimited => "Too Many Requests",
            Self::RandomFailure => "Internal Server Error",
        }
    }
}

/// Refusal reasons from WebSocket `auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// Secret missing, invalid, expired, or upgrade auth deadline exceeded (`4401`).
    Unauthorized,
    /// Failed-attempt rate limit exceeded for a non-matching secret (`4429`).
    RateLimited,
}

impl AuthError {
    /// Returns the WebSocket close code for this refusal.
    pub const fn close_code(self) -> u16 {
        match self {
            Self::Unauthorized => WS_CLOSE_UNAUTHORIZED,
            Self::RateLimited => WS_CLOSE_RATE_LIMITED,
        }
    }
}

/// Constant-time equality over two fixed 16-byte secret buffers (`F-060-UBI-10`).
///
/// Always reads all 16 bytes of both inputs without short-circuiting.
pub fn constant_time_eq_16(a: &[u8; SECRET_LEN_BYTES], b: &[u8; SECRET_LEN_BYTES]) -> bool {
    let mut diff = 0u8;
    for i in 0..SECRET_LEN_BYTES {
        diff |= core::hint::black_box(a[i] ^ b[i]);
    }
    core::hint::black_box(diff) == 0
}

/// Constant-time equality over arbitrary byte slices (`F-060-UBI-10`).
///
/// Always inspects every byte up to `max(a.len(), b.len())` and folds length
/// mismatch into the accumulator without short-circuiting.
pub fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = usize::from(a.len() != b.len());
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(core::hint::black_box(ba ^ bb));
    }
    core::hint::black_box(diff) == 0
}

/// Encodes 16 raw secret bytes as canonical URL-safe base64 without padding.
pub fn encode_secret(bytes: &[u8; SECRET_LEN_BYTES]) -> Zeroizing<String> {
    Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes))
}

/// Strictly decodes canonical URL-safe unpadded base64 into 16 raw secret bytes.
pub fn decode_secret(encoded: &str) -> Option<Zeroizing<[u8; SECRET_LEN_BYTES]>> {
    if encoded.len() != ENCODED_SECRET_LEN {
        return None;
    }
    let mut out = Zeroizing::new([0u8; SECRET_LEN_BYTES]);
    let decoded_len = URL_SAFE_NO_PAD
        .decode_slice(encoded.as_bytes(), &mut *out)
        .ok()?;
    if decoded_len != SECRET_LEN_BYTES {
        out.zeroize();
        return None;
    }
    Some(out)
}

/// Formats the browser link URL with the token placed strictly in the URL fragment.
pub fn format_browser_link(port: u16, token: &str) -> Zeroizing<String> {
    Zeroizing::new(format!("http://127.0.0.1:{port}/#t={token}"))
}

fn elapsed_max(issued: ClockSample, now: ClockSample) -> Duration {
    let mono_elapsed = now.mono.saturating_duration_since(issued.mono);
    let wall_elapsed = now
        .wall
        .duration_since(issued.wall)
        .unwrap_or(Duration::ZERO);
    mono_elapsed.max(wall_elapsed)
}

struct SecretSlot {
    bytes: Zeroizing<[u8; SECRET_LEN_BYTES]>,
    active: bool,
    issued_at: Option<ClockSample>,
}

impl SecretSlot {
    fn empty() -> Self {
        Self {
            bytes: Zeroizing::new([0u8; SECRET_LEN_BYTES]),
            active: false,
            issued_at: None,
        }
    }

    fn set(&mut self, bytes: &[u8; SECRET_LEN_BYTES], now: ClockSample) {
        self.bytes.zeroize();
        self.bytes.copy_from_slice(bytes);
        self.active = true;
        self.issued_at = Some(now);
    }

    fn revoke(&mut self) {
        self.bytes.zeroize();
        self.active = false;
        self.issued_at = None;
    }

    fn is_expired(&self, now: ClockSample, ttl: Duration) -> bool {
        self.active
            && self
                .issued_at
                .is_some_and(|issued| elapsed_max(issued, now) >= ttl)
    }

    fn matches(&self, presented: &[u8; SECRET_LEN_BYTES]) -> bool {
        // Always execute the constant-time comparison even when inactive.
        let eq = constant_time_eq_16(&self.bytes, presented);
        self.active && eq
    }
}

#[derive(Clone, Copy)]
struct ActiveSocket {
    id: SocketId,
    started_at: SystemTime,
}

struct SessionInner {
    token: SecretSlot,
    secret: SecretSlot,
    active_socket: Option<ActiveSocket>,
    next_socket_id: u64,
    closed_sockets: VecDeque<(SocketId, u16)>,
    failed_attempts: VecDeque<ClockSample>,
}

impl SessionInner {
    fn new() -> Self {
        Self {
            token: SecretSlot::empty(),
            secret: SecretSlot::empty(),
            active_socket: None,
            next_socket_id: 1,
            closed_sockets: VecDeque::with_capacity(MAX_CLOSED_SOCKET_RECORDS),
            failed_attempts: VecDeque::with_capacity(MAX_FAILED_ATTEMPTS_PER_MINUTE + 1),
        }
    }

    fn prune_failed_attempts(&mut self, now: ClockSample) {
        while let Some(&oldest) = self.failed_attempts.front() {
            if elapsed_max(oldest, now) >= FAILED_ATTEMPT_WINDOW {
                self.failed_attempts.pop_front();
            } else {
                break;
            }
        }
    }

    fn is_rate_limited(&self) -> bool {
        self.failed_attempts.len() >= MAX_FAILED_ATTEMPTS_PER_MINUTE
    }

    fn record_failure(&mut self, now: ClockSample) {
        if self.failed_attempts.len() > MAX_FAILED_ATTEMPTS_PER_MINUTE {
            self.failed_attempts.pop_front();
        }
        self.failed_attempts.push_back(now);
    }

    fn record_closed_socket(&mut self, id: SocketId, close_code: u16) {
        if self.closed_sockets.len() >= MAX_CLOSED_SOCKET_RECORDS {
            self.closed_sockets.pop_front();
        }
        self.closed_sockets.push_back((id, close_code));
    }

    fn expire_secret_if_needed(&mut self, now: ClockSample) {
        if self.secret.is_expired(now, SECRET_TTL) {
            self.secret.revoke();
            if let Some(active) = self.active_socket.take() {
                self.record_closed_socket(active.id, WS_CLOSE_UNAUTHORIZED);
            }
        }
    }
}

/// Thread-safe ephemeral credential and single-session manager for `editxr-web`.
pub struct SessionService<R = OsRandom, C = SystemClock> {
    rng: R,
    clock: C,
    inner: Mutex<SessionInner>,
}

impl<R, C> fmt::Debug for SessionService<R, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionService")
            .field("credentials", &"[REDACTED]")
            .finish()
    }
}

impl Default for SessionService<OsRandom, SystemClock> {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionService<OsRandom, SystemClock> {
    /// Creates a new session service backed by the OS CSPRNG and system clock.
    pub fn new() -> Self {
        Self::with_rng_and_clock(OsRandom, SystemClock)
    }
}

impl<R: RandomSource, C: Clock> SessionService<R, C> {
    /// Creates a new session service with explicit random and clock providers.
    pub fn with_rng_and_clock(rng: R, clock: C) -> Self {
        Self {
            rng,
            clock,
            inner: Mutex::new(SessionInner::new()),
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, SessionInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn draw_16(&self) -> Result<Zeroizing<[u8; SECRET_LEN_BYTES]>, RandomError> {
        let mut bytes = Zeroizing::new([0u8; SECRET_LEN_BYTES]);
        self.rng.fill_bytes(&mut *bytes)?;
        Ok(bytes)
    }

    /// Mints a fresh 128-bit one-time link token, revoking and zeroizing any unused prior token.
    ///
    /// Does not disturb an already-active session secret or connected WebSocket.
    ///
    /// # Errors
    /// Returns [`RandomError`] if the OS random source fails.
    pub fn mint_token(&self) -> Result<Zeroizing<String>, RandomError> {
        let fresh = self.draw_16()?;
        let now = self.clock.now();
        let mut inner = self.lock_inner();
        inner.token.revoke();
        inner.token.set(&fresh, now);
        Ok(encode_secret(&fresh))
    }

    /// Mints a fresh 128-bit per-response CSP style nonce (`F-060-UBI-04`, `F-060-UBI-07`).
    ///
    /// # Errors
    /// Returns [`RandomError`] if the OS random source fails.
    pub fn mint_csp_nonce(&self) -> Result<String, RandomError> {
        let fresh = self.draw_16()?;
        Ok(URL_SAFE_NO_PAD.encode(*fresh))
    }

    /// Atomically exchanges an unused valid token for a distinct 128-bit session secret.
    ///
    /// Runs under a single `Mutex` critical section (`A-20`, `F-060-EVT-05`, `F-060-UBI-41`):
    /// 1. Prunes/checks the 60 s failed-attempt throttle (`429`).
    /// 2. Refuses `409` if an authenticated socket is currently active (`F-060-UNW-38`).
    /// 3. Verifies token freshness (`max(monotonic, wall_clock) < 10 min`) and constant-time equality (`401`).
    /// 4. Immediately zeroizes & consumes the token, zeroizes & revokes any prior session secret,
    ///    draws a distinct 128-bit session secret (`secret != token`), and stores it (8 h TTL).
    ///
    /// # Errors
    /// Returns [`ExchangeError`] (`401`, `409`, `429`, or `500`).
    pub fn exchange(&self, presented_token: &str) -> Result<Zeroizing<String>, ExchangeError> {
        let decoded = decode_secret(presented_token);
        let now = self.clock.now();
        let mut inner = self.lock_inner();

        inner.prune_failed_attempts(now);
        inner.expire_secret_if_needed(now);

        if inner.is_rate_limited() {
            return Err(ExchangeError::RateLimited);
        }

        if inner.active_socket.is_some() {
            return Err(ExchangeError::SessionActive);
        }

        if inner.token.is_expired(now, TOKEN_TTL) {
            inner.token.revoke();
            inner.record_failure(now);
            return Err(ExchangeError::Unauthorized);
        }

        let matched = decoded
            .as_deref()
            .is_some_and(|presented| inner.token.matches(presented));
        if !matched {
            inner.record_failure(now);
            return Err(ExchangeError::Unauthorized);
        }

        // Preserve consumed token bytes briefly in Zeroizing memory to guarantee secret != token.
        let consumed_token = Zeroizing::new(*inner.token.bytes);
        inner.token.revoke();
        inner.secret.revoke();

        let mut new_secret = None;
        for _ in 0..MAX_DISTINCT_SECRET_ATTEMPTS {
            let candidate = self.draw_16().map_err(|_| ExchangeError::RandomFailure)?;
            if !constant_time_eq_16(&candidate, &consumed_token) {
                new_secret = Some(candidate);
                break;
            }
        }
        let Some(new_secret) = new_secret else {
            return Err(ExchangeError::RandomFailure);
        };

        inner.secret.set(&new_secret, now);
        Ok(encode_secret(&new_secret))
    }

    /// Authenticates a newly upgraded WebSocket connection with the current session secret.
    ///
    /// Valid-secret exemption (`A-07`, `F-060-UNW-10`): a connection presenting the currently
    /// valid, non-expired session secret within the 5 s upgrade deadline succeeds even if bad
    /// attempts have tripped the per-minute throttle.
    ///
    /// # Errors
    /// Returns [`AuthError`] (`4401` or `4429`).
    pub fn authenticate_socket(
        &self,
        presented_secret: &str,
        upgraded_at: ClockSample,
    ) -> Result<AuthSuccess, AuthError> {
        let decoded = decode_secret(presented_secret);
        let now = self.clock.now();
        let mut inner = self.lock_inner();

        inner.prune_failed_attempts(now);
        inner.expire_secret_if_needed(now);

        if elapsed_max(upgraded_at, now) > AUTH_DEADLINE {
            return Err(AuthError::Unauthorized);
        }

        let matched = decoded
            .as_deref()
            .is_some_and(|presented| inner.secret.matches(presented));
        if !matched {
            if inner.is_rate_limited() {
                return Err(AuthError::RateLimited);
            }
            inner.record_failure(now);
            return Err(AuthError::Unauthorized);
        }

        let socket_id = SocketId(inner.next_socket_id);
        inner.next_socket_id = inner.next_socket_id.saturating_add(1);

        let replaced_socket = inner.active_socket.take().map(|old| {
            inner.record_closed_socket(old.id, WS_CLOSE_REPLACED);
            ReplacedSocket {
                socket_id: old.id,
                close_code: WS_CLOSE_REPLACED,
            }
        });

        inner.active_socket = Some(ActiveSocket {
            id: socket_id,
            started_at: now.wall,
        });

        Ok(AuthSuccess {
            socket_id,
            replaced_socket,
            session_started_at: now.wall,
        })
    }

    /// Verifies that `socket_id` is still active and its session secret has not expired.
    ///
    /// # Errors
    /// Returns the WebSocket close code (`4000`, `4002`, or `4401`) when the socket must close.
    pub fn check_active_socket(&self, socket_id: SocketId) -> Result<(), u16> {
        let now = self.clock.now();
        let mut inner = self.lock_inner();
        inner.expire_secret_if_needed(now);

        if inner.active_socket.is_some_and(|a| a.id == socket_id) {
            return Ok(());
        }

        let code = inner
            .closed_sockets
            .iter()
            .rev()
            .find_map(|&(id, close_code)| (id == socket_id).then_some(close_code))
            .unwrap_or(WS_CLOSE_UNAUTHORIZED);
        Err(code)
    }

    /// Marks `socket_id` disconnected while keeping the session secret valid for reconnect.
    ///
    /// If `socket_id` was already displaced by a newer socket, this is a no-op.
    pub fn disconnect_socket(&self, socket_id: SocketId) {
        let mut inner = self.lock_inner();
        if inner.active_socket.is_some_and(|a| a.id == socket_id) {
            inner.active_socket = None;
        }
    }

    /// Ends the active browser session (`Web: End browser session`), revoking and zeroizing credentials.
    pub fn end_session(&self) -> EndSessionOutcome {
        let mut inner = self.lock_inner();
        inner.token.revoke();
        inner.secret.revoke();
        let closed_socket = inner.active_socket.take().map(|active| {
            inner.record_closed_socket(active.id, WS_CLOSE_ENDED_BY_USER);
            active.id
        });
        EndSessionOutcome {
            closed_socket,
            close_code: WS_CLOSE_ENDED_BY_USER,
        }
    }

    /// Returns the non-secret connection status for the status bar.
    pub fn status(&self) -> SocketStatus {
        let now = self.clock.now();
        let mut inner = self.lock_inner();
        inner.expire_secret_if_needed(now);
        match inner.active_socket {
            Some(active) => SocketStatus {
                active_clients: 1,
                session_started_at: Some(active.started_at),
            },
            None => SocketStatus {
                active_clients: 0,
                session_started_at: None,
            },
        }
    }

    #[cfg(test)]
    fn debug_slot_bytes(&self) -> ([u8; SECRET_LEN_BYTES], [u8; SECRET_LEN_BYTES]) {
        let guard = self.lock_inner();
        (*guard.token.bytes, *guard.secret.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    struct MockClock {
        state: Mutex<ClockSample>,
    }

    impl MockClock {
        fn new() -> Self {
            Self {
                state: Mutex::new(ClockSample {
                    mono: Instant::now(),
                    wall: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                }),
            }
        }

        fn advance_both(&self, delta: Duration) {
            let mut guard = self.state.lock().expect("mock clock lock");
            guard.mono += delta;
            guard.wall += delta;
        }

        fn advance_wall_only(&self, delta: Duration) {
            let mut guard = self.state.lock().expect("mock clock lock");
            guard.wall += delta;
        }

        fn advance_mono_with_wall_backwards(&self, mono_delta: Duration, wall_back: Duration) {
            let mut guard = self.state.lock().expect("mock clock lock");
            guard.mono += mono_delta;
            guard.wall = guard
                .wall
                .checked_sub(wall_back)
                .unwrap_or(SystemTime::UNIX_EPOCH);
        }
    }

    impl Clock for MockClock {
        fn now(&self) -> ClockSample {
            *self.state.lock().expect("mock clock lock")
        }
    }

    struct SharedClock(Arc<MockClock>);

    impl Clock for SharedClock {
        fn now(&self) -> ClockSample {
            self.0.now()
        }
    }

    struct ScriptedRng {
        chunks: Mutex<VecDeque<[u8; SECRET_LEN_BYTES]>>,
    }

    impl ScriptedRng {
        fn new(items: impl IntoIterator<Item = [u8; SECRET_LEN_BYTES]>) -> Self {
            Self {
                chunks: Mutex::new(items.into_iter().collect()),
            }
        }
    }

    impl RandomSource for ScriptedRng {
        fn fill_bytes(&self, dest: &mut [u8]) -> Result<(), RandomError> {
            let chunk = self
                .chunks
                .lock()
                .expect("scripted rng lock")
                .pop_front()
                .ok_or(RandomError::OsRngFailed)?;
            if dest.len() != SECRET_LEN_BYTES {
                return Err(RandomError::OsRngFailed);
            }
            dest.copy_from_slice(&chunk);
            Ok(())
        }
    }

    // traceability: F-060 - F-060-UBI-10 constant-time compare rejects 15-byte prefix and length mismatch
    // mutant: M1 early-exit slice compare or starts_with accepts 15-byte prefix match
    #[test]
    fn constant_time_compare_rejects_fifteen_byte_prefix_and_shorter_prefix() {
        let target: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let mut diff_last = target;
        diff_last[15] ^= 0x01;
        let mut diff_first = target;
        diff_first[0] ^= 0x01;

        assert!(constant_time_eq_16(&target, &target));
        assert!(!constant_time_eq_16(&target, &diff_last));
        assert!(!constant_time_eq_16(&target, &diff_first));

        assert!(constant_time_eq_bytes(&target, &target));
        assert!(!constant_time_eq_bytes(&target, &diff_last));
        assert!(!constant_time_eq_bytes(&target, &target[..15]));
        assert!(!constant_time_eq_bytes(&target[..15], &target));
        assert!(!constant_time_eq_bytes(&target, &[]));

        // Strict base64 decode rejects wrong length, padding, and malformed tokens.
        let encoded = encode_secret(&target);
        assert_eq!(*decode_secret(&encoded).expect("valid decode"), target);
        assert!(decode_secret(&encoded[..21]).is_none());
        assert!(decode_secret(&format!("{}==", encoded.as_str())).is_none());
        assert!(decode_secret("").is_none());
    }

    // traceability: F-060 - F-060-UBI-08 and F-060-UBI-09 20 tokens and secrets are 128-bit unique and distinct
    // mutant: secret reuses token bytes or truncates below 16 bytes
    #[test]
    fn twenty_minted_tokens_and_exchanged_secrets_are_128_bit_unique_and_distinct() {
        let svc = SessionService::new();
        let mut seen_tokens = HashSet::new();
        let mut seen_secrets = HashSet::new();
        for _ in 0..20 {
            let token = svc.mint_token().expect("mint token");
            let decoded_tok = decode_secret(&token).expect("16-byte token");
            assert_eq!(decoded_tok.len(), 16);
            assert!(seen_tokens.insert(token.to_string()));

            let secret = svc.exchange(&token).expect("exchange token");
            let decoded_sec = decode_secret(&secret).expect("16-byte secret");
            assert_eq!(decoded_sec.len(), 16);
            assert_ne!(&*decoded_sec, &*decoded_tok);
            assert!(seen_secrets.insert(secret.to_string()));
        }
    }

    // traceability: F-060 - F-060-UBI-09 secret redraws if CSPRNG yields identical bytes to token
    // mutant: omit secret != token re-draw check
    #[test]
    fn exchange_redraws_secret_if_rng_returns_same_bytes_as_token() {
        let same = [0xAA; 16];
        let distinct = [0xBB; 16];
        let svc = SessionService::with_rng_and_clock(
            ScriptedRng::new([same, same, distinct]),
            MockClock::new(),
        );
        let token = svc.mint_token().expect("mint token");
        let secret = svc
            .exchange(&token)
            .expect("exchange redraws distinct secret");
        assert_ne!(secret.as_str(), token.as_str());
        assert_eq!(*decode_secret(&secret).expect("decode"), distinct);
    }

    // traceability: F-060 - F-060-UBI-07 OS CSPRNG uniformity over 10000 bytes (S-WEB-12)
    // mutant: non-uniform or constant RNG output fails chi-squared threshold 1e-6
    #[test]
    fn os_random_passes_chi_squared_uniformity_over_10000_bytes() {
        let rng = OsRandom;
        let mut buf = [0u8; 10_000];
        rng.fill_bytes(&mut buf).expect("os random 10000 bytes");

        let mut counts = [0u32; 256];
        for b in buf {
            counts[usize::from(b)] += 1;
        }
        let expected = 10_000.0_f64 / 256.0_f64;
        let chi_sq: f64 = counts
            .iter()
            .map(|&c| {
                let diff = f64::from(c) - expected;
                (diff * diff) / expected
            })
            .sum();
        // For df = 255, upper critical value at alpha = 1e-6 is ~376.4 and lower is ~162.
        assert!(
            chi_sq > 140.0 && chi_sq < 380.0,
            "chi-squared {chi_sq:.2} outside plausible uniform OS CSPRNG range"
        );
    }

    // traceability: F-060 - F-060-UBI-12 zeroize memory inspection on token consume, prior secret revoke, and end_session (U1)
    // mutant: M2 skip zeroize on revoke leaves non-zero credential bytes in slot memory
    #[test]
    fn revoked_tokens_and_secrets_are_zeroized_in_place() {
        let svc = SessionService::with_rng_and_clock(
            ScriptedRng::new([[0x11; 16], [0x22; 16], [0x33; 16], [0x44; 16]]),
            MockClock::new(),
        );
        let tok1 = svc.mint_token().expect("mint tok1");
        let (tok_raw, sec_raw) = svc.debug_slot_bytes();
        assert_eq!(tok_raw, [0x11; 16]);
        assert_eq!(sec_raw, [0u8; 16]);

        // Exchange consumes and zeroizes tok1, mints sec1.
        let _sec1 = svc.exchange(&tok1).expect("exchange tok1");
        let (tok_raw, sec_raw) = svc.debug_slot_bytes();
        assert_eq!(tok_raw, [0u8; 16], "consumed token slot must be zeroized");
        assert_eq!(sec_raw, [0x22; 16]);

        // End session zeroizes active secret and any unused minted token.
        let _tok2 = svc.mint_token().expect("mint tok2");
        let _ = svc.end_session();
        let (tok_raw, sec_raw) = svc.debug_slot_bytes();
        assert_eq!(tok_raw, [0u8; 16], "revoked token slot must be zeroized");
        assert_eq!(sec_raw, [0u8; 16], "revoked secret slot must be zeroized");
    }

    // traceability: F-060 - F-060-EVT-05 and F-060-UNW-07 16-thread concurrent exchange race allows exactly one winner (A-20)
    // mutant: non-atomic token check-then-consume lets multiple threads exchange one token
    #[test]
    fn sixteen_thread_concurrent_exchange_race_yields_one_ok_and_fifteen_unauthorized() {
        let svc = Arc::new(SessionService::new());
        let token = svc.mint_token().expect("mint token");
        let barrier = Arc::new(Barrier::new(16));
        let ok_count = Arc::new(AtomicUsize::new(0));
        let unauth_count = Arc::new(AtomicUsize::new(0));
        let rate_limited_count = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..16 {
            let svc = Arc::clone(&svc);
            let token = token.to_string();
            let barrier = Arc::clone(&barrier);
            let ok_count = Arc::clone(&ok_count);
            let unauth_count = Arc::clone(&unauth_count);
            let rate_limited_count = Arc::clone(&rate_limited_count);
            handles.push(thread::spawn(move || {
                barrier.wait();
                match svc.exchange(&token) {
                    Ok(_) => {
                        ok_count.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(ExchangeError::Unauthorized) => {
                        unauth_count.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(ExchangeError::RateLimited) => {
                        rate_limited_count.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(other) => panic!("unexpected exchange error: {other:?}"),
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread join");
        }
        assert_eq!(ok_count.load(Ordering::SeqCst), 1);
        // First 10 losers get 401; remaining 5 hit the 10/min throttle (429), total 15 rejected.
        assert_eq!(
            unauth_count.load(Ordering::SeqCst) + rate_limited_count.load(Ordering::SeqCst),
            15
        );
        assert_eq!(unauth_count.load(Ordering::SeqCst), 10);
        assert_eq!(rate_limited_count.load(Ordering::SeqCst), 5);
    }

    // traceability: F-060 - F-060-UBI-41 second exchange revokes and zeroizes prior session secret (A-20)
    // mutant: M3 leave prior secret valid on new exchange
    #[test]
    fn second_session_exchange_revokes_prior_session_secret() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok1 = svc.mint_token().expect("mint tok1");
        let sec1 = svc.exchange(&tok1).expect("exchange tok1");
        let auth1 = svc
            .authenticate_socket(&sec1, clock.now())
            .expect("auth sec1");
        svc.disconnect_socket(auth1.socket_id);

        // No socket is open; a fresh link exchanges and MUST invalidate sec1.
        let tok2 = svc.mint_token().expect("mint tok2");
        let sec2 = svc.exchange(&tok2).expect("exchange tok2");
        assert_ne!(sec1.as_str(), sec2.as_str());

        let old_res = svc.authenticate_socket(&sec1, clock.now());
        assert_eq!(old_res, Err(AuthError::Unauthorized));

        let new_res = svc.authenticate_socket(&sec2, clock.now());
        assert!(new_res.is_ok(), "new secret must authenticate");
    }

    // traceability: F-060 - F-060-EVT-03 and F-060-UNW-06 minting new link kills unused old token and auth rejects used token
    // mutant: mint_token keeps prior unused token valid or auth accepts exchanged token
    #[test]
    fn mint_token_invalidates_unused_prior_token_and_auth_rejects_used_token() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok1 = svc.mint_token().expect("mint tok1");
        let tok2 = svc.mint_token().expect("mint tok2");
        assert_eq!(svc.exchange(&tok1), Err(ExchangeError::Unauthorized));

        let sec = svc.exchange(&tok2).expect("exchange tok2");
        // Reusing tok2 in /exchange returns 401; presenting tok2 in WS auth returns 4401.
        assert_eq!(svc.exchange(&tok2), Err(ExchangeError::Unauthorized));
        assert_eq!(
            svc.authenticate_socket(&tok2, clock.now()),
            Err(AuthError::Unauthorized)
        );
        assert!(svc.authenticate_socket(&sec, clock.now()).is_ok());
    }

    // traceability: F-060 - F-060-UNW-08 token expires after 10 min via monotonic or sleep-aware wall clock (A-10)
    // mutant: check monotonic clock only so wall-clock sleep jump leaves expired token valid
    #[test]
    fn unused_token_expires_at_ten_minutes_including_wall_clock_sleep_jump() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        // Still valid at 9m59s.
        let tok_valid = svc.mint_token().expect("mint");
        clock.advance_both(Duration::from_secs(9 * 60 + 59));
        assert!(svc.exchange(&tok_valid).is_ok());

        // Wall-clock jump of 10m00s (host slept, monotonic advanced 0 s) MUST expire and zeroize.
        let tok_sleep = svc.mint_token().expect("mint sleep token");
        clock.advance_wall_only(TOKEN_TTL);
        assert_eq!(svc.exchange(&tok_sleep), Err(ExchangeError::Unauthorized));
        let (tok_raw, _) = svc.debug_slot_bytes();
        assert_eq!(tok_raw, [0u8; 16], "expired token must be zeroized");

        // Monotonic 10m00s even if wall clock jumped backwards MUST also expire.
        let tok_ntp = svc.mint_token().expect("mint ntp token");
        clock.advance_mono_with_wall_backwards(TOKEN_TTL, Duration::from_secs(300));
        assert_eq!(svc.exchange(&tok_ntp), Err(ExchangeError::Unauthorized));
    }

    // traceability: F-060 - F-060-UNW-09 secret expires after 8 hours via wall-clock sleep jump and closes active socket with 4401 (A-10)
    // mutant: ignore wall-clock jump on 8-hour session secret expiry
    #[test]
    fn session_secret_expires_at_eight_hours_including_wall_sleep_jump() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok = svc.mint_token().expect("mint");
        let sec = svc.exchange(&tok).expect("exchange");
        clock.advance_both(Duration::from_secs(8 * 60 * 60 - 1));
        let auth = svc
            .authenticate_socket(&sec, clock.now())
            .expect("valid at 7h59m59s");
        assert_eq!(svc.check_active_socket(auth.socket_id), Ok(()));

        // Sleep jump of 1 second crosses 8h00m00s.
        clock.advance_wall_only(Duration::from_secs(1));
        assert_eq!(
            svc.check_active_socket(auth.socket_id),
            Err(WS_CLOSE_UNAUTHORIZED)
        );
        let (_, sec_raw) = svc.debug_slot_bytes();
        assert_eq!(sec_raw, [0u8; 16], "expired secret must be zeroized");
        assert_eq!(
            svc.authenticate_socket(&sec, clock.now()),
            Err(AuthError::Unauthorized)
        );
    }

    // traceability: F-060 - F-060-UNW-06 auth succeeds at exact 5 s boundary and closes 4401 past 5 s
    // mutant: omit 5 s upgrade auth deadline check
    #[test]
    fn socket_auth_after_five_second_upgrade_deadline_returns_4401() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok = svc.mint_token().expect("mint");
        let sec = svc.exchange(&tok).expect("exchange");

        let upgraded_ok = clock.now();
        clock.advance_both(AUTH_DEADLINE);
        let ok = svc
            .authenticate_socket(&sec, upgraded_ok)
            .expect("exact 5 s boundary succeeds");
        svc.disconnect_socket(ok.socket_id);

        let upgraded_late = clock.now();
        clock.advance_both(AUTH_DEADLINE + Duration::from_millis(1));
        assert_eq!(
            svc.authenticate_socket(&sec, upgraded_late),
            Err(AuthError::Unauthorized)
        );
    }

    // traceability: F-060 - F-060-UNW-10 11th failed attempt throttles 429/4429 while valid secret remains exempt (A-07)
    // mutant: M4 lock out valid session secret after 11 bad auth requests
    #[test]
    fn failed_attempt_throttle_blocks_eleventh_bad_request_but_exempts_valid_secret() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok = svc.mint_token().expect("mint");
        let sec = svc.exchange(&tok).expect("exchange");

        // 10 bad auth attempts return 4401.
        for _ in 0..MAX_FAILED_ATTEMPTS_PER_MINUTE {
            assert_eq!(
                svc.authenticate_socket("not-the-right-secret!!", clock.now()),
                Err(AuthError::Unauthorized)
            );
        }
        // 11th bad auth returns 4429, and bad /exchange returns 429.
        assert_eq!(
            svc.authenticate_socket("not-the-right-secret!!", clock.now()),
            Err(AuthError::RateLimited)
        );
        assert_eq!(
            svc.exchange("not-the-right-token!!!"),
            Err(ExchangeError::RateLimited)
        );

        // CRITICAL (A-07): presenting the currently valid secret MUST STILL SUCCEED!
        let auth = svc
            .authenticate_socket(&sec, clock.now())
            .expect("valid secret must bypass failed-attempt lockout");
        assert_eq!(svc.status().active_clients, 1);
        svc.disconnect_socket(auth.socket_id);

        // After 60 s window elapses, bad attempts return 401/4401 again (window pruned).
        clock.advance_both(FAILED_ATTEMPT_WINDOW + Duration::from_secs(1));
        assert_eq!(
            svc.authenticate_socket("not-the-right-secret!!", clock.now()),
            Err(AuthError::Unauthorized)
        );
    }

    // traceability: F-060 - F-060-UNW-38, F-060-EVT-32, F-060-EVT-33 active 409 conflict, same-secret 4000 replace, and 4002 end_session
    // mutant: allow second exchange while socket is open or return 409 on same-secret reconnect
    #[test]
    fn active_session_returns_409_reconnect_replaces_with_4000_and_end_session_closes_with_4002() {
        let clock = Arc::new(MockClock::new());
        let svc = SessionService::with_rng_and_clock(OsRandom, SharedClock(Arc::clone(&clock)));

        let tok1 = svc.mint_token().expect("mint tok1");
        let sec1 = svc.exchange(&tok1).expect("exchange tok1");
        let first = svc
            .authenticate_socket(&sec1, clock.now())
            .expect("first auth");
        assert!(first.replaced_socket.is_none());
        assert_eq!(svc.status().active_clients, 1);

        // Minting a new link while connected does not drop first session; exchanging it returns 409.
        let tok2 = svc.mint_token().expect("mint tok2");
        let err = svc.exchange(&tok2).expect_err("must refuse 409");
        assert_eq!(err, ExchangeError::SessionActive);
        assert_eq!(err.status_code(), 409);
        assert_eq!(err.response_body(), SESSION_ACTIVE_CONFLICT_MESSAGE);
        assert_eq!(svc.check_active_socket(first.socket_id), Ok(()));

        // Same-secret reconnect replaces the first socket with close code 4000 (no 409).
        let second = svc
            .authenticate_socket(&sec1, clock.now())
            .expect("same-secret reconnect succeeds");
        assert_eq!(
            second.replaced_socket,
            Some(ReplacedSocket {
                socket_id: first.socket_id,
                close_code: WS_CLOSE_REPLACED,
            })
        );
        assert_eq!(
            svc.check_active_socket(first.socket_id),
            Err(WS_CLOSE_REPLACED)
        );
        assert_eq!(svc.check_active_socket(second.socket_id), Ok(()));

        // Disconnecting the displaced socket must NOT clear the newer active socket.
        svc.disconnect_socket(first.socket_id);
        assert_eq!(svc.status().active_clients, 1);
        assert_eq!(svc.check_active_socket(second.socket_id), Ok(()));

        // End browser session closes active socket with 4002 and revokes secret.
        let ended = svc.end_session();
        assert_eq!(ended.closed_socket, Some(second.socket_id));
        assert_eq!(ended.close_code, WS_CLOSE_ENDED_BY_USER);
        assert_eq!(
            svc.check_active_socket(second.socket_id),
            Err(WS_CLOSE_ENDED_BY_USER)
        );
        assert_eq!(svc.status().active_clients, 0);
        assert_eq!(
            svc.authenticate_socket(&sec1, clock.now()),
            Err(AuthError::Unauthorized)
        );

        // Fresh link now succeeds.
        let tok3 = svc.mint_token().expect("mint tok3");
        assert!(svc.exchange(&tok3).is_ok());
    }

    // traceability: F-060 - F-060-UBI-11 and F-060-UBI-04 debug redaction, clean error bodies, and distinct CSP nonces
    // mutant: print raw token or secret in Debug output or reuse CSP nonce
    #[test]
    fn debug_output_and_error_bodies_never_leak_secrets_and_csp_nonces_differ() {
        let svc = SessionService::new();
        let tok = svc.mint_token().expect("mint");
        let dbg_with_tok = format!("{svc:?}");
        assert!(!dbg_with_tok.contains(tok.as_str()));

        let sec = svc.exchange(&tok).expect("exchange");
        let dbg_with_sec = format!("{svc:?}");
        assert!(!dbg_with_sec.contains(tok.as_str()));
        assert!(!dbg_with_sec.contains(sec.as_str()));

        for err in [
            ExchangeError::Unauthorized,
            ExchangeError::SessionActive,
            ExchangeError::RateLimited,
            ExchangeError::RandomFailure,
        ] {
            let body = err.response_body();
            assert!(!body.contains(tok.as_str()));
            assert!(!body.contains(sec.as_str()));
        }

        let n1 = svc.mint_csp_nonce().expect("nonce 1");
        let n2 = svc.mint_csp_nonce().expect("nonce 2");
        assert_ne!(n1, n2);
        assert_eq!(decode_secret(&n1).expect("16-byte nonce").len(), 16);
        assert_eq!(decode_secret(&n2).expect("16-byte nonce").len(), 16);

        let link = format_browser_link(48123, &tok);
        assert!(link.starts_with("http://127.0.0.1:48123/#t="));
        assert!(!link.contains('?'));
    }
}
