//! Raw-frame `tungstenite` WebSocket transport for `editxr-web` (`F-060`, `A-22`).
//!
//! Operates directly on [`tungstenite::protocol::frame::FrameSocket`] so
//! fragmented (`!is_final` or continuation), binary, unmasked, or `> 1 MiB`
//! client frames are rejected immediately with close codes `1002` or `1009`
//! before any message reassembly occurs.

use std::io;
use std::net::{Shutdown, TcpStream};
use std::time::{Duration, Instant};

use tungstenite::protocol::frame::coding::{CloseCode, Control, Data, OpCode};
use tungstenite::protocol::frame::{CloseFrame, Frame, FrameSocket, Utf8Bytes};
use tungstenite::protocol::WebSocketConfig;

use crate::session::AUTH_DEADLINE;

/// Maximum incoming WebSocket client frame payload (1 MiB, `F-060-UNW-18`).
pub const MAX_CLIENT_FRAME_BYTES: usize = 1_048_576;

/// Maximum outgoing server message size / write buffer cap (4 MiB, `F-060-UNW-44`).
pub const MAX_SERVER_MESSAGE_BYTES: usize = 4 * 1_048_576;

/// Maximum payload length for WebSocket control frames per RFC 6455 §5.5.
const MAX_CONTROL_FRAME_BYTES: usize = 125;

/// Default WebSocket keepalive ping interval (`20 s`, `F-060-UNW-21`).
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(20);

/// Default WebSocket pong wait deadline (`10 s`, `F-060-UNW-21`).
pub const DEFAULT_PONG_TIMEOUT: Duration = Duration::from_secs(10);

/// Default socket write timeout (`5 s`, `F-060-UNW-44`).
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// WebSocket close code for protocol violations (unmasked, binary, fragmented frames).
pub const WS_CLOSE_PROTOCOL_ERROR: u16 = 1002;

/// WebSocket close code for invalid UTF-8 text payload.
pub const WS_CLOSE_INVALID_UTF8: u16 = 1007;

/// WebSocket close code for slow client write timeout or dead pong timeout.
pub const WS_CLOSE_POLICY_VIOLATION: u16 = 1008;

/// WebSocket close code for frame payload header exceeding 1 MiB.
pub const WS_CLOSE_MESSAGE_TOO_BIG: u16 = 1009;

/// Configurable transport limits and keepalive intervals for [`RawWebSocket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsConfig {
    /// Maximum incoming client frame payload in bytes (default 1 MiB).
    pub max_client_frame_bytes: usize,
    /// Maximum outgoing server message size in bytes (default 4 MiB).
    pub max_server_message_bytes: usize,
    /// Interval between server ping frames (default 20 s).
    pub ping_interval: Duration,
    /// Maximum wait for a pong reply after a ping is sent (default 10 s).
    pub pong_timeout: Duration,
    /// Maximum wait for a socket write before closing `1008` (default 5 s).
    pub write_timeout: Duration,
    /// Maximum wait after upgrade for a valid `auth` message (default 5 s).
    pub auth_deadline: Duration,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_client_frame_bytes: MAX_CLIENT_FRAME_BYTES,
            max_server_message_bytes: MAX_SERVER_MESSAGE_BYTES,
            ping_interval: DEFAULT_PING_INTERVAL,
            pong_timeout: DEFAULT_PONG_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            auth_deadline: AUTH_DEADLINE,
        }
    }
}

/// Returns the explicit `tungstenite` [`WebSocketConfig`] matching F-060 limits (`A-22`).
pub fn tungstenite_websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_CLIENT_FRAME_BYTES))
        .max_frame_size(Some(MAX_CLIENT_FRAME_BYTES))
        .max_write_buffer_size(MAX_SERVER_MESSAGE_BYTES)
        .accept_unmasked_frames(false)
}

/// Incoming event from [`RawWebSocket::read_next_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    /// A valid final masked UTF-8 text frame.
    Text(String),
    /// A masked ping frame (already answered with a pong).
    ControlPing,
    /// A masked pong frame (already cleared pending keepalive wait).
    ControlPong,
    /// Poll window elapsed with no incoming frame; caller may check timers/feed.
    Idle,
    /// Peer closed the connection cleanly or sent a Close frame.
    Closed(Option<u16>),
}

/// Terminal transport error closing the WebSocket connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsCloseError {
    /// Client frame header announced payload `> max_client_frame_bytes` (`1009`).
    FrameTooLarge,
    /// Client sent unmasked, binary, fragmented, reserved-bit, or invalid control frame (`1002`).
    ProtocolViolation(&'static str),
    /// Client sent non-UTF-8 bytes in a text frame (`1007`).
    InvalidUtf8,
    /// Client failed to reply to ping within `pong_timeout` (`1008`).
    PongTimeout,
    /// Outbound write blocked longer than `write_timeout` or exceeded 4 MiB (`1008`).
    SlowClient,
    /// Underlying socket I/O failure.
    Io(String),
}

