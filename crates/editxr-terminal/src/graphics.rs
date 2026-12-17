//! Byte-level encoder/decoder for the Kitty graphics protocol.
//!
//! This module is deliberately inert: it builds command bytes and parses
//! reply bytes, and nothing else. No I/O, no globals, no filesystem access.
//! The caller owns the terminal connection; this module only owns the wire
//! format, which keeps every rule here testable without a real terminal.
//!
//! Protocol forms, verbatim from
//! <https://sw.kovidgoyal.net/kitty/graphics-protocol/>, with `ESC` standing
//! for the single byte `0x1B`, `CSI` for `ESC [`, and `ESC \` for the string
//! terminator (`0x1B 0x5C`):
//!
//! ```text
//! query              ESC _ G i=31,s=1,v=1,a=q,t=d,f=24 ; AAAA ESC \
//! reply, ok          ESC _ G i=31;OK ESC \
//! reply, error       ESC _ G i=31;<error message> ESC \
//! cursor_to          CSI <row+1> ; <col+1> H
//! transmit+display   ESC _ G a=T,f=100,i=<id>,p=<placement>,c=<cols>,
//!                        r=<rows>,C=1,q=2,m=1 ; <base64 chunk> ESC \
//!   continuation     ESC _ G m=1 ; <base64 chunk> ESC \
//!   final chunk      ESC _ G m=0 ; <base64 chunk> ESC \
//! place existing     ESC _ G a=p,i=<id>,p=<placement>,c=<cols>,r=<rows>,
//!                        C=1,q=2 ESC \
//! delete placement   ESC _ G a=d,d=i,i=<id>,p=<placement> ESC \
//! delete image       ESC _ G a=d,d=I,i=<id> ESC \
//! ```
//!
//! The spaces around `ESC`, `CSI`, and `;` above are for legibility only;
//! the actual wire bytes have no spaces, which is why the tests below
//! assert exact byte strings rather than a "looks like the protocol" shape.
//!
//! Callers, not this module, sequence commands: the protocol renders a
//! placement "at the current cursor position, from the upper left corner
//! of the current cell", so whoever owns the terminal cursor must write
//! [`cursor_to`] immediately before every [`transmit_png`] and
//! [`place_existing`] call. This module has no cursor state of its own, so
//! it cannot enforce that ordering itself.

const ESC: u8 = 0x1B;

/// The graphics id this module uses for its own capability query.
///
/// Fixed rather than caller-supplied: a query is a one-shot handshake this
/// module owns end to end (it both builds the query and parses the matching
/// reply), so there is no case where a caller needs a different id here.
pub const QUERY_ID: u32 = 31;

/// Largest base64 payload, in bytes, carried by a single transmit command.
///
/// Kitty terminals cap the escape sequence length a client may send in one
/// APC string; splitting at this boundary is what keeps a large image from
/// producing a single command a terminal would refuse or truncate.
pub const MAX_CHUNK: usize = 4096;

/// Builds the capability query in the exact form the protocol defines.
///
/// The payload `AAAA` is the base64 encoding of a single zero pixel: the
/// query asks the terminal to decode a throwaway 1x1 image and echo the
/// result, which is how a client tells "understands graphics" apart from
/// "silently ignores unknown escape sequences".
pub fn query() -> Vec<u8> {
    let mut out = Vec::new();
    out.push(ESC);
    out.extend_from_slice(b"_G");
    out.extend_from_slice(format!("i={QUERY_ID},s=1,v=1,a=q,t=d,f=24").as_bytes());
    out.push(b';');
    out.extend_from_slice(b"AAAA");
    out.push(ESC);
    out.push(b'\\');
    out
}

/// Builds the cursor-position command that must precede every placement.
///
/// Per the protocol, "The image is rendered at the current cursor
/// position, from the upper left corner of the current cell." Placement
/// commands carry no coordinates of their own, so this is the only way to
/// choose where a placement lands. `row` and `col` are 0-based cell
/// coordinates; this translates them to the CSI cursor-position form's
/// 1-based ones.
pub fn cursor_to(row: u16, col: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(ESC);
    out.push(b'[');
    out.extend_from_slice(format!("{};{}H", row + 1, col + 1).as_bytes());
    out
}

