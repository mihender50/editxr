//! Image references in Markdown, and the pixel size in a file's header.
//!
//! `![alt](src){width=40c height=12c}` — one node, one source range, cells as the
//! unit (founder decision 2026-09-29). This module does the two things that do not
//! depend on how the block is laid out on screen: recognising the reference, and
//! reading a pixel size out of a file header without a decode library.
//!
//! # It reuses the link grammar rather than adding a second one
//!
//! An image reference is `[text](target)` with a leading `!`, and
//! [`crate::link_editing::parse_links_in_line`] (F-039) already parses that,
//! escapes included, and reports a `span`. So this module does **not** re-implement
//! bracket matching: it asks that function what links are on the line and checks
//! that exactly one of them is an image occupying the whole line. Two grammars for
//! one syntax would drift, and the one that drifted would be this one.
//!
//! What is genuinely new here is the attribute block and the header reader.
//!
//! # Why the attribute parse is strict
//!
//! A half-understood reference that renders at a size the author did not ask for
//! is worse than one that renders as the literal text they typed. So the attribute
//! block is all-or-nothing: anything this module does not fully understand is not
//! an image at all.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::link_editing::parse_links_in_line;

/// A recognised image reference, with the size the author asked for if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    /// The alt text between `[` and `]`. May be empty.
    pub alt: String,
    /// The source path between `(` and `)`. Never empty.
    pub src: String,
    /// The requested footprint in cells, when the attribute block was present.
    ///
    /// `None` means the author wrote no attribute block, and the renderer applies
    /// the documented defaults. It deliberately does **not** mean "invalid
    /// attributes": a malformed attribute block makes the whole line ordinary
    /// text, so this type cannot represent one.
    pub cells: Option<(u16, u16)>,
}

/// What a file's header says about its pixel dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelSize {
    /// Width and height read from the header.
    Known(u32, u32),
    /// The file could not be read at all.
    Unavailable,
    /// The bytes were read but are not a format this reads.
    Unsupported,
}

impl PixelSize {
    /// The one line the placeholder shows for this size.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Known(w, h) => format!("{w}x{h} px"),
            Self::Unavailable => "unavailable".to_owned(),
            Self::Unsupported => "unsupported format".to_owned(),
        }
    }
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Parse a whole source line as an image reference.
///
/// Returns `None` unless the line is *entirely* an image reference (leading and
/// trailing whitespace aside). This slice does not do inline images, and a line
/// with prose around the reference is prose.
#[must_use]
pub fn parse_image_line(line: &str) -> Option<ImageRef> {
    let trimmed = line.trim();

    // The link grammar does the bracket matching. An image is a link whose `[`
    // is preceded by exactly one `!` at the very start of the line.
    let inner = parse_links_in_line(trimmed)
        .into_iter()
        .find(|found| found.span.start == 1)?;
    if !trimmed.starts_with("![") {
        return None;
    }
    if inner.target.is_empty() {
        // A reference with no source has nothing to render and no file to read.
        return None;
    }

    // Whatever follows the link's span must be exactly the attribute block, or
    // nothing. Prose after the reference makes the line prose: this slice does
    // not do inline images.
    let rest = trimmed.get(inner.span.end..)?;
    let cells = if rest.is_empty() {
        None
    } else {
        Some(parse_attributes(rest)?)
    };

    Some(ImageRef {
        alt: inner.text,
        src: inner.target,
        cells,
    })
}

/// Byte length of the attribute block `{width=Wc height=Hc}` that `rest`
/// starts with, if it starts with exactly one. The rendered view hides it
/// after an inline image (#549); the grammar is the strict one above, so a
/// half-understood block stays visible.
#[must_use]
pub fn attribute_block_len(rest: &str) -> Option<usize> {
    let end = rest.find('}')?;
    parse_attributes(&rest[..=end]).map(|_| end + 1)
}

/// Parse exactly `{width=<digits>c height=<digits>c}`.
///
/// Both attributes, in that order, integers only, the `c` unit mandatory. A
/// dimension of zero is rejected: a block with no extent is not a block, and
/// accepting it would put a divide-by-zero or an empty border in the renderer.
fn parse_attributes(text: &str) -> Option<(u16, u16)> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let (w_part, h_part) = inner.split_once(' ')?;
    let w = parse_cell_value(w_part.strip_prefix("width=")?)?;
    let h = parse_cell_value(h_part.strip_prefix("height=")?)?;
    Some((w, h))
}

/// `<digits>c` as a non-zero cell count.
fn parse_cell_value(text: &str) -> Option<u16> {
    let digits = text.strip_suffix('c')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u16 = digits.parse().ok()?;
    (value > 0).then_some(value)
}

// EX-214-S3S4 -- begin
//
// What a click inserts and how a resize rewrites a reference. Pure text: nothing
// here touches a file, a terminal or the document. The editor commits the text.

/// The alt text of the reference a click inserts.
pub const INSERTED_ALT: &str = "image";

/// The source path of the reference a click inserts. A placeholder name: the
/// block reads "unavailable" until a file of that name sits beside the document,
/// or the author edits the path.
pub const INSERTED_SRC: &str = "image.png";

/// The smallest footprint a resize produces: a border and one interior cell.
pub const MIN_CELLS: u16 = 3;

/// The widest footprint a resize produces, in cells. A bound on external input
/// (INV-011): the reference is text and may name any `u16`, but a resize never
/// writes more than this.
pub const MAX_WIDTH_CELLS: u16 = 500;

/// The tallest footprint a resize produces, in cells.
pub const MAX_HEIGHT_CELLS: u16 = 200;

/// One cell of change along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeStep {
    /// One cell wider.
    Wider,
    /// One cell narrower.
    Narrower,
    /// One cell taller.
    Taller,
    /// One cell shorter.
    Shorter,
}

