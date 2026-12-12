//! Diagnostics and Privacy Redaction (F-050, Spec Checkpoint 5).
//!
//! Enforces:
//! - F-050-UBI-01: Canonical source, workspace identity, capability policy, revision checks,
//!   and single-writer reducer invariants are preserved during diagnostic generation and redaction.
//! - F-050-UNW-01: If diagnostic redaction fails or encounters invalid input, canonical document
//!   state and revision are preserved without partial mutation.
//! - Persistent diagnostics exclude by default:
//!   - raw document source,
//!   - raw agent prompts,
//!   - tool argument content unless schema-classified safe,
//!   - auth headers and bearer tokens,
//!   - API keys, credentials, and secrets,
//!   - environment variable values,
//!   - clipboard content.
//! - Full file paths are replaced with stable local hashes in persistent diagnostics by default.

use std::collections::HashMap;

/// Privacy redaction policy for diagnostic logs and doctor reports (F-050).
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyRedactionPolicy {
    /// Whether to redact API keys, tokens, and authorization headers (default true).
    pub redact_secrets: bool,
    /// Whether to replace full file paths with stable local hashes (default true for persistent logs).
    pub redact_full_paths: bool,
    /// Whether to redact raw document source content (default true).
    pub redact_raw_source: bool,
    /// Whether to redact environment variable values (default true).
    pub redact_env_values: bool,
    /// Whether to redact clipboard content (default true).
    pub redact_clipboard: bool,
}

impl Default for PrivacyRedactionPolicy {
    fn default() -> Self {
        Self {
            redact_secrets: true,
            redact_full_paths: true,
            redact_raw_source: true,
            redact_env_values: true,
            redact_clipboard: true,
        }
    }
}

/// A structured diagnostic entry before or after privacy redaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticRecord {
    /// Diagnostic code or category (e.g. "ERR-AUTH", "IO-WARN").
    pub code: String,
    /// Diagnostic message.
    pub message: String,
    /// Associated file path hint (if any).
    pub path_hint: Option<String>,
    /// Detailed diagnostic payload or stack context.
    pub details: String,
}

/// Engine performing redaction of secrets, tokens, paths, and sensitive user data (F-050).
#[derive(Debug, Clone)]
pub struct PrivacyRedactor {
    policy: PrivacyRedactionPolicy,
}

impl Default for PrivacyRedactor {
    fn default() -> Self {
        Self::new(PrivacyRedactionPolicy::default())
    }
}

impl PrivacyRedactor {
    /// Creates a new redactor with the specified policy.
    #[must_use]
    pub fn new(policy: PrivacyRedactionPolicy) -> Self {
        Self { policy }
    }

    /// Returns reference to active policy.
    #[must_use]
    pub fn policy(&self) -> &PrivacyRedactionPolicy {
        &self.policy
    }

    /// Redacts sensitive secrets, authorization tokens, bearer tokens, and keys from text.
    #[must_use]
    pub fn redact_text(&self, input: &str) -> String {
        if !self.policy.redact_secrets {
            return input.to_string();
        }

        let mut output = input.to_string();

        // Common token patterns and prefixes
        let sensitive_prefixes = [
            "bearer ",
            "bearer:",
            "ghp_",
            "gho_",
            "glpat-",
            "sk-",
            "xoxb-",
            "xoxp-",
            "api_key=",
            "apikey=",
            "token=",
            "secret=",
            "password=",
            "auth=",
        ];

        for prefix in sensitive_prefixes {
            // Case folding can change byte lengths. Map its search offsets
            // back to original character boundaries before recording edits.
            let mut lower = String::new();
            let mut original_offsets = Vec::new();
            for (offset, ch) in output.char_indices() {
                lower.extend(ch.to_lowercase());
                original_offsets.resize(lower.len(), offset);
            }
            original_offsets.push(output.len());

            let mut ranges = Vec::new();
            let mut last_end = 0;
            let mut search_idx = 0;
            while let Some(pos) = lower[search_idx..].find(prefix) {
                let start = search_idx + pos;
                search_idx = start + prefix.len();
                let val_start = original_offsets[search_idx];
                // A repeated prefix inside a value is already covered. Skip
                // it before scanning the same value's suffix again.
                if val_start < last_end {
                    continue;
                }
                let end = output[val_start..]
                    .find(|c: char| {
                        c.is_whitespace() || c == ',' || c == '"' || c == '\'' || c == ';'
                    })
                    .map_or(output.len(), |e| val_start + e);

                if end > val_start {
                    ranges.push((val_start, end));
                    last_end = end;
                }
            }
            // Earlier byte offsets remain valid when edits run right to left.
            for (start, end) in ranges.into_iter().rev() {
                output.replace_range(start..end, "[REDACTED]");
            }
        }

        output
    }

    /// Hashes a full filesystem path into a stable anonymized identifier.
    #[must_use]
    pub fn hash_path(&self, path: &str) -> String {
        if !self.policy.redact_full_paths {
            return path.to_string();
        }

        // Compute stable 64-bit FNV-1a hash
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in path.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }

        format!("path#{hash:016x}")
    }

    /// Sanitizes an environment variable map by redacting all values.
    #[must_use]
    pub fn sanitize_env(&self, env: &HashMap<String, String>) -> HashMap<String, String> {
        let mut sanitized = HashMap::new();
        for (k, v) in env {
            if self.policy.redact_env_values {
                let is_sensitive_key = k.to_lowercase().contains("token")
                    || k.to_lowercase().contains("secret")
                    || k.to_lowercase().contains("key")
                    || k.to_lowercase().contains("auth")
                    || k.to_lowercase().contains("pass");

                if is_sensitive_key || !v.is_empty() {
                    sanitized.insert(k.clone(), "[REDACTED]".to_string());
                } else {
                    sanitized.insert(k.clone(), String::new());
                }
            } else {
                sanitized.insert(k.clone(), v.clone());
            }
        }
        sanitized
    }

    /// Sanitizes a diagnostic record for persistent storage or export.
    #[must_use]
    pub fn sanitize_diagnostic(&self, record: &DiagnosticRecord) -> DiagnosticRecord {
        let sanitized_msg = self.redact_text(&record.message);
        let sanitized_details = self.redact_text(&record.details);
        let sanitized_path = record.path_hint.as_ref().map(|p| self.hash_path(p));

        DiagnosticRecord {
            code: record.code.clone(),
            message: sanitized_msg,
            path_hint: sanitized_path,
            details: sanitized_details,
        }
    }
}