/// Builds the command(s) to transmit a PNG and place it on the screen,
/// splitting the base64 payload across [`MAX_CHUNK`]-sized commands per
/// the protocol's chunked-transfer rule.
///
/// Only the first command carries the placement keys
/// (`a=T,f=100,i=,p=,c=,r=,C=1,q=2`); every later command carries only the
/// `m` continuation flag, because the protocol treats the first command as
/// opening a multi-part transfer that the following commands merely
/// append to.
///
/// `C=1` is set because, per the protocol, "the client can ask the
/// terminal emulator to not move the cursor at all by specifying `C=1`";
/// without it the terminal would advance the cursor by the placement's
/// `cols`/`rows` on its own, desynchronising it from the cell painter's
/// own cursor cache. `q=2` is set because you can "set it to `2` to
/// suppress failure responses", so a transfer the terminal rejects cannot
/// inject a reply into the key stream this module's caller reads next.
///
/// `placement_id`, paired with `image_id`, is what the protocol uses to
/// tell placements of the same image apart: "Every placement is uniquely
/// identified by the pair of the image id and the placement id", and
/// "every transmitted image can be displayed an arbitrary number of times
/// on the screen, in different locations".
pub fn transmit_png(image_id: u32, placement_id: u32, cols: u16, rows: u16, png: &[u8]) -> Vec<u8> {
    let encoded = base64_encode(png);
    // `chunks` yields nothing for an empty slice, but the protocol still
    // needs one command (with an empty payload) to open and close the
    // transfer, so that case is carved out explicitly.
    let chunks: Vec<&[u8]> = if encoded.is_empty() {
        vec![encoded.as_slice()]
    } else {
        encoded.chunks(MAX_CHUNK).collect()
    };
    let last_index = chunks.len() - 1;

    let mut out = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let is_last = index == last_index;
        let m_flag = u8::from(!is_last);
        out.push(ESC);
        out.extend_from_slice(b"_G");
        if index == 0 {
            let keys = format!(
                "a=T,f=100,i={image_id},p={placement_id},c={cols},r={rows},C=1,q=2,m={m_flag}"
            );
            out.extend_from_slice(keys.as_bytes());
        } else {
            out.extend_from_slice(format!("m={m_flag}").as_bytes());
        }
        out.push(b';');
        out.extend_from_slice(chunk);
        out.push(ESC);
        out.push(b'\\');
    }
    out
}

/// Builds the command that displays an already-transmitted image as a new
/// placement, without resending any image data.
///
/// This is the protocol's `a=p` action: because "every transmitted image
/// can be displayed an arbitrary number of times on the screen, in
/// different locations", redisplaying it (after a scroll or resize, say)
/// only needs a placement command, not another transfer.
///
/// The limit this accepts, stated: with `q=2` a placement that names an image
/// the terminal no longer holds reports nothing, and the block shows blank cells
/// rather than the placeholder. That is reachable -- the terminal evicts images
/// under its own quota, and this code never learns of it. `q=1` was tried first
/// so an id error would come back, but nothing consumes a reply: the recogniser
/// swallows every `Gi=<n>;` and `classify_payload` ignores the id, so one failed
/// placement would flip the session to Unsupported. Until a reply consumer
/// exists, silence we have chosen beats an error we would misread.
///
/// This carries the same `C=1` (leave the cursor where the caller put it) and
/// `q=2` (suppress failure replies) keys as [`transmit_png`], for the same
/// reasons.
pub fn place_existing(image_id: u32, placement_id: u32, cols: u16, rows: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(ESC);
    out.extend_from_slice(b"_G");
    let keys = format!("a=p,i={image_id},p={placement_id},c={cols},r={rows},C=1,q=2");
    out.extend_from_slice(keys.as_bytes());
    out.push(ESC);
    out.push(b'\\');
    out
}

