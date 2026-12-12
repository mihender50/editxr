//! Transport abstraction (spec §19A.7).
//!
//! The spec fixes the shape:
//!
//! ```text
//! trait McpTransport {
//!     fn start(&mut self, handler: McpHandler) -> Result<()>;
//!     fn shutdown(&mut self) -> Result<()>;
//! }
//! ```
//!
//! Two deviations from that sketch, both declared rather than silent:
//!
//! 1. **The trait is generic over the handler** (`McpTransport<H>`). The sketch
//!    passes `McpHandler` by value as though it were a concrete type; in Rust it
//!    is a trait, and a generic parameter renders it with no allocation and no
//!    dynamic dispatch. A boxed `dyn` form can be added later without changing
//!    any caller.
//! 2. **`McpHandler`'s own signature is not specified anywhere in §19A** and is
//!    this implementation's choice. It is deliberately narrow — bytes in, bytes
//!    out — so that the editor capability surface (§19A.10's
//!    `EditorControlService`) lands *behind* it in the read-surface unit rather
//!    than being guessed at here.
//!
//! **No network transport exists in this crate.** §19A.7 says remote transport
//! "SHALL be disabled by default" and that any network-capable transport needs
//! a separate ADR and threat-model extension. The strongest available form of
//! "disabled" is that the capability is absent rather than switched off, so
//! there is no flag to misconfigure and no code path to audit.
//!
//! §19A.7 requires transport lifecycle not to own editor state. This
//! scaffold stores `Option<H>`, and a concrete `H` could own such state;
//! the generic bound does not prohibit it. Concrete handlers must satisfy
//! that requirement when editor integration is wired.

use core::fmt;

use crate::frame::{self, Decoder, FrameError};
use crate::limits::Limits;
use crate::ndjson::{self, LineDecoder, NdjsonError};

/// What a transport hands a request to, and takes a response from.
///
/// Decoded text in, optional response text out. A handler returning `None` is the JSON-RPC notification
/// case — a message that is answered with silence rather than with an empty
/// reply — which is why the return is an `Option` and not an empty `String`.
pub trait McpHandler {
    /// Handles one decoded request payload, optionally producing one response.
    fn handle(&mut self, request: &str) -> Option<String>;
}

/// Why a transport operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransportError {
    /// `start` was called on a transport that is already running.
    AlreadyStarted,
    /// An operation needing a running transport was called before `start`.
    NotStarted {
        /// The operation that was attempted.
        operation: &'static str,
    },
    /// A frame could not be decoded or encoded.
    Frame(FrameError),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyStarted => f.write_str(
                "transport is already started; it was not restarted and the running \
                 transport is untouched",
            ),
            Self::NotStarted { operation } => write!(
                f,
                "transport is not started, so `{operation}` did nothing; call `start` first"
            ),
            Self::Frame(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Frame(e) => Some(e),
            _ => None,
        }
    }
}

impl From<FrameError> for TransportError {
    fn from(e: FrameError) -> Self {
        Self::Frame(e)
    }
}

/// The transport abstraction §19A.7 requires.
pub trait McpTransport<H: McpHandler> {
    /// Starts the transport and gives it the handler that will answer requests.
    ///
    /// # Errors
    ///
    /// [`TransportError::AlreadyStarted`] if a handler is already installed.
    /// The running transport is left untouched.
    fn start(&mut self, handler: H) -> Result<(), TransportError>;

    /// Stops the transport and releases its resources.
    ///
    /// # Errors
    ///
    /// [`TransportError::NotStarted`] if the transport was never started.
    fn shutdown(&mut self) -> Result<(), TransportError>;
}

/// A local, in-process transport driven by byte chunks.
///
/// It performs **no IO**. Bytes are fed in and response frames come out, which
/// is the same reason `editxr-testkit`'s golden harness takes a frame value
/// rather than a terminal: a transport that requires a socket can only be
/// tested by having a socket, and every conformance test then carries an
/// operating system in its fixture.
///
/// The socket, pipe or stdio loop that supplies these bytes is the caller's,
/// and it is where the process-level concerns of §19A.7 belong.
#[derive(Debug)]
pub struct LocalTransport<H: McpHandler> {
    limits: Limits,
    decoder: Decoder,
    handler: Option<H>,
    fatal_error: Option<FrameError>,
}

impl<H: McpHandler> LocalTransport<H> {
    /// A transport that is not yet started.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            decoder: Decoder::new(limits),
            handler: None,
            fatal_error: None,
        }
    }

    /// Whether `start` has been called and `shutdown` has not.
    pub fn is_running(&self) -> bool {
        self.handler.is_some()
    }

    /// Feeds bytes from the peer and returns whatever response frames they
    /// produced, already encoded.
    ///
    /// A chunk may contain no complete frame, exactly one, or several; the
    /// return is a `Vec` for that reason rather than for batching.
    ///
    /// # Errors
    ///
    /// [`TransportError::NotStarted`] if called before `start`.
    /// [`TransportError::Frame`] for a malformed or oversized frame. Frames
    /// decoded before the offending one have already been handled, and their
    /// responses are lost with the error — which is why the caller's contract
    /// on error is to close the connection rather than to continue reading.
    /// The first frame error is retained: later feeds return it without consuming
    /// input or calling the handler until explicit shutdown and start.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, TransportError> {
        let Some(handler) = self.handler.as_mut() else {
            return Err(TransportError::NotStarted { operation: "feed" });
        };
        if let Some(error) = &self.fatal_error {
            return Err(TransportError::Frame(error.clone()));
        }
        let result: Result<_, TransportError> = (|| {
            let mut input = bytes;
            let mut out = Vec::new();
            while let Some(request) = self.decoder.next_frame(&mut input)? {
                if let Some(reply) = handler.handle(&request) {
                    out.push(frame::encode(&reply, self.limits)?);
                }
            }
            Ok(out)
        })();
        if let Err(TransportError::Frame(error)) = &result {
            self.fatal_error = Some(error.clone());
        }
        result
    }

    /// Bytes buffered by the decoder and not yet formed into a frame.
    pub fn buffered(&self) -> usize {
        self.decoder.buffered()
    }
}

