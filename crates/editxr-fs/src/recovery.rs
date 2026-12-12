//! Crash recovery storage and envelope encoding (ADR-014, spec §17, F-015). The ADR-014 fence record had no caller and was removed in ADR-040 stage 2(e).
//!
//! # ADR-014 Specification
//! - Fixed magic: `EXRREC01` (8 bytes).
//! - Fixed 64 KiB header region (65536 bytes) with JSON header followed by verified zero padding.
//! - Raw payload source bytes follow the header region.
//! - Monotonically advances by generation and revision.
//! - Atomic write via temporary file in session directory followed by atomic replacement rename.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::sha256::hex_decode_32;
pub use crate::sha256::{hex_encode_32, sha256};

/// Current supported crash recovery schema version (ADR-014).
///
/// Schema 2 stores the canonical path in its lossless platform form (`path_platform` plus
/// `path_hex`: raw `OsStr` bytes on Unix/macOS, UTF-16 code units on Windows) and JSON-escapes
/// its string fields. Schema 1 (the original writer) interpolated every string raw; the reader
/// keeps reading it with exactly those literal semantics and the writer never emits it.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// Largest canonical path, in raw bytes (Windows: two bytes per UTF-16 code unit), that a
/// recovery header stores (ADR-014: at most 16 KiB of raw bytes/code units).
pub(crate) const MAX_RECOVERY_PATH_BYTES: usize = 16 * 1024;

/// Fixed 64 KiB header size in the recovery envelope (ADR-014 §15).
pub const HEADER_REGION_SIZE: usize = 65_536;

/// Payload size an explicit-cap caller may choose (256 MiB). The default reader
/// ([`read_recovery_envelope`]) enforces NO ceiling (ADR-014: no fixed
/// checkpoint or document size limit); working memory is bounded by streaming
/// validation and one exact, fallible payload reservation instead.
pub const MAX_RECOVERY_PAYLOAD_BYTES: u64 = 256 * 1024 * 1024;

/// Magic 8-byte preamble identifying `EditXR` recovery records.
pub const RECOVERY_MAGIC: &[u8; 8] = b"EXRREC01";

/// Typed error returned during recovery record persistence or ingestion.
#[derive(Debug)]
pub enum RecoveryError {
    /// Underlying filesystem IO error.
    Io(io::Error),
    /// Record header or payload failed validation (magic, padding, length, checksum).
    CorruptRecord(String),
    /// Record schema version is incompatible with this editor version (F-015-STA-01).
    IncompatibleSchema(u32),
    /// The canonical path's lossless form exceeds [`MAX_RECOVERY_PATH_BYTES`] (raw byte count given).
    PathTooLong(usize),
    /// A checkpoint exceeds the reader's payload ceiling; existing recovery is retained.
    PayloadTooLarge {
        /// Actual snapshot length in bytes.
        payload_bytes: u64,
        /// Shared inclusive recovery payload ceiling in bytes.
        limit: u64,
    },
}

impl std::fmt::Display for RecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "recovery IO error: {err}"),
            Self::CorruptRecord(reason) => write!(f, "corrupt recovery record: {reason}"),
            Self::IncompatibleSchema(ver) => {
                write!(f, "incompatible recovery schema version {ver}")
            }
            Self::PathTooLong(bytes) => write!(
                f,
                "recovery canonical path is {bytes} bytes; the limit is {MAX_RECOVERY_PATH_BYTES}"
            ),
            Self::PayloadTooLarge {
                payload_bytes,
                limit,
            } => write!(
                f,
                "recovery unavailable: payload {payload_bytes} bytes exceeds limit {limit} bytes"
            ),
        }
    }
}

impl std::error::Error for RecoveryError {}

impl From<io::Error> for RecoveryError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Checks a checkpoint size without allocating or changing the filesystem.
///
/// # Errors
/// Returns `RecoveryError::PayloadTooLarge` above the reader's inclusive ceiling.
pub fn check_recovery_payload_size(payload_bytes: u64) -> Result<(), RecoveryError> {
    if payload_bytes > MAX_RECOVERY_PAYLOAD_BYTES {
        return Err(RecoveryError::PayloadTooLarge {
            payload_bytes,
            limit: MAX_RECOVERY_PAYLOAD_BYTES,
        });
    }
    Ok(())
}

