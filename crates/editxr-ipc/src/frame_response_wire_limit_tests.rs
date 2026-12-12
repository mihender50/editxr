//! B12-05: response wire limits, independent of request decoding.
use super::{encode, Decoder, FrameError, HEADER_LEN};
use crate::limits::Limits;

// traceability: untraced - B12-05-01/03 library framing configuration witness; no catalog or reach change authorized
#[test]
fn response_configuration_accepts_wire_max_and_refuses_max_plus_one() {
    let wire_max = u32::MAX as usize;
    let valid = Limits {
        max_response_bytes: wire_max,
        ..Limits::default()
    };
    assert_eq!(
        encode("", valid).expect("wire ceiling is valid"),
        [0, 0, 0, 0]
    );
    #[cfg(target_pointer_width = "64")]
    {
        let invalid = Limits {
            max_response_bytes: wire_max + 1,
            ..valid
        };
        for payload in ["", "x"] {
            let error = encode(payload, invalid)
                .expect_err("unrepresentable configuration must refuse even a tiny payload");
            assert_eq!(
                error,
                FrameError::ResponseLimitUnrepresentable {
                    limit: wire_max + 1,
                    wire_max
                }
            );
            let diagnostic = error.to_string();
            assert!(
                diagnostic.contains("response limit 4294967296"),
                "{diagnostic}"
            );
            assert!(
                diagnostic.contains("wire maximum 4294967295"),
                "{diagnostic}"
            );
            assert!(diagnostic.contains("Nothing was written"), "{diagnostic}");
        }
    }
}

// traceability: untraced - B12-05-01 rejects a maximum usize response configuration without a giant fixture
#[cfg(target_pointer_width = "64")]
#[test]
fn response_configuration_rejects_usize_max_for_empty_payload() {
    let error = encode(
        "",
        Limits {
            max_response_bytes: usize::MAX,
            ..Limits::default()
        },
    )
    .expect_err("configuration is checked before frame allocation");
    assert_eq!(
        error,
        FrameError::ResponseLimitUnrepresentable {
            limit: usize::MAX,
            wire_max: u32::MAX as usize
        }
    );
    let diagnostic = error.to_string();
    assert!(diagnostic.contains(&usize::MAX.to_string()), "{diagnostic}");
    assert!(
        diagnostic.contains("wire maximum 4294967295"),
        "{diagnostic}"
    );
}

// traceability: untraced - B12-05-03 inclusive byte bounds and exact big-endian UTF-8 frame compatibility
#[test]
fn inclusive_small_response_cap_preserves_wire_bytes_and_utf8() {
    for (payload, cap, header) in [
        ("", 0, [0, 0, 0, 0]),
        ("x", 1, [0, 0, 0, 1]),
        ("é漢", 5, [0, 0, 0, 5]),
    ] {
        let limits = Limits {
            max_request_bytes: cap,
            max_response_bytes: cap,
            ..Limits::default()
        };
        let encoded = encode(payload, limits).expect("exact cap is accepted");
        assert_eq!(&encoded[..HEADER_LEN], &header);
        assert_eq!(&encoded[HEADER_LEN..], payload.as_bytes());
        let mut input = encoded.as_slice();
        assert_eq!(
            Decoder::new(limits)
                .next_frame(&mut input)
                .expect("round trip"),
            Some(payload.to_owned())
        );
        assert!(input.is_empty());
        let over = format!("{payload}x");
        assert_eq!(
            encode(&over, limits),
            Err(FrameError::ResponseTooLarge {
                bytes: cap + 1,
                limit: cap
            })
        );
    }
}

// traceability: untraced - B12-05-02 checks measured u32 length bounds without constructing a giant payload
#[test]
fn measured_response_length_accepts_wire_max_and_refuses_max_plus_one() {
    let wire_max = u32::MAX as usize;
    assert_eq!(
        super::checked_response_length(wire_max - 1),
        Ok(u32::MAX - 1)
    );
    assert_eq!(super::checked_response_length(wire_max), Ok(u32::MAX));
    #[cfg(target_pointer_width = "64")]
    {
        for bytes in [wire_max + 1, usize::MAX] {
            assert_eq!(
                super::checked_response_length(bytes),
                Err(FrameError::ResponseTooLarge {
                    bytes,
                    limit: wire_max
                })
            );
        }
    }
}
