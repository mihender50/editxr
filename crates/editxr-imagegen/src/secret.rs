//! The API key type and text sanitising helpers.

use secrecy::{ExposeSecret, SecretString};
use std::fmt;
use zeroize::Zeroize;

/// An image-provider API key.
///
/// The bytes live in a [`SecretString`], which zeroizes on drop. `Debug`
/// always prints `[REDACTED]`; there is deliberately no `Display`, no `Clone`
/// and no serialisation. The only way to read the key is [`ApiKey::expose`],
/// which call sites use to build a header value in-process.
pub struct ApiKey(SecretString);

/// Copies `s` into a buffer of exactly its length, then wipes `s`. An exact
/// buffer means `String::into_boxed_str` (inside `SecretString`) does not
/// reallocate and leave an unwiped old buffer behind.
fn exact_copy_and_wipe(s: &mut String) -> String {
    let exact = String::from(s.as_str());
    s.zeroize();
    exact
}

/// Longest slice of untrusted text examined for key material. Text beyond this
/// is never displayed (display is capped far lower).
const SCRUB_WINDOW_CHARS: usize = 2000;
/// Shortest key fragment (prefix, suffix or middle run) that is redacted.
const MIN_FRAGMENT_CHARS: usize = 8;

impl ApiKey {
    /// Wraps `key`. The caller's buffer is wiped; the secret lives in an
    /// exact-size allocation that zeroizes on drop. Copies made before this
    /// call (the process environment, the terminal reader's line buffer) are
    /// outside this type's control and are not claimed to be wiped.
    #[must_use]
    pub fn new(mut key: String) -> Self {
        Self(SecretString::from(exact_copy_and_wipe(&mut key)))
    }

    /// The key text, for building one request header. Never log the result.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// True when the key holds no characters.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.expose_secret().is_empty()
    }

    /// Redacts the key, and any run of at least 8 of its characters (a prefix,
    /// suffix or middle piece), from `text`. A key split by control or format
    /// characters is caught too, at the cost of dropping those characters.
    #[must_use]
    pub fn scrub(&self, text: &str) -> String {
        let key: Vec<char> = self.expose().chars().collect();
        if key.len() < MIN_FRAGMENT_CHARS {
            return if key.is_empty() {
                text.to_owned()
            } else {
                text.replace(self.expose(), "[REDACTED]")
            };
        }
        let window: Vec<char> = text.chars().take(SCRUB_WINDOW_CHARS).collect();
        let first = redact_runs(&window, &key);
        let stripped: Vec<char> = first
            .iter()
            .copied()
            .filter(|c| !is_forbidden_display_char(*c))
            .collect();
        let second = redact_runs(&stripped, &key);
        let chosen = if second == stripped { first } else { second };
        chosen.into_iter().collect()
    }

    /// Scrub the RAW text first, then sanitise, then truncate. This order
    /// matters: truncating first can cut an echoed key in half.
    #[must_use]
    pub fn scrub_and_sanitize(&self, raw: &str, max_chars: usize) -> String {
        sanitize_display(&self.scrub(raw), max_chars)
    }
}

/// Replaces every run of >= `MIN_FRAGMENT_CHARS` characters that also occurs
/// in `key` with `[REDACTED]`.
fn redact_runs(text: &[char], key: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let mut best = 0;
        for j in 0..key.len() {
            let run = text[i..]
                .iter()
                .zip(&key[j..])
                .take_while(|(a, b)| a == b)
                .count();
            best = best.max(run);
        }
        if best >= MIN_FRAGMENT_CHARS {
            out.extend("[REDACTED]".chars());
            i += best;
        } else {
            out.push(text[i]);
            i += 1;
        }
    }
    out
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey([REDACTED])")
    }
}

/// True for characters that must not reach a terminal from untrusted text:
/// controls plus Unicode format (Cf, including bidi overrides U+202A-202E and
/// isolates U+2066-2069, zero-width characters, BOM, tag characters) and the
/// line/paragraph separators (Zl, Zp).
///
/// The table is copied from `editxr_terminal::text_sizing::is_forbidden_osc66_char`
/// (the OSC 66 sanitiser). `editxr-imagegen` may not depend on
/// `editxr-terminal` (`dependency-direction.toml`), so the table is duplicated;
/// keep the two in step.
#[must_use]
pub fn is_forbidden_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

/// Makes an untrusted string safe to print in a terminal: forbidden characters
/// (see [`is_forbidden_display_char`]) become spaces and the result is cut to
/// `max_chars` characters.
#[must_use]
pub fn sanitize_display(text: &str, max_chars: usize) -> String {
    // Observe each actual iterator step, including repeated chars().nth() rescans.
    #[cfg(test)]
    let text = ObservedText(text);
    let mut out: String = text
        .chars()
        .map(|c| if is_forbidden_display_char(c) { ' ' } else { c })
        .take(max_chars)
        .collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
struct ObservedText<'a>(&'a str);

