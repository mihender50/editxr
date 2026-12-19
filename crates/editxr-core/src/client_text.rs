//! Client coordinate mirrors (`TextMirror`, `ClientText`), UTF-16 <-> UTF-8
//! offset conversion, and CRLF-preserving change mapping (`F-060-UBI-18`,
//! `F-060-UBI-19`, `F-060-EVT-28`, `F-060-UNW-27`, `F-060-UNW-31`,
//! `F-060-UNW-32`, `D-INTERFACES.md` §3).
//!
//! Pure data and algorithms only: zero I/O, zero clocks, `#![forbid(unsafe_code)]`.

use std::fmt;
use std::ops::Range;

use editxr_document::{BufferRevision, CommitRecord, DocumentState};

/// Maximum editable document size and per-push inserted text size (1 MiB).
pub const MAX_WEB_DOC_BYTES: usize = 1_048_576;

/// Maximum number of change ranges permitted in one browser `push`.
pub const MAX_WEB_PUSH_RANGES: usize = 256;

/// One change expressed in client LF text using UTF-16 code-unit offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientChange {
    /// Inclusive start offset in client LF UTF-16 code units.
    pub from: u32,
    /// Exclusive end offset in client LF UTF-16 code units.
    pub to: u32,
    /// Inserted text (LF-normalized for client coordinates).
    pub insert: String,
}

/// One validated change expressed in client LF UTF-8 byte offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientByteChange {
    /// Half-open byte range in client LF text.
    pub range: Range<usize>,
    /// Text to insert at `range`.
    pub insert: String,
}

/// Validation or limit error while mapping client coordinates or planning a push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OffsetError {
    /// Offset is past the end of the text or range is inverted (`-32602`).
    OutOfBounds,
    /// Ranges overlap or are not in ascending order (`-32602`).
    Overlap,
    /// UTF-16 offset lands inside a surrogate pair (`-32602`, `F-060-UNW-31`).
    SplitsSurrogatePair,
    /// More than [`MAX_WEB_PUSH_RANGES`] ranges in one push (`1006`, `F-060-UNW-27`).
    TooManyRanges,
    /// Inserted text exceeds [`MAX_WEB_DOC_BYTES`] (`1006`, `F-060-UNW-32`).
    InsertTooLarge,
    /// Document exceeds [`MAX_WEB_DOC_BYTES`] (`1006`, `F-060-UNW-16`/`UNW-49`).
    DocTooLarge,
}

impl fmt::Display for OffsetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds => f.write_str("offset out of bounds"),
            Self::Overlap => f.write_str("overlapping or unsorted change ranges"),
            Self::SplitsSurrogatePair => f.write_str("offset splits a UTF-16 surrogate pair"),
            Self::TooManyRanges => f.write_str("too many change ranges in push"),
            Self::InsertTooLarge => f.write_str("inserted text exceeds 1 MiB limit"),
            Self::DocTooLarge => f.write_str("document exceeds 1 MiB limit"),
        }
    }
}

impl std::error::Error for OffsetError {}

/// Converts a UTF-16 code-unit offset in `text` to a UTF-8 byte offset on a
/// Unicode scalar boundary (`F-060-UBI-19`, `F-060-UNW-31`).
///
/// # Errors
/// Returns [`OffsetError::SplitsSurrogatePair`] when `utf16` points to the
/// trailing unit of an astral character, or [`OffsetError::OutOfBounds`] when
/// `utf16` exceeds the text's UTF-16 length.
pub fn utf16_to_byte(text: &str, utf16: u32) -> Result<usize, OffsetError> {
    let mut byte_pos = 0usize;
    let mut u16_pos = 0u32;
    advance_utf16_cursor(text, &mut byte_pos, &mut u16_pos, utf16)
}

/// Converts a UTF-8 byte offset in `text` to its UTF-16 code-unit offset.
pub fn byte_to_utf16(text: &str, byte: usize) -> u32 {
    let mut u16_pos = 0u32;
    for (idx, ch) in text.char_indices() {
        if idx >= byte {
            break;
        }
        u16_pos = u16_pos.saturating_add(u32::try_from(ch.len_utf16()).unwrap_or(1));
    }
    u16_pos
}

fn advance_utf16_cursor(
    text: &str,
    byte_pos: &mut usize,
    u16_pos: &mut u32,
    target: u32,
) -> Result<usize, OffsetError> {
    while *u16_pos < target {
        let rest = &text[*byte_pos..];
        let Some(ch) = rest.chars().next() else {
            return Err(OffsetError::OutOfBounds);
        };
        let units = u32::try_from(ch.len_utf16()).unwrap_or(1);
        if units == 2 && *u16_pos + 1 == target {
            return Err(OffsetError::SplitsSurrogatePair);
        }
        *byte_pos += ch.len_utf8();
        *u16_pos += units;
    }
    Ok(*byte_pos)
}