/// `![alt](src){width=Wc height=Hc}` for the given footprint.
#[must_use]
pub fn format_reference(alt: &str, src: &str, cells: (u16, u16)) -> String {
    format!("![{alt}]({src}){{width={}c height={}c}}", cells.0, cells.1)
}

/// The reference a click inserts, at the default footprint.
#[must_use]
pub fn inserted_reference() -> String {
    format_reference(
        INSERTED_ALT,
        INSERTED_SRC,
        (
            crate::markdown_projection::DEFAULT_IMAGE_WIDTH,
            crate::markdown_projection::DEFAULT_IMAGE_HEIGHT,
        ),
    )
}

/// The footprint a reference occupies before any clamp to the viewport: the
/// requested cells, or the documented default when it carries no attribute block.
#[must_use]
pub fn effective_cells(reference: &ImageRef) -> (u16, u16) {
    reference.cells.unwrap_or((
        crate::markdown_projection::DEFAULT_IMAGE_WIDTH,
        crate::markdown_projection::DEFAULT_IMAGE_HEIGHT,
    ))
}

/// The cell pixel size assumed when the terminal reports none (an 8x16 cell is
/// the common default of terminals that give no pixel size at all).
pub const FALLBACK_CELL_PIXELS: (u16, u16) = (8, 16);

/// The most rows a fitted image may occupy, however large the viewport is.
/// A smaller viewport lowers the bound further (the caller passes the lesser).
pub const MAX_FIT_ROWS: u16 = 20;

/// A footprint computed from an image's pixel size (IMF1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FittedCells {
    /// Columns and rows of the box.
    pub cells: (u16, u16),
    /// The image was scaled below its natural size to fit the width or the
    /// row bound; the editor says so rather than shrinking it silently.
    pub scaled_down: bool,
}

/// The box an image with no explicit `cells` is drawn in.
///
/// `pixels` is the image's width and height, `cell_pixels` one cell's width and
/// height (a zero is replaced by [`FALLBACK_CELL_PIXELS`]), `max_cols` the text
/// width available and `max_rows` the row bound. The image keeps its aspect
/// ratio: it is drawn at its natural size when that fits, and otherwise scaled
/// down by one factor on both axes until it does. Each axis is then rounded to
/// the nearest whole cell, so `cols * cell_w : rows * cell_h` matches
/// `width : height` to within one cell. It is never scaled up, and never cut.
///
/// `None` when the image has no extent or there is no room at all.
#[must_use]
pub fn fit_cells(
    pixels: (u32, u32),
    cell_pixels: (u16, u16),
    max_cols: u16,
    max_rows: u16,
) -> Option<FittedCells> {
    let (width, height) = (u64::from(pixels.0), u64::from(pixels.1));
    if width == 0 || height == 0 || max_cols == 0 || max_rows == 0 {
        return None;
    }
    let cell_w = u64::from(if cell_pixels.0 == 0 {
        FALLBACK_CELL_PIXELS.0
    } else {
        cell_pixels.0
    });
    let cell_h = u64::from(if cell_pixels.1 == 0 {
        FALLBACK_CELL_PIXELS.1
    } else {
        cell_pixels.1
    });
    let room_w = u64::from(max_cols) * cell_w;
    let room_h = u64::from(max_rows) * cell_h;

    // The scale is the smallest of 1, room_w / width and room_h / height, kept
    // as a fraction so no float rounding enters the aspect.
    let (mut num, mut den) = (1_u64, 1_u64);
    for (room, extent) in [(room_w, width), (room_h, height)] {
        if room * den < extent * num {
            (num, den) = (room, extent);
        }
    }
    let scaled_down = num < den;
    let round_cells = |extent: u64, cell: u64| -> u16 {
        let scaled = extent * num; // in units of 1 / den pixel
        let cells = (2 * scaled + cell * den) / (2 * cell * den);
        u16::try_from(cells.max(1)).unwrap_or(u16::MAX)
    };
    let cols = round_cells(width, cell_w).min(max_cols);
    let rows = round_cells(height, cell_h).min(max_rows);
    Some(FittedCells {
        cells: (cols, rows),
        scaled_down,
    })
}

/// A footprint held inside `MIN_CELLS` and the maxima.
#[must_use]
pub fn clamp_cells(cells: (u16, u16)) -> (u16, u16) {
    (
        cells.0.clamp(MIN_CELLS, MAX_WIDTH_CELLS),
        cells.1.clamp(MIN_CELLS, MAX_HEIGHT_CELLS),
    )
}

/// The footprint after one step, always inside the bounds.
///
/// `current` is held to the bounds first (F-055-EVT-35), so a footprint the
/// author wrote outside them always comes out inside them: a step toward the
/// inside lands one cell further in, and a step toward the bound it already
/// breaks lands on that bound. A step from a footprint inside the bounds that
/// would leave them changes nothing.
#[must_use]
pub fn step_cells(current: (u16, u16), step: ResizeStep) -> (u16, u16) {
    let (w, h) = clamp_cells(current);
    match step {
        ResizeStep::Wider if w < MAX_WIDTH_CELLS => (w + 1, h),
        ResizeStep::Narrower if w > MIN_CELLS => (w - 1, h),
        ResizeStep::Taller if h < MAX_HEIGHT_CELLS => (w, h + 1),
        ResizeStep::Shorter if h > MIN_CELLS => (w, h - 1),
        _ => (w, h),
    }
}

