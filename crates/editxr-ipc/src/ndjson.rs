//! Newline-delimited UTF-8 JSON-RPC 2.0 framing for MCP stdio routes (ADR-044, #1265).
//!
//! External MCP stdio routes (`editxr integrations claude mcp`, `editxr integrations copilot mcp`)
//! delimit messages with `\n` (`0x0A`), stripping one optional preceding `\r` (`0x0D`) on input
//! and writing compact single-line UTF-8 JSON terminated by `\n` on output.
//!
//! Local Unix-domain socket IPC (`listener.rs`, `session.rs`, F-018, A2A F-022) continues to use
//! the 4-byte unsigned big-endian framing in [`crate::frame`].
//!
//! Every inbound line is bounded before unbounded allocation (`INV-011`): a payload of
//! `N <= Limits::max_request_bytes` bytes succeeds, while arrival of byte `N + 1` before `\n`
//! immediately clears the buffer, latches a terminal [`NdjsonError::LineTooLong`], and refuses
//! all subsequent bytes.

use core::fmt;

use crate::limits::Limits;

/// Why an NDJSON stdio message could not be decoded or encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum NdjsonError {
    /// An inbound line exceeded [`Limits::max_request_bytes`] before `\n` arrived.
    LineTooLong {
        /// Byte count at which the bound was breached (`limit + 1`).
        observed: usize,
        /// Configured maximum request payload length in bytes.
        limit: usize,
    },
    /// An outbound payload exceeded [`Limits::max_response_bytes`].
    ResponseTooLarge {
        /// Payload length in bytes.
        bytes: usize,
        /// Configured maximum response payload length in bytes.
        limit: usize,
    },
    /// An outbound payload contained a raw `\n` or `\r` byte, which would corrupt NDJSON framing.
    EmbeddedNewline {
        /// Byte offset of the first raw `\n` or `\r` byte.
        offset: usize,
    },
    /// An inbound line was not valid UTF-8.
    NotUtf8 {
        /// Offset of the first invalid byte from the start of the line.
        valid_up_to: usize,
        /// Total length of the invalid line in bytes.
        line_len: usize,
    },
    /// `stdin` reached EOF with non-empty bytes still buffered without a terminating `\n`.
    UnterminatedLine {
        /// Number of non-empty trailing bytes buffered at EOF.
        buffered: usize,
    },
}

impl fmt::Display for NdjsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLong { observed, limit } => write!(
                f,
                "NDJSON line reached {observed} bytes without newline; the limit is {limit}. \
                 Buffer cleared; close the stream before reading more"
            ),
            Self::ResponseTooLarge { bytes, limit } => write!(
                f,
                "NDJSON response payload is {bytes} bytes; the limit is {limit}. Nothing was written"
            ),
            Self::EmbeddedNewline { offset } => write!(
                f,
                "NDJSON response payload contains a raw newline byte at offset {offset}. \
                 Nothing was written"
            ),
            Self::NotUtf8 {
                valid_up_to,
                line_len,
            } => write!(
                f,
                "NDJSON line of {line_len} bytes is not valid UTF-8; first invalid byte at offset \
                 {valid_up_to}. The stream is terminated"
            ),
            Self::UnterminatedLine { buffered } => write!(
                f,
                "NDJSON stream ended at EOF with {buffered} unterminated trailing bytes"
            ),
        }
    }
}

impl std::error::Error for NdjsonError {}

/// Encodes one compact single-line UTF-8 JSON-RPC payload as `<payload>\n`.
///
/// Rejects payloads larger than [`Limits::max_response_bytes`] and any payload containing a raw
/// `\n` (`0x0A`) or `\r` (`0x0D`) byte so outbound NDJSON framing can never be split or forged.
///
/// # Errors
///
/// Returns [`NdjsonError::ResponseTooLarge`] or [`NdjsonError::EmbeddedNewline`] without writing.
pub fn encode_line(payload: &str, limits: Limits) -> Result<Vec<u8>, NdjsonError> {
    let raw = payload.as_bytes();
    if raw.len() > limits.max_response_bytes {
        return Err(NdjsonError::ResponseTooLarge {
            bytes: raw.len(),
            limit: limits.max_response_bytes,
        });
    }
    if let Some(offset) = raw.iter().position(|&b| b == b'\n' || b == b'\r') {
        return Err(NdjsonError::EmbeddedNewline { offset });
    }
    let mut out = Vec::with_capacity(raw.len() + 1);
    out.extend_from_slice(raw);
    out.push(b'\n');
    Ok(out)
}

/// Incremental pre-allocation-bounded NDJSON line decoder (`INV-011`).
///
/// Admits at most `Limits::max_request_bytes` payload bytes per line (excluding the terminating
/// `\n` or `\r\n`), skips empty lines, validates UTF-8, and latches any terminal framing error.
#[derive(Debug)]
pub struct LineDecoder {
    limits: Limits,
    buffer: Vec<u8>,
    pending_cr: bool,
    terminal_error: Option<NdjsonError>,
}