fn edit_wants_left_widen(raw: &[u8], s: usize, e: usize, ins: &str) -> bool {
    if s == 0 || raw[s - 1] != b'\r' {
        return false;
    }
    let before_next = raw.get(s).copied();
    let after_next = if let Some(&first) = ins.as_bytes().first() {
        Some(first)
    } else {
        raw.get(e).copied()
    };
    before_next == Some(b'\n') || after_next == Some(b'\n')
}

fn edit_wants_right_widen(raw: &[u8], s: usize, e: usize, ins: &str) -> bool {
    if e >= raw.len() || raw[e] != b'\n' {
        return false;
    }
    let before_prev = if e > 0 { raw.get(e - 1).copied() } else { None };
    let after_prev = if let Some(&last) = ins.as_bytes().last() {
        Some(last)
    } else if s > 0 {
        raw.get(s - 1).copied()
    } else {
        None
    };
    before_prev == Some(b'\r') || after_prev == Some(b'\r')
}

fn advance_raw_to_client_utf16(raw: &[u8], raw_pos: &mut usize, u16_pos: &mut u32, target: usize) {
    while *raw_pos < target {
        let b = raw[*raw_pos];
        if b < 0x80 {
            if b == b'\r' && *raw_pos + 1 < raw.len() && raw[*raw_pos + 1] == b'\n' {
                *raw_pos += 2;
                *u16_pos += 1;
            } else {
                *raw_pos += 1;
                *u16_pos += 1;
            }
        } else if b < 0xE0 {
            *raw_pos += 2;
            *u16_pos += 1;
        } else if b < 0xF0 {
            *raw_pos += 3;
            *u16_pos += 1;
        } else {
            *raw_pos += 4;
            *u16_pos += 2;
        }
    }
}

/// Returns whether two client change lists are identical (`F-060-EVT-28`).
pub fn same_change(a: &[ClientChange], b: &[ClientChange]) -> bool {
    a == b
}

/// App-side mirror of raw (BOM-free) canonical document bytes that translates
/// each [`CommitRecord`] into client LF UTF-16 [`ClientChange`]s.
#[derive(Debug, Clone)]
pub struct TextMirror {
    raw: String,
    generation: u64,
    revision: BufferRevision,
}

impl TextMirror {
    /// Builds a mirror from `doc`'s current BOM-free rope bytes.
    ///
    /// # Errors
    /// Returns [`OffsetError::DocTooLarge`] when `doc.rope().len_bytes() > MAX_WEB_DOC_BYTES`.
    pub fn from_document(doc: &DocumentState) -> Result<Self, OffsetError> {
        let len = doc.rope().len_bytes();
        if len > MAX_WEB_DOC_BYTES {
            return Err(OffsetError::DocTooLarge);
        }
        let raw = doc
            .rope()
            .slice_to_string(0..len)
            .map_err(|_| OffsetError::OutOfBounds)?;
        Ok(Self {
            raw,
            generation: doc.generation(),
            revision: doc.revision(),
        })
    }

    /// Current buffer revision mirrored here.
    pub const fn revision(&self) -> BufferRevision {
        self.revision
    }

    /// Document generation mirrored here.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Length of the mirrored raw BOM-free text in bytes.
    pub fn raw_len_bytes(&self) -> usize {
        self.raw.len()
    }

    /// Returns the client LF-normalized view (`\r\n` -> `\n`; lone `\r` preserved).
    pub fn client_text(&self) -> String {
        self.raw.replace("\r\n", "\n")
    }