/// Metadata header stored in the 64 KiB recovery envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEnvelopeHeader {
    /// Editor session UUID.
    pub session_id: String,
    /// Semantic version of the editor process.
    pub editor_version: String,
    /// Recovery format schema version (2 for new records; 1 is read-only legacy).
    pub schema_version: u32,
    /// Canonical path of the edited document.
    pub canonical_path: PathBuf,
    /// Buffer revision captured in this checkpoint.
    pub buffer_revision: u64,
    /// Last verified saved revision at the time of the checkpoint.
    pub saved_revision: u64,
    /// File size on disk at base open/save.
    pub base_disk_len: u64,
    /// Modification time on disk at base open/save (signed epoch seconds).
    pub base_disk_modified_secs: Option<i64>,
    /// FNV-1a of the verified base bytes (change detection, not integrity).
    pub base_disk_checksum: Option<u64>,
    /// Cryptographic SHA-256 digest of the verified base bytes (F-015, #448).
    pub base_disk_sha256: Option<[u8; 32]>,
    /// Payload source size in bytes.
    pub payload_bytes: u64,
    /// Hex-encoded FNV-1a checksum of the payload bytes.
    pub payload_checksum: String,
    /// Epoch timestamp in milliseconds when written.
    pub timestamp_ms: u64,
}

/// A parsed, verified recovery checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryEnvelope {
    /// Header metadata.
    pub header: RecoveryEnvelopeHeader,
    /// Recovered source bytes.
    pub payload: Vec<u8>,
}

/// Computes the 64-bit FNV-1a checksum for deterministic payload integrity.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u64 {
    fnv_update(FNV_OFFSET, bytes)
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325_u64;

fn fnv_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3_u64);
    }
    hash
}

/// Writes an atomic crash recovery envelope to disk.
///
/// Follows ADR-014:
/// - Writes to a sibling temp file.
/// - Formats the fixed 64 KiB header region with magic, version, JSON, and verified zero padding.
/// - Writes the exact payload bytes.
/// - Flushes, syncs, and renames atomically to `target_path`.
///
/// # Errors
/// Returns `RecoveryError::Io` on any disk or rename failure. Before anything is written it returns
/// `RecoveryError::PayloadTooLarge` above the payload ceiling,
/// `RecoveryError::IncompatibleSchema` for any header whose schema is not [`CURRENT_SCHEMA_VERSION`]
/// (older, including the ambiguous schema 1, or newer: the writer emits only the current schema) and `RecoveryError::PathTooLong` when the lossless
/// path form exceeds [`MAX_RECOVERY_PATH_BYTES`].
pub fn write_recovery_envelope(
    target_path: &Path,
    header: &RecoveryEnvelopeHeader,
    payload: &[u8],
) -> Result<(), RecoveryError> {
    write_recovery_envelope_with_remover(target_path, header, payload, |p| fs::remove_file(p))
}

/// Test seam: `remove` is the temp-file removal used by the cleanup guard.
pub(crate) fn write_recovery_envelope_with_remover(
    target_path: &Path,
    header: &RecoveryEnvelopeHeader,
    payload: &[u8],
    remove: fn(&Path) -> std::io::Result<()>,
) -> Result<(), RecoveryError> {
    check_recovery_payload_size(payload.len() as u64)?;
    // #253 RWS-01: only the current schema is writable; every other version is refused before any filesystem effect.
    if header.schema_version != CURRENT_SCHEMA_VERSION {
        return Err(RecoveryError::IncompatibleSchema(header.schema_version));
    }
    let (path_platform, path_hex) = encode_canonical_path(&header.canonical_path)?;
    if let Some(parent) = target_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }

    let temp_name = format!(
        ".tmp-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let temp_path = target_path.with_file_name(temp_name);

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp_path)?;
    let mut temp_guard = TempFileGuard::new(&temp_path, remove);

    // 1. Magic (8 bytes)
    file.write_all(RECOVERY_MAGIC)?;

    // 2. Schema version (4 bytes, little-endian)
    file.write_all(&header.schema_version.to_le_bytes())?;

    // 3. Prepare JSON header
    let base_disk_sha256_json = header.base_disk_sha256.as_ref().map_or_else(
        || "null".to_string(),
        |digest| format!("\"{}\"", hex_encode_32(digest)),
    );
    let json_str = format!(
        "{{\"session_id\":\"{}\",\"editor_version\":\"{}\",\"schema_version\":{},\"path_platform\":\"{}\",\"path_hex\":\"{}\",\"buffer_revision\":{},\"saved_revision\":{},\"base_disk_len\":{},\"base_disk_modified_secs\":{},\"base_disk_checksum\":{},\"base_disk_sha256\":{},\"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":{}}}",
        json_escape(&header.session_id),
        json_escape(&header.editor_version),
        header.schema_version,
        path_platform,
        path_hex,
        header.buffer_revision,
        header.saved_revision,
        header.base_disk_len,
        header.base_disk_modified_secs.map_or_else(|| "null".to_string(), |s| s.to_string()),
        header.base_disk_checksum.map_or_else(|| "null".to_string(), |value| value.to_string()),
        base_disk_sha256_json,
        payload.len(),
        json_escape(&header.payload_checksum),
        header.timestamp_ms
    );
    let json_bytes = json_str.as_bytes();

    // 4. JSON length (4 bytes, little-endian)
    let json_len = u32::try_from(json_bytes.len())
        .map_err(|_| RecoveryError::CorruptRecord("json header exceeds u32".into()))?;
    file.write_all(&json_len.to_le_bytes())?;

    // 5. JSON content
    file.write_all(json_bytes)?;

    // 6. Zero padding to complete the fixed 64 KiB header
    let written_so_far = 8 + 4 + 4 + json_bytes.len();
    if written_so_far > HEADER_REGION_SIZE {
        return Err(RecoveryError::CorruptRecord(
            "header exceeds 64 KiB region".into(),
        ));
    }
    let padding_len = HEADER_REGION_SIZE - written_so_far;
    let zeroes = vec![0u8; padding_len];
    file.write_all(&zeroes)?;

    // 7. Payload bytes
    file.write_all(payload)?;

    file.flush()?;
    file.sync_all()?;
    drop(file);

    fs::rename(&temp_path, target_path)?;
    temp_guard.disarm();
    Ok(())
}