/// The byte range of `line` to replace, and its replacement, so that the
/// reference carries `cells` and every other byte of the line is untouched.
///
/// `None` when `line` is not an image reference.
#[must_use]
pub fn attribute_edit(line: &str, cells: (u16, u16)) -> Option<(usize, usize, String)> {
    // Validates the whole line, attribute block included: a line this module
    // would not render as a block is not one to rewrite.
    parse_image_line(line)?;
    let lead = line.len() - line.trim_start().len();
    let content_end = line.trim_end().len();
    let trimmed = &line[lead..content_end];
    let image_link = parse_links_in_line(trimmed)
        .into_iter()
        .find(|found| found.span.start == 1)?;
    let start = lead + image_link.span.end;
    Some((
        start,
        content_end,
        format!("{{width={}c height={}c}}", cells.0, cells.1),
    ))
}

// EX-214-S3S4 -- end

/// The most of a file this ever reads to find its dimensions.
///
/// Both headers live in the first few dozen bytes; the rest of the file is
/// pixels this code never decodes.
pub const HEADER_LIMIT: usize = 4096;

thread_local! {
    static THREAD_HEADER_OPENS: AtomicUsize = const { AtomicUsize::new(0) };
}

/// A header-open count scoped to the calling thread.
pub struct HeaderOpenCounter;

impl HeaderOpenCounter {
    /// Returns the number of headers opened on the calling thread.
    pub fn load(&self, order: Ordering) -> usize {
        THREAD_HEADER_OPENS.with(|count| count.load(order))
    }

    fn fetch_add(value: usize, order: Ordering) -> usize {
        THREAD_HEADER_OPENS.with(|count| count.fetch_add(value, order))
    }
}

/// How many times a header has been opened on the calling thread.
///
/// Tests can read this to verify that an idle editor opens nothing without
/// counting opens from concurrent renders on other threads.
pub static HEADER_OPENS: HeaderOpenCounter = HeaderOpenCounter;

/// How many bytes of headers have been read, process-wide.
///
/// The witness that the read is bounded: with `std::fs::read` restored this
/// grows by the whole file, which is what makes the bound testable rather than
/// merely asserted.
pub static HEADER_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Read at most [`HEADER_LIMIT`] bytes of `path`, and only if it is a file.
///
/// Two bounds, both learned the hard way:
///
/// **Regular files only.** `File::open` on a FIFO blocks until a writer appears,
/// and this runs on the UI thread inside a paint, so the editor would hang with
/// no way out. `metadata` follows symlinks and answers without opening, so a
/// FIFO, socket, device or directory is refused before anything can block.
///
/// **A bounded read.** `std::fs::read` reads to end of file: a megabyte pulled
/// off disk for a header that lives in the first few dozen bytes. `Read::take`
/// bounds it (INV-011: every external input is bounded).
fn read_header(path: &Path) -> std::io::Result<Vec<u8>> {
    read_header_with(path, || {}, || {})
}

// The two callbacks make the path-swap boundaries deterministic in the owned
// tests. Production always supplies no-op callbacks and uses this same opener.
fn read_header_with(
    path: &Path,
    before_open: impl FnOnce(),
    after_read: impl FnOnce(),
) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let meta = std::fs::metadata(path)?;
    let admitted = header_file_identity(&meta)?;
    before_open();
    let file = open_header_file(path)?;
    let opened = header_file_identity(&file.metadata()?)?;
    if opened != admitted {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "opened image header is not the admitted file",
        ));
    }
    HeaderOpenCounter::fetch_add(1, Ordering::Relaxed);
    let mut bytes = Vec::with_capacity(HEADER_LIMIT);
    file.take(HEADER_LIMIT as u64).read_to_end(&mut bytes)?;
    after_read();
    let current = header_file_identity(&std::fs::metadata(path)?)?;
    if current != opened {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "image header path changed while reading",
        ));
    }
    HEADER_BYTES.fetch_add(bytes.len(), Ordering::Relaxed);
    Ok(bytes)
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
const IMAGE_HEADER_O_NONBLOCK: i32 = 0x0004;
#[cfg(any(target_os = "linux", target_os = "android"))]
const IMAGE_HEADER_O_NONBLOCK: i32 = 0x0800;

fn open_header_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android"
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(IMAGE_HEADER_O_NONBLOCK);
        options.open(path)
    }
    #[cfg(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            target_os = "linux",
            target_os = "android"
        ))
    ))]
    {
        let _ = path;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "nonblocking image header open is unsupported on this Unix target",
        ))
    }
    #[cfg(not(unix))]
    {
        options.open(path)
    }
}

#[cfg(unix)]
type HeaderFileIdentity = (u64, u64);
#[cfg(not(unix))]
type HeaderFileIdentity = (u64, std::time::SystemTime);

fn header_file_identity(meta: &std::fs::Metadata) -> std::io::Result<HeaderFileIdentity> {
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        Ok((meta.len(), meta.modified()?))
    }
}

/// The identity a cached header result is valid for: length and modification
/// time. A file replaced in place changes at least one of them.
#[must_use]
pub fn header_identity(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

/// Read a pixel size from a file on disk.
///
/// Any read failure -- missing, a directory, no permission -- is
/// [`PixelSize::Unavailable`]; the placeholder says so rather than the editor
/// failing. At most [`HEADER_LIMIT`] bytes are read.
///
/// The doc this replaces promised 64 KiB while the body called `std::fs::read`,
/// which reads to end of file. REVIEW-225 found it: a promise in a comment is
/// not a bound, and the file it was reading could be a FIFO.
#[must_use]
pub fn pixel_size_of(path: &Path) -> PixelSize {
    match read_header(path) {
        Ok(bytes) => pixel_size_from_bytes(&bytes),
        Err(_) => PixelSize::Unavailable,
    }
}

/// Which header a file turned out to carry.
///
/// Not derived from the extension: a `.png` that is really a JPEG would be
/// transmitted as a PNG payload and rejected by the terminal, and the block
/// would show nothing at all rather than a placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    /// A PNG signature. The only compressed payload the Kitty protocol accepts.
    Png,
    /// A JPEG start-of-image marker. Readable for its size, not transmittable.
    Jpeg,
    /// Neither, or unreadable.
    Unsupported,
}

