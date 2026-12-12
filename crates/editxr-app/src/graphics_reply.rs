//! A terminal's answer to a graphics capability query, and why it arrives as
//! keystrokes.
//!
//! # The defect this exists to fix
//!
//! A terminal may send a Kitty graphics reply at any time -- in answer to a
//! query this program sent, in answer to one sent by a program that ran before
//! it, or unprompted. The reply is an APC sequence:
//!
//! ```text
//! ESC _ G i=31;OK ESC \
//! ```
//!
//! Crossterm 0.29 has **no APC event**. Its unix parser dispatches `ESC O`,
//! `ESC [` and `ESC ESC`, and everything else falls to a catch-all that
//! re-parses the remainder of the buffer as ordinary keys with `ALT` set. So
//! that sequence does not reach this application as an escape sequence at all.
//! It reaches it as `alt+_`, the eight plain keys `G i = 3 1 ; O K`, and
//! `alt+\` -- and eight of those are printable characters that the editor
//! inserts into the open document.
//!
//! This was measured, not inferred. Against the release binary on a pty, writing
//! an unsolicited reply moved the caret from column 1 to column 9 and left row 0
//! reading `Gbefore`, in a capture byte-for-byte identical to typing the literal
//! text `Gi=31;OK`. The document is corrupted, silently, by a terminal doing
//! nothing worse than answering a question.
//!
//! # Why the parse happens here and not at the byte level
//!
//! Because by the time the application can see anything, the byte framing is
//! gone. Recognising the reply in its *decoded key* form is not a workaround
//! for the input layer; it is the only layer at which the information still
//! exists, short of replacing the reader.
//!
//! # Why it replays
//!
//! `alt+_` is a key a user can press. A recogniser that swallowed everything
//! after it until some terminator would eat a sentence. So the collected keys
//! are held, checked against the shape a real reply must have, and handed back
//! in typing order the moment they cannot be one -- including the `alt+_`
//! itself, so nothing a user typed is lost.
//!
//! The one case that is NOT returned is a payload that stays plausible past
//! [`MAX_PAYLOAD`]: that is a runaway APC sequence rather than typing, and
//! typing it out is the defect this module exists to prevent.

/// What the terminal has said about the graphics protocol.
///
/// `Unknown` and `Unsupported` are deliberately distinct even though both mean
/// "do not transmit": a terminal that answered with an error has answered, and
/// asking it again would be noise, while a terminal that has said nothing may
/// still speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsCapability {
    /// Nothing has been heard.
    Unknown,
    /// The terminal answered `OK`.
    Supported,
    /// The terminal answered with an error, or was overridden off.
    Unsupported,
}

/// How far into a reply the key stream has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReplyScan {
    Idle,
    /// Collecting the payload between `alt+_` and `alt+\`.
    Collecting {
        payload: String,
        swallowed: Vec<String>,
    },
}

/// What the caller should do with a key offered to the recogniser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyVerdict {
    /// Not part of a reply: handle it normally.
    Pass,
    /// Part of a reply: drop it.
    Swallow,
    /// It looked like a reply and turned out not to be. These keys were held
    /// back and must now be handled in order.
    Replay(Vec<String>),
}

/// The longest payload worth collecting before concluding this is not a reply.
///
/// A real reply is `Gi=31;OK` or `Gi=31;<error message>`, and the error
/// messages are prose. The bound stops a stray `alt+_` from holding an
/// unbounded amount of a user's typing before the recogniser gives up and
/// replays it -- but it is also a leak threshold, because exceeding it replays
/// what was collected. So it sits far above any message a terminal is likely to
/// send rather than close to it.
const MAX_PAYLOAD: usize = 256;

/// Recognises a graphics capability reply in the decoded key stream.
#[derive(Debug)]
pub struct ReplyRecogniser {
    scan: ReplyScan,
    capability: GraphicsCapability,
}

impl Default for ReplyRecogniser {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplyRecogniser {
    /// A recogniser that has not yet heard from the terminal.
    #[must_use]
    pub fn new() -> Self {
        Self {
            scan: ReplyScan::Idle,
            capability: GraphicsCapability::Unknown,
        }
    }

    /// What the terminal has said so far.
    #[must_use]
    pub const fn capability(&self) -> GraphicsCapability {
        self.capability
    }

    /// Force the answer, for `EDITXR_GRAPHICS` and for tests.
    pub fn force(&mut self, capability: GraphicsCapability) {
        self.capability = capability;
    }

    /// Whether a complete reply has been seen.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.capability != GraphicsCapability::Unknown
    }

