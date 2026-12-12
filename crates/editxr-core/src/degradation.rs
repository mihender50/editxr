//! Large-Document Degradation and Parser Fallback Policy (F-048).
//!
//! Enforces:
//! - F-048-UBI-01: Canonical rope, workspace identity, capability policy, revision checks,
//!   and single-writer reducer invariants are preserved under degradation.
//! - F-048-UNW-01: Degradation rejects unsupported expensive operations gracefully without
//!   partial mutation or canonical corruption.
//! - Annex §25 & §7673:
//!   - Files > 50 MiB activate `large_file_mode`.
//!   - In `large_file_mode`, diagram previews are disabled.
//!   - In `large_file_mode`, full-document MCP reads are disabled (bounded reads remain available).
//!   - Bounded visible viewport editing remains available.
//!   - Malformed markdown parser error nodes use safe plain-text fallback representation,
//!     leaving source rope authoritative and allowing continuous typing.

/// Threshold in bytes above which a file enters large-file mode (50 MiB = 52,428,800 bytes).
pub const LARGE_FILE_THRESHOLD_BYTES: u64 = 50 * 1024 * 1024;

/// Threshold in bytes for a single line above which chunked projection is used (1 MiB).
pub const LARGE_LINE_THRESHOLD_BYTES: usize = 1024 * 1024;

/// Threshold in row count for tables above which windowed layout is used (10,000 rows).
pub const LARGE_TABLE_ROW_THRESHOLD: usize = 10_000;

/// Policy controlling degradation of expensive features for large or malformed documents (F-048).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentDegradationPolicy {
    /// Whether large-file mode is active (> 50 MiB).
    pub large_file_mode: bool,
    /// Whether diagram preview rendering is permitted.
    pub diagram_previews_enabled: bool,
    /// Whether full-document unpaged MCP reads are permitted.
    pub full_document_mcp_reads_enabled: bool,
    /// Whether bounded viewport editing is available.
    pub bounded_editing_available: bool,
    /// Whether a parser error node has triggered safe fallback representation.
    pub parser_error_fallback_active: bool,
}

impl Default for DocumentDegradationPolicy {
    fn default() -> Self {
        Self {
            large_file_mode: false,
            diagram_previews_enabled: true,
            full_document_mcp_reads_enabled: true,
            bounded_editing_available: true,
            parser_error_fallback_active: false,
        }
    }
}

impl DocumentDegradationPolicy {
    /// Creates a degradation policy based on document byte size.
    #[must_use]
    pub fn from_file_size(byte_size: u64) -> Self {
        if byte_size > LARGE_FILE_THRESHOLD_BYTES {
            Self {
                large_file_mode: true,
                diagram_previews_enabled: false,
                full_document_mcp_reads_enabled: false,
                bounded_editing_available: true,
                parser_error_fallback_active: false,
            }
        } else {
            Self::default()
        }
    }

    /// Sets parser error fallback status when an error node is encountered during parsing.
    pub fn set_parser_error_fallback(&mut self, active: bool) {
        self.parser_error_fallback_active = active;
    }

    /// Returns safe projection representation for a block (raw text fallback if malformed).
    #[must_use]
    pub fn safe_fallback_projection<'a>(&self, raw_source: &'a str) -> &'a str {
        raw_source
    }
}
