//! Header-level image validation: magic-number sniff (PNG, JPEG, WebP) and
//! dimension sanity. Reads only a few header bytes, never decodes pixels, and
//! never trusts a server-claimed MIME type.

use std::fmt;

/// Largest accepted width or height in pixels.
pub const MAX_DIMENSION: u32 = 8192;
/// Largest accepted pixel count (`width * height`).
pub const MAX_PIXELS: u64 = 50_000_000;

/// Detected container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
    /// WebP.
    Webp,
}

impl ImageFormat {
    /// File extension, without the dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }
}

/// What the header says about an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    /// Sniffed format.
    pub format: ImageFormat,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Why image bytes were rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// No bytes.
    Empty,
    /// Not PNG, JPEG or WebP.
    UnknownFormat,
    /// Header too short or inconsistent.
    Malformed,
    /// A side is zero.
    ZeroDimension,
    /// A side or the pixel count exceeds the caps.
    TooLarge {
        /// Claimed width.
        width: u32,
        /// Claimed height.
        height: u32,
    },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the image is empty"),
            Self::UnknownFormat => f.write_str("the image is not a PNG, JPEG or WebP"),
            Self::Malformed => f.write_str("the image header is malformed"),
            Self::ZeroDimension => f.write_str("the image has a zero dimension"),
            Self::TooLarge { width, height } => {
                write!(
                    f,
                    "the image dimensions {width}x{height} exceed the safety cap"
                )
            }
        }
    }
}

impl std::error::Error for ImageError {}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 2)?;
    Some(u32::from(s[0]) << 8 | u32::from(s[1]))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 2)?;
    Some(u32::from(s[1]) << 8 | u32::from(s[0]))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 3)?;
    Some(u32::from(s[2]) << 16 | u32::from(s[1]) << 8 | u32::from(s[0]))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn png_dims(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(12..16)? != b"IHDR" || be32(b, 8)? != 13 {
        return None;
    }
    Some((be32(b, 16)?, be32(b, 20)?))
}

fn jpeg_dims(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    // Every iteration advances `i` by at least 2, so this ends within `b.len()`.
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let marker = b[i + 1];
        match marker {
            0xFF => i += 1, // fill byte
            0x01 | 0xD0..=0xD8 => i += 2,
            0xD9 | 0xDA => return None, // end / scan before any frame header
            _ => {
                let len = usize::try_from(be16(b, i + 2)?).ok()?;
                if len < 2 {
                    return None;
                }
                let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
                if is_sof {
                    return Some((be16(b, i + 7)?, be16(b, i + 5)?));
                }
                i = i.checked_add(2 + len)?;
            }
        }
    }
    None
}

fn webp_dims(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => {
            if b.get(23..26)? != [0x9D, 0x01, 0x2A] {
                return None;
            }
            Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            if *b.get(20)? != 0x2F {
                return None;
            }
            let bits = le32(b, 21)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

/// Sniffs the format from magic bytes and reads the claimed dimensions.
///
/// # Errors
///
/// An [`ImageError`] for empty, unknown, malformed, zero-sized or oversized
/// images.
pub fn inspect(bytes: &[u8]) -> Result<ImageInfo, ImageError> {
    if bytes.is_empty() {
        return Err(ImageError::Empty);
    }
    let (format, dims) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        (ImageFormat::Png, png_dims(bytes))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        (ImageFormat::Jpeg, jpeg_dims(bytes))
    } else if bytes.len() >= 16 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        (ImageFormat::Webp, webp_dims(bytes))
    } else {
        return Err(ImageError::UnknownFormat);
    };
    let (width, height) = dims.ok_or(ImageError::Malformed)?;
    if width == 0 || height == 0 {
        return Err(ImageError::ZeroDimension);
    }
    if width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(ImageError::TooLarge { width, height });
    }
    Ok(ImageInfo {
        format,
        width,
        height,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 17, 8];
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        v
    }

    fn webp_vp8x(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x1a\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        v.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        v.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        v
    }

    fn webp_vp8l(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x1a\0\0\0WEBPVP8L\x05\0\0\0\x2f".to_vec();
        v.extend_from_slice(&((w - 1) | ((h - 1) << 14)).to_le_bytes());
        v
    }

    fn webp_vp8(w: u16, h: u16) -> Vec<u8> {
        let mut v = b"RIFF\x1a\0\0\0WEBPVP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
        v.extend_from_slice(&w.to_le_bytes());
        v.extend_from_slice(&h.to_le_bytes());
        v
    }

    // F-059-UNW-01
    #[test]
    fn sniffs_all_three_formats_and_reads_dimensions() {
        assert_eq!(
            inspect(&png(640, 480)).unwrap(),
            ImageInfo {
                format: ImageFormat::Png,
                width: 640,
                height: 480
            }
        );
        assert_eq!(
            inspect(&jpeg(1024, 768)).unwrap(),
            ImageInfo {
                format: ImageFormat::Jpeg,
                width: 1024,
                height: 768
            }
        );
        assert_eq!(inspect(&webp_vp8x(300, 200)).unwrap().width, 300);
        assert_eq!(inspect(&webp_vp8l(300, 200)).unwrap().height, 200);
        assert_eq!(
            inspect(&webp_vp8(300, 200)).unwrap().format,
            ImageFormat::Webp
        );
    }

    // F-059-UNW-01
    #[test]
    fn rejects_oversized_zero_unknown_and_empty() {
        assert_eq!(
            inspect(&png(60000, 60000)).unwrap_err(),
            ImageError::TooLarge {
                width: 60000,
                height: 60000
            }
        );
        assert!(
            matches!(inspect(&png(8192, 8192)), Err(ImageError::TooLarge { .. })),
            "pixel cap"
        );
        assert_eq!(inspect(&png(0, 5)).unwrap_err(), ImageError::ZeroDimension);
        assert_eq!(
            inspect(b"GIF89a....").unwrap_err(),
            ImageError::UnknownFormat
        );
        assert_eq!(inspect(b"").unwrap_err(), ImageError::Empty);
        assert!(matches!(
            inspect(&jpeg(9000, 10)),
            Err(ImageError::TooLarge { .. })
        ));
    }

    // F-059-UNW-01
    #[test]
    fn truncated_and_garbage_headers_never_panic() {
        let full = [
            png(10, 10),
            jpeg(10, 10),
            webp_vp8x(10, 10),
            webp_vp8l(10, 10),
            webp_vp8(10, 10),
        ];
        for sample in &full {
            for cut in 0..sample.len() {
                let _ = inspect(&sample[..cut]);
            }
        }
        let mut loop_jpeg = vec![0xFF, 0xD8, 0xFF];
        loop_jpeg.extend(std::iter::repeat_n(0xFF, 5000));
        assert_eq!(inspect(&loop_jpeg).unwrap_err(), ImageError::Malformed);
        let mut wide_len = vec![0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xFF];
        wide_len.extend(std::iter::repeat_n(0, 20));
        assert_eq!(inspect(&wide_len).unwrap_err(), ImageError::Malformed);
    }
}
