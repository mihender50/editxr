//! Framing tests (spec §19.2, §19.3).
//!
//! Every diagnostic in this module is **rendered** and its content asserted,
//! including each number it quotes, per `crew/RULE-rendered-diagnostics.md`.
//! Asserting the error *variant* proves the branch was reached and says nothing
//! about the sentence a person reads at three in the morning.

use crate::frame::{self, Decoder, FrameError, HEADER_LEN};
use crate::limits::Limits;

fn small_limits() -> Limits {
    Limits {
        max_request_bytes: 64,
        max_response_bytes: 64,
        ..Limits::default()
    }
}

// traceability: untraced - §19.2 framing has no F- requirement of its own in this manifest; the bound and malformed-input cases that DO map are filed under F-017-UNW-02 and F-018-UNW-01
#[test]
fn a_payload_round_trips_through_the_frame() {
    let encoded = frame::encode("{\"jsonrpc\":\"2.0\"}", Limits::default()).expect("within limits");
    assert_eq!(
        &encoded[..HEADER_LEN],
        &[0, 0, 0, 17],
        "32-bit big-endian length"
    );

    let mut decoder = Decoder::new(Limits::default());
    let mut input = encoded.as_slice();
    let out = decoder.next_frame(&mut input).expect("decodes");
    assert_eq!(input, [] as [u8; 0]);
    assert_eq!(out.as_deref(), Some("{\"jsonrpc\":\"2.0\"}"));
    assert_eq!(decoder.buffered(), 0, "the frame was consumed");
}

// traceability: untraced - §19.2 framing has no F- requirement of its own in this manifest; the bound and malformed-input cases that DO map are filed under F-017-UNW-02 and F-018-UNW-01
#[test]
fn an_empty_payload_is_a_frame_and_not_a_missing_one() {
    let encoded = frame::encode("", Limits::default()).expect("within limits");
    assert_eq!(encoded, vec![0, 0, 0, 0], "header only");

    let mut decoder = Decoder::new(Limits::default());
    let mut input = encoded.as_slice();
    assert_eq!(
        decoder.next_frame(&mut input).expect("decodes").as_deref(),
        Some(""),
        "an empty payload is Some(\"\"), never None — None means 'need more bytes'"
    );
}

// traceability: untraced - §19.2 framing has no F- requirement of its own in this manifest; the bound and malformed-input cases that DO map are filed under F-017-UNW-02 and F-018-UNW-01
#[test]
fn a_frame_split_across_chunks_is_assembled() {
    let encoded = frame::encode("hello", Limits::default()).expect("within limits");
    let mut decoder = Decoder::new(Limits::default());

    for (i, byte) in encoded.iter().enumerate() {
        let mut input = std::slice::from_ref(byte);
        let result = decoder.next_frame(&mut input).expect("no decode error");
        assert_eq!(input, [] as [u8; 0]);
        if i + 1 < encoded.len() {
            assert_eq!(result, None, "byte {i} completes nothing");
        } else {
            assert_eq!(result.as_deref(), Some("hello"));
        }
    }
}

// traceability: untraced - §19.2 framing has no F- requirement of its own in this manifest; the bound and malformed-input cases that DO map are filed under F-017-UNW-02 and F-018-UNW-01
#[test]
fn several_frames_in_one_chunk_come_out_in_order() {
    let mut bytes = frame::encode("one", Limits::default()).expect("ok");
    bytes.extend(frame::encode("two", Limits::default()).expect("ok"));
    bytes.extend(frame::encode("three", Limits::default()).expect("ok"));

    let mut decoder = Decoder::new(Limits::default());
    let mut input = bytes.as_slice();
    let mut seen = Vec::new();
    while let Some(f) = decoder.next_frame(&mut input).expect("decodes") {
        seen.push(f);
    }
    assert_eq!(seen, vec!["one", "two", "three"]);
    assert_eq!(decoder.buffered(), 0);
}

// --- bounds (INV-011, §19.3) ---------------------------------------------

#[test]
fn an_oversized_header_is_refused_and_its_message_names_both_numbers() {
    let mut decoder = Decoder::new(small_limits());
    // Declares 65 bytes against a 64-byte limit, and sends no payload at all.
    let mut input = &[0, 0, 0, 65][..];
    let err = decoder
        .next_frame(&mut input)
        .expect_err("65 > 64 is refused");
    assert_eq!(
        err,
        FrameError::DeclaredTooLarge {
            declared: 65,
            limit: 64
        }
    );

    let rendered = err.to_string();
    assert!(
        rendered.contains("declares 65 bytes"),
        "the declared size is named: {rendered:?}"
    );
    assert!(
        rendered.contains("the limit is 64"),
        "the limit is named: {rendered:?}"
    );
    assert!(
        rendered.contains("No payload was admitted"),
        "and the reader is told what is now true: {rendered:?}"
    );
    assert!(
        !rendered.contains("UTF-8"),
        "an oversize refusal must not mention encoding: {rendered:?}"
    );
}

#[test]
fn an_oversized_frame_costs_four_bytes_not_its_declared_size() {
    let mut decoder = Decoder::new(small_limits());
    assert_eq!(decoder.buffer_ceiling(), 64 + HEADER_LEN);

    // A peer claiming 4 GiB must not cause 4 GiB to be buffered.
    let mut input = &[0xFF, 0xFF, 0xFF, 0xFF][..];
    let err = decoder.next_frame(&mut input).expect_err("refused");
    assert_eq!(
        err,
        FrameError::DeclaredTooLarge {
            declared: 0xFFFF_FFFF,
            limit: 64
        }
    );
    assert_eq!(
        decoder.buffered(),
        0,
        "the header was consumed and no payload was admitted"
    );
}