/// The format of bytes already in hand.
#[must_use]
pub fn format_from_bytes(bytes: &[u8]) -> ImageFormat {
    if bytes.len() >= 8 && bytes[..8] == PNG_SIGNATURE {
        return ImageFormat::Png;
    }
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return ImageFormat::Jpeg;
    }
    ImageFormat::Unsupported
}

/// Read both the size and the format of `path` in ONE bounded read.
///
/// The size alone was all S1 needed. S2 needs the format too, and reading it
/// separately would mean a second open per painted frame -- exactly what
/// [`HEADER_OPENS`] exists to forbid. One read, both answers.
#[must_use]
pub fn header_of(path: &Path) -> (PixelSize, ImageFormat) {
    match read_header(path) {
        Ok(bytes) => (pixel_size_from_bytes(&bytes), format_from_bytes(&bytes)),
        Err(_) => (PixelSize::Unavailable, ImageFormat::Unsupported),
    }
}

#[cfg(test)]
#[path = "image_header_handle_tests.rs"]
mod image_header_handle_tests;

/// Read a pixel size from bytes already in hand.
///
/// Separate from [`pixel_size_of`] so the formats can be tested without touching
/// the filesystem, and so a test can construct a header byte by byte instead of
/// the repository carrying a binary fixture.
#[must_use]
pub fn pixel_size_from_bytes(bytes: &[u8]) -> PixelSize {
    if let Some(size) = png_size(bytes) {
        return size;
    }
    if let Some(size) = jpeg_size(bytes) {
        return size;
    }
    PixelSize::Unsupported
}

