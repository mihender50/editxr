# WebSocket outbound byte cap

Implementation reference checked at base `81efe3adb38e1f958db346b882cdd03359f199ef`.
This describes the raw WebSocket transport, separately from NDJSON line limits.

## Direction and defaults
[`WsConfig` and its defaults](../../crates/editxr-web/src/ws.rs#L48)
configure these distinct payload limits:

| Direction | Configuration field | Default constant and bytes |
| --- | --- | --- |
| Incoming client frame | `max_client_frame_bytes` | `MAX_CLIENT_FRAME_BYTES`: 1 MiB (1,048,576) |
| Outgoing server text | `max_server_message_bytes` | `MAX_SERVER_MESSAGE_BYTES`: 4 MiB (4,194,304) |

Both [constants](../../crates/editxr-web/src/ws.rs#L18) are byte counts.
[`RawWebSocket::send_text`](../../crates/editxr-web/src/ws.rs#L313) compares
`text.len()` (UTF-8 bytes, excluding framing) with `max_server_message_bytes`
using strict `>`: exactly at the configured cap passes this size guard.
Above it, the method attempts Close **1008** with reason **`slow client`** and
returns `WsCloseError::SlowClient` without sending the text frame.

## Small configurable examples
With `WsConfig { max_server_message_bytes: 64, ..WsConfig::default() }`:

| Rust text expression | UTF-8 bytes | Size-guard outcome |
| --- | --- | --- |
| `"a".repeat(64)` | 64 | Passes |
| `"a".repeat(65)` | 65 | Slow-client refusal |
| `"é".repeat(32)` | 64 | Passes (32 characters) |
| `format!("{}a", "é".repeat(32))` | 65 | Slow-client refusal |

Passing this guard does not promise delivery. [`send_frame_bounded`](../../crates/editxr-web/src/ws.rs#L285)
uses `write_timeout`; `WouldBlock`, `TimedOut`, or `WriteBufferFull` also attempt
1008 / `slow client` and return `SlowClient`; other send errors return `Io`.
[`send_close`](../../crates/editxr-web/src/ws.rs#L323) ignores the Close send result
and shuts down the stream: a blocked peer is not guaranteed to receive Close.

Existing transport witnesses (not rerun for this reference):
[default limits and oversized incoming frame](../../crates/editxr-web/tests/http_ws_transport.rs#L707),
[32/64-byte echo and 65/100-byte Close code plus reason](../../crates/editxr-web/tests/http_ws_transport.rs#L885).