#[test]
fn a_response_over_the_limit_is_refused_and_nothing_is_written() {
    let payload = "x".repeat(65);
    let err = frame::encode(&payload, small_limits()).expect_err("65 > 64");
    assert_eq!(
        err,
        FrameError::ResponseTooLarge {
            bytes: 65,
            limit: 64
        }
    );

    let rendered = err.to_string();
    assert!(rendered.contains("is 65 bytes"), "got {rendered:?}");
    assert!(rendered.contains("the limit is 64"), "got {rendered:?}");
    assert!(
        rendered.contains("Nothing was written"),
        "the reader is told the write did not half-happen: {rendered:?}"
    );
}

#[test]
fn a_payload_exactly_at_the_limit_is_accepted() {
    let payload = "x".repeat(64);
    let encoded = frame::encode(&payload, small_limits()).expect("64 == 64 is within");

    let mut decoder = Decoder::new(small_limits());
    let mut input = encoded.as_slice();
    assert_eq!(
        decoder
            .next_frame(&mut input)
            .expect("decodes")
            .map(|s| s.len()),
        Some(64),
        "the bound is inclusive on both sides, or encode and decode disagree"
    );
}

// --- encoding (§19.2: the payload is UTF-8) -------------------------------

#[test]
fn a_non_utf8_payload_is_refused_and_the_message_locates_the_bad_byte() {
    let mut bytes = vec![0, 0, 0, 3];
    bytes.extend_from_slice(&[b'a', 0xFF, b'c']);

    let mut decoder = Decoder::new(Limits::default());
    let mut input = bytes.as_slice();
    let err = decoder
        .next_frame(&mut input)
        .expect_err("0xFF is not UTF-8");
    assert_eq!(
        err,
        FrameError::NotUtf8 {
            valid_up_to: 1,
            payload_len: 3
        }
    );

    let rendered = err.to_string();
    assert!(
        rendered.contains("of 3 bytes"),
        "the payload length is named: {rendered:?}"
    );
    assert!(
        rendered.contains("offset 1"),
        "the first bad byte is located: {rendered:?}"
    );
    assert!(
        rendered.contains("no message is delivered"),
        "and the reader learns the frame did not half-arrive: {rendered:?}"
    );
}

#[test]
fn a_bad_frame_does_not_desynchronise_the_stream() {
    let mut bytes = vec![0, 0, 0, 2];
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    bytes.extend(frame::encode("after", Limits::default()).expect("ok"));

    let mut decoder = Decoder::new(Limits::default());
    let mut input = bytes.as_slice();
    decoder
        .next_frame(&mut input)
        .expect_err("the bad frame is refused");
    assert_eq!(
        decoder
            .next_frame(&mut input)
            .expect("the next frame still decodes")
            .as_deref(),
        Some("after"),
        "a refused frame is consumed whole, or every later frame is garbage"
    );
}

// traceability: untraced - §19.2 framing has no F- requirement of its own in this manifest; the bound and malformed-input cases that DO map are filed under F-017-UNW-02 and F-018-UNW-01
#[test]
fn multibyte_utf8_survives_the_round_trip() {
    // A grapheme that is several scalars and several bytes, since the frame
    // length is in BYTES and a length in characters would pass a naive test.
    let payload = "漢字 e\u{301} \u{1f469}\u{200d}\u{1f467}";
    let encoded = frame::encode(payload, Limits::default()).expect("ok");

    let declared = u32::from_be_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]) as usize;
    assert_eq!(
        declared,
        payload.len(),
        "the header counts bytes, not chars"
    );
    assert_ne!(
        declared,
        payload.chars().count(),
        "the fixture must discriminate bytes from chars or it proves nothing"
    );

    let mut decoder = Decoder::new(Limits::default());
    let mut input = encoded.as_slice();
    assert_eq!(
        decoder.next_frame(&mut input).expect("decodes").as_deref(),
        Some(payload)
    );
}

#[test]
fn many_coalesced_valid_frames_never_fill_beyond_one_frame() {
    let mut bytes = Vec::new();
    for _ in 0..100 {
        bytes.extend(frame::encode("x", small_limits()).expect("ok"));
    }
    assert!(bytes.len() > 64 + HEADER_LEN);
    let mut input = bytes.as_slice();
    let mut decoder = Decoder::new(small_limits());
    let mut count = 0;
    while let Some(frame) = decoder.next_frame(&mut input).expect("valid frames") {
        assert_eq!(frame, "x");
        assert!(decoder.buffered() <= decoder.buffer_ceiling());
        count += 1;
    }
    assert_eq!(count, 100);
    assert_eq!(input, [] as [u8; 0]);
}

#[test]
fn an_oversized_header_leaves_its_payload_in_the_callers_slice() {
    let mut bytes = vec![0, 0, 0, 65];
    bytes.extend([b'x'; 65]);
    let mut input = bytes.as_slice();
    let mut decoder = Decoder::new(small_limits());
    let err = decoder.next_frame(&mut input).expect_err("65 > 64");
    assert_eq!(
        err,
        FrameError::DeclaredTooLarge {
            declared: 65,
            limit: 64,
        }
    );
    assert_eq!(input.len(), 65, "only the four header bytes were read");
    assert!(input.iter().all(|byte| *byte == b'x'));
    assert_eq!(decoder.buffered(), 0);
    assert_eq!(
        decoder
            .next_frame(&mut input)
            .expect_err("terminal until reset"),
        err
    );
    assert_eq!(input.len(), 65, "terminal errors cannot consume payload");
}