impl<H: McpHandler> McpTransport<H> for LocalTransport<H> {
    fn start(&mut self, handler: H) -> Result<(), TransportError> {
        if self.handler.is_some() {
            return Err(TransportError::AlreadyStarted);
        }
        self.handler = Some(handler);
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), TransportError> {
        if self.handler.is_none() {
            return Err(TransportError::NotStarted {
                operation: "shutdown",
            });
        }
        self.handler = None;
        self.decoder = Decoder::new(self.limits);
        self.fatal_error = None;
        Ok(())
    }
}

/// Why an NDJSON stdio transport operation failed (ADR-044, #1265).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum StdioTransportError {
    /// `start` was called on a transport that is already running.
    AlreadyStarted,
    /// An operation needing a running transport was called before `start`.
    NotStarted {
        /// The operation that was attempted.
        operation: &'static str,
    },
    /// An NDJSON line could not be decoded or encoded.
    Ndjson(NdjsonError),
}

impl fmt::Display for StdioTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyStarted => f.write_str(
                "stdio transport is already started; it was not restarted and the running \
                 transport is untouched",
            ),
            Self::NotStarted { operation } => write!(
                f,
                "stdio transport is not started, so `{operation}` did nothing; call `start` first"
            ),
            Self::Ndjson(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for StdioTransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Ndjson(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NdjsonError> for StdioTransportError {
    fn from(e: NdjsonError) -> Self {
        Self::Ndjson(e)
    }
}

/// An in-process newline-delimited JSON-RPC 2.0 transport for MCP stdio routes (ADR-044, #1265).
///
/// Mirrors [`LocalTransport`] with zero IO, using [`LineDecoder`] and [`ndjson::encode_line`]
/// instead of 4-byte length-prefixed framing. Local Unix-domain socket IPC continues to use
/// [`LocalTransport`].
#[derive(Debug)]
pub struct StdioTransport<H: McpHandler> {
    limits: Limits,
    decoder: LineDecoder,
    handler: Option<H>,
    fatal_error: Option<NdjsonError>,
}

impl<H: McpHandler> StdioTransport<H> {
    /// A stdio transport that is not yet started.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            decoder: LineDecoder::new(limits),
            handler: None,
            fatal_error: None,
        }
    }

    /// Whether `start` has been called and `shutdown` has not.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.handler.is_some()
    }

    /// Feeds bytes from `stdin` and returns any encoded `<compact-json>\n` responses.
    ///
    /// Notifications (where the handler returns `None`) and empty lines emit zero bytes.
    /// The first NDJSON error is latched as terminal: later feeds return it without consuming
    /// input or invoking the handler until explicit `shutdown` and `start`.
    ///
    /// # Errors
    ///
    /// Returns [`StdioTransportError::NotStarted`] if called before `start`, or
    /// [`StdioTransportError::Ndjson`] on oversized/non-UTF-8 input or invalid/oversized output.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, StdioTransportError> {
        let Some(handler) = self.handler.as_mut() else {
            return Err(StdioTransportError::NotStarted { operation: "feed" });
        };
        if let Some(error) = &self.fatal_error {
            return Err(StdioTransportError::Ndjson(error.clone()));
        }
        let result: Result<_, StdioTransportError> = (|| {
            let mut input = bytes;
            let mut out = Vec::new();
            while let Some(request) = self.decoder.next_line(&mut input)? {
                if let Some(reply) = handler.handle(&request) {
                    out.push(ndjson::encode_line(&reply, self.limits)?);
                }
            }
            Ok(out)
        })();
        if let Err(StdioTransportError::Ndjson(error)) = &result {
            self.fatal_error = Some(error.clone());
        }
        result
    }

    /// Verifies that no unterminated trailing bytes remain buffered when `stdin` reaches EOF.
    ///
    /// # Errors
    ///
    /// Returns [`StdioTransportError::NotStarted`] if called before `start`, or
    /// [`StdioTransportError::Ndjson`] if a fatal error was latched or non-empty bytes lack `\n`.
    pub fn finish_input(&mut self) -> Result<(), StdioTransportError> {
        if self.handler.is_none() {
            return Err(StdioTransportError::NotStarted {
                operation: "finish_input",
            });
        }
        if let Some(error) = &self.fatal_error {
            return Err(StdioTransportError::Ndjson(error.clone()));
        }
        if let Err(error) = self.decoder.finish_eof() {
            self.fatal_error = Some(error.clone());
            return Err(StdioTransportError::Ndjson(error));
        }
        Ok(())
    }

    /// Bytes currently buffered by the decoder and not yet formed into a line.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.decoder.buffered()
    }
}

impl<H: McpHandler> McpTransport<H> for StdioTransport<H> {
    fn start(&mut self, handler: H) -> Result<(), TransportError> {
        if self.handler.is_some() {
            return Err(TransportError::AlreadyStarted);
        }
        self.handler = Some(handler);
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), TransportError> {
        if self.handler.is_none() {
            return Err(TransportError::NotStarted {
                operation: "shutdown",
            });
        }
        self.handler = None;
        self.decoder = LineDecoder::new(self.limits);
        self.fatal_error = None;
        Ok(())
    }
}