#[cfg(test)]
impl ObservedText<'_> {
    fn chars(&self) -> impl Iterator<Item = char> + '_ {
        self.0.chars().inspect(|_| {
            SANITIZE_WORK.with(|work| work.set(work.get().saturating_add(1)));
        })
    }
}

#[cfg(test)]
thread_local! {
    static SANITIZE_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_sanitize_work() {
    SANITIZE_WORK.with(|work| work.set(0));
}

#[cfg(test)]
pub(crate) fn sanitize_work() -> usize {
    SANITIZE_WORK.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CANARY: &str = "CANARY-KEY-7f3a9c0d51e84b26";

    // F-059-UBI-02
    #[test]
    fn debug_of_the_key_is_redacted() {
        let key = ApiKey::new(CANARY.to_owned());
        let shown = format!("{key:?} {:#?}", Some(&key));
        assert!(shown.contains("[REDACTED]"));
        assert!(!shown.contains(CANARY), "key leaked through Debug: {shown}");
    }

    #[test]
    fn scrub_removes_the_key_from_server_text() {
        let key = ApiKey::new(CANARY.to_owned());
        let scrubbed = key.scrub(&format!("bad key {CANARY} given"));
        assert_eq!(scrubbed, "bad key [REDACTED] given");
    }

    #[test]
    fn sanitize_strips_escape_sequences_and_bounds_length() {
        let s = sanitize_display("ok\x1b[2J\x07\nnext", 100);
        assert!(!s.chars().any(char::is_control));
        let long = sanitize_display(&"a".repeat(500), 10);
        assert_eq!(long.chars().count(), 11);
    }

    // F-059-UBI-02
    #[test]
    fn sanitize_strips_bidi_format_and_line_separator_characters() {
        let spoof = "pay\u{202E}gnp.exe \u{2066}x\u{2069}\u{200B}\u{FEFF}\u{2028}\u{2029}\u{E0041}\u{00AD}end";
        let cleaned = sanitize_display(spoof, 200);
        for c in cleaned.chars() {
            assert!(!c.is_control(), "{c:?}");
            assert!(
                !matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}' | '\u{E0001}'..='\u{E007F}' | '\u{00AD}'),
                "{c:?} survived"
            );
        }
        assert!(cleaned.starts_with("pay") && cleaned.ends_with("end"));
    }

    // F-059-UBI-02
    #[test]
    fn scrub_removes_the_key_before_truncation_can_cut_it() {
        let key = ApiKey::new(CANARY.to_owned());
        let raw = format!("{}{CANARY} trailing", "m".repeat(190));
        let shown = key.scrub_and_sanitize(&raw, 200);
        assert!(
            !shown.contains("CANARY"),
            "prefix of the key survived: {shown}"
        );
        assert!(shown.contains("[REDACTED]"));
    }

    // F-059-UBI-02
    #[test]
    fn scrub_catches_a_key_split_by_a_control_character_and_long_fragments() {
        let key = ApiKey::new(CANARY.to_owned());
        let split = format!("bad {}\u{7}{} here", &CANARY[..10], &CANARY[10..]);
        let shown = key.scrub_and_sanitize(&split, 200);
        assert!(
            !shown.contains(&CANARY[..8]) && !shown.contains(&CANARY[CANARY.len() - 8..]),
            "{shown}"
        );
        let fragment = key.scrub_and_sanitize(&format!("prefix {} only", &CANARY[..14]), 200);
        assert!(!fragment.contains("CANARY-K"), "{fragment}");
        let suffix = key.scrub_and_sanitize(
            &format!("suffix {} only", &CANARY[CANARY.len() - 12..]),
            200,
        );
        assert!(!suffix.contains(&CANARY[CANARY.len() - 8..]), "{suffix}");
        let unrelated = key.scrub_and_sanitize("nothing to see CANARY", 200);
        assert_eq!(
            unrelated, "nothing to see CANARY",
            "short fragments are not redacted"
        );
    }

    // F-059-UBI-02
    #[test]
    fn constructing_a_key_leaves_an_exact_size_buffer_and_wipes_the_source() {
        let mut roomy = String::with_capacity(4096);
        roomy.push_str(CANARY);
        let exact = exact_copy_and_wipe(&mut roomy);
        assert_eq!(exact, CANARY);
        assert_eq!(
            exact.capacity(),
            exact.len(),
            "no reallocation left for into_boxed_str"
        );
        assert!(roomy.is_empty(), "source cleared");
    }
}