    /// Applies `rec` to the raw mirror and returns the corresponding client LF
    /// UTF-16 [`ClientChange`] list, widening ranges at CRLF boundaries so
    /// applying the returned changes to pre-commit client text produces exact
    /// post-commit client text (`F-060-UBI-18`, `F-060-EVT-28`).
    pub fn apply_record(&mut self, rec: &CommitRecord) -> Vec<ClientChange> {
        let mut work: Vec<(usize, usize, String)> = rec
            .source_edits
            .iter()
            .map(|e| (e.byte_range.start, e.byte_range.end, e.inserted.clone()))
            .collect();
        work.sort_by_key(|(s, e, _)| (*s, *e));

        {
            let raw = self.raw.as_bytes();
            loop {
                let mut changed = false;

                let mut i = 0;
                while i + 1 < work.len() {
                    let (s1, e1, ref ins1) = work[i];
                    let (s2, e2, ref ins2) = work[i + 1];
                    let first_widens_right = edit_wants_right_widen(raw, s1, e1, ins1);
                    let second_widens_left = edit_wants_left_widen(raw, s2, e2, ins2);
                    let touching_crlf = e1 == s2 && ins1.ends_with('\r') && ins2.starts_with('\n');
                    let collide = (e1 == s2 && (first_widens_right || second_widens_left))
                        || (e1 + 1 == s2 && first_widens_right && second_widens_left);
                    let crlf_bridge = e1 == s2
                        && ((ins1.is_empty() && s1 > 0 && raw[s1 - 1] == b'\r')
                            || (ins2.is_empty() && e2 < raw.len() && raw[e2] == b'\n')
                            || (ins1.is_empty() && ins2.starts_with('\n'))
                            || (ins2.is_empty() && ins1.ends_with('\r')));
                    if touching_crlf || collide || crlf_bridge {
                        let mid = &self.raw[e1..s2];
                        let mut merged = String::with_capacity(ins1.len() + mid.len() + ins2.len());
                        merged.push_str(ins1);
                        merged.push_str(mid);
                        merged.push_str(ins2);
                        work[i] = (s1, e2, merged);
                        work.remove(i + 1);
                        changed = true;
                    } else {
                        i += 1;
                    }
                }

                for idx in 0..work.len() {
                    let prev_e = if idx > 0 { work[idx - 1].1 } else { 0 };
                    let (s, e, ref mut ins) = work[idx];
                    if edit_wants_left_widen(raw, s, e, ins) && s > prev_e {
                        ins.insert(0, '\r');
                        work[idx].0 = s - 1;
                        changed = true;
                    }
                }
                for idx in 0..work.len() {
                    let next_s = if idx + 1 < work.len() {
                        work[idx + 1].0
                    } else {
                        raw.len()
                    };
                    let (s, e, ref mut ins) = work[idx];
                    if edit_wants_right_widen(raw, s, e, ins) && e < next_s {
                        ins.push('\n');
                        work[idx].1 = e + 1;
                        changed = true;
                    }
                }

                if !changed {
                    break;
                }
            }
        }

        let mut changes = Vec::with_capacity(work.len());
        {
            let raw = self.raw.as_bytes();
            let mut raw_pos = 0usize;
            let mut u16_pos = 0u32;
            for (s, e, ins) in work {
                advance_raw_to_client_utf16(raw, &mut raw_pos, &mut u16_pos, s);
                let from = u16_pos;
                advance_raw_to_client_utf16(raw, &mut raw_pos, &mut u16_pos, e);
                let to = u16_pos;
                changes.push(ClientChange {
                    from,
                    to,
                    insert: ins.replace("\r\n", "\n"),
                });
            }
        }

        for edit in rec.source_edits.iter().rev() {
            self.raw
                .replace_range(edit.byte_range.clone(), &edit.inserted);
        }
        self.revision = rec.revision;
        changes
    }
}

/// Adapter-side mirror of the client LF text used to validate and plan browser
/// `push` changes into client UTF-8 byte offsets.
#[derive(Debug, Clone)]
pub struct ClientText {
    text: String,
    revision: u64,
    generation: u64,
}

impl ClientText {
    /// Initializes `ClientText` from an LF-normalized snapshot.
    ///
    /// # Errors
    /// Returns [`OffsetError::DocTooLarge`] if `text.len() > MAX_WEB_DOC_BYTES`.
    pub fn from_snapshot(
        text: String,
        revision: u64,
        generation: u64,
    ) -> Result<Self, OffsetError> {
        if text.len() > MAX_WEB_DOC_BYTES {
            return Err(OffsetError::DocTooLarge);
        }
        Ok(Self {
            text,
            revision,
            generation,
        })
    }

    /// Current revision held by the client mirror.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Current document generation held by the client mirror.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Current LF-normalized client text.
    pub fn client_text(&self) -> &str {
        &self.text
    }

    /// Applies committed client changes and advances the mirrored revision.
    ///
    /// # Panics
    /// Panics if a committed [`ClientChange`] contains an out-of-bounds or
    /// mid-surrogate UTF-16 offset (which cannot occur for changes emitted by
    /// [`TextMirror::apply_record`]).
    pub fn apply_client_changes(&mut self, entry_revision: u64, changes: &[ClientChange]) {
        if !changes.is_empty() {
            let mut resolved = Vec::with_capacity(changes.len());
            let mut byte_pos = 0usize;
            let mut u16_pos = 0u32;
            for change in changes {
                let start =
                    advance_utf16_cursor(&self.text, &mut byte_pos, &mut u16_pos, change.from)
                        .expect("committed client change start must be valid UTF-16 boundary");
                let end = advance_utf16_cursor(&self.text, &mut byte_pos, &mut u16_pos, change.to)
                    .expect("committed client change end must be valid UTF-16 boundary");
                resolved.push((start..end, change.insert.as_str()));
            }
            for (range, insert) in resolved.into_iter().rev() {
                self.text.replace_range(range, insert);
            }
        }
        self.revision = entry_revision;
    }