/// Escapes a string for use between JSON double quotes: `"`, a backslash and every
/// control character below 0x20.
fn json_escape(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

/// Platform tag of the lossless path form this build writes and accepts.
#[cfg(unix)]
const PATH_PLATFORM: &str = "unix";
#[cfg(windows)]
const PATH_PLATFORM: &str = "windows";
#[cfg(not(any(unix, windows)))]
const PATH_PLATFORM: &str = "unsupported";

/// The lossless platform path form (ADR-014): Unix/macOS raw `OsStr` bytes as two lowercase hex
/// digits each; Windows UTF-16 code units as four lowercase hex digits each (most significant first).
fn encode_canonical_path(path: &Path) -> Result<(&'static str, String), RecoveryError> {
    use std::fmt::Write as _;
    let mut hex = String::new();
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = path.as_os_str().as_bytes();
        if bytes.len() > MAX_RECOVERY_PATH_BYTES {
            return Err(RecoveryError::PathTooLong(bytes.len()));
        }
        for b in bytes {
            let _ = write!(hex, "{b:02x}");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.len() * 2 > MAX_RECOVERY_PATH_BYTES {
            return Err(RecoveryError::PathTooLong(units.len() * 2));
        }
        for u in units {
            let _ = write!(hex, "{u:04x}");
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        return Err(RecoveryError::CorruptRecord(
            "no lossless recovery path form on this platform".into(),
        ));
    }
    Ok((PATH_PLATFORM, hex))
}

/// Inverse of [`encode_canonical_path`]: refuses another platform's tag, non-lowercase or
/// odd-length hex, an empty path and a path over [`MAX_RECOVERY_PATH_BYTES`].
fn decode_canonical_path(platform: &str, hex: &str) -> Result<PathBuf, RecoveryError> {
    if platform != PATH_PLATFORM {
        return Err(RecoveryError::CorruptRecord(format!(
            "recovery path platform '{platform}' is not this platform '{PATH_PLATFORM}'"
        )));
    }
    if hex.is_empty() || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(RecoveryError::CorruptRecord(
            "malformed path_hex: expected non-empty lowercase hex".into(),
        ));
    }
    if hex.len() / 2 > MAX_RECOVERY_PATH_BYTES {
        return Err(RecoveryError::CorruptRecord(format!(
            "path_hex holds more than {MAX_RECOVERY_PATH_BYTES} bytes"
        )));
    }
    let digit = |b: u8| -> u16 { u16::from(if b <= b'9' { b - b'0' } else { b - b'a' + 10 }) };
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        if hex.len() % 2 != 0 {
            return Err(RecoveryError::CorruptRecord(
                "malformed path_hex: odd length".into(),
            ));
        }
        let bytes: Vec<u8> = hex
            .as_bytes()
            .chunks(2)
            .map(|pair| u8::try_from((digit(pair[0]) << 4) | digit(pair[1])).unwrap_or(0))
            .collect();
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if hex.len() % 4 != 0 {
            return Err(RecoveryError::CorruptRecord(
                "malformed path_hex: not whole UTF-16 code units".into(),
            ));
        }
        let units: Vec<u16> = hex
            .as_bytes()
            .chunks(4)
            .map(|q| (digit(q[0]) << 12) | (digit(q[1]) << 8) | (digit(q[2]) << 4) | digit(q[3]))
            .collect();
        Ok(PathBuf::from(std::ffi::OsString::from_wide(&units)))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = digit;
        Err(RecoveryError::CorruptRecord(
            "no lossless recovery path form on this platform".into(),
        ))
    }
}

/// Removes the recovery temp file on drop unless disarmed after a successful
/// rename. Removal errors are ignored so the original write error is returned.
struct TempFileGuard<'a> {
    path: &'a Path,
    remove: fn(&Path) -> std::io::Result<()>,
    armed: bool,
}

impl<'a> TempFileGuard<'a> {
    const fn new(path: &'a Path, remove: fn(&Path) -> std::io::Result<()>) -> Self {
        Self {
            path,
            remove,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = (self.remove)(self.path);
        }
    }
}

