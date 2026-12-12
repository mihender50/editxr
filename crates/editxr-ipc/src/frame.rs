//! Message framing (spec §19.2).
//!
//! > JSON-RPC messages SHALL use an explicit framing protocol. Recommended:
//! > 32-bit unsigned big-endian message length, followed by UTF-8 JSON payload.
//!
//! **This module does not know the payload is JSON, and that is deliberate.**
//! Framing is a property of the byte stream; parsing is a property of the
//! payload. Keeping them apart is what lets this crate carry no external
//! dependency until the read surface needs one, and it means a framing bug and
//! a parsing bug cannot be mistaken for one another in a diagnostic.
//!
//! What is checked here: the declared length against the configured bound, and
//! that the payload is valid UTF-8 — which §19.2 requires of the payload
//! regardless of what the text turns out to mean.

use core::fmt;

use crate::limits::Limits;

/// Bytes in the length prefix: a 32-bit unsigned big-endian integer.
pub const HEADER_LEN: usize = 4;

/// Why a frame could not be decoded or encoded.
///
/// Every variant carries the measured values, not a description of them: a
/// diagnostic that names a limit without naming the value that exceeded it
/// sends the reader back to the source to find out what happened.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameError {
    /// The declared payload length exceeds the configured bound.
    ///
    /// Raised from the **header alone**, before any payload byte is buffered,
    /// so an oversized frame costs four bytes rather than its declared size.
    DeclaredTooLarge {
        /// The length the header declared, in bytes.
        declared: usize,
        /// The configured bound that rejected it, in bytes.
        limit: usize,
    },
    /// An outgoing payload exceeds the configured response bound.
    ResponseTooLarge {
        /// The payload's length in bytes.
        bytes: usize,
        /// The configured bound that rejected it, in bytes.
        limit: usize,
    },
    /// The configured response bound cannot be represented by the wire header.
    ResponseLimitUnrepresentable {
        /// The caller-configured response limit, in bytes.
        limit: usize,
        /// Largest length representable by the 32-bit wire header.
        wire_max: usize,
    },
    /// The payload is not valid UTF-8.
    NotUtf8 {
        /// Offset of the first invalid byte, counted from the payload start.
        valid_up_to: usize,
        /// The payload's declared length in bytes.
        payload_len: usize,
    },
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DeclaredTooLarge { declared, limit } => write!(
                f,
                "frame header declares {declared} bytes; the limit is {limit}. \
                 No payload was admitted; close the connection before reading more"
            ),
            Self::ResponseTooLarge { bytes, limit } => write!(
                f,
                "response payload is {bytes} bytes; the limit is {limit}. \
                 Nothing was written"
            ),
            Self::ResponseLimitUnrepresentable { limit, wire_max } => write!(
                f,
                "response limit {limit} exceeds the wire maximum {wire_max}. Nothing was written"
            ),
            Self::NotUtf8 {
                valid_up_to,
                payload_len,
            } => write!(
                f,
                "frame payload of {payload_len} bytes is not valid UTF-8; \
                 first invalid byte at offset {valid_up_to}. The frame was \
                 consumed and no message is delivered"
            ),
        }
    }
}

impl std::error::Error for FrameError {}

/// Encodes one payload as a length-prefixed frame.
///
/// The payload is `&str`, so "the payload is UTF-8" is a property of the type
/// rather than a check that could be skipped.
///
/// # Errors
///
/// [`FrameError::ResponseTooLarge`] when the payload exceeds
/// [`Limits::max_response_bytes`], or [`FrameError::ResponseLimitUnrepresentable`]
/// when the configured response limit exceeds the 32-bit wire ceiling.
/// Nothing is written in either case.
pub fn encode(payload: &str, limits: Limits) -> Result<Vec<u8>, FrameError> {
    if limits.max_response_bytes > u32::MAX as usize {
        return Err(FrameError::ResponseLimitUnrepresentable {
            limit: limits.max_response_bytes,
            wire_max: u32::MAX as usize,
        });
    }
    let bytes = payload.len();
    if bytes > limits.max_response_bytes {
        return Err(FrameError::ResponseTooLarge {
            bytes,
            limit: limits.max_response_bytes,
        });
    }
    let header = checked_response_length(bytes)?.to_be_bytes();
    let mut out = Vec::with_capacity(HEADER_LEN + bytes);
    out.extend_from_slice(&header);
    out.extend_from_slice(payload.as_bytes());
    Ok(out)
}