impl WsCloseError {
    /// Returns the WebSocket close code corresponding to this error.
    pub const fn close_code(&self) -> u16 {
        match self {
            Self::FrameTooLarge => WS_CLOSE_MESSAGE_TOO_BIG,
            Self::ProtocolViolation(_) => WS_CLOSE_PROTOCOL_ERROR,
            Self::InvalidUtf8 => WS_CLOSE_INVALID_UTF8,
            Self::PongTimeout | Self::SlowClient => WS_CLOSE_POLICY_VIOLATION,
            Self::Io(_) => 1006,
        }
    }
}

/// Raw-frame server WebSocket over a `TcpStream`.
pub struct RawWebSocket {
    socket: FrameSocket<TcpStream>,
    config: WsConfig,
    last_ping_sent: Instant,
    awaiting_pong_since: Option<Instant>,
}

impl RawWebSocket {
    /// Wraps an already-upgraded `TcpStream` and any trailing bytes read after the HTTP header block.
    pub fn from_upgraded(stream: TcpStream, leftover: Vec<u8>, config: WsConfig) -> Self {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_write_timeout(Some(config.write_timeout));
        let socket = if leftover.is_empty() {
            FrameSocket::new(stream)
        } else {
            FrameSocket::from_partially_read(stream, leftover)
        };
        Self {
            socket,
            config,
            last_ping_sent: Instant::now(),
            awaiting_pong_since: None,
        }
    }

    /// Reads the next raw frame or fires keepalive ping/pong timers within `poll_timeout`.
    ///
    /// # Errors
    /// Returns [`WsCloseError`] after attempting a best-effort close frame.
    pub fn read_next_event(&mut self, poll_timeout: Duration) -> Result<WsEvent, WsCloseError> {
        let now = Instant::now();
        if let Some(sent_at) = self.awaiting_pong_since {
            if now.saturating_duration_since(sent_at) >= self.config.pong_timeout {
                self.send_close(WS_CLOSE_POLICY_VIOLATION, "pong timeout");
                return Err(WsCloseError::PongTimeout);
            }
        } else if now.saturating_duration_since(self.last_ping_sent) >= self.config.ping_interval {
            self.send_frame_bounded(Frame::ping(Vec::new()))?;
            self.last_ping_sent = now;
            self.awaiting_pong_since = Some(now);
        }

        let next_deadline_in = if let Some(sent_at) = self.awaiting_pong_since {
            self.config
                .pong_timeout
                .saturating_sub(now.saturating_duration_since(sent_at))
        } else {
            self.config
                .ping_interval
                .saturating_sub(now.saturating_duration_since(self.last_ping_sent))
        };
        let effective_timeout = poll_timeout
            .min(next_deadline_in)
            .max(Duration::from_millis(1));
        let _ = self
            .socket
            .get_ref()
            .set_read_timeout(Some(effective_timeout));

        match self.socket.read(Some(self.config.max_client_frame_bytes)) {
            Ok(Some(frame)) => self.handle_raw_frame(frame),
            Ok(None) => Ok(WsEvent::Closed(None)),
            Err(tungstenite::Error::Capacity(_)) => {
                self.send_close(WS_CLOSE_MESSAGE_TOO_BIG, "frame too large");
                Err(WsCloseError::FrameTooLarge)
            }
            Err(tungstenite::Error::Io(ref err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(WsEvent::Idle)
            }
            Err(tungstenite::Error::Protocol(_)) => {
                self.send_close(WS_CLOSE_PROTOCOL_ERROR, "protocol error");
                Err(WsCloseError::ProtocolViolation("malformed frame"))
            }
            Err(err) => Err(WsCloseError::Io(err.to_string())),
        }
    }

    fn handle_raw_frame(&mut self, frame: Frame) -> Result<WsEvent, WsCloseError> {
        let header = frame.header().clone();
        if header.rsv1 || header.rsv2 || header.rsv3 {
            self.send_close(WS_CLOSE_PROTOCOL_ERROR, "reserved bits unsupported");
            return Err(WsCloseError::ProtocolViolation("reserved bits"));
        }
        let Some(mask) = header.mask else {
            self.send_close(WS_CLOSE_PROTOCOL_ERROR, "unmasked frame");
            return Err(WsCloseError::ProtocolViolation("unmasked frame"));
        };
        if !header.is_final || matches!(header.opcode, OpCode::Data(Data::Continue)) {
            self.send_close(WS_CLOSE_PROTOCOL_ERROR, "fragmented frame rejected");
            return Err(WsCloseError::ProtocolViolation("fragmented frame"));
        }

        let mut payload = frame.into_payload().to_vec();
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[idx & 3];
        }

        match header.opcode {
            OpCode::Data(Data::Text) => {
                if let Ok(text) = String::from_utf8(payload) {
                    Ok(WsEvent::Text(text))
                } else {
                    self.send_close(WS_CLOSE_INVALID_UTF8, "invalid utf-8");
                    Err(WsCloseError::InvalidUtf8)
                }
            }
            OpCode::Data(Data::Binary) => {
                self.send_close(WS_CLOSE_PROTOCOL_ERROR, "binary frame rejected");
                Err(WsCloseError::ProtocolViolation("binary frame"))
            }
            OpCode::Data(Data::Reserved(_)) | OpCode::Control(Control::Reserved(_)) => {
                self.send_close(WS_CLOSE_PROTOCOL_ERROR, "reserved opcode");
                Err(WsCloseError::ProtocolViolation("reserved opcode"))
            }
            OpCode::Control(Control::Ping) => {
                if payload.len() > MAX_CONTROL_FRAME_BYTES {
                    self.send_close(WS_CLOSE_PROTOCOL_ERROR, "control frame too large");
                    return Err(WsCloseError::ProtocolViolation("control frame too large"));
                }
                self.send_frame_bounded(Frame::pong(payload))?;
                Ok(WsEvent::ControlPing)
            }
            OpCode::Control(Control::Pong) => {
                if payload.len() > MAX_CONTROL_FRAME_BYTES {
                    self.send_close(WS_CLOSE_PROTOCOL_ERROR, "control frame too large");
                    return Err(WsCloseError::ProtocolViolation("control frame too large"));
                }
                self.awaiting_pong_since = None;
                Ok(WsEvent::ControlPong)
            }
            OpCode::Control(Control::Close) => {
                if payload.len() > MAX_CONTROL_FRAME_BYTES || payload.len() == 1 {
                    self.send_close(WS_CLOSE_PROTOCOL_ERROR, "invalid close frame");
                    return Err(WsCloseError::ProtocolViolation("invalid close frame"));
                }
                let peer_code = if payload.len() >= 2 {
                    Some(u16::from_be_bytes([payload[0], payload[1]]))
                } else {
                    None
                };
                self.send_close(peer_code.unwrap_or(1000), "");
                Ok(WsEvent::Closed(peer_code))
            }
            OpCode::Data(Data::Continue) => unreachable!("handled above"),
        }
    }