/// Reads, parses, and validates a crash recovery envelope from disk.
///
/// Enforces:
/// - Exact `EXRREC01` magic.
/// - Supported schema version (F-015-STA-01: returns `IncompatibleSchema` if newer).
/// - Exact 64 KiB header region and verified zero padding.
/// - Bounded JSON header parsing.
/// - Exact payload length matching file size minus 64 KiB.
/// - Checksum verification matching payload bytes.
///
/// There is no fixed payload ceiling (ADR-014). The checksum is verified by a
/// streaming pass over a 64 KiB scratch buffer BEFORE the payload is reserved,
/// so a corrupt or planted file never costs a payload-sized allocation; a valid
/// record is then read into one exactly sized, fallibly reserved buffer.
///
/// # Errors
/// Returns `RecoveryError::CorruptRecord` on any corrupted byte or size mismatch,
/// `RecoveryError::IncompatibleSchema` on an unsupported version, and
/// `RecoveryError::Io` with kind `OutOfMemory` when a valid payload cannot be
/// reserved (the record is intact; this is a resource failure, not corruption).
pub fn read_recovery_envelope(path: &Path) -> Result<RecoveryEnvelope, RecoveryError> {
    read_recovery_envelope_observed(path, None, &mut |_| {})
}

fn out_of_memory(len: u64) -> RecoveryError {
    RecoveryError::Io(io::Error::new(
        io::ErrorKind::OutOfMemory,
        format!("cannot reserve {len} bytes for the recovery payload"),
    ))
}

fn length_changed(expected_len: u64, read: u64, at_least: bool) -> RecoveryError {
    RecoveryError::CorruptRecord(format!(
        "payload length changed during read: expected {expected_len}, read {}{read}",
        if at_least { "at least " } else { "" }
    ))
}