impl LineDecoder {
    /// Creates an empty decoder with the given byte bounds.
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            buffer: Vec::new(),
            pending_cr: false,
            terminal_error: None,
        }
    }

    /// Bytes currently buffered and not yet terminated by `\n`.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buffer.len() + usize::from(self.pending_cr)
    }

    /// Maximum payload bytes this decoder will ever buffer for one line.
    #[must_use]
    pub fn buffer_ceiling(&self) -> usize {
        self.limits.max_request_bytes
    }

    /// Advances `input` until the next non-empty `\n`-terminated UTF-8 line is decoded, or until
    /// `input` is exhausted.
    ///
    /// Empty lines (`\n` or `\r\n`) are skipped silently. A single `\r` immediately preceding `\n`
    /// is stripped and does not count against `max_request_bytes`, even when `\r` and `\n` arrive
    /// in separate chunks.
    ///
    /// # Errors
    ///
    /// Returns [`NdjsonError::LineTooLong`] as soon as payload byte `max_request_bytes + 1` arrives
    /// without `\n`, or [`NdjsonError::NotUtf8`] if a completed line is not valid UTF-8. Errors
    /// are terminal and latched for all subsequent calls.
    pub fn next_line(&mut self, input: &mut &[u8]) -> Result<Option<String>, NdjsonError> {
        if let Some(err) = &self.terminal_error {
            return Err(err.clone());
        }

        while !input.is_empty() {
            if self.pending_cr {
                if input[0] == b'\n' {
                    *input = &input[1..];
                    self.pending_cr = false;
                    if let Some(line) = self.take_nonempty_line()? {
                        return Ok(Some(line));
                    }
                    continue;
                }
                // Previous CR was not followed by LF: it counts as a literal payload byte.
                if self.buffer.len() >= self.limits.max_request_bytes {
                    return Err(self.latch_too_long());
                }
                self.buffer.push(b'\r');
                self.pending_cr = false;
            }

            let remaining = self.limits.max_request_bytes - self.buffer.len();
            let scan_len = input.len().min(remaining.saturating_add(1));
            let scan = &input[..scan_len];

            if let Some(pos) = scan.iter().position(|&b| b == b'\n' || b == b'\r') {
                // `pos <= remaining`, so `buffer.len() + pos <= max_request_bytes`.
                let delim = scan[pos];
                self.buffer.extend_from_slice(&scan[..pos]);
                *input = &input[pos + 1..];
                if delim == b'\r' {
                    self.pending_cr = true;
                } else if let Some(line) = self.take_nonempty_line()? {
                    return Ok(Some(line));
                }
            } else if input.len() > remaining {
                // Byte `max_request_bytes + 1` arrived before any CR/LF: fail closed pre-allocation.
                return Err(self.latch_too_long());
            } else {
                self.buffer.extend_from_slice(input);
                *input = &[];
            }
        }

        Ok(None)
    }

    /// Finalizes the stream at `stdin` EOF.
    ///
    /// Returns `Ok(())` only if no error is latched and no unterminated bytes remain buffered.
    ///
    /// # Errors
    ///
    /// Returns any latched [`NdjsonError`], or latches and returns
    /// [`NdjsonError::UnterminatedLine`] if non-empty trailing bytes lacked a `\n` terminator.
    pub fn finish_eof(&mut self) -> Result<(), NdjsonError> {
        if let Some(err) = &self.terminal_error {
            return Err(err.clone());
        }
        let buffered = self.buffered();
        if buffered > 0 {
            self.buffer.clear();
            self.pending_cr = false;
            let err = NdjsonError::UnterminatedLine { buffered };
            self.terminal_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    fn latch_too_long(&mut self) -> NdjsonError {
        let limit = self.limits.max_request_bytes;
        self.buffer.clear();
        self.pending_cr = false;
        let err = NdjsonError::LineTooLong {
            observed: limit.saturating_add(1),
            limit,
        };
        self.terminal_error = Some(err.clone());
        err
    }

    fn take_nonempty_line(&mut self) -> Result<Option<String>, NdjsonError> {
        if self.buffer.is_empty() {
            return Ok(None);
        }
        let raw = core::mem::take(&mut self.buffer);
        match String::from_utf8(raw) {
            Ok(line) => Ok(Some(line)),
            Err(err) => {
                let valid_up_to = err.utf8_error().valid_up_to();
                let line_len = err.into_bytes().len();
                let frame_err = NdjsonError::NotUtf8 {
                    valid_up_to,
                    line_len,
                };
                self.terminal_error = Some(frame_err.clone());
                Err(frame_err)
            }
        }
    }
}