/// Builds the command that deletes one placement of one image.
///
/// Uses the protocol's `d=i` deletion target: "If you specify a `p` key
/// for the placement id as well, then only the placement with the
/// specified image id and placement id will be deleted" — and `d=i`
/// itself keeps the underlying image data resident, so the same image can
/// still be redisplayed later with [`place_existing`].
pub fn delete_placement(image_id: u32, placement_id: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(ESC);
    out.extend_from_slice(b"_G");
    out.extend_from_slice(format!("a=d,d=i,i={image_id},p={placement_id}").as_bytes());
    out.push(ESC);
    out.push(b'\\');
    out
}

/// Builds the command that deletes an image and frees its transmitted
/// data.
///
/// Uses `d=I` rather than [`delete_placement`]'s `d=i`: the protocol
/// distinguishes deleting one placement from freeing the image data
/// outright, and `d=I` is the "also free the image" form, for when no
/// placement of this image will be redisplayed.
pub fn delete_image(image_id: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(ESC);
    out.extend_from_slice(b"_G");
    out.extend_from_slice(format!("a=d,d=I,i={image_id}").as_bytes());
    out.push(ESC);
    out.push(b'\\');
    out
}

/// Finds the first occurrence of `needle` in `haystack`, if any.
///
/// A hand-rolled search rather than a `str`/`Vec` API: the input is raw
/// terminal bytes, not necessarily valid UTF-8, so this has to work purely
/// in terms of byte windows.
#[cfg(test)]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Standard base64 alphabet (RFC 4648 section 4): unpadded index -> byte.
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `data` as standard (padded) base64.
///
/// Written by hand instead of pulling in a dependency: the graphics
/// protocol only ever needs this one encoding direction, and the module's
/// whole reason to exist is to stay free of external crates so its output
/// is exhaustively checkable against the RFC's own test vectors.
fn base64_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().div_ceil(3) * 4);
    let mut whole = data.chunks_exact(3);
    for triple in whole.by_ref() {
        let n =
            (usize::from(triple[0]) << 16) | (usize::from(triple[1]) << 8) | usize::from(triple[2]);
        out.push(BASE64_ALPHABET[(n >> 18) & 0x3F]);
        out.push(BASE64_ALPHABET[(n >> 12) & 0x3F]);
        out.push(BASE64_ALPHABET[(n >> 6) & 0x3F]);
        out.push(BASE64_ALPHABET[n & 0x3F]);
    }
    match whole.remainder() {
        [a] => {
            let n = usize::from(*a) << 16;
            out.push(BASE64_ALPHABET[(n >> 18) & 0x3F]);
            out.push(BASE64_ALPHABET[(n >> 12) & 0x3F]);
            out.extend_from_slice(b"==");
        }
        [a, b] => {
            let n = (usize::from(*a) << 16) | (usize::from(*b) << 8);
            out.push(BASE64_ALPHABET[(n >> 18) & 0x3F]);
            out.push(BASE64_ALPHABET[(n >> 12) & 0x3F]);
            out.push(BASE64_ALPHABET[(n >> 6) & 0x3F]);
            out.push(b'=');
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_matches_protocol_bytes_exactly() {
        let expected = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\".to_vec();
        assert_eq!(query(), expected);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), b"".to_vec());
        assert_eq!(base64_encode(b"f"), b"Zg==".to_vec());
        assert_eq!(base64_encode(b"fo"), b"Zm8=".to_vec());
        assert_eq!(base64_encode(b"foo"), b"Zm9v".to_vec());
        assert_eq!(base64_encode(b"foob"), b"Zm9vYg==".to_vec());
        assert_eq!(base64_encode(b"fooba"), b"Zm9vYmE=".to_vec());
        assert_eq!(base64_encode(b"foobar"), b"Zm9vYmFy".to_vec());
    }

    #[test]
    fn cursor_to_matches_protocol_bytes_exactly() {
        // Row/col are 0-based inputs; the wire form is 1-based, so (0, 0)
        // is the top-left cell and must render as row 1, col 1.
        assert_eq!(cursor_to(0, 0), b"\x1b[1;1H".to_vec());
        assert_eq!(cursor_to(2, 19), b"\x1b[3;20H".to_vec());
    }

    #[test]
    fn transmit_png_small_payload_is_one_final_command() {
        // base64("hi") == "aGk=", well under MAX_CHUNK, so this must come
        // out as a single command carrying the full key set and m=0.
        let expected = b"\x1b_Ga=T,f=100,i=1,p=2,c=3,r=4,C=1,q=2,m=0;aGk=\x1b\\".to_vec();
        assert_eq!(transmit_png(1, 2, 3, 4, b"hi"), expected);
    }

    /// Splits a run of concatenated `ESC _ G <keys> ; <payload> ESC \`
    /// commands into `(keys, payload)` pairs, for asserting the structural
    /// properties of a multi-chunk transfer.
    fn split_commands(bytes: &[u8]) -> Vec<(&[u8], &[u8])> {
        let mut out = Vec::new();
        let mut rest = bytes;
        while let Some(start) = find_subslice(rest, &[ESC, b'_', b'G']) {
            let after_start = &rest[start + 3..];
            let end = find_subslice(after_start, &[ESC, b'\\'])
                .expect("test input has a terminator for every opened command");
            let content = &after_start[..end];
            let semicolon = content
                .iter()
                .position(|&b| b == b';')
                .expect("every graphics command has a key/payload separator");
            out.push((&content[..semicolon], &content[semicolon + 1..]));
            rest = &after_start[end + 2..];
        }
        out
    }

    #[test]
    fn transmit_png_large_payload_splits_into_chunks() {
        // 7500 is divisible by 3, so base64 needs no padding: encoded len
        // is exactly 10_000, which is not a multiple of MAX_CHUNK (4096),
        // so the split is 4096 + 4096 + 1808 (a genuinely partial last
        // chunk), all still divisible by 4.
        let png = vec![0u8; 7500];
        let out = transmit_png(42, 7, 100, 50, &png);
        let commands = split_commands(&out);

        assert_eq!(commands.len(), 3);

        let (first_keys, first_payload) = commands[0];
        assert_eq!(first_keys, b"a=T,f=100,i=42,p=7,c=100,r=50,C=1,q=2,m=1");
        let (second_keys, second_payload) = commands[1];
        assert_eq!(second_keys, b"m=1");
        let (third_keys, third_payload) = commands[2];
        assert_eq!(third_keys, b"m=0");

        for payload in [first_payload, second_payload] {
            assert!(payload.len() <= MAX_CHUNK);
            assert_eq!(payload.len() % 4, 0);
        }
        assert!(third_payload.len() <= MAX_CHUNK);
        assert_eq!(
            first_payload.len() + second_payload.len() + third_payload.len(),
            10_000
        );
    }

    #[test]
    fn place_existing_matches_protocol_bytes_exactly() {
        let expected = b"\x1b_Ga=p,i=1,p=2,c=3,r=4,C=1,q=2\x1b\\".to_vec();
        assert_eq!(place_existing(1, 2, 3, 4), expected);
    }

    #[test]
    fn delete_placement_matches_protocol_bytes_exactly() {
        let expected = b"\x1b_Ga=d,d=i,i=5,p=9\x1b\\".to_vec();
        assert_eq!(delete_placement(5, 9), expected);
    }

    #[test]
    fn delete_image_matches_protocol_bytes_exactly() {
        let expected = b"\x1b_Ga=d,d=I,i=5\x1b\\".to_vec();
        assert_eq!(delete_image(5), expected);
    }

    #[test]
    fn delete_placement_and_delete_image_differ_only_in_d_flag() {
        let placement = delete_placement(5, 9);
        let image = delete_image(5);
        // Both commands share the "ESC _ G a=d,d=" prefix (9 bytes); the
        // very next byte is the only thing that tells "delete one
        // placement" (i, image data stays resident for place_existing)
        // from "delete the whole image" (I, frees the image data too).
        let shared_prefix = b"\x1b_Ga=d,d=";
        assert_eq!(&placement[..shared_prefix.len()], shared_prefix);
        assert_eq!(&image[..shared_prefix.len()], shared_prefix);
        assert_eq!(placement[shared_prefix.len()], b'i');
        assert_eq!(image[shared_prefix.len()], b'I');
    }

    #[test]
    fn transmit_png_and_place_existing_pin_cursor_and_suppress_errors() {
        let transmit = transmit_png(1, 2, 3, 4, b"hi");
        let (transmit_keys, _payload) = split_commands(&transmit)[0];
        // Assert on the key section specifically, not "contains C=1
        // somewhere in the whole command", so a future edit that drops
        // either key from the key-building code is still caught even if
        // an unrelated byte elsewhere happened to match.
        assert!(find_subslice(transmit_keys, b"C=1").is_some());
        assert!(find_subslice(transmit_keys, b"q=2").is_some());

        let place = place_existing(1, 2, 3, 4);
        // place_existing carries no `;`-delimited payload, so its whole
        // content (between the ESC _ G prefix and the ESC \ terminator)
        // is key section.
        let place_content = &place[3..place.len() - 2];
        assert!(find_subslice(place_content, b"C=1").is_some());
        // REVIEW-230-R3 RV5: `q=1` was chosen so an id error would come back
        // and route to a re-transmission -- but nothing consumes a reply. The
        // recogniser swallows every `Gi=<n>;` and `classify_payload` ignores
        // the id, so one failed placement would flip the whole session to
        // Unsupported. Until a reply consumer exists, `q=2` is the honest
        // setting: silence we have decided on, rather than an error we would
        // misread.
        assert!(find_subslice(place_content, b"q=2").is_some());
        assert!(find_subslice(place_content, b"q=1").is_none());
    }

    fn expected_zero_base64(a_count: usize, padding: &[u8]) -> Vec<u8> {
        let mut expected = vec![b'A'; a_count];
        expected.extend_from_slice(padding);
        expected
    }

    fn verify_chunk_boundary_stream(
        bytes: &[u8],
        image_id: u32,
        placement_id: u32,
        cols: u16,
        rows: u16,
        expected_chunk_lens: &[usize],
        expected_payload: &[u8],
    ) -> Result<(), String> {
        let commands = split_commands(bytes);
        if commands.is_empty() {
            return Err("empty command stream".into());
        }
        let reconstructed_len: usize = commands
            .iter()
            .map(|(keys, payload)| 3 + keys.len() + 1 + payload.len() + 2)
            .sum();
        if reconstructed_len != bytes.len() {
            return Err(format!(
                "stream framing mismatch: parsed {reconstructed_len} bytes of {}",
                bytes.len()
            ));
        }
        if commands.len() != expected_chunk_lens.len() {
            return Err(format!(
                "chunk count mismatch: got {}, want {}",
                commands.len(),
                expected_chunk_lens.len()
            ));
        }

        let last = commands.len() - 1;
        let first_m = u8::from(last > 0);
        let expected_first_keys = format!(
            "a=T,f=100,i={image_id},p={placement_id},c={cols},r={rows},C=1,q=2,m={first_m}"
        );
        if commands[0].0 != expected_first_keys.as_bytes() {
            return Err(format!(
                "first command keys mismatch: got {:?}, want {:?}",
                String::from_utf8_lossy(commands[0].0),
                expected_first_keys
            ));
        }

        let mut terminal_count = 0usize;
        let mut combined = Vec::with_capacity(expected_payload.len());
        for (idx, &(keys, payload)) in commands.iter().enumerate() {
            let is_last = idx == last;
            if idx > 0 {
                let want_keys: &[u8] = if is_last { b"m=0" } else { b"m=1" };
                if keys != want_keys {
                    return Err(format!(
                        "chunk {idx} keys mismatch: got {:?}, want {:?}",
                        String::from_utf8_lossy(keys),
                        String::from_utf8_lossy(want_keys)
                    ));
                }
            }
            if keys == b"m=0" || keys.ends_with(b",m=0") {
                terminal_count += 1;
            }
            if payload.is_empty() {
                return Err(format!("chunk {idx} has empty payload"));
            }
            if payload.len() > MAX_CHUNK || payload.len() % 4 != 0 {
                return Err(format!(
                    "chunk {idx} invalid payload length {}",
                    payload.len()
                ));
            }
            if payload.len() != expected_chunk_lens[idx] {
                return Err(format!(
                    "chunk {idx} length mismatch: got {}, want {}",
                    payload.len(),
                    expected_chunk_lens[idx]
                ));
            }
            combined.extend_from_slice(payload);
        }

        if terminal_count != 1 {
            return Err(format!(
                "expected exactly one terminal m=0 command, found {terminal_count}"
            ));
        }
        if combined != expected_payload {
            return Err(format!(
                "concatenated payload mismatch: got {} bytes, want {} bytes",
                combined.len(),
                expected_payload.len()
            ));
        }
        Ok(())
    }

    fn assert_valid_stream(
        bytes: &[u8],
        placement: (u32, u32, u16, u16),
        chunk_lens: &[usize],
        payload: &[u8],
    ) {
        let (image_id, placement_id, cols, rows) = placement;
        assert_eq!(
            verify_chunk_boundary_stream(
                bytes,
                image_id,
                placement_id,
                cols,
                rows,
                chunk_lens,
                payload,
            ),
            Ok(()),
            "original stream must pass before corruption"
        );
    }

    fn assert_diagnostic(result: Result<(), String>, prefix: &str, context: &str) {
        let error = result.expect_err(context);
        assert!(
            error.starts_with(prefix),
            "{context}: expected {prefix}, got {error}"
        );
    }

    fn assert_corrupted_streams_rejected(image_id: u32, placement_id: u32, cols: u16, rows: u16) {
        let placement = (image_id, placement_id, cols, rows);
        let valid_6145 = transmit_png(image_id, placement_id, cols, rows, &vec![0u8; 6145]);
        let expected_6145 = expected_zero_base64(8194, b"==");
        assert_valid_stream(&valid_6145, placement, &[4096, 4096, 4], &expected_6145);
        let last_cmd_start = valid_6145
            .windows(3)
            .rposition(|w| w == [ESC, b'_', b'G'])
            .expect("6145 stream has a final command");
        let dropped_final = &valid_6145[..last_cmd_start];
        // Original count rejects before keys; shortened count reaches final keys.
        assert_diagnostic(
            verify_chunk_boundary_stream(
                dropped_final,
                image_id,
                placement_id,
                cols,
                rows,
                &[4096, 4096, 4],
                &expected_6145,
            ),
            "chunk count mismatch:",
            "oracle must reject a stream with its final chunk dropped",
        );
        assert_diagnostic(
            verify_chunk_boundary_stream(
                dropped_final,
                image_id,
                placement_id,
                cols,
                rows,
                &[4096, 4096],
                &expected_6145,
            ),
            "chunk 1 keys mismatch:",
            "oracle must reject a truncated stream even with shortened expected chunk count",
        );

        let valid_6144 = transmit_png(image_id, placement_id, cols, rows, &vec![0u8; 6144]);
        let expected_6144 = expected_zero_base64(8192, b"");
        assert_valid_stream(&valid_6144, placement, &[4096, 4096], &expected_6144);
        let mut non_terminal_final = valid_6144;
        let m0_pos =
            find_subslice(&non_terminal_final, b"m=0;").expect("6144 stream has terminal m=0;");
        non_terminal_final[m0_pos + 2] = b'1';
        assert_diagnostic(
            verify_chunk_boundary_stream(
                &non_terminal_final,
                image_id,
                placement_id,
                cols,
                rows,
                &[4096, 4096],
                &expected_6144,
            ),
            "chunk 1 keys mismatch:",
            "oracle must reject m=1 on the final chunk",
        );

        let mut trailing_empty = transmit_png(image_id, placement_id, cols, rows, &vec![0u8; 3072]);
        let expected_3072 = expected_zero_base64(4096, b"");
        assert_valid_stream(&trailing_empty, placement, &[4096], &expected_3072);
        let m0_3072 =
            find_subslice(&trailing_empty, b",m=0;").expect("3072 stream has single-command m=0;");
        trailing_empty[m0_3072 + 3] = b'1';
        // Framing and keys pass, so this control reaches the empty payload check.
        trailing_empty.extend_from_slice(b"\x1b_Gm=0;\x1b\\");
        assert_diagnostic(
            verify_chunk_boundary_stream(
                &trailing_empty,
                image_id,
                placement_id,
                cols,
                rows,
                &[4096, 0],
                &expected_3072,
            ),
            "chunk 1 has empty payload",
            "oracle must reject an empty trailing m=0 command",
        );

        let mut bad_padding = transmit_png(image_id, placement_id, cols, rows, &vec![0u8; 3071]);
        let expected_3071 = expected_zero_base64(4095, b"=");
        assert_valid_stream(&bad_padding, placement, &[4096], &expected_3071);
        let pad_pos = bad_padding
            .iter()
            .rposition(|&b| b == b'=')
            .expect("3071 stream has = padding");
        bad_padding[pad_pos] = b'A';
        assert_diagnostic(
            verify_chunk_boundary_stream(
                &bad_padding,
                image_id,
                placement_id,
                cols,
                rows,
                &[4096],
                &expected_3071,
            ),
            "concatenated payload mismatch:",
            "oracle must reject corrupted Base64 padding",
        );
    }

    // traceability: untraced - #1350 CX-GRAPHICS-CHUNK-01 pin Kitty transmit_png Base64 chunk boundaries (3071, 3072, 3073, 6144, 6145) and terminal m=0 framing.
    // mutant: drop the final chunk or keep m=1 on the final chunk of a serialized transfer (rejected by verify_chunk_boundary_stream).
    #[test]
    fn cx_graphics_chunk_boundary_matrix() {
        let (image_id, placement_id, cols, rows) = (17, 3, 80, 24);

        // Exact-multiple Base64 cases (no padding, no empty trailing m=0 command).
        let exact_multiples: [(usize, usize, &[usize]); 2] =
            [(3072, 4096, &[4096]), (6144, 8192, &[4096, 4096])];
        for (input_len, a_count, chunk_lens) in exact_multiples {
            let png = vec![0u8; input_len];
            let stream = transmit_png(image_id, placement_id, cols, rows, &png);
            let expected = expected_zero_base64(a_count, b"");
            assert_eq!(
                verify_chunk_boundary_stream(
                    &stream,
                    image_id,
                    placement_id,
                    cols,
                    rows,
                    chunk_lens,
                    &expected,
                ),
                Ok(()),
                "exact-multiple case len={input_len}"
            );
        }

        // Padded boundary and padded-overflow cases.
        let padded_cases: [(usize, usize, &[u8], &[usize]); 3] = [
            (3071, 4095, b"=", &[4096]),
            (3073, 4098, b"==", &[4096, 4]),
            (6145, 8194, b"==", &[4096, 4096, 4]),
        ];
        for (input_len, a_count, padding, chunk_lens) in padded_cases {
            let png = vec![0u8; input_len];
            let stream = transmit_png(image_id, placement_id, cols, rows, &png);
            let expected = expected_zero_base64(a_count, padding);
            assert_eq!(
                verify_chunk_boundary_stream(
                    &stream,
                    image_id,
                    placement_id,
                    cols,
                    rows,
                    chunk_lens,
                    &expected,
                ),
                Ok(()),
                "padded boundary case len={input_len}"
            );
        }

        // Explicit negative controls through the same oracle on test-local corrupted streams.
        assert_corrupted_streams_rejected(image_id, placement_id, cols, rows);
    }
}