/// Streams exactly `expected_len` payload bytes through a fixed scratch buffer and returns their
/// checksum without holding them. A source that has more or fewer bytes is a length change.
fn stream_payload_checksum<R: Read>(
    source: &mut R,
    expected_len: u64,
) -> Result<u64, RecoveryError> {
    let mut scratch = vec![0u8; 64 * 1024];
    let (mut hash, mut done) = (FNV_OFFSET, 0u64);
    while done < expected_len {
        let want = usize::try_from((expected_len - done).min(scratch.len() as u64))
            .unwrap_or(scratch.len());
        match source.read(&mut scratch[..want]) {
            Ok(0) => return Err(length_changed(expected_len, done, false)),
            Ok(n) => {
                hash = fnv_update(hash, &scratch[..n]);
                done += n as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    probe_past_end(source, expected_len)?;
    Ok(hash)
}

/// One byte past the expected length: anything there means the source grew.
fn probe_past_end<R: Read>(source: &mut R, expected_len: u64) -> Result<(), RecoveryError> {
    let mut probe = [0u8; 1];
    loop {
        match source.read(&mut probe) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                return Err(length_changed(
                    expected_len,
                    expected_len.saturating_add(1),
                    true,
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
}

/// Reads exactly `expected_len` bytes into ONE buffer reserved at that exact size (fallibly, so an
/// unreservable size is an `OutOfMemory` error, not an abort). The buffer never grows: a source that
/// holds more is detected by a one-byte probe, never by reading it into the buffer. `limit` is an
/// explicit caller cap; pass `u64::MAX` for none.
pub(crate) fn read_payload_bounded<R: Read>(
    mut source: R,
    expected_len: u64,
    limit: u64,
) -> Result<Vec<u8>, RecoveryError> {
    if expected_len > limit {
        return Err(RecoveryError::CorruptRecord(format!(
            "payload length {expected_len} bytes exceeds limit of {limit} bytes"
        )));
    }
    let len = usize::try_from(expected_len).map_err(|_| out_of_memory(expected_len))?;
    let mut payload = Vec::new();
    payload
        .try_reserve_exact(len)
        .map_err(|_| out_of_memory(expected_len))?;
    let read = (&mut source).take(expected_len).read_to_end(&mut payload)?;
    if read as u64 != expected_len {
        return Err(length_changed(expected_len, read as u64, false));
    }
    probe_past_end(&mut source, expected_len)?;
    Ok(payload)
}

#[cfg(test)]
pub(crate) fn read_recovery_envelope_bounded(
    path: &Path,
    max_payload: u64,
) -> Result<RecoveryEnvelope, RecoveryError> {
    read_recovery_envelope_observed(path, Some(max_payload), &mut |_| {})
}

/// `max_payload` is an explicit caller cap (`None` = no ceiling). `on_reserve` is a test seam called with
/// the payload length right before the payload buffer is reserved.
pub(crate) fn read_recovery_envelope_observed(
    path: &Path,
    max_payload: Option<u64>,
    on_reserve: &mut dyn FnMut(u64),
) -> Result<RecoveryEnvelope, RecoveryError> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let file_len = metadata.len();

    if file_len < HEADER_REGION_SIZE as u64 {
        return Err(RecoveryError::CorruptRecord(
            "file smaller than 64 KiB header".into(),
        ));
    }

    // 1. Read magic
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic)?;
    if &magic != RECOVERY_MAGIC {
        return Err(RecoveryError::CorruptRecord(format!(
            "magic mismatch: expected {RECOVERY_MAGIC:?}, found {magic:?}"
        )));
    }

    // 2. Read schema version
    let mut ver_bytes = [0u8; 4];
    file.read_exact(&mut ver_bytes)?;
    let schema_version = u32::from_le_bytes(ver_bytes);
    if schema_version > CURRENT_SCHEMA_VERSION {
        return Err(RecoveryError::IncompatibleSchema(schema_version));
    }

    // 3. Read JSON length
    let mut json_len_bytes = [0u8; 4];
    file.read_exact(&mut json_len_bytes)?;
    let json_len = u32::from_le_bytes(json_len_bytes) as usize;

    if 16 + json_len > HEADER_REGION_SIZE {
        return Err(RecoveryError::CorruptRecord(
            "JSON header length overflow".into(),
        ));
    }

    // 4. Read JSON string
    let mut json_buf = vec![0u8; json_len];
    file.read_exact(&mut json_buf)?;
    let json_str = std::str::from_utf8(&json_buf)
        .map_err(|_| RecoveryError::CorruptRecord("JSON header is invalid UTF-8".into()))?;

    // 5. Verify zero padding
    let padding_len = HEADER_REGION_SIZE - (16 + json_len);
    let mut padding = vec![0u8; padding_len];
    file.read_exact(&mut padding)?;
    if padding.iter().any(|&b| b != 0) {
        return Err(RecoveryError::CorruptRecord(
            "non-zero byte in header padding".into(),
        ));
    }

    // 6. Parse JSON fields
    let header = parse_header_json(json_str, schema_version)?;

    // 7. Verify payload size (the header's own length proves nothing: the file length decides)
    let expected_payload_len = file_len - HEADER_REGION_SIZE as u64;
    if let Some(max) = max_payload {
        if expected_payload_len > max {
            return Err(RecoveryError::CorruptRecord(format!(
                "payload length {expected_payload_len} bytes exceeds limit of {max} bytes"
            )));
        }
    }
    if header.payload_bytes != expected_payload_len {
        return Err(RecoveryError::CorruptRecord(format!(
            "payload length mismatch: header specifies {}, disk has {expected_payload_len}",
            header.payload_bytes
        )));
    }

    // 8. Verify the checksum by streaming, before any payload-sized reservation
    let streamed = stream_payload_checksum(&mut file, expected_payload_len)?;
    let streamed_hex = format!("{streamed:016x}");
    if header.payload_checksum != streamed_hex {
        return Err(RecoveryError::CorruptRecord(format!(
            "checksum mismatch: expected {}, got {streamed_hex}",
            header.payload_checksum
        )));
    }

    // 9. Read the verified payload through the same open file into one exact, fallible reservation
    file.seek(SeekFrom::Start(HEADER_REGION_SIZE as u64))?;
    on_reserve(expected_payload_len);
    let payload = read_payload_bounded(
        &mut file,
        expected_payload_len,
        max_payload.unwrap_or(u64::MAX),
    )?;
    if checksum(&payload) != streamed {
        return Err(RecoveryError::CorruptRecord(
            "payload changed during read: checksum differs from the verified pass".into(),
        ));
    }

    Ok(RecoveryEnvelope { header, payload })
}

/// Simple, zero-dependency JSON parser for recovery headers.
enum JsonVal<'a> {
    Str(&'a str),
    Null,
    Raw(&'a str),
}

fn parse_quoted_string<'a>(
    inner: &'a str,
    chars: &[u8],
    mut i: usize,
) -> Result<(&'a str, usize), RecoveryError> {
    if i >= chars.len() || chars[i] != b'"' {
        return Err(RecoveryError::CorruptRecord(
            "expected opening quote".into(),
        ));
    }
    i += 1;
    let start = i;
    while i < chars.len() && chars[i] != b'"' {
        if chars[i] == b'\\' && i + 1 < chars.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    if i >= chars.len() {
        return Err(RecoveryError::CorruptRecord("unterminated string".into()));
    }
    let s = &inner[start..i];
    i += 1;
    Ok((s, i))
}

fn verify_trailing_delimiters(
    chars: &[u8],
    mut i: usize,
    context: &str,
) -> Result<usize, RecoveryError> {
    while i < chars.len() && chars[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < chars.len() && chars[i] != b',' {
        return Err(RecoveryError::CorruptRecord(format!(
            "trailing junk after {context}"
        )));
    }
    Ok(i)
}

fn is_json_number(token: &str) -> bool {
    let bytes = token.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'-'));
    match bytes.get(i) {
        Some(b'0') => i += 1,
        Some(b'1'..=b'9') => {
            i += 1;
            while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        }
        _ => return false,
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    if matches!(bytes.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(bytes.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        let start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == start {
            return false;
        }
    }
    i == bytes.len()
}

fn tokenize_json_object(input: &str) -> Result<Vec<(&str, JsonVal<'_>)>, RecoveryError> {
    let s = input.trim();
    if !s.starts_with('{') || !s.ends_with('}') {
        return Err(RecoveryError::CorruptRecord(
            "envelope JSON must be an object".into(),
        ));
    }
    let inner = &s[1..s.len() - 1];
    let mut fields = Vec::new();
    let mut seen_keys = HashSet::new();
    let chars = inner.as_bytes();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        while i < len && chars[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        let (key, next_i) = parse_quoted_string(inner, chars, i).map_err(|_| {
            RecoveryError::CorruptRecord(format!("expected string key at byte offset {i}"))
        })?;
        if key.contains('\\') {
            return Err(RecoveryError::CorruptRecord(format!(
                "escaped key not permitted in envelope header: {key}"
            )));
        }
        if !seen_keys.insert(key) {
            return Err(RecoveryError::CorruptRecord(format!(
                "duplicate key in envelope header: {key}"
            )));
        }
        i = next_i;

        while i < len && chars[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || chars[i] != b':' {
            return Err(RecoveryError::CorruptRecord(format!(
                "expected ':' after key '{key}'"
            )));
        }
        i += 1;

        while i < len && chars[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            return Err(RecoveryError::CorruptRecord(format!(
                "expected value for key '{key}'"
            )));
        }

        if chars[i] == b'"' {
            let (val_str, next_i) = parse_quoted_string(inner, chars, i).map_err(|_| {
                RecoveryError::CorruptRecord(format!("unterminated string value for key '{key}'"))
            })?;
            i = verify_trailing_delimiters(
                chars,
                next_i,
                &format!("string value for key '{key}'"),
            )?;
            fields.push((key, JsonVal::Str(val_str)));
        } else {
            let val_start = i;
            while i < len && !chars[i].is_ascii_whitespace() && chars[i] != b',' {
                i += 1;
            }
            let token = &inner[val_start..i];
            i = verify_trailing_delimiters(chars, i, &format!("value for key '{key}'"))?;

            // The recovery header is flat. Reject unknown nested or malformed values
            // instead of silently ignoring data this narrow tokenizer cannot parse.
            if token == "null" {
                fields.push((key, JsonVal::Null));
            } else if matches!(token, "true" | "false") || is_json_number(token) {
                fields.push((key, JsonVal::Raw(token)));
            } else {
                return Err(RecoveryError::CorruptRecord(format!(
                    "invalid flat JSON value for key '{key}'"
                )));
            }
        }
        if i < len {
            i += 1; // consume the one comma accepted by verify_trailing_delimiters
            if inner[i..].trim().is_empty() {
                return Err(RecoveryError::CorruptRecord(
                    "trailing comma in envelope header".into(),
                ));
            }
        }
    }

    Ok(fields)
}

fn parse_base_disk_sha256(
    fields: &[(&str, JsonVal<'_>)],
    decoded_str: Option<&str>,
) -> Result<Option<[u8; 32]>, RecoveryError> {
    match fields.iter().find(|(k, _)| *k == "base_disk_sha256") {
        Some((_, JsonVal::Str(raw_hex))) => {
            let hex_str = decoded_str.unwrap_or(raw_hex);
            if hex_str.len() != 64 {
                return Err(RecoveryError::CorruptRecord(format!(
                    "malformed base_disk_sha256: invalid length {} (expected 64)",
                    hex_str.len()
                )));
            }
            if !hex_str.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
                return Err(RecoveryError::CorruptRecord(format!(
                    "malformed base_disk_sha256: contains non-lowercase-hex characters '{hex_str}'"
                )));
            }
            let decoded = hex_decode_32(hex_str).ok_or_else(|| {
                RecoveryError::CorruptRecord(format!(
                    "malformed base_disk_sha256: invalid 32-byte hex string '{hex_str}'"
                ))
            })?;
            Ok(Some(decoded))
        }
        Some((_, JsonVal::Raw(other))) => Err(RecoveryError::CorruptRecord(format!(
            "malformed base_disk_sha256: expected hex string or null, got '{other}'"
        ))),
        Some((_, JsonVal::Null)) | None => Ok(None),
    }
}

fn header_json_string_error() -> RecoveryError {
    RecoveryError::CorruptRecord("invalid JSON string value in schema 2 envelope header".into())
}

fn decode_schema_two_strings<'a>(
    fields: &[(&'a str, JsonVal<'a>)],
) -> Result<Vec<(&'a str, String)>, RecoveryError> {
    fields
        .iter()
        .filter_map(|(k, v)| match v {
            JsonVal::Str(raw) => Some((*k, *raw)),
            JsonVal::Null | JsonVal::Raw(_) => None,
        })
        .map(|(k, raw)| {
            let mut rest = raw;
            decode_json_string_body(&mut rest, false, header_json_string_error)
                .map(|decoded| (k, decoded))
        })
        .collect()
}

fn find_header_string(
    fields: &[(&str, JsonVal<'_>)],
    decoded_strings: Option<&[(&str, String)]>,
    key: &str,
) -> Option<String> {
    if let Some(decoded) = decoded_strings {
        return decoded
            .iter()
            .find_map(|(k, v)| (*k == key).then(|| v.clone()));
    }
    fields.iter().find_map(|(k, v)| match v {
        JsonVal::Str(s) if *k == key => Some((*s).to_string()),
        _ => None,
    })
}

fn parse_optional_i64(
    fields: &[(&str, JsonVal<'_>)],
    key: &str,
) -> Result<Option<i64>, RecoveryError> {
    match fields.iter().find(|(k, _)| *k == key) {
        Some((_, JsonVal::Raw(raw))) => {
            let digits = raw.strip_prefix('-').unwrap_or(raw);
            let is_int_token = !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'));
            if !is_int_token {
                return Err(RecoveryError::CorruptRecord(format!(
                    "malformed {key}: expected integer or null, got '{raw}'"
                )));
            }
            raw.parse::<i64>().map(Some).map_err(|_| {
                RecoveryError::CorruptRecord(format!(
                    "malformed {key}: integer out of i64 range '{raw}'"
                ))
            })
        }
        Some((_, JsonVal::Str(s))) => Err(RecoveryError::CorruptRecord(format!(
            "malformed {key}: expected integer or null, got string '{s}'"
        ))),
        Some((_, JsonVal::Null)) | None => Ok(None),
    }
}

fn parse_optional_u64(
    fields: &[(&str, JsonVal<'_>)],
    key: &str,
) -> Result<Option<u64>, RecoveryError> {
    match fields.iter().find(|(k, _)| *k == key) {
        Some((_, JsonVal::Raw(raw))) => {
            let is_uint_token = !raw.is_empty()
                && raw.bytes().all(|b| b.is_ascii_digit())
                && (*raw == "0" || !raw.starts_with('0'));
            if !is_uint_token {
                return Err(RecoveryError::CorruptRecord(format!(
                    "malformed {key}: expected unsigned integer or null, got '{raw}'"
                )));
            }
            raw.parse::<u64>().map(Some).map_err(|_| {
                RecoveryError::CorruptRecord(format!(
                    "malformed {key}: integer out of u64 range '{raw}'"
                ))
            })
        }
        Some((_, JsonVal::Str(s))) => Err(RecoveryError::CorruptRecord(format!(
            "malformed {key}: expected unsigned integer or null, got string '{s}'"
        ))),
        Some((_, JsonVal::Null)) | None => Ok(None),
    }
}

fn validate_embedded_schema_version(
    fields: &[(&str, JsonVal<'_>)],
    schema_version: u32,
) -> Result<(), RecoveryError> {
    if schema_version == 0 {
        return Err(RecoveryError::CorruptRecord(
            "unsupported schema_version: binary preamble specifies schema 0".into(),
        ));
    }
    let embedded = match fields.iter().find(|(k, _)| *k == "schema_version") {
        Some((_, JsonVal::Raw(raw))) => {
            let is_uint_token = !raw.is_empty()
                && raw.bytes().all(|b| b.is_ascii_digit())
                && (*raw == "0" || !raw.starts_with('0'));
            if !is_uint_token {
                return Err(RecoveryError::CorruptRecord(format!(
                    "malformed schema_version: expected u32 integer, got '{raw}'"
                )));
            }
            raw.parse::<u32>().map_err(|_| {
                RecoveryError::CorruptRecord(format!(
                    "malformed schema_version: integer out of u32 range '{raw}'"
                ))
            })?
        }
        Some((_, JsonVal::Str(s))) => {
            return Err(RecoveryError::CorruptRecord(format!(
                "malformed schema_version: expected u32 integer, got string '{s}'"
            )));
        }
        Some((_, JsonVal::Null)) => {
            return Err(RecoveryError::CorruptRecord(
                "malformed schema_version: expected u32 integer, got null".into(),
            ));
        }
        None if schema_version == 1 => return Ok(()),
        None => {
            return Err(RecoveryError::CorruptRecord(
                "missing schema_version".into(),
            ));
        }
    };
    if embedded != schema_version {
        return Err(RecoveryError::CorruptRecord(format!(
            "schema_version mismatch: header specifies {embedded}, preamble has {schema_version}"
        )));
    }
    Ok(())
}

fn parse_header_json(
    json: &str,
    schema_version: u32,
) -> Result<RecoveryEnvelopeHeader, RecoveryError> {
    let fields = tokenize_json_object(json)?;
    // R7-R2-02: schema 1 strings were interpolated raw by the original writer, so they are read
    // literally (exactly as the original reader did); only schema 2 strings are JSON-escaped.
    let escaped = schema_version >= 2;
    let decoded_strings = if escaped {
        Some(decode_schema_two_strings(&fields)?)
    } else {
        None
    };

    let get_str = |key: &str| find_header_string(&fields, decoded_strings.as_deref(), key);

    let get_u64 = |key: &str| -> Option<u64> {
        fields.iter().find_map(|(k, v)| {
            if *k == key {
                match v {
                    JsonVal::Raw(r) => r.parse::<u64>().ok(),
                    JsonVal::Null | JsonVal::Str(_) => None,
                }
            } else {
                None
            }
        })
    };

    let session_id = get_str("session_id")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing session_id".into()))?;
    let editor_version = get_str("editor_version")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing editor_version".into()))?;
    validate_embedded_schema_version(&fields, schema_version)?;
    let has = |key: &str| fields.iter().any(|(k, _)| *k == key);
    let canonical_path = if escaped {
        // R7-R2-01: schema 2 carries only the lossless platform path form.
        if has("canonical_path") {
            return Err(RecoveryError::CorruptRecord(
                "schema 2 header carries a text canonical_path".into(),
            ));
        }
        let platform = get_str("path_platform")
            .ok_or_else(|| RecoveryError::CorruptRecord("missing path_platform".into()))?;
        let hex = get_str("path_hex")
            .ok_or_else(|| RecoveryError::CorruptRecord("missing path_hex".into()))?;
        decode_canonical_path(&platform, &hex)?
    } else {
        get_str("canonical_path")
            .map(PathBuf::from)
            .ok_or_else(|| RecoveryError::CorruptRecord("missing canonical_path".into()))?
    };
    let buffer_revision = get_u64("buffer_revision")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing buffer_revision".into()))?;
    let saved_revision = get_u64("saved_revision")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing saved_revision".into()))?;
    let base_disk_len = get_u64("base_disk_len")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing base_disk_len".into()))?;
    let base_disk_modified_secs = parse_optional_i64(&fields, "base_disk_modified_secs")?;
    let base_disk_checksum = parse_optional_u64(&fields, "base_disk_checksum")?;
    let decoded_sha256 = decoded_strings.as_deref().and_then(|strings| {
        strings
            .iter()
            .find_map(|(k, v)| (*k == "base_disk_sha256").then_some(v.as_str()))
    });
    let base_disk_sha256 = parse_base_disk_sha256(&fields, decoded_sha256)?;
    let payload_bytes = get_u64("payload_bytes")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing payload_bytes".into()))?;
    let payload_checksum = get_str("payload_checksum")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing payload_checksum".into()))?;
    let timestamp_ms = get_u64("timestamp_ms")
        .ok_or_else(|| RecoveryError::CorruptRecord("missing timestamp_ms".into()))?;

    Ok(RecoveryEnvelopeHeader {
        session_id,
        editor_version,
        schema_version,
        canonical_path,
        buffer_revision,
        saved_revision,
        base_disk_len,
        base_disk_modified_secs,
        base_disk_checksum,
        base_disk_sha256,
        payload_bytes,
        payload_checksum,
        timestamp_ms,
    })
}

fn parse_json_hex4(rest: &mut &str, err: fn() -> RecoveryError) -> Result<u32, RecoveryError> {
    let digits = rest.as_bytes().get(..4).ok_or_else(err)?;
    let mut value = 0;
    for byte in digits {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return Err(err()),
        };
        value = value * 16 + u32::from(digit);
    }
    *rest = &rest[4..];
    Ok(value)
}

fn decode_json_string_body(
    rest: &mut &str,
    stop_at_quote: bool,
    err: fn() -> RecoveryError,
) -> Result<String, RecoveryError> {
    let mut value = String::with_capacity(if stop_at_quote { 0 } else { rest.len() });
    while let Some(c) = rest.chars().next() {
        *rest = &rest[c.len_utf8()..];
        match c {
            '"' if stop_at_quote => return Ok(value),
            '"' => return Err(err()),
            '\\' => {
                let escape = rest.chars().next().ok_or_else(err)?;
                *rest = &rest[escape.len_utf8()..];
                let decoded = match escape {
                    '"' | '\\' | '/' => escape,
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let mut scalar = parse_json_hex4(rest, err)?;
                        if (0xd800..=0xdbff).contains(&scalar) {
                            *rest = rest.strip_prefix("\\u").ok_or_else(err)?;
                            let low = parse_json_hex4(rest, err)?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err(err());
                            }
                            scalar = 0x10000 + (scalar - 0xd800) * 0x400 + low - 0xdc00;
                        }
                        char::from_u32(scalar).ok_or_else(err)?
                    }
                    _ => return Err(err()),
                };
                value.push(decoded);
            }
            c if c < '\u{20}' => return Err(err()),
            c => value.push(c),
        }
    }
    if stop_at_quote {
        Err(err())
    } else {
        Ok(value)
    }
}