fn checked_response_length(bytes: usize) -> Result<u32, FrameError> {
    u32::try_from(bytes).map_err(|_| FrameError::ResponseTooLarge {
        bytes,
        limit: u32::MAX as usize,
    })
}

/// Incremental decoder for caller-owned byte slices.
///
/// It admits only enough bytes to complete one frame. The header is checked
/// before any payload byte enters the buffer, and the buffer never contains
/// more than `max_request_bytes + HEADER_LEN` bytes (INV-011). An oversized
/// header makes the decoder terminal until a new decoder is constructed.
#[derive(Debug)]
pub struct Decoder {
    limits: Limits,
    buffer: Vec<u8>,
    terminal_error: Option<FrameError>,
}

impl Decoder {
    /// A decoder holding no bytes.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            buffer: Vec::new(),
            terminal_error: None,
        }
    }

    /// Bytes currently buffered and not yet formed into a frame.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// The largest number of bytes this decoder buffers for one frame.
    pub fn buffer_ceiling(&self) -> usize {
        self.limits.max_request_bytes.saturating_add(HEADER_LEN)
    }

    /// Consumes at most one frame from `input`, advancing the borrowed slice.
    ///
    /// `Ok(None)` means more bytes are needed. If a slice contains several
    /// frames, call again with the remaining slice; no following frame is
    /// copied before the current one has been decoded. A rejected oversized
    /// header leaves its payload in the caller's slice and makes this decoder
    /// terminal, so those bytes can never be mistaken for a new header.
    ///
    /// # Errors
    ///
    /// [`FrameError::DeclaredTooLarge`] when the header exceeds the request
    /// limit. No payload byte is admitted; the caller must close the connection.
    /// [`FrameError::NotUtf8`] when a complete payload is not UTF-8. That frame
    /// is consumed and later bytes remain available in `input`.
    pub fn next_frame(&mut self, input: &mut &[u8]) -> Result<Option<String>, FrameError> {
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }

        if self.buffer.len() < HEADER_LEN {
            let count = (HEADER_LEN - self.buffer.len()).min(input.len());
            self.buffer.extend_from_slice(&input[..count]);
            *input = &input[count..];
            if self.buffer.len() < HEADER_LEN {
                return Ok(None);
            }
        }

        let mut header = [0_u8; HEADER_LEN];
        header.copy_from_slice(&self.buffer[..HEADER_LEN]);
        let declared = u32::from_be_bytes(header) as usize;
        if declared > self.limits.max_request_bytes {
            let error = FrameError::DeclaredTooLarge {
                declared,
                limit: self.limits.max_request_bytes,
            };
            self.buffer.clear();
            self.terminal_error = Some(error.clone());
            return Err(error);
        }

        let total = HEADER_LEN + declared;
        let count = (total - self.buffer.len()).min(input.len());
        self.buffer.extend_from_slice(&input[..count]);
        *input = &input[count..];
        if self.buffer.len() < total {
            return Ok(None);
        }

        match std::str::from_utf8(&self.buffer[HEADER_LEN..]) {
            Ok(text) => {
                let decoded = text.to_owned();
                self.buffer.clear();
                Ok(Some(decoded))
            }
            Err(error) => {
                let failure = FrameError::NotUtf8 {
                    valid_up_to: error.valid_up_to(),
                    payload_len: declared,
                };
                self.buffer.clear();
                Err(failure)
            }
        }
    }
}

#[cfg(test)]
#[path = "frame_response_wire_limit_tests.rs"]
mod response_wire_limit_tests;
