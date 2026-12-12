//! Opt-in loopback browser editing adapter for `editxr` (F-060, ADR-042, ADR-043).
//!
//! This crate owns:
//! - Ephemeral credential and session lifecycle (`session`)
//! - Embedded static client assets (`assets`)
//! - Bounded synchronous HTTP/1.1 loopback listener, security headers, and connection/fd caps (`http`)
//! - Raw-frame `tungstenite` WebSocket transport (`ws`)
//! - Collab wire protocol parser and serializer (`protocol`)
//! - Stateful collab protocol adapter, rate/reset guards, and coalesced audit trail (`adapter`)

#![forbid(unsafe_code)]

/// Collab protocol engine, rate/reset guards, coalesced audit trail, and live adapter runtime.
pub mod adapter;
/// Embedded static client assets (`index.html`, `app.js`, `app.css`).
pub mod assets;
/// Bounded synchronous HTTP/1.1 loopback listener, security guards, and connection/fd caps.
pub mod http;
/// Collab wire protocol parser, allow-list validator, and JSON serializer.
pub mod protocol;
/// Ephemeral one-time token, session secret, CSP nonce, and active-socket
/// lifecycle management (F-060, ADR-042).
pub mod session;
/// Raw-frame `tungstenite` WebSocket transport (rejects fragmentation, binary, unmasked, >1 MiB).
pub mod ws;