    /// Validates `changes` against range count, insert size, ordering, bounds,
    /// surrogate-pair alignment, and resulting document size, returning planned
    /// client LF UTF-8 byte changes (`F-060-UNW-27`, `UNW-31`, `UNW-32`).
    ///
    /// # Errors
    /// Returns [`OffsetError`] for any violated limit or invalid range.
    pub fn plan(&self, changes: &[ClientChange]) -> Result<Vec<ClientByteChange>, OffsetError> {
        if changes.len() > MAX_WEB_PUSH_RANGES {
            return Err(OffsetError::TooManyRanges);
        }
        let mut total_insert = 0usize;
        let mut prev_to: Option<u32> = None;
        for change in changes {
            total_insert = total_insert.saturating_add(change.insert.len());
            if total_insert > MAX_WEB_DOC_BYTES {
                return Err(OffsetError::InsertTooLarge);
            }
            if change.from > change.to {
                return Err(OffsetError::OutOfBounds);
            }
            if prev_to.is_some_and(|pt| change.from < pt) {
                return Err(OffsetError::Overlap);
            }
            prev_to = Some(change.to);
        }

        let mut planned = Vec::with_capacity(changes.len());
        let mut byte_pos = 0usize;
        let mut u16_pos = 0u32;
        let mut total_removed = 0usize;
        for change in changes {
            let start = advance_utf16_cursor(&self.text, &mut byte_pos, &mut u16_pos, change.from)?;
            let end = advance_utf16_cursor(&self.text, &mut byte_pos, &mut u16_pos, change.to)?;
            total_removed = total_removed.saturating_add(end - start);
            planned.push(ClientByteChange {
                range: start..end,
                insert: change.insert.clone(),
            });
        }

        let resulting_bytes = self
            .text
            .len()
            .saturating_sub(total_removed)
            .saturating_add(total_insert);
        if resulting_bytes > MAX_WEB_DOC_BYTES {
            return Err(OffsetError::DocTooLarge);
        }

        Ok(planned)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use editxr_document::{
        Affinity, AnchorId, AnchorRange, AnchorRef, AnchorTable, DocumentRope, EditOp,
        MutationOrigin, SourceEdit, Transaction, TransactionId, TransactionMetadata,
    };

    use super::*;

    fn apply_client_changes_ref(before: &str, changes: &[ClientChange]) -> String {
        let mut ct = ClientText::from_snapshot(before.to_owned(), 0, 1).expect("valid snapshot");
        ct.apply_client_changes(1, changes);
        ct.client_text().to_owned()
    }

    // traceability: F-060 - F-060-UBI-19/F-060-UNW-31 UTF-16 <-> UTF-8 conversion and surrogate-pair split refusal
    // mutant: M1 count UTF-16 units as UTF-8 bytes in utf16_to_byte/byte_to_utf16
    #[test]
    fn utf16_conversion_handles_bmp_astral_and_refuses_surrogate_splits() {
        let s = "aé中😀b";
        // UTF-8 bytes: 'a'=1(0..1), 'é'=2(1..3), '中'=3(3..6), '😀'=4(6..10), 'b'=1(10..11)
        // UTF-16 units: 'a'=1(0), 'é'=1(1), '中'=1(2), '😀'=2(3..5), 'b'=1(5..6)
        assert_eq!(utf16_to_byte(s, 0), Ok(0));
        assert_eq!(utf16_to_byte(s, 1), Ok(1));
        assert_eq!(utf16_to_byte(s, 2), Ok(3));
        assert_eq!(utf16_to_byte(s, 3), Ok(6));
        assert_eq!(utf16_to_byte(s, 4), Err(OffsetError::SplitsSurrogatePair));
        assert_eq!(utf16_to_byte(s, 5), Ok(10));
        assert_eq!(utf16_to_byte(s, 6), Ok(11));
        assert_eq!(utf16_to_byte(s, 7), Err(OffsetError::OutOfBounds));

        assert_eq!(byte_to_utf16(s, 0), 0);
        assert_eq!(byte_to_utf16(s, 1), 1);
        assert_eq!(byte_to_utf16(s, 3), 2);
        assert_eq!(byte_to_utf16(s, 6), 3);
        assert_eq!(byte_to_utf16(s, 10), 5);
        assert_eq!(byte_to_utf16(s, 11), 6);
    }

    // traceability: F-060 - F-060-UNW-27/F-060-UNW-31/F-060-UNW-32 ClientText::plan limits, bounds, overlap, and surrogate refusal
    // mutant: omit >256 range cap, >1 MiB insert cap, overlap check, or surrogate-pair check in ClientText::plan
    #[test]
    fn client_text_plan_enforces_limits_ordering_bounds_and_surrogates() {
        let ct = ClientText::from_snapshot("a😀b\nc".into(), 5, 2).expect("valid");
        assert_eq!(ct.revision(), 5);
        assert_eq!(ct.generation(), 2);

        // Valid multi-change touching ranges across astral char
        let planned = ct
            .plan(&[
                ClientChange {
                    from: 0,
                    to: 1,
                    insert: "A".into(),
                },
                ClientChange {
                    from: 1,
                    to: 3,
                    insert: "🎉".into(),
                },
                ClientChange {
                    from: 5,
                    to: 6,
                    insert: "C".into(),
                },
            ])
            .expect("valid plan");
        assert_eq!(planned[0].range, 0..1);
        assert_eq!(planned[1].range, 1..5);
        assert_eq!(planned[2].range, 7..8);

        // Surrogate pair split on from or to -> SplitsSurrogatePair (-32602)
        assert_eq!(
            ct.plan(&[ClientChange {
                from: 2,
                to: 3,
                insert: String::new(),
            }]),
            Err(OffsetError::SplitsSurrogatePair)
        );
        assert_eq!(
            ct.plan(&[ClientChange {
                from: 1,
                to: 2,
                insert: String::new(),
            }]),
            Err(OffsetError::SplitsSurrogatePair)
        );

        // Out of bounds and inverted range
        assert_eq!(
            ct.plan(&[ClientChange {
                from: 0,
                to: 7,
                insert: String::new(),
            }]),
            Err(OffsetError::OutOfBounds)
        );
        assert_eq!(
            ct.plan(&[ClientChange {
                from: 4,
                to: 3,
                insert: String::new(),
            }]),
            Err(OffsetError::OutOfBounds)
        );

        // Unsorted and overlapping -> Overlap
        assert_eq!(
            ct.plan(&[
                ClientChange {
                    from: 3,
                    to: 4,
                    insert: "x".into(),
                },
                ClientChange {
                    from: 0,
                    to: 1,
                    insert: "y".into(),
                },
            ]),
            Err(OffsetError::Overlap)
        );
        assert_eq!(
            ct.plan(&[
                ClientChange {
                    from: 0,
                    to: 4,
                    insert: String::new(),
                },
                ClientChange {
                    from: 3,
                    to: 5,
                    insert: String::new(),
                },
            ]),
            Err(OffsetError::Overlap)
        );
    }

    // traceability: F-060 - F-060-UNW-27/F-060-UNW-32 ClientText::plan range count, insert size, and 1 MiB document size caps
    // mutant: omit >256 range cap, >1 MiB insert cap, or >1 MiB doc cap in ClientText::plan
    #[test]
    fn client_text_plan_enforces_range_insert_and_document_size_caps() {
        let ct = ClientText::from_snapshot("a😀b\nc".into(), 5, 2).expect("valid");
        let too_many: Vec<ClientChange> = (0..=MAX_WEB_PUSH_RANGES)
            .map(|_| ClientChange {
                from: 0,
                to: 0,
                insert: String::new(),
            })
            .collect();
        assert_eq!(ct.plan(&too_many), Err(OffsetError::TooManyRanges));

        assert_eq!(
            ct.plan(&[ClientChange {
                from: 0,
                to: 0,
                insert: "x".repeat(MAX_WEB_DOC_BYTES + 1),
            }]),
            Err(OffsetError::InsertTooLarge)
        );
        assert_eq!(
            ClientText::from_snapshot("a".repeat(MAX_WEB_DOC_BYTES + 1), 0, 1).unwrap_err(),
            OffsetError::DocTooLarge
        );
        let large_ct =
            ClientText::from_snapshot("a".repeat(MAX_WEB_DOC_BYTES - 10), 0, 1).expect("valid");
        assert_eq!(
            large_ct.plan(&[ClientChange {
                from: 0,
                to: 0,
                insert: "b".repeat(11),
            }]),
            Err(OffsetError::DocTooLarge)
        );
    }

    // traceability: F-060 - F-060-UBI-18/F-060-EVT-28 U6 CRLF/lone-CR edge widening and divergence detection
    // mutant: M2 skip CRLF edge widening in TextMirror::apply_record
    #[test]
    fn text_mirror_widens_crlf_edges_and_preserves_client_text_identity() {
        let check = |raw: &[u8], edit: SourceEdit, expected_client: &str| -> Vec<ClientChange> {
            let doc = DocumentState::new(DocumentRope::from_bytes(raw).expect("valid utf-8"));
            let mut mirror = TextMirror::from_document(&doc).expect("mirror");
            let before = mirror.client_text();
            let rec = CommitRecord {
                previous_revision: BufferRevision::from_u64(0),
                revision: BufferRevision::from_u64(1),
                origin: MutationOrigin::HumanCommand,
                source_edits: vec![edit],
            };
            let changes = mirror.apply_record(&rec);
            assert_eq!(mirror.client_text(), expected_client);
            assert_eq!(apply_client_changes_ref(&before, &changes), expected_client);
            changes
        };

        let changes_lone_cr = check(
            b"a\rb",
            SourceEdit {
                byte_range: 2..2,
                removed: String::new(),
                inserted: "\n".into(),
            },
            "a\nb",
        );
        assert!(!same_change(
            &[ClientChange {
                from: 2,
                to: 2,
                insert: "\n".into(),
            }],
            &changes_lone_cr
        ));

        check(
            b"a\rX\nb",
            SourceEdit {
                byte_range: 2..3,
                removed: "X".into(),
                inserted: String::new(),
            },
            "a\nb",
        );
        check(
            b"a\r\nb",
            SourceEdit {
                byte_range: 2..2,
                removed: String::new(),
                inserted: "Z".into(),
            },
            "a\rZ\nb",
        );
    }

    // traceability: F-060 - F-060-UBI-18 BOM-prefixed CRLF document with emoji round-trips transparently
    // mutant: include BOM bytes inside TextMirror raw coordinates
    #[test]
    fn text_mirror_excludes_bom_and_matches_client_lf_push_on_crlf_doc() {
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice("hi😀\r\nworld\r\n".as_bytes());
        let mut doc_bom = DocumentState::new(DocumentRope::from_bytes(&bom_bytes).expect("bom"));
        doc_bom.set_commit_recording(true);
        let mut anchors = AnchorTable::new();
        anchors.insert_byte_offset("mid", 8);
        let mut mirror_bom = TextMirror::from_document(&doc_bom).expect("bom mirror");
        let before_bom = mirror_bom.client_text();
        assert_eq!(before_bom, "hi😀\nworld\n");

        let tx = Transaction {
            id: TransactionId("bom-1".into()),
            origin: MutationOrigin::HumanCommand,
            base_revision: doc_bom.revision(),
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: AnchorId("mid".into()),
                    affinity: Affinity::After,
                },
                text: "new\nline".into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        doc_bom.commit(&tx, &mut anchors).expect("commit on bom");
        let recs = doc_bom.take_commit_records();
        assert_eq!(recs.records.len(), 1);
        let changes_bom = mirror_bom.apply_record(&recs.records[0]);
        assert_eq!(mirror_bom.client_text(), "hi😀\nnew\nlineworld\n");
        assert_eq!(
            apply_client_changes_ref(&before_bom, &changes_bom),
            mirror_bom.client_text()
        );
        assert!(same_change(
            &[ClientChange {
                from: 5,
                to: 5,
                insert: "new\nline".into(),
            }],
            &changes_bom
        ));
    }

    fn assert_mirror_edits_match(fixture: &str, edits: &[SourceEdit]) {
        let doc = DocumentState::new(DocumentRope::from_bytes(fixture.as_bytes()).expect("utf-8"));
        let mut mirror = TextMirror::from_document(&doc).expect("mirror");
        let client_before = mirror.client_text();
        let mut expected_raw = fixture.to_owned();
        for edit in edits.iter().rev() {
            expected_raw.replace_range(edit.byte_range.clone(), &edit.inserted);
        }
        let expected_client = expected_raw.replace("\r\n", "\n");
        let rec = CommitRecord {
            previous_revision: BufferRevision::from_u64(0),
            revision: BufferRevision::from_u64(1),
            origin: MutationOrigin::HumanCommand,
            source_edits: edits.to_vec(),
        };
        let changes = mirror.apply_record(&rec);
        assert_eq!(mirror.client_text(), expected_client);
        let reconstructed = apply_client_changes_ref(&client_before, &changes);
        assert_eq!(
            reconstructed, expected_client,
            "mismatch for fixture={fixture:?}, edits={edits:?}, changes={changes:?}"
        );
    }

    // traceability: F-060 - F-060-UBI-18/F-060-UBI-19 U6 exhaustive property-style matrix over BMP, astral emoji, lone CR, CRLF, mixed endings, and multi-op edits
    // mutant: break multi-edit merging or CRLF widening for arbitrary mixed-ending documents
    #[test]
    fn text_mirror_property_matrix_round_trips_mixed_endings_and_unicode() {
        let fixtures = [
            "",
            "\r",
            "\n",
            "\r\n",
            "\r\r\n\n\r",
            "a\rb\nc\r\nd",
            "😀\r\n🎉\r中\né\r\n",
            "\r\n😀\rX\n🇺🇸\r\n",
        ];
        let inserts = ["", "x", "\r", "\n", "\r\n", "\n\r", "😀", "\r😀\n"];

        for &fixture in &fixtures {
            let bounds: Vec<usize> = fixture
                .char_indices()
                .map(|(i, _)| i)
                .chain(std::iter::once(fixture.len()))
                .collect();

            for &s in &bounds {
                for &e in &bounds {
                    if e < s {
                        continue;
                    }
                    for &ins in &inserts {
                        assert_mirror_edits_match(
                            fixture,
                            &[SourceEdit {
                                byte_range: s..e,
                                removed: fixture[s..e].to_owned(),
                                inserted: ins.to_owned(),
                            }],
                        );
                    }
                }
            }

            if bounds.len() >= 3 {
                for i in 0..bounds.len() - 1 {
                    for j in i..bounds.len() {
                        let (s1, e1, s2) = (bounds[i], bounds[i + 1], bounds[j]);
                        if s2 < e1 {
                            continue;
                        }
                        let e2 = bounds[(j + 1).min(bounds.len() - 1)];
                        for &(ins1, ins2) in
                            &[("\r", "\n"), ("", ""), ("\r", "😀"), ("😀\r", "\n🎉")]
                        {
                            assert_mirror_edits_match(
                                fixture,
                                &[
                                    SourceEdit {
                                        byte_range: s1..e1,
                                        removed: fixture[s1..e1].to_owned(),
                                        inserted: ins1.to_owned(),
                                    },
                                    SourceEdit {
                                        byte_range: s2..e2,
                                        removed: fixture[s2..e2].to_owned(),
                                        inserted: ins2.to_owned(),
                                    },
                                ],
                            );
                        }
                    }
                }
            }
        }
    }

    fn mapping_budget_passes(
        small_median_ms: f64,
        large_median_ms: f64,
        large_p95_ms: f64,
        strict_budget: Option<f64>,
    ) -> bool {
        large_median_ms / small_median_ms <= 8.0
            && strict_budget.is_none_or(|budget| large_p95_ms <= budget)
    }

    fn strict_mapping_budget_ms(calibration_ms: f64) -> f64 {
        (3.0 * calibration_ms).min(50.0)
    }

    fn mapping_calibration_ms(bytes: &[u8]) -> f64 {
        let bytes = std::hint::black_box(bytes);
        let mut checksum = 0_u64;
        let mut offset = 0;
        let started = Instant::now();
        while offset < bytes.len() / 2 {
            checksum = checksum
                .rotate_left(5)
                .wrapping_add(u64::from(bytes[offset]));
            offset += 1;
        }
        std::hint::black_box(checksum);
        started.elapsed().as_secs_f64() * 1000.0
    }

    // traceability: untraced - #1350 scaling and opt-in timing policy control (EX-1350).
    // mutant: accept a quadratic scaling ratio of 16 by raising the limit to 16.
    #[test]
    fn text_mirror_mapping_budget_accepts_host_slowdown_but_rejects_mapping_regression() {
        // Common host slowdown preserves the linear ratio, even above 50 ms.
        assert!(mapping_budget_passes(1.0, 4.0, 4.0, None));
        assert!(mapping_budget_passes(100.0, 400.0, 400.0, None));
        assert!(mapping_budget_passes(1.0, 8.0, 8.0, None));
        assert!(!mapping_budget_passes(1.0, 8.001, 8.001, None));
        assert!(!mapping_budget_passes(1.0, 16.0, 16.0, None));
        assert!(!mapping_budget_passes(100.0, 1600.0, 1600.0, None));
        assert!(!mapping_budget_passes(0.0, 4.0, 4.0, None));
        assert!(!mapping_budget_passes(0.0, 0.0, 0.0, None));
        assert_eq!(strict_mapping_budget_ms(2.0).to_bits(), 6.0_f64.to_bits());
        assert_eq!(
            strict_mapping_budget_ms(100.0).to_bits(),
            50.0_f64.to_bits()
        );
        // Strict mode keeps the original absolute p95 boundary, including equality.
        assert!(mapping_budget_passes(12.5, 50.0, 50.0, Some(50.0)));
        assert!(!mapping_budget_passes(12.5, 50.0, 50.001, Some(50.0)));
        assert!(mapping_budget_passes(12.5, 50.0, 50.001, None));
    }

    // Historical name retained. The default scaling check uses the outlier-robust
    // median ratio median(1 MiB) / median(256 KiB) <= 8 across all 20 samples per
    // size (average of sorted indices 9 and 10) in the same run. Linear mapping
    // scales about 4x; quadratic mapping scales about 16x. Only strict mode
    // (FACTORY_PERF_STRICT=1) enforces the absolute p95 budget (sorted index 18)
    // of min(50 ms, 3*C), where C is independent half-document checksum p95
    // measured in this run. Command:
    // FACTORY_PERF_STRICT=1 cargo test --locked -p editxr-core --lib
    // client_text::tests::text_mirror_one_mib_commit_mapping_meets_50ms_p95_budget
    // -- --exact --nocapture (invoke through cargo-safe).
    // Interleave sizes and alternate order to reduce scheduling and warm-up bias.
    // Keep all 20 samples per size; no retries or sample dropping.
    // This measures size scaling, not constant-factor slowdowns at both sizes.
    // traceability: F-060 - F-060 U6 mapping has load-safe scaling and opt-in strict p95
    // mutant: introduce quadratic prefix-mapping scans in TextMirror::apply_record
    #[test]
    fn text_mirror_one_mib_commit_mapping_meets_50ms_p95_budget() {
        let strict = std::env::var("FACTORY_PERF_STRICT").as_deref() == Ok("1");
        let mut calibration_ms = Vec::with_capacity(20);
        let line = "- item 😀 café 0123456789abcdef\r\n";
        let mut fixtures = [256 * 1024, MAX_WEB_DOC_BYTES].map(|size| {
            let initial = line.repeat((size - 1024) / line.len());
            let doc =
                DocumentState::new(DocumentRope::from_bytes(initial.as_bytes()).expect("utf-8"));
            let mirror = TextMirror::from_document(&doc).expect("mirror");
            let client = ClientText::from_snapshot(mirror.client_text(), 0, mirror.generation())
                .expect("client");
            (initial, mirror, client, Vec::with_capacity(20))
        });
        for i in 0..20u64 {
            for index in if i % 2 == 0 { [0, 1] } else { [1, 0] } {
                let (initial, mirror, client, samples_ms) = &mut fixtures[index];
                let pos = (mirror.raw_len_bytes() / 2)
                    .min(mirror.raw_len_bytes().saturating_sub(line.len()));
                let snapped = pos - (pos % line.len());
                let rec = CommitRecord {
                    previous_revision: BufferRevision::from_u64(i),
                    revision: BufferRevision::from_u64(i + 1),
                    origin: MutationOrigin::HumanInput,
                    source_edits: vec![SourceEdit {
                        byte_range: snapped..snapped + 4,
                        removed: "- it".into(),
                        inserted: "* IT".into(),
                    }],
                };
                let before = if strict && index == 1 {
                    mapping_calibration_ms(initial.as_bytes())
                } else {
                    0.0
                };
                let t0 = Instant::now();
                let changes = mirror.apply_record(&rec);
                samples_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
                if strict && index == 1 {
                    calibration_ms.push(before.max(mapping_calibration_ms(initial.as_bytes())));
                }
                client.apply_client_changes(i + 1, &changes);
            }
        }
        let stats = fixtures.each_mut().map(|(initial, mirror, client, samples)| {
            assert_eq!(client.client_text(), mirror.client_text());
            assert!(
                client.client_text().contains("* IT"),
                "commits must actually mutate client text"
            );
            let bytes = initial.len();
            println!(
                "TextMirror samples: bytes={bytes} count=20 median_indices=9,10 p95_index=18 mapping_ms={samples:?}"
            );
            samples.sort_by(f64::total_cmp);
            let median = f64::midpoint(samples[9], samples[10]);
            let p95 = samples[18];
            (median, p95)
        });
        let strict_budget = if strict {
            println!("TextMirror strict calibration_ms={calibration_ms:?}");
            calibration_ms.sort_by(f64::total_cmp);
            assert!(calibration_ms[18] > 0.0, "calibration must be measurable");
            Some(strict_mapping_budget_ms(calibration_ms[18]))
        } else {
            None
        };
        let (small_median, small_p95) = stats[0];
        let (large_median, large_p95) = stats[1];
        let ratio = large_median / small_median;
        let scaling = if ratio <= 8.0 { "PASS" } else { "FAIL" };
        println!(
            "TextMirror scaling verdict={scaling} small_median_ms={small_median:.6} large_median_ms={large_median:.6} ratio={ratio:.6} limit=8 small_p95_ms={small_p95:.6} large_p95_ms={large_p95:.6} strict={strict} strict_budget_ms={strict_budget:?}"
        );
        assert!(
            mapping_budget_passes(small_median, large_median, large_p95, strict_budget),
            "REGRESSION: mapping median scaling ratio {ratio:.2} exceeds 8, or strict={strict} 1 MiB p95 {large_p95:.2} ms exceeds {strict_budget:?}"
        );
    }

    // traceability: F-060 - F-060-UBI-18 DocumentState::commit -> TextMirror::apply_record -> ClientText end-to-end anchor edit test
    // mutant: drop source_edits or miscompute client offset on replace range
    #[test]
    fn text_mirror_and_client_text_stay_identical_across_replace_undo_redo() {
        let mut doc =
            DocumentState::new(DocumentRope::from_bytes("a😀\r\nb\r\nc".as_bytes()).expect("utf8"));
        doc.set_commit_recording(true);
        let mut anchors = AnchorTable::new();
        anchors.insert_byte_offset("s", 1); // start of 😀
        anchors.insert_byte_offset("e", 5); // end of 😀

        let mut mirror = TextMirror::from_document(&doc).expect("mirror");
        let mut client = ClientText::from_snapshot(mirror.client_text(), 0, mirror.generation())
            .expect("client");

        let tx = Transaction {
            id: TransactionId("r1".into()),
            origin: MutationOrigin::HumanCommand,
            base_revision: doc.revision(),
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: AnchorId("s".into()),
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: AnchorId("e".into()),
                        affinity: Affinity::After,
                    },
                },
                text: "🎉\n!".into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        doc.commit(&tx, &mut anchors).expect("replace");
        doc.undo(&mut anchors).expect("undo");
        doc.redo(&mut anchors).expect("redo");

        let drained = doc.take_commit_records();
        assert_eq!(drained.records.len(), 3);
        for rec in &drained.records {
            let changes = mirror.apply_record(rec);
            client.apply_client_changes(rec.revision.get(), &changes);
            assert_eq!(client.client_text(), mirror.client_text());
        }
        assert_eq!(client.client_text(), "a🎉\n!\nb\nc");
    }
}