/// PNG: the IHDR chunk is always first, so width and height are big-endian `u32`
/// at fixed offsets 16 and 20.
fn png_size(bytes: &[u8]) -> Option<PixelSize> {
    if bytes.len() < 24
        || bytes[..8] != PNG_SIGNATURE
        || bytes[8..12] != 13_u32.to_be_bytes()
        || bytes[12..16] != *b"IHDR"
    {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    // PNG integer dimensions are nonzero and limited to 31 bits.
    if w == 0 || h == 0 || w > 0x7fff_ffff || h > 0x7fff_ffff {
        return Some(PixelSize::Unsupported);
    }
    Some(PixelSize::Known(w, h))
}

/// JPEG: walk the marker chain to the first start-of-frame and read the pair.
///
/// Height comes before width in SOF, which is the opposite of PNG and the usual
/// place to get this wrong.
fn jpeg_size(bytes: &[u8]) -> Option<PixelSize> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xFF {
            // Not at a marker: the chain is broken, so stop rather than scan for
            // a byte pair that might be image data.
            return Some(PixelSize::Unsupported);
        }
        let marker = bytes[i + 1];
        // Padding fill bytes are legal between markers.
        if marker == 0xFF {
            i += 1;
            continue;
        }
        let length = usize::from(u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]));
        if matches!(marker, 0xC0..=0xC2) {
            // SOF payload: precision(1), height(2), width(2).
            let h_at = i + 5;
            if h_at + 4 > bytes.len() {
                return Some(PixelSize::Unsupported);
            }
            let h = u32::from(u16::from_be_bytes([bytes[h_at], bytes[h_at + 1]]));
            let w = u32::from(u16::from_be_bytes([bytes[h_at + 2], bytes[h_at + 3]]));
            if w == 0 || h == 0 {
                return Some(PixelSize::Unsupported);
            }
            return Some(PixelSize::Known(w, h));
        }
        if length < 2 {
            return Some(PixelSize::Unsupported);
        }
        i += 2 + length;
    }
    Some(PixelSize::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::{parse_image_line, pixel_size_from_bytes, ImageRef, PixelSize, PNG_SIGNATURE};
    use std::sync::atomic::Ordering;

    /// The header counters are process-wide and these tests run in parallel,
    /// so a delta measured in one can absorb another test's reads (N-6). Every
    /// counter-reading test takes this first. It can only turn a spurious RED
    /// into a correct one; it can never manufacture a GREEN.
    static COUNTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn counter_lock() -> std::sync::MutexGuard<'static, ()> {
        COUNTER_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A fixture directory this process owns. The round-3 tests used a fixed
    /// name, which two concurrent runs of the suite share (N-6).
    fn fixture_dir(name: &str) -> std::path::PathBuf {
        let dir = crate::test_tmp::temp_dir().join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn png_header(w: u32, h: u32) -> Vec<u8> {
        // A PNG's first 24 bytes are all this reader looks at: signature, the
        // IHDR length and type, then the two dimensions. Constructed here rather
        // than committed as a binary so the fixture is reviewable in the diff.
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes
    }

    fn jpeg_header(w: u16, h: u16) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        // One APP0 segment first, so the test proves the marker walk actually
        // walks rather than reading a fixed offset.
        bytes.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes
    }

    // traceability: untraced - F-055 parse contract, added with the feature
    #[test]
    fn a_reference_with_an_attribute_block_parses_to_its_cells() {
        assert_eq!(
            parse_image_line("![a cat](cat.png){width=40c height=12c}"),
            Some(ImageRef {
                alt: "a cat".to_owned(),
                src: "cat.png".to_owned(),
                cells: Some((40, 12)),
            })
        );
    }

    // traceability: untraced - F-055 parse contract: the size is optional
    #[test]
    fn a_reference_without_an_attribute_block_parses_with_no_cells() {
        let parsed = parse_image_line("![](x.png)").expect("a reference with empty alt is valid");
        assert_eq!(parsed.alt, "");
        assert_eq!(parsed.src, "x.png");
        assert_eq!(
            parsed.cells, None,
            "no attribute block means the renderer applies defaults, not that the \
             size was rejected"
        );
    }

    // traceability: untraced - control: a malformed size is TEXT, not a default
    #[test]
    fn a_malformed_attribute_block_makes_the_whole_line_text() {
        // Each of these is a plausible thing to type and a different way to be
        // wrong. None may parse: a reference that renders at a size the author
        // did not ask for is the failure this strictness exists to prevent.
        for line in [
            "![a](x.png){width=40 height=12c}",    // missing the unit on width
            "![a](x.png){width=40c}",              // only one attribute
            "![a](x.png){height=12c width=40c}",   // wrong order
            "![a](x.png){width=40c height=12px}",  // wrong unit
            "![a](x.png){width=0c height=12c}",    // zero extent
            "![a](x.png){width=-4c height=12c}",   // negative
            "![a](x.png){ width=40c height=12c }", // inner padding
            "![a](x.png){width=40c height=12c} trailing",
        ] {
            assert_eq!(
                parse_image_line(line),
                None,
                "{line:?} must be literal text, not an image"
            );
        }
    }

    // traceability: untraced - control: this slice does not do inline images
    #[test]
    fn a_reference_with_prose_around_it_is_not_a_block() {
        for line in [
            "see ![a](x.png)",
            "![a](x.png) and more",
            "!(x.png)",
            "![a]",
            "![a]()",
            "[a](x.png)",
        ] {
            assert_eq!(parse_image_line(line), None, "{line:?} is not a block");
        }
    }

    // traceability: untraced - F-055: PNG dimensions from the header
    #[test]
    fn a_png_header_gives_its_dimensions() {
        assert_eq!(
            pixel_size_from_bytes(&png_header(800, 600)),
            PixelSize::Known(800, 600)
        );
    }

    // traceability: F-055-UNW-03 - malformed PNG integer dimensions stay unsupported
    #[test]
    fn png_dimensions_stay_within_the_spec_integer_range() {
        let header = |w: u32, h: u32| {
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.extend_from_slice(&13_u32.to_be_bytes());
            bytes.extend_from_slice(b"IHDR");
            bytes.extend_from_slice(&w.to_be_bytes());
            bytes.extend_from_slice(&h.to_be_bytes());
            bytes
        };
        for (w, h) in [(1, 1), (800, 600), (0x7fff_ffff, 1), (1, 0x7fff_ffff)] {
            assert_eq!(pixel_size_from_bytes(&header(w, h)), PixelSize::Known(w, h));
        }
        for (w, h) in [
            (0x8000_0000, 1),
            (1, 0x8000_0000),
            (u32::MAX, 1),
            (1, u32::MAX),
            (u32::MAX, u32::MAX),
            (0, 1),
            (1, 0),
        ] {
            assert_eq!(
                pixel_size_from_bytes(&header(w, h)),
                PixelSize::Unsupported,
                "invalid PNG integer dimensions {w}x{h} must not become Known"
            );
        }
    }

    // traceability: F-055-UNW-03 - a PNG signature alone does not make the first chunk IHDR.
    #[test]
    fn png_dimensions_require_a_valid_ihdr_chunk_header() {
        let good = png_header(32, 16);
        assert_eq!(pixel_size_from_bytes(&good), PixelSize::Known(32, 16));
        for (length, kind) in [(12u32, *b"IHDR"), (14, *b"IHDR"), (13, *b"IDAT")] {
            let mut malformed = good.clone();
            malformed[8..12].copy_from_slice(&length.to_be_bytes());
            malformed[12..16].copy_from_slice(&kind);
            assert_eq!(
                pixel_size_from_bytes(&malformed),
                PixelSize::Unsupported,
                "wrong first chunk cannot supply PNG dimensions"
            );
        }
        for end in [0, 7, 8, 12, 16, 23] {
            assert_eq!(pixel_size_from_bytes(&good[..end]), PixelSize::Unsupported);
        }
    }

    // traceability: untraced - F-055: JPEG dimensions, height before width
    #[test]
    fn a_jpeg_sof_gives_its_dimensions_height_first() {
        // 1024x768 with height stored first. A reader that swapped them would
        // return 768x1024 and this asserts the exact pair, not just that it
        // parsed.
        assert_eq!(
            pixel_size_from_bytes(&jpeg_header(1024, 768)),
            PixelSize::Known(1024, 768)
        );
    }

    // traceability: untraced - control: unsupported and truncated inputs
    #[test]
    fn anything_else_is_unsupported_rather_than_a_guess() {
        assert_eq!(pixel_size_from_bytes(b"GIF89a..."), PixelSize::Unsupported);
        assert_eq!(pixel_size_from_bytes(b""), PixelSize::Unsupported);
        // A truncated PNG: the signature is right but the dimensions are not
        // there. Reading past the end would panic; guessing would lie.
        assert_eq!(
            pixel_size_from_bytes(&PNG_SIGNATURE),
            PixelSize::Unsupported
        );
        // A PNG claiming a zero dimension is corrupt, not a 0x0 image.
        assert_eq!(
            pixel_size_from_bytes(&png_header(0, 600)),
            PixelSize::Unsupported
        );
    }

    // traceability: untraced - B4: the header read is bounded
    #[test]
    fn reading_a_header_never_reads_the_whole_file() {
        // A megabyte whose first bytes are a valid PNG header. An unbounded read
        // returns all of it; worse, on a FIFO or /dev/zero an unbounded read
        // never returns at all and the editor hangs on the frame that touches it.
        let _guard = counter_lock();
        let dir = fixture_dir("editxr-image-ref-bound");
        let path = dir.join("big.png");
        let mut bytes = super::tests::png_header(640, 480);
        bytes.resize(1024 * 1024, 0);
        std::fs::write(&path, &bytes).expect("write the fixture");

        // A counter witnesses only the path it sits on. `HEADER_BYTES` is a
        // `fetch_add` inside `read_header`, so it proves the PRIMITIVE is
        // bounded and says nothing about a `pixel_size_of` that never calls it
        // -- which is precisely the mutation REVIEW-225-R2 named (restore
        // `match std::fs::read(path)`, a5e660b:141) and precisely why the
        // round-3 version of this test still passed with it applied. The
        // primitive is measured here; the ENTRY POINT is measured below.
        let before = super::HEADER_BYTES.load(Ordering::Relaxed);
        let read = super::read_header(&path).expect("the header must be readable");
        let pulled = super::HEADER_BYTES.load(Ordering::Relaxed) - before;
        assert!(
            pulled <= super::HEADER_LIMIT,
            "pulled {pulled} bytes off disk for a {}-byte file; the header lives              in the first few dozen and an unbounded read is what hangs on a FIFO",
            bytes.len()
        );
        assert!(read.len() <= super::HEADER_LIMIT);

        // X1: the same claim, asserted where the product enters the filesystem.
        // `pixel_size_of` must reach the disk THROUGH the bounded reader: one
        // open, and between one byte and `HEADER_LIMIT` of them. An unbounded
        // read placed inside `pixel_size_of` bypasses both counters, so both
        // deltas are zero and both assertions below fail.
        let opens_before = super::HEADER_OPENS.load(Ordering::Relaxed);
        let bytes_before = super::HEADER_BYTES.load(Ordering::Relaxed);
        // And it still answers correctly from those bytes.
        assert_eq!(
            super::pixel_size_of(&path),
            PixelSize::Known(640, 480),
            "a bounded read must still find the dimensions"
        );
        let opens = super::HEADER_OPENS.load(Ordering::Relaxed) - opens_before;
        let entry_bytes = super::HEADER_BYTES.load(Ordering::Relaxed) - bytes_before;
        assert_eq!(
            opens, 1,
            "pixel_size_of reached the disk through the bounded reader {opens} \
             time(s), not once: 0 means it read the file some other way, and \
             every other way is unbounded"
        );
        assert!(
            (1..=super::HEADER_LIMIT).contains(&entry_bytes),
            "pixel_size_of pulled {entry_bytes} bytes through the bounded \
             reader for a {}-byte file; it must pull between 1 and {}",
            bytes.len(),
            super::HEADER_LIMIT
        );
        let _ = std::fs::remove_file(&path);
    }

    // traceability: untraced - R1a: a non-regular path is refused before any open
    #[test]
    fn a_non_regular_path_is_refused_without_opening_it() {
        // The app path reaches the same outcome through `header_identity`, which
        // has its own `is_file` check -- so the app-level test passes even with
        // THIS guard removed, and cannot witness it. This test calls the reader
        // directly, where the guard is the only thing standing between a paint
        // and `File::open` on a FIFO.
        let _guard = counter_lock();
        let dir = fixture_dir("editxr-image-ref-notafile");

        let before = super::HEADER_OPENS.load(Ordering::Relaxed);
        assert_eq!(
            super::pixel_size_of(&dir),
            PixelSize::Unavailable,
            "a directory has no header"
        );
        assert_eq!(
            super::HEADER_OPENS.load(Ordering::Relaxed),
            before,
            "and it must be refused by metadata BEFORE any open: File::open on a              FIFO blocks the UI thread inside a paint, with no way out"
        );
    }

    // traceability: untraced - F-055: the three label strings the block shows
    #[test]
    fn the_label_is_the_one_line_the_placeholder_shows() {
        assert_eq!(PixelSize::Known(800, 600).label(), "800x600 px");
        assert_eq!(PixelSize::Unavailable.label(), "unavailable");
        assert_eq!(PixelSize::Unsupported.label(), "unsupported format");
    }

    // EX-214-S3S4 -- begin

    #[test]
    fn the_inserted_reference_is_one_default_sized_image_line() {
        let text = super::inserted_reference();
        assert_eq!(text, "![image](image.png){width=40c height=4c}");
        assert!(
            !text.contains('\n'),
            "one line: the editor adds the newline"
        );
        assert_eq!(
            parse_image_line(&text),
            Some(ImageRef {
                alt: "image".to_owned(),
                src: "image.png".to_owned(),
                cells: Some((40, 4)),
            }),
            "what a click inserts must be something the renderer reads as an image block"
        );
    }

    #[test]
    fn a_step_changes_one_axis_by_one_cell() {
        use super::ResizeStep::{Narrower, Shorter, Taller, Wider};
        assert_eq!(super::step_cells((40, 4), Wider), (41, 4));
        assert_eq!(super::step_cells((40, 4), Narrower), (39, 4));
        assert_eq!(super::step_cells((40, 4), Taller), (40, 5));
        assert_eq!(super::step_cells((40, 4), Shorter), (40, 3));
    }

    #[test]
    fn a_step_that_would_leave_the_bounds_changes_nothing() {
        use super::ResizeStep::{Narrower, Shorter, Taller, Wider};
        use super::{MAX_HEIGHT_CELLS, MAX_WIDTH_CELLS, MIN_CELLS};
        assert_eq!(
            super::step_cells((MIN_CELLS, MIN_CELLS), Narrower),
            (MIN_CELLS, MIN_CELLS)
        );
        assert_eq!(
            super::step_cells((MIN_CELLS, MIN_CELLS), Shorter),
            (MIN_CELLS, MIN_CELLS)
        );
        assert_eq!(
            super::step_cells((MAX_WIDTH_CELLS, 4), Wider),
            (MAX_WIDTH_CELLS, 4)
        );
        assert_eq!(
            super::step_cells((40, MAX_HEIGHT_CELLS), Taller),
            (40, MAX_HEIGHT_CELLS)
        );
        // One cell inside each edge the step still lands on the edge.
        assert_eq!(
            super::step_cells((MIN_CELLS + 1, 9), Narrower),
            (MIN_CELLS, 9)
        );
        assert_eq!(
            super::step_cells((MAX_WIDTH_CELLS - 1, 4), Wider),
            (MAX_WIDTH_CELLS, 4)
        );
        assert_eq!(
            super::step_cells((40, MAX_HEIGHT_CELLS - 1), Taller),
            (40, MAX_HEIGHT_CELLS)
        );
    }

    #[test]
    fn a_step_from_a_footprint_outside_the_bounds_lands_inside_them() {
        use super::ResizeStep::{Narrower, Shorter, Taller, Wider};
        assert_eq!(super::step_cells((1, 1), Narrower), (3, 3));
        assert_eq!(super::step_cells((1, 1), Shorter), (3, 3));
        assert_eq!(super::step_cells((1, 1), Wider), (4, 3));
        assert_eq!(super::step_cells((1, 1), Taller), (3, 4));
        assert_eq!(super::step_cells((9999, 9999), Wider), (500, 200));
        assert_eq!(super::step_cells((9999, 9999), Taller), (500, 200));
        assert_eq!(super::step_cells((9999, 9999), Narrower), (499, 200));
        assert_eq!(super::step_cells((9999, 9999), Shorter), (500, 199));
    }

    #[test]
    fn clamp_cells_holds_a_footprint_inside_the_bounds() {
        assert_eq!(super::clamp_cells((0, 0)), (3, 3));
        assert_eq!(super::clamp_cells((2, 2)), (3, 3));
        assert_eq!(super::clamp_cells((3, 3)), (3, 3));
        assert_eq!(super::clamp_cells((40, 4)), (40, 4));
        assert_eq!(super::clamp_cells((500, 200)), (500, 200));
        assert_eq!(super::clamp_cells((501, 201)), (500, 200));
        assert_eq!(super::clamp_cells((u16::MAX, u16::MAX)), (500, 200));
    }

    /// Every shape `parse_image_line` accepts, which is the enumeration source of
    /// the attribute-edit invariant: no attribute block, an attribute block,
    /// leading and trailing whitespace, an empty alt, a path with a space.
    const ATTRIBUTE_EDIT_CASES: [&str; 6] = [
        "![cat](cat.png)",
        "![cat](cat.png){width=10c height=4c}",
        "  ![cat](cat.png){width=10c height=4c}",
        "![cat](cat.png){width=10c height=4c}  ",
        "![](cat.png)",
        "![a cat](dir/my cat.png){width=7c height=3c}",
    ];

    fn apply(line: &str, edit: &(usize, usize, String)) -> String {
        let mut out = String::new();
        out.push_str(&line[..edit.0]);
        out.push_str(&edit.2);
        out.push_str(&line[edit.1..]);
        out
    }

    #[test]
    fn an_attribute_edit_rewrites_only_the_attribute_block() {
        for line in ATTRIBUTE_EDIT_CASES {
            let before = parse_image_line(line).expect("every case is an image line");
            let edit = super::attribute_edit(line, (21, 6))
                .unwrap_or_else(|| panic!("{line:?} is an image line, so it has an edit"));
            let after_line = apply(line, &edit);
            let after = parse_image_line(&after_line)
                .unwrap_or_else(|| panic!("{after_line:?} must still be an image line"));
            assert_eq!(after.alt, before.alt, "alt of {line:?}");
            assert_eq!(after.src, before.src, "src of {line:?}");
            assert_eq!(after.cells, Some((21, 6)), "cells of {line:?}");
            assert!(
                after_line.contains("{width=21c height=6c}"),
                "{after_line:?} carries the attribute block"
            );
            // Every byte before the replaced range and after it is the author's.
            assert_eq!(&after_line[..edit.0], &line[..edit.0]);
            assert!(after_line.ends_with(&line[edit.1..]));
            // Trailing whitespace the author typed survives.
            assert_eq!(
                after_line.len() - after_line.trim_end().len(),
                line.len() - line.trim_end().len(),
                "trailing whitespace of {line:?}"
            );
        }
    }

    #[test]
    fn an_attribute_edit_on_a_line_that_is_not_an_image_is_none() {
        for line in [
            "plain text",
            "![cat](cat.png) trailing prose",
            "![cat](cat.png){width=0c height=1c}",
            "![cat]()",
            "[cat](cat.png)",
            "",
        ] {
            assert_eq!(super::attribute_edit(line, (10, 4)), None, "{line:?}");
        }
    }

    #[test]
    fn format_reference_is_what_parse_image_line_reads() {
        assert_eq!(
            parse_image_line(&super::format_reference("a b", "x/y.png", (12, 5))),
            Some(ImageRef {
                alt: "a b".to_owned(),
                src: "x/y.png".to_owned(),
                cells: Some((12, 5)),
            })
        );
        let bare = parse_image_line("![a](b.png)").expect("bare reference");
        assert_eq!(super::effective_cells(&bare), (40, 4), "documented default");
    }
    // EX-214-S3S4 -- end

    // IMF1 (editxr #1246): the box an image with no `cells` is drawn in.
    // mutants (each a one-line change, each fails the named test):
    //   M1 return the fixed 40x4 box          -> fit_keeps_aspect_for_square_wide_and_tall
    //   M2 swap width and height in the scale -> fit_keeps_aspect_for_square_wide_and_tall
    //   M3 ignore cell_pixels (assume 1:2)    -> fit_uses_the_cell_pixel_size
    //   M4 drop the max_rows term             -> tall_image_is_bounded_and_flagged
    use super::{fit_cells, FittedCells, FALLBACK_CELL_PIXELS};

    fn fitted(pixels: (u32, u32), cell: (u16, u16), cols: u16, rows: u16) -> FittedCells {
        fit_cells(pixels, cell, cols, rows).expect("a box")
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: M1 fit_cells returns the fixed 40x4 box
    #[test]
    fn fit_keeps_aspect_for_square_wide_and_tall() {
        // Cell 10x20 px, 80 columns, 20 rows: room is 800x400 px.
        let square = fitted((512, 512), (10, 20), 80, 20);
        assert_eq!(square.cells, (40, 20), "512x512 -> 400x400 px");
        let wide = fitted((1024, 256), (10, 20), 80, 20);
        assert_eq!(wide.cells, (80, 10), "1024x256 -> 800x200 px");
        let tall = fitted((256, 1024), (10, 20), 80, 20);
        assert_eq!(tall.cells, (10, 20), "256x1024 -> 100x400 px");
        for boxed in [square, wide, tall] {
            assert!(boxed.scaled_down, "all three exceed the room: {boxed:?}");
        }
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: M2 width and height swapped in the scale
    #[test]
    fn fit_is_aspect_correct_to_within_one_cell_for_many_sizes() {
        for (w, h) in [
            (512, 512),
            (1000, 333),
            (333, 1000),
            (4000, 3000),
            (97, 211),
            (640, 480),
        ] {
            for cell in [(10_u16, 20_u16), (8, 16), (7, 15), (12, 24)] {
                let boxed = fitted((w, h), cell, 120, 30);
                let (cols, rows) = boxed.cells;
                let drawn_w = u64::from(cols) * u64::from(cell.0);
                let drawn_h = u64::from(rows) * u64::from(cell.1);
                // drawn_w / drawn_h == w / h, to within one cell on each axis.
                let off_w = (drawn_w * u64::from(h)).abs_diff(drawn_h * u64::from(w));
                let tolerance = u64::from(cell.0) * u64::from(h) + u64::from(cell.1) * u64::from(w);
                assert!(off_w <= tolerance, "{w}x{h} at {cell:?} -> {boxed:?}");
            }
        }
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: M3 cell pixel size ignored, fixed 1:2 cell assumed
    #[test]
    fn fit_uses_the_cell_pixel_size() {
        // The same image is twice as many columns wide on a 5-px-wide cell as on a 10-px one.
        let narrow_cells = fitted((100, 100), (5, 20), 200, 50);
        let wide_cells = fitted((100, 100), (10, 20), 200, 50);
        assert_eq!(narrow_cells.cells, (20, 5));
        assert_eq!(wide_cells.cells, (10, 5));
        assert!(!narrow_cells.scaled_down && !wide_cells.scaled_down);
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: M4 the max-rows term dropped from the scale
    #[test]
    fn tall_image_is_bounded_and_flagged() {
        let boxed = fitted((256, 1024), (10, 20), 80, 6);
        assert_eq!(boxed.cells.1, 6, "rows equal the bound, never more");
        assert_eq!(
            boxed.cells,
            (3, 6),
            "256x1024 in 120 px of height -> 30x120 px"
        );
        assert!(boxed.scaled_down, "the editor must say it was fitted");
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: scaled_down is true at exactly the room (num <= den)
    #[test]
    fn fit_is_exact_at_the_room_boundary_and_flags_one_past_it() {
        // 80 columns of 10 px: an 800 px wide image fits as it is; 801 does not.
        assert!(!fitted((800, 100), (10, 20), 80, 20).scaled_down);
        assert_eq!(fitted((800, 100), (10, 20), 80, 20).cells, (80, 5));
        assert!(fitted((801, 100), (10, 20), 80, 20).scaled_down);
        // 20 rows of 20 px: a 400 px tall image fits; 401 does not.
        assert!(!fitted((100, 400), (10, 20), 80, 20).scaled_down);
        assert!(fitted((100, 401), (10, 20), 80, 20).scaled_down);
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: a zero cell width is used as is instead of the 8x16 fallback
    #[test]
    fn fit_falls_back_when_the_terminal_reports_no_cell_size() {
        assert_eq!(FALLBACK_CELL_PIXELS, (8, 16));
        assert_eq!(
            fit_cells((256, 256), (0, 0), 80, 20),
            fit_cells((256, 256), FALLBACK_CELL_PIXELS, 80, 20),
            "an unreported size is the 8x16 fallback"
        );
        assert_eq!(
            fitted((256, 256), (0, 20), 80, 20).cells,
            fitted((256, 256), (8, 20), 80, 20).cells,
            "one zero axis falls back on that axis only"
        );
    }

    // traceability: untraced - IMF1 (#1246) has no row in spec/traceability/features.yaml (protected path outside this slice); the release-binary witness is the evidence
    // mutant: the scale starts at the room instead of 1, so a small image is enlarged
    #[test]
    fn fit_never_scales_up_and_refuses_nothing_to_draw() {
        assert_eq!(fitted((16, 32), (8, 16), 80, 20).cells, (2, 2));
        assert!(!fitted((16, 32), (8, 16), 80, 20).scaled_down);
        assert_eq!(fit_cells((0, 10), (8, 16), 80, 20), None);
        assert_eq!(fit_cells((10, 0), (8, 16), 80, 20), None);
        assert_eq!(fit_cells((10, 10), (8, 16), 0, 20), None);
        assert_eq!(fit_cells((10, 10), (8, 16), 80, 0), None);
        // A sliver keeps at least one cell on each axis.
        assert_eq!(fitted((1, 1), (8, 16), 80, 20).cells, (1, 1));
    }
}