    fn send_frame_bounded(&mut self, frame: Frame) -> Result<(), WsCloseError> {
        let _ = self
            .socket
            .get_ref()
            .set_write_timeout(Some(self.config.write_timeout));
        match self.socket.send(frame) {
            Ok(()) => Ok(()),
            Err(tungstenite::Error::Io(ref err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                self.send_close(WS_CLOSE_POLICY_VIOLATION, "slow client");
                Err(WsCloseError::SlowClient)
            }
            Err(tungstenite::Error::WriteBufferFull(_)) => {
                self.send_close(WS_CLOSE_POLICY_VIOLATION, "slow client");
                Err(WsCloseError::SlowClient)
            }
            Err(err) => Err(WsCloseError::Io(err.to_string())),
        }
    }

    /// Sends one final unmasked server text frame bounded by `max_server_message_bytes` and `write_timeout`.
    ///
    /// # Errors
    /// Returns [`WsCloseError::SlowClient`] or [`WsCloseError::Io`] on timeout or failure.
    pub fn send_text(&mut self, text: &str) -> Result<(), WsCloseError> {
        if text.len() > self.config.max_server_message_bytes {
            self.send_close(WS_CLOSE_POLICY_VIOLATION, "slow client");
            return Err(WsCloseError::SlowClient);
        }
        let frame = Frame::message(text.as_bytes().to_vec(), OpCode::Data(Data::Text), true);
        self.send_frame_bounded(frame)
    }

    /// Sends a WebSocket Close frame with `code` and static `reason`, then shuts down the stream.
    pub fn send_close(&mut self, code: u16, reason: &'static str) {
        let _ = self
            .socket
            .get_ref()
            .set_write_timeout(Some(Duration::from_millis(500)));
        let close = CloseFrame {
            code: CloseCode::from(code),
            reason: Utf8Bytes::from_static(reason),
        };
        let _ = self.socket.send(Frame::close(Some(close)));
        let _ = self.socket.get_ref().shutdown(Shutdown::Both);
    }

    /// Returns the peer socket address if available.
    ///
    /// # Errors
    /// Returns [`io::Error`] if querying the peer address fails.
    pub fn peer_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.socket.get_ref().peer_addr()
    }
}