    /// Offer one decoded key to the recogniser.
    pub fn offer(&mut self, key: &str) -> KeyVerdict {
        match &mut self.scan {
            ReplyScan::Idle => {
                if key == "alt+_" {
                    self.scan = ReplyScan::Collecting {
                        payload: String::new(),
                        swallowed: Vec::new(),
                    };
                    KeyVerdict::Swallow
                } else {
                    KeyVerdict::Pass
                }
            }
            ReplyScan::Collecting { payload, swallowed } => {
                if key == "alt+\\" {
                    let seen = payload.clone();
                    self.scan = ReplyScan::Idle;
                    self.capability = classify_payload(&seen);
                    return KeyVerdict::Swallow;
                }
                if let Some(character) = payload_char(key) {
                    if payload.len() < MAX_PAYLOAD {
                        let mut candidate = payload.clone();
                        candidate.push(character);
                        if prefix_is_plausible(&candidate) {
                            payload.push(character);
                            swallowed.push(key.to_owned());
                            return KeyVerdict::Swallow;
                        }
                    }
                }
                // Not a reply after all. Everything held goes back in the order
                // it was typed, including the `alt+_` that opened the scan --
                // without it the recogniser would still be eating one keystroke
                // of a user's input on every false positive.
                let mut held = vec!["alt+_".to_owned()];
                held.append(swallowed);
                held.push(key.to_owned());
                self.scan = ReplyScan::Idle;
                KeyVerdict::Replay(held)
            }
        }
    }
}

/// The character a decoded key contributes to a payload, if any.
///
/// The accepted alphabet is: every key whose name IS its character, plus the
/// names the decoder gives printables that have one. `canonical_key`
/// (editxr-terminal/src/input.rs) maps `KeyCode::Char(' ')` to "space" and
/// `KeyCode::Tab` to "tab"; every other printable decodes to itself, and every
/// remaining key name ("enter", "ctrl+s", "left", "f3") is a key no payload can
/// contain.
///
/// REVIEW-229 found this: round 1 accepted only single-character keys, so a
/// real error reply -- `Gi=31;ENOENT: file not found`, prose with spaces --
/// broke the scan at the first space and replayed `Gi=31;ENOENT:` into the
/// document. The one error test used "ERR" and could not see it.
fn payload_char(key: &str) -> Option<char> {
    match key {
        "space" => Some(' '),
        "tab" => Some('\t'),
        _ => {
            let mut characters = key.chars();
            let only = characters.next()?;
            characters.next().is_none().then_some(only)
        }
    }
}

/// Whether what has been collected so far can still become `Gi=<digits>;...`.
///
/// Checked after every key, so a stray `alt+_` costs at most one keystroke of
/// delay before the rest of the user's typing is replayed.
fn prefix_is_plausible(payload: &str) -> bool {
    // Walk characters, not bytes: the free text after the `;` can hold a
    // multibyte character, and a byte index into it is not a slice boundary
    // (editxr #252). Only the first three positions and the digits before the
    // `;` are constrained, and all of those are ASCII.
    let mut after_semicolon = false;
    for (index, character) in payload.chars().enumerate() {
        let ok = match index {
            0 => character == 'G',
            1 => character == 'i',
            2 => character == '=',
            // Digits, then one `;`, and after that the payload is free text --
            // the protocol's error messages are prose.
            _ if after_semicolon => true,
            _ => character.is_ascii_digit() || character == ';',
        };
        if !ok {
            return false;
        }
        if index >= 3 && character == ';' {
            after_semicolon = true;
        }
    }
    true
}

/// `OK` means supported; anything else in a well-formed reply is the error
/// message the protocol documents, which means the terminal understood the
/// query and refused it.
fn classify_payload(payload: &str) -> GraphicsCapability {
    match payload.split_once(';') {
        Some((_, "OK")) => GraphicsCapability::Supported,
        _ => GraphicsCapability::Unsupported,
    }
}

/// Read `EDITXR_GRAPHICS`, the override the battery and the tests use.
///
/// Deliberately not a feature flag and not a CI switch: it selects which
/// terminal the app believes it is talking to, which is exactly what a test
/// harness must be able to say and what a real run must never need to.
#[must_use]
pub fn capability_override() -> Option<GraphicsCapability> {
    capability_override_of(&std::env::var("EDITXR_GRAPHICS").ok()?)
}

