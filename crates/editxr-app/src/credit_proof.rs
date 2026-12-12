//! Opt-in runtime byte credit configuration and release-binary witness (F-053).
//!
//! Three environment variables, all absent in normal use (the defaults are the
//! accepted ADR-013 pools of 8 MiB each):
//!
//! * `EDITXR_BYTE_CREDIT_LIMITS=effect=<bytes>,projection=<bytes>` lowers a pool
//!   cap (zero disables it). A value above the accepted ceiling is **refused at
//!   startup, never clamped** (F-053-UBI-01): the editor prints the reason and
//!   exits with status 2 before it touches a document.
//! * `EDITXR_BYTE_CREDIT_LOG=<path>` writes one line per admission, refusal and
//!   release (`reserve|refuse|release <pool> <bytes> used=<after>`). The file
//!   must not exist yet and is created `0600`. It also arms a control file,
//!   `<path>.control`, read once per loop step: `<n> hold <bytes>` reserves that
//!   many bytes of the effect pool and keeps them, standing in for another
//!   retained payload so a witness can force a busy pool deterministically;
//!   `<n> release` returns them. `<n>` must rise with every command.
//!
//! None of these can edit a document; they only change or observe accounting.

use editxr_core::runtime_budget::{BudgetLimits, BudgetPool, ByteBudget, Reservation};

/// Pool caps, `effect=<bytes>,projection=<bytes>` (either key may be omitted).
pub const LIMITS_ENV: &str = "EDITXR_BYTE_CREDIT_LIMITS";
/// Accounting trace file (must not exist).
pub const LOG_ENV: &str = "EDITXR_BYTE_CREDIT_LOG";

fn number(key: &str, text: &str) -> Result<usize, String> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{key}: `{text}` is not a whole number of bytes"));
    }
    text.parse::<usize>()
        .map_err(|_| format!("{key}: `{text}` is too large"))
}

/// Parse the limits text. Unknown keys, duplicates and non-numbers are refused.
///
/// # Errors
///
/// Returns the refusal reason as plain text.
pub fn parse_limits(text: &str) -> Result<BudgetLimits, String> {
    let mut limits = BudgetLimits::default();
    let (mut seen_effect, mut seen_projection) = (false, false);
    for part in text.split(',') {
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| format!("{LIMITS_ENV}: `{part}` is not key=bytes"))?;
        match key {
            "effect" if !seen_effect => {
                seen_effect = true;
                limits.effect_completion_bytes = number(key, value)?;
            }
            "projection" if !seen_projection => {
                seen_projection = true;
                limits.projection_cache_bytes = number(key, value)?;
            }
            "effect" | "projection" => return Err(format!("{LIMITS_ENV}: `{key}` given twice")),
            _ => return Err(format!("{LIMITS_ENV}: unknown pool `{key}`")),
        }
    }
    Ok(limits)
}

fn budget() -> Result<ByteBudget, String> {
    let limits = match std::env::var(LIMITS_ENV) {
        Ok(text) => parse_limits(&text)?,
        Err(std::env::VarError::NotPresent) => BudgetLimits::default(),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!("{LIMITS_ENV}: not valid UTF-8"))
        }
    };
    ByteBudget::with_limits(limits).map_err(|err| match err {
        editxr_core::runtime_budget::BudgetError::InvalidLimit {
            pool,
            requested,
            maximum,
        } => format!(
            "runtime byte credit limit refused: {pool:?} {requested} exceeds the accepted maximum {maximum} (not clamped)"
        ),
        other => format!("runtime byte credit limit refused: {other:?}"),
    })
}

fn open_log() -> Result<Option<std::fs::File>, String> {
    let Some(path) = std::env::var_os(LOG_ENV) else {
        return Ok(None);
    };
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(&path)
        .map(Some)
        .map_err(|err| format!("{LOG_ENV}: cannot create the log: {err}"))
}

/// The witness control channel armed by `EDITXR_BYTE_CREDIT_LOG`.
pub(crate) struct CreditProof {
    control: std::path::PathBuf,
    sequence: usize,
    held: Option<Reservation>,
}

impl CreditProof {
    fn parse(bytes: &[u8]) -> Option<(usize, Option<usize>)> {
        if bytes.len() > 64 {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?.trim_end_matches('\n');
        let mut words = text.split(' ');
        let sequence = number("sequence", words.next()?).ok()?;
        match (words.next()?, words.next(), words.next()) {
            ("hold", Some(bytes), None) => Some((sequence, Some(number("hold", bytes).ok()?))),
            ("release", None, None) => Some((sequence, None)),
            _ => None,
        }
    }

    /// Read the control file once; apply a command whose sequence is new.
    pub(crate) fn poll(&mut self, budget: &ByteBudget) {
        use std::io::Read;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let Ok(file) = options.open(&self.control) else {
            return;
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return;
        }
        let mut bytes = Vec::with_capacity(65);
        if file.take(65).read_to_end(&mut bytes).is_err() {
            return;
        }
        let Some((sequence, command)) = Self::parse(&bytes) else {
            return;
        };
        if sequence <= self.sequence {
            return;
        }
        self.sequence = sequence;
        self.held = None; // a new command first returns whatever the last one held
        if let Some(bytes) = command {
            self.held = budget.try_reserve(BudgetPool::EffectCompletion, bytes).ok();
        }
    }
}

/// Build the editor's one shared budget from the environment, and the witness
/// control channel when a log is requested. Called once from `EditorApp::new`;
/// a configuration that `validate_env` would refuse falls back to the defaults.
pub(crate) fn budget_from_env() -> (ByteBudget, Option<CreditProof>) {
    let Ok(budget) = budget() else {
        return (ByteBudget::default(), None);
    };
    let Some(path) = std::env::var_os(LOG_ENV) else {
        return (budget, None);
    };
    let Ok(Some(file)) = open_log() else {
        return (budget, None);
    };
    budget.trace_to(file);
    let mut control = path;
    control.push(".control");
    let proof = CreditProof {
        control: std::path::PathBuf::from(control),
        sequence: 0,
        held: None,
    };
    (budget, Some(proof))
}

/// Refuse a bad configuration before the editor starts (F-053-UBI-01).
///
/// # Errors
///
/// Returns the refusal reason; the binary prints it and exits with status 2.
pub fn validate_env() -> Result<(), String> {
    budget().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: F-053-UBI-01 - the limits text lowers either cap and refuses anything else.
    #[test]
    fn limits_text_lowers_caps_and_refuses_malformed_input() {
        let limits = parse_limits("effect=1024,projection=0").unwrap();
        assert_eq!(limits.effect_completion_bytes, 1024);
        assert_eq!(limits.projection_cache_bytes, 0);
        assert_eq!(
            parse_limits("effect=7").unwrap().projection_cache_bytes,
            editxr_core::runtime_budget::MAX_POOL_BYTES
        );
        for bad in [
            "",
            "effect",
            "effect=",
            "effect=-1",
            "effect=1,effect=2",
            "disk=1",
            "effect=1x",
        ] {
            assert!(parse_limits(bad).is_err(), "{bad:?} must be refused");
        }
    }
}