/// The mapping alone, so a test can assert it without touching the ambient
/// environment -- the tests of one crate share a process, and a test that sets
/// an environment variable can change another test's answer.
#[must_use]
pub fn capability_override_of(value: &str) -> Option<GraphicsCapability> {
    match value {
        "off" => Some(GraphicsCapability::Unsupported),
        "kitty" => Some(GraphicsCapability::Supported),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{capability_override_of, GraphicsCapability, KeyVerdict, ReplyRecogniser};

    fn feed(recogniser: &mut ReplyRecogniser, keys: &[&str]) -> Vec<KeyVerdict> {
        keys.iter().map(|key| recogniser.offer(key)).collect()
    }

    /// The exact key sequence measured on this host: crossterm turns
    /// `ESC _ G i = 3 1 ; O K ESC \` into these ten keys.
    const OK_REPLY_KEYS: [&str; 10] = ["alt+_", "G", "i", "=", "3", "1", ";", "O", "K", "alt+\\"];

    // traceability: F-055-UNW-04 - a graphics answer never reaches the document
    #[test]
    fn an_ok_reply_is_swallowed_whole_and_reports_supported() {
        let mut recogniser = ReplyRecogniser::new();
        let verdicts = feed(&mut recogniser, &OK_REPLY_KEYS);
        assert!(
            verdicts
                .iter()
                .all(|verdict| *verdict == KeyVerdict::Swallow),
            "every key of a reply must be swallowed, or the leftovers are typed \
             into the document; got {verdicts:?}"
        );
        assert_eq!(recogniser.capability(), GraphicsCapability::Supported);
        assert!(recogniser.settled());
    }

    // traceability: F-055-UNW-04 - an error answer is an answer
    #[test]
    fn an_error_reply_reports_unsupported_rather_than_unknown() {
        // A terminal that understands the query and refuses it has answered.
        // Reporting Unknown would leave the editor believing it might yet speak.
        let mut recogniser = ReplyRecogniser::new();
        feed(
            &mut recogniser,
            &[
                "alt+_", "G", "i", "=", "3", "1", ";", "E", "R", "R", "alt+\\",
            ],
        );
        assert_eq!(recogniser.capability(), GraphicsCapability::Unsupported);
    }

    /// `ESC _ G i=31;ENOENT: file not found ESC \\` as crossterm decodes it.
    ///
    /// The spaces are the point: `canonical_key` maps a literal space to the
    /// key name "space" (input.rs:88), not to " ".
    const ERROR_REPLY_KEYS: [&str; 30] = [
        "alt+_", "G", "i", "=", "3", "1", ";", "E", "N", "O", "E", "N", "T", ":", "space", "f",
        "i", "l", "e", "space", "n", "o", "t", "space", "f", "o", "u", "n", "d", "alt+\\",
    ];

    // traceability: F-055-UNW-04 - a prose error reply leaks nothing
    #[test]
    fn an_error_reply_with_spaces_is_swallowed_whole() {
        // A real error payload is prose. If the scan breaks on the first space
        // it replays what it collected, and `Gi=31;ENOENT:` is typed into the
        // document -- the very defect this guard exists to prevent, reached by
        // the commonest reply a terminal that refuses the query can send.
        let mut recogniser = ReplyRecogniser::new();
        let verdicts = feed(&mut recogniser, &ERROR_REPLY_KEYS);
        let leaked: Vec<&KeyVerdict> = verdicts
            .iter()
            .filter(|verdict| !matches!(verdict, KeyVerdict::Swallow))
            .collect();
        assert_eq!(
            leaked,
            [] as [&KeyVerdict; 0],
            "every key of a prose error reply must be swallowed; these were not: {leaked:?}"
        );
        assert_eq!(
            recogniser.capability(),
            GraphicsCapability::Unsupported,
            "and the terminal has still answered"
        );
    }

    // traceability: F-055-UNW-04 - a multibyte error reply must not panic the scan.
    #[test]
    fn an_error_reply_with_a_multibyte_character_is_swallowed_whole() {
        // The payload after the `;` is free text, so a terminal localised to a
        // non-ASCII language can send it. The old scan sliced the payload at a
        // byte index inside the two-byte `\u{e9}` and panicked.
        let mut recogniser = ReplyRecogniser::new();
        let verdicts = feed(
            &mut recogniser,
            &[
                "alt+_", "G", "i", "=", "3", "1", ";", "\u{e9}", "c", "h", "e", "c", "alt+\\",
            ],
        );
        assert!(
            verdicts
                .iter()
                .all(|verdict| *verdict == KeyVerdict::Swallow),
            "every key of a multibyte error reply must be swallowed; got {verdicts:?}"
        );
        assert_eq!(recogniser.capability(), GraphicsCapability::Unsupported);
    }

    // traceability: F-055-UNW-04 - a multibyte character before the `;` is not a reply.
    #[test]
    fn a_multibyte_character_in_the_id_digits_gives_the_held_keys_back() {
        // Control for the test above: before the `;` only digits are allowed,
        // so a multibyte character ends the scan and everything comes back.
        let mut recogniser = ReplyRecogniser::new();
        for key in ["alt+_", "G", "i", "=", "3"] {
            assert_eq!(recogniser.offer(key), KeyVerdict::Swallow);
        }
        assert_eq!(
            recogniser.offer("\u{e9}"),
            KeyVerdict::Replay(vec![
                "alt+_".to_owned(),
                "G".to_owned(),
                "i".to_owned(),
                "=".to_owned(),
                "3".to_owned(),
                "\u{e9}".to_owned(),
            ])
        );
    }

    // traceability: F-055-UNW-04 - ordinary typing is untouched
    #[test]
    fn ordinary_typing_passes_through_untouched() {
        let mut recogniser = ReplyRecogniser::new();
        let verdicts = feed(&mut recogniser, &["H", "e", "l", "l", "o", "enter"]);
        assert!(
            verdicts.iter().all(|verdict| *verdict == KeyVerdict::Pass),
            "nothing here is a reply; got {verdicts:?}"
        );
        assert_eq!(recogniser.capability(), GraphicsCapability::Unknown);
    }

    // traceability: F-055-UNW-04 - the payload text alone is not the trigger
    #[test]
    fn the_same_characters_typed_by_hand_still_reach_the_document() {
        // The discriminator between a guard that recognises the protocol's
        // FRAMING and one that merely censors a string. A filter keyed on the
        // text "Gi=31;OK" would pass every other test in this file and fail
        // this one -- and it would silently eat a user typing about the
        // protocol.
        let mut recogniser = ReplyRecogniser::new();
        let verdicts = feed(&mut recogniser, &["G", "i", "=", "3", "1", ";", "O", "K"]);
        assert!(
            verdicts.iter().all(|verdict| *verdict == KeyVerdict::Pass),
            "typed text is not a terminal reply; got {verdicts:?}"
        );
    }

    // traceability: F-055-UNW-04 - the recogniser is lossless for real typing
    #[test]
    fn a_stray_alt_underscore_gives_the_following_keys_back() {
        let mut recogniser = ReplyRecogniser::new();
        assert_eq!(recogniser.offer("alt+_"), KeyVerdict::Swallow);
        // `H` cannot begin `Gi=`, so the recogniser abandons at once.
        assert_eq!(
            recogniser.offer("H"),
            KeyVerdict::Replay(vec!["alt+_".to_owned(), "H".to_owned()]),
            "the alt+_ that opened the scan comes back too, so nothing typed is lost"
        );
        assert_eq!(
            recogniser.offer("i"),
            KeyVerdict::Pass,
            "and it is idle again"
        );
    }

    // traceability: F-055-UNW-04 - a plausible prefix that never terminates
    #[test]
    fn a_long_plausible_prefix_that_never_terminates_is_given_back() {
        let mut recogniser = ReplyRecogniser::new();
        assert_eq!(recogniser.offer("alt+_"), KeyVerdict::Swallow);
        for key in ["G", "i", "="] {
            assert_eq!(recogniser.offer(key), KeyVerdict::Swallow);
        }
        // A named key can never be part of a payload. Everything held comes
        // back, and so does the key that settled it, in typing order.
        match recogniser.offer("enter") {
            KeyVerdict::Replay(held) => {
                assert_eq!(held, vec!["alt+_", "G", "i", "=", "enter"]);
            }
            other => panic!("expected the held keys back, got {other:?}"),
        }
    }

    // traceability: F-055-UNW-04 - a second reply is recognised after the first
    #[test]
    fn a_second_reply_is_recognised_after_the_first_has_settled() {
        // A terminal may answer more than once -- a query from a program that
        // ran before this one can land mid-session. The recogniser must not
        // latch after the first answer.
        let mut recogniser = ReplyRecogniser::new();
        feed(&mut recogniser, &OK_REPLY_KEYS);
        let verdicts = feed(&mut recogniser, &OK_REPLY_KEYS);
        assert!(
            verdicts
                .iter()
                .all(|verdict| *verdict == KeyVerdict::Swallow),
            "a later reply is swallowed too; got {verdicts:?}"
        );
    }

    // traceability: untraced - the EDITXR_GRAPHICS mapping is a test and battery
    // affordance, not behaviour F-055-UNW-04 promises; the clause is about a
    // reply never reaching the document, which holds whatever the override says.
    #[test]
    fn the_override_maps_only_the_two_documented_values() {
        assert_eq!(
            capability_override_of("off"),
            Some(GraphicsCapability::Unsupported)
        );
        assert_eq!(
            capability_override_of("kitty"),
            Some(GraphicsCapability::Supported)
        );
        assert_eq!(capability_override_of("yes"), None);
        assert_eq!(capability_override_of(""), None);
    }
}
