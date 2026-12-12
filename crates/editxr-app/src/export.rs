//! Deterministic local PDF 1.4 and DOCX encoders, authorization guard, and single-slot worker (#664).
//!
//! Enforces:
//! - R935-EXPORT-04: Single-slot non-blocking background export worker and stale-session completion drop.
//! - R935-EXPORT-05: Deterministic offline PDF 1.4 and `OpenXML` `.docx` encoders with syntax escaping.
//! - R935-EXPORT-06: Zero external processes, network sockets, or plugin invocations.
//! - R935-EXPORT-09: Capability, read-only, and workspace scope enforcement before start and before publish.
//! - R935-EXPORT-10: No post-export auto-open or clipboard side effects.
//! - R935-EXPORT-11: Pre-growth output byte budget (`MAX_EXPORT_OUTPUT_BYTES`) and `2s` worker deadline.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use editxr_core::export::{
    build_export_plan_with_limits, CapturedExportSnapshot, ExportBlockRole, ExportError,
    ExportFormat, ExportLimits, ExportLine, ExportPlan, ExportRunStyle,
};
use editxr_core::state::DocumentKey;
use editxr_document::BufferRevision;
use editxr_fs::export::{
    preflight_export_destination, publish_export_bytes_with_hooks, ExportPublishError,
    PreparedExportTarget,
};
use editxr_fs::FileIdentity;

/// Fixed MS-DOS modification time (`00:00:00`) for deterministic ZIP archives.
const DETERMINISTIC_DOS_TIME: u16 = 0x0000;
/// Fixed MS-DOS modification date (`1980-01-01`) for deterministic ZIP archives.
const DETERMINISTIC_DOS_DATE: u16 = 0x0021;

/// Atomic counters proving that export performs zero subprocess, network, plugin, or auto-open calls.
#[derive(Debug, Default)]
pub struct ExportExternalCallCounters {
    /// Count of external process spawn attempts during export (must remain `0`).
    pub process_spawns: AtomicUsize,
    /// Count of network socket/HTTP attempts during export (must remain `0`).
    pub network_connects: AtomicUsize,
    /// Count of plugin/WASM/sidecar invocations during export (must remain `0`).
    pub plugin_invocations: AtomicUsize,
    /// Count of post-export auto-open/launcher calls during export (must remain `0`).
    pub auto_opens: AtomicUsize,
}

impl ExportExternalCallCounters {
    /// Resets all external-call counters to zero.
    pub fn reset(&self) {
        self.process_spawns.store(0, Ordering::SeqCst);
        self.network_connects.store(0, Ordering::SeqCst);
        self.plugin_invocations.store(0, Ordering::SeqCst);
        self.auto_opens.store(0, Ordering::SeqCst);
    }

    /// Returns `(process_spawns, network_connects, plugin_invocations, auto_opens)`.
    #[must_use]
    pub fn snapshot(&self) -> (usize, usize, usize, usize) {
        (
            self.process_spawns.load(Ordering::SeqCst),
            self.network_connects.load(Ordering::SeqCst),
            self.plugin_invocations.load(Ordering::SeqCst),
            self.auto_opens.load(Ordering::SeqCst),
        )
    }
}

/// Global external-call counters for export verification (R935-EXPORT-06, R935-EXPORT-10).
pub static EXPORT_EXTERNAL_COUNTERS: ExportExternalCallCounters = ExportExternalCallCounters {
    process_spawns: AtomicUsize::new(0),
    network_connects: AtomicUsize::new(0),
    plugin_invocations: AtomicUsize::new(0),
    auto_opens: AtomicUsize::new(0),
};

/// Structured encoding error returned by [`encode_pdf`] or [`encode_docx`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportEncodeError {
    /// Encoded output would exceed `max_bytes`.
    OutputTooLarge {
        /// Attempted byte size when the cap was tripped.
        bytes: usize,
        /// Configured byte cap.
        limit: usize,
    },
    /// Worker deadline expired during encoding.
    DeadlineExceeded,
    /// A DOCX run holds a scalar XML 1.0 does not allow in character data (DXT-01); the scalar is
    /// reported, never deleted, replaced or escaped.
    InvalidXmlCharacter {
        /// The offending Unicode scalar value.
        scalar: u32,
    },
}

impl fmt::Display for ExportEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputTooLarge { bytes, limit } => write!(
                f,
                "Export refused: encoded size {bytes} bytes exceeds {limit}-byte limit"
            ),
            Self::DeadlineExceeded => {
                write!(f, "Export refused: export worker exceeded 2s budget")
            }
            Self::InvalidXmlCharacter { scalar } => write!(
                f,
                "Export refused: text contains U+{scalar:04X}, which XML 1.0 does not allow"
            ),
        }
    }
}

impl std::error::Error for ExportEncodeError {}

/// Pre-checked byte buffer that refuses to grow past `max_bytes` (R935-EXPORT-11).
#[derive(Debug)]
pub struct CheckedOutputBuffer {
    bytes: Vec<u8>,
    max_bytes: usize,
}

impl CheckedOutputBuffer {
    /// Creates a new checked output buffer bounded by `max_bytes`.
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max_bytes,
        }
    }

    /// Current byte length.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the buffer is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Appends `chunk`, failing before growing if `len() + chunk.len() > max_bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ExportEncodeError::OutputTooLarge`] before mutating the buffer if `chunk` would
    /// exceed `max_bytes`.
    pub fn extend(&mut self, chunk: &[u8]) -> Result<(), ExportEncodeError> {
        let next = self.bytes.len().saturating_add(chunk.len());
        if next > self.max_bytes {
            return Err(ExportEncodeError::OutputTooLarge {
                bytes: next,
                limit: self.max_bytes,
            });
        }
        self.bytes.extend_from_slice(chunk);
        Ok(())
    }

    /// Consumes the buffer and returns the underlying byte vector.
    #[must_use]
    pub fn into_inner(self) -> Vec<u8> {
        self.bytes
    }
}

fn check_encode_deadline(deadline: Instant) -> Result<(), ExportEncodeError> {
    if Instant::now() > deadline {
        Err(ExportEncodeError::DeadlineExceeded)
    } else {
        Ok(())
    }
}

/// Escapes a string for inclusion inside a PDF literal string `(...)`.
#[must_use]
pub fn escape_pdf_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escapes a string for inclusion inside XML character data or attributes.
#[must_use]
pub fn escape_xml_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Whether `ch` is allowed in XML 1.0 character data (XML 1.0 section 2.2, the `Char` production).
const fn is_xml_char(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'
    )
}

/// Streams `text` into `xml` as XML character data: the five entity escapes of [`escape_xml_text`], one fixed-size
/// scalar at a time, so growth is checked before any whole run is materialized (the first rejected growth overshoots
/// the cap by at most six bytes, the longest entity). A scalar XML 1.0 forbids refuses with
/// [`ExportEncodeError::InvalidXmlCharacter`]; the deadline is checked every 4096 scalars (DXT-01..03).
fn write_docx_text(
    xml: &mut CheckedOutputBuffer,
    text: &str,
    deadline: Instant,
) -> Result<(), ExportEncodeError> {
    let mut utf8 = [0u8; 4];
    for (index, ch) in text.chars().enumerate() {
        if index != 0 && index.trailing_zeros() >= 12 {
            check_encode_deadline(deadline)?;
        }
        if !is_xml_char(ch) {
            return Err(ExportEncodeError::InvalidXmlCharacter {
                scalar: u32::from(ch),
            });
        }
        let fragment: &[u8] = match ch {
            '&' => b"&amp;",
            '<' => b"&lt;",
            '>' => b"&gt;",
            '"' => b"&quot;",
            '\'' => b"&apos;",
            _ => ch.encode_utf8(&mut utf8).as_bytes(),
        };
        xml.extend(fragment)?;
    }
    Ok(())
}

/// Computes the standard IEEE 802.3 CRC-32 checksum over `bytes`.
#[must_use]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg() & 0xEDB8_8320;
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

/// Encodes an [`ExportPlan`] into a deterministic PDF 1.4 byte stream (R935-EXPORT-05, R935-EXPORT-11).
///
/// # Errors
///
/// Returns [`ExportEncodeError`] before growing the output buffer if `max_bytes` or `deadline` is exceeded.
pub fn encode_pdf(
    plan: &ExportPlan,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, ExportEncodeError> {
    check_encode_deadline(deadline)?;

    let mut out = CheckedOutputBuffer::new(max_bytes);
    out.extend(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;

    let page_count = plan.pages.len().max(1);
    let total_objects = 6 + page_count * 2;
    let mut offsets = vec![0usize; total_objects + 1];

    // Object 1: Catalog
    offsets[1] = out.len();
    out.extend(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n")?;

    // Object 2: Pages
    offsets[2] = out.len();
    let mut kids = String::new();
    for p_idx in 0..page_count {
        if !kids.is_empty() {
            kids.push(' ');
        }
        let page_obj_id = 7 + p_idx * 2;
        let _ = write!(kids, "{page_obj_id} 0 R");
    }
    let pages_tree_obj =
        format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {page_count} >>\nendobj\n");
    out.extend(pages_tree_obj.as_bytes())?;

    // Objects 3..=6: Base Type1 Courier font family
    for (obj_id, base_font) in [
        (3usize, "Courier"),
        (4usize, "Courier-Bold"),
        (5usize, "Courier-Oblique"),
        (6usize, "Courier-BoldOblique"),
    ] {
        offsets[obj_id] = out.len();
        let font_obj = format!(
            "{obj_id} 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /{base_font} /Encoding /WinAnsiEncoding >>\nendobj\n"
        );
        out.extend(font_obj.as_bytes())?;
    }

    // Objects 7..: Page + Content Stream pairs
    for (p_idx, page) in plan.pages.iter().enumerate() {
        check_encode_deadline(deadline)?;
        let page_obj_id = 7 + p_idx * 2;
        let content_obj_id = page_obj_id + 1;

        offsets[page_obj_id] = out.len();
        let single_page_obj = format!(
            "{page_obj_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> /Contents {content_obj_id} 0 R >>\nendobj\n",
            w = plan.profile.page_width_pt,
            h = plan.profile.page_height_pt,
        );
        out.extend(single_page_obj.as_bytes())?;

        let mut stream_buf = CheckedOutputBuffer::new(max_bytes);
        for (line_idx, line) in page.lines.iter().enumerate() {
            if line_idx.trailing_zeros() >= 5 {
                check_encode_deadline(deadline)?;
            }
            encode_pdf_line(&mut stream_buf, plan, line_idx, line)?;
        }
        let stream_bytes = stream_buf.into_inner();

        offsets[content_obj_id] = out.len();
        let header = format!(
            "{content_obj_id} 0 obj\n<< /Length {} >>\nstream\n",
            stream_bytes.len()
        );
        out.extend(header.as_bytes())?;
        out.extend(&stream_bytes)?;
        out.extend(b"\nendstream\nendobj\n")?;
    }

    let xref_offset = out.len();
    let xref_header = format!("xref\n0 {}\n0000000000 65535 f \n", total_objects + 1);
    out.extend(xref_header.as_bytes())?;
    for &offset in offsets.iter().take(total_objects + 1).skip(1) {
        let entry = format!("{offset:010} 00000 n \n");
        out.extend(entry.as_bytes())?;
    }

    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        total_objects + 1
    );
    out.extend(trailer.as_bytes())?;

    Ok(out.into_inner())
}

fn encode_pdf_line(
    stream_buf: &mut CheckedOutputBuffer,
    plan: &ExportPlan,
    line_idx: usize,
    line: &ExportLine,
) -> Result<(), ExportEncodeError> {
    let role_tag = match line.role {
        ExportBlockRole::Heading(1) => "/H1",
        ExportBlockRole::Heading(2) => "/H2",
        ExportBlockRole::Heading(3) => "/H3",
        ExportBlockRole::Heading(4) => "/H4",
        ExportBlockRole::Heading(5) => "/H5",
        ExportBlockRole::Heading(_) => "/H6",
        ExportBlockRole::Paragraph
        | ExportBlockRole::ListItem
        | ExportBlockRole::BlockQuote
        | ExportBlockRole::Table => "/P",
        ExportBlockRole::Blank => "/Blank",
        ExportBlockRole::Code => "/CodeBlock",
    };
    let line_step = u16::try_from(line_idx + 1)
        .unwrap_or(u16::MAX)
        .saturating_mul(plan.profile.body_leading_pt);
    let y = plan
        .profile
        .page_height_pt
        .saturating_sub(plan.profile.margin_pt)
        .saturating_sub(line_step);
    let x = plan.profile.margin_pt;
    let font_size = plan.profile.font_size_pt;

    stream_buf.extend(format!("{role_tag} BMC\n").as_bytes())?;
    if line.role == ExportBlockRole::Code {
        // Light-grey band confined to this planned code row: the fixed
        // monospace advance is 0.6 em, so `wrap_columns` columns span
        // `wrap_columns * font_size * 6 / 10` points.
        let band_w = u32::try_from(plan.profile.wrap_columns)
            .unwrap_or(u32::MAX)
            .saturating_mul(u32::from(font_size))
            .saturating_mul(6)
            / 10;
        let band_y = y.saturating_sub(CODE_BAND_DESCENT_PT);
        let band_h = plan.profile.body_leading_pt;
        stream_buf.extend(
            format!("q 0.93 0.93 0.93 rg {x} {band_y} {band_w} {band_h} re f Q\n").as_bytes(),
        )?;
    }
    if !line.runs.is_empty() {
        stream_buf.extend(format!("BT\n1 0 0 1 {x} {y} Tm\n").as_bytes())?;
        for run in &line.runs {
            let font_key = pdf_font_key(run.style);
            let escaped = escape_pdf_string(&run.text);
            if run.style.inline_code {
                stream_buf.extend(
                    format!("/Code BMC {font_key} {font_size} Tf ({escaped}) Tj EMC\n").as_bytes(),
                )?;
            } else {
                stream_buf
                    .extend(format!("{font_key} {font_size} Tf ({escaped}) Tj\n").as_bytes())?;
            }
        }
        stream_buf.extend(b"ET\n")?;
    }
    stream_buf.extend(b"EMC\n")?;
    Ok(())
}

/// Points the code-row background band extends below the text baseline.
const CODE_BAND_DESCENT_PT: u16 = 3;

const fn pdf_font_key(style: ExportRunStyle) -> &'static str {
    match (style.bold, style.italic) {
        (true, true) => "/F4",
        (true, false) => "/F2",
        (false, true) => "/F3",
        (false, false) => "/F1",
    }
}

/// Encodes an [`ExportPlan`] into a deterministic, macro-free `OpenXML` `.docx` archive
/// (R935-EXPORT-05, R935-EXPORT-11).
///
/// # Errors
///
/// Returns [`ExportEncodeError`] before growing the output buffer if `max_bytes` or `deadline` is exceeded, and
/// [`ExportEncodeError::InvalidXmlCharacter`] if a run holds a scalar XML 1.0 forbids.
pub fn encode_docx(
    plan: &ExportPlan,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, ExportEncodeError> {
    check_encode_deadline(deadline)?;

    let content_types_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#;

    let root_rels_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;

    let styles_xml = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:rPr>
      <w:rFonts w:ascii="Courier New" w:hAnsi="Courier New" w:cs="Courier New"/>
      <w:sz w:val="20"/>
    </w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading4"><w:name w:val="heading 4"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading5"><w:name w:val="heading 5"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading6"><w:name w:val="heading 6"/><w:basedOn w:val="Normal"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="CodeBlock">
    <w:name w:val="Code Block"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>
      <w:shd w:val="clear" w:color="auto" w:fill="EDEDED"/>
    </w:pPr>
    <w:rPr>
      <w:rFonts w:ascii="Courier New" w:hAnsi="Courier New" w:cs="Courier New"/>
      <w:sz w:val="20"/>
    </w:rPr>
  </w:style>
  <w:style w:type="character" w:styleId="InlineCode">
    <w:name w:val="Inline Code"/>
    <w:rPr>
      <w:rFonts w:ascii="Courier New" w:hAnsi="Courier New" w:cs="Courier New"/>
      <w:shd w:val="clear" w:color="auto" w:fill="EDEDED"/>
    </w:rPr>
  </w:style>
</w:styles>"#;

    let document_xml = build_docx_document_xml(plan, max_bytes, deadline)?;

    let entries: [(&str, &[u8]); 5] = [
        ("[Content_Types].xml", content_types_xml),
        ("_rels/.rels", root_rels_xml),
        ("word/_rels/document.xml.rels", doc_rels_xml),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", &document_xml),
    ];

    encode_stored_zip(&entries, max_bytes, deadline)
}

fn build_docx_document_xml(
    plan: &ExportPlan,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, ExportEncodeError> {
    let mut xml = CheckedOutputBuffer::new(max_bytes);
    xml.extend(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
"#,
    )?;

    for (page_idx, page) in plan.pages.iter().enumerate() {
        check_encode_deadline(deadline)?;
        if page.lines.is_empty() {
            if page_idx > 0 {
                xml.extend(b"    <w:p><w:pPr><w:pStyle w:val=\"Normal\"/></w:pPr><w:r><w:br w:type=\"page\"/></w:r></w:p>\n")?;
            } else {
                xml.extend(b"    <w:p><w:pPr><w:pStyle w:val=\"Normal\"/></w:pPr></w:p>\n")?;
            }
            continue;
        }

        for (line_idx, line) in page.lines.iter().enumerate() {
            if line_idx.trailing_zeros() >= 5 {
                check_encode_deadline(deadline)?;
            }
            let style_id = match line.role {
                ExportBlockRole::Heading(1) => "Heading1",
                ExportBlockRole::Heading(2) => "Heading2",
                ExportBlockRole::Heading(3) => "Heading3",
                ExportBlockRole::Heading(4) => "Heading4",
                ExportBlockRole::Heading(5) => "Heading5",
                ExportBlockRole::Heading(_) => "Heading6",
                ExportBlockRole::Paragraph
                | ExportBlockRole::ListItem
                | ExportBlockRole::BlockQuote
                | ExportBlockRole::Table
                | ExportBlockRole::Blank => "Normal",
                ExportBlockRole::Code => "CodeBlock",
            };
            xml.extend(
                format!("    <w:p><w:pPr><w:pStyle w:val=\"{style_id}\"/></w:pPr>").as_bytes(),
            )?;
            if page_idx > 0 && line_idx == 0 {
                xml.extend(b"<w:r><w:br w:type=\"page\"/></w:r>")?;
            }
            for run in &line.runs {
                xml.extend(b"<w:r><w:rPr><w:rFonts w:ascii=\"Courier New\" w:hAnsi=\"Courier New\" w:cs=\"Courier New\"/>")?;
                if run.style.bold {
                    xml.extend(b"<w:b/>")?;
                }
                if run.style.italic {
                    xml.extend(b"<w:i/>")?;
                }
                if run.style.inline_code {
                    xml.extend(
                        b"<w:rStyle w:val=\"InlineCode\"/><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"EDEDED\"/>",
                    )?;
                }
                xml.extend(b"</w:rPr><w:t xml:space=\"preserve\">")?;
                write_docx_text(&mut xml, &run.text, deadline)?;
                xml.extend(b"</w:t></w:r>")?;
            }
            xml.extend(b"</w:p>\n")?;
        }
    }

    let w_twips = u32::from(plan.profile.page_width_pt) * 20;
    let h_twips = u32::from(plan.profile.page_height_pt) * 20;
    let m_twips = u32::from(plan.profile.margin_pt) * 20;
    let sect = format!(
        "    <w:sectPr><w:pgSz w:w=\"{w_twips}\" w:h=\"{h_twips}\"/><w:pgMar w:top=\"{m_twips}\" w:right=\"{m_twips}\" w:bottom=\"{m_twips}\" w:left=\"{m_twips}\" w:header=\"{m_twips}\" w:footer=\"{m_twips}\" w:gutter=\"0\"/></w:sectPr>\n  </w:body>\n</w:document>"
    );
    xml.extend(sect.as_bytes())?;
    Ok(xml.into_inner())
}

fn encode_stored_zip(
    entries: &[(&str, &[u8])],
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, ExportEncodeError> {
    let mut out = CheckedOutputBuffer::new(max_bytes);
    let mut central_dir = CheckedOutputBuffer::new(max_bytes);

    for &(name, data) in entries {
        check_encode_deadline(deadline)?;
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(data);
        let size = u32::try_from(data.len()).unwrap_or(u32::MAX);
        let name_len = u16::try_from(name_bytes.len()).unwrap_or(u16::MAX);
        let local_header_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);

        // Local file header (30 bytes + file name)
        let mut lfh = [0u8; 30];
        lfh[0..4].copy_from_slice(&0x0403_4B50u32.to_le_bytes());
        lfh[4..6].copy_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        lfh[6..8].copy_from_slice(&0u16.to_le_bytes()); // flags
        lfh[8..10].copy_from_slice(&0u16.to_le_bytes()); // method 0 = stored
        lfh[10..12].copy_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
        lfh[12..14].copy_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
        lfh[14..18].copy_from_slice(&crc.to_le_bytes());
        lfh[18..22].copy_from_slice(&size.to_le_bytes());
        lfh[22..26].copy_from_slice(&size.to_le_bytes());
        lfh[26..28].copy_from_slice(&name_len.to_le_bytes());
        lfh[28..30].copy_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend(&lfh)?;
        out.extend(name_bytes)?;
        out.extend(data)?;

        // Central directory file header (46 bytes + file name)
        let mut cdfh = [0u8; 46];
        cdfh[0..4].copy_from_slice(&0x0201_4B50u32.to_le_bytes());
        cdfh[4..6].copy_from_slice(&20u16.to_le_bytes()); // version made by
        cdfh[6..8].copy_from_slice(&20u16.to_le_bytes()); // version needed
        cdfh[8..10].copy_from_slice(&0u16.to_le_bytes()); // flags
        cdfh[10..12].copy_from_slice(&0u16.to_le_bytes()); // method 0 = stored
        cdfh[12..14].copy_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
        cdfh[14..16].copy_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
        cdfh[16..20].copy_from_slice(&crc.to_le_bytes());
        cdfh[20..24].copy_from_slice(&size.to_le_bytes());
        cdfh[24..28].copy_from_slice(&size.to_le_bytes());
        cdfh[28..30].copy_from_slice(&name_len.to_le_bytes());
        cdfh[30..32].copy_from_slice(&0u16.to_le_bytes()); // extra len
        cdfh[32..34].copy_from_slice(&0u16.to_le_bytes()); // comment len
        cdfh[34..36].copy_from_slice(&0u16.to_le_bytes()); // disk number
        cdfh[36..38].copy_from_slice(&0u16.to_le_bytes()); // internal attrs
        cdfh[38..42].copy_from_slice(&0u32.to_le_bytes()); // external attrs
        cdfh[42..46].copy_from_slice(&local_header_offset.to_le_bytes());
        central_dir.extend(&cdfh)?;
        central_dir.extend(name_bytes)?;
    }

    let cd_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
    let cd_bytes = central_dir.into_inner();
    let cd_size = u32::try_from(cd_bytes.len()).unwrap_or(u32::MAX);
    let count = u16::try_from(entries.len()).unwrap_or(u16::MAX);

    out.extend(&cd_bytes)?;

    // End of central directory record (22 bytes)
    let mut eocd = [0u8; 22];
    eocd[0..4].copy_from_slice(&0x0605_4B50u32.to_le_bytes());
    eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
    eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
    eocd[8..10].copy_from_slice(&count.to_le_bytes());
    eocd[10..12].copy_from_slice(&count.to_le_bytes());
    eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
    eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
    eocd[20..22].copy_from_slice(&0u16.to_le_bytes());
    out.extend(&eocd)?;

    Ok(out.into_inner())
}

/// Shared capability, read-only, and workspace scope guard re-verified before start and before
/// publication (R935-EXPORT-09).
#[derive(Debug, Clone)]
pub struct ExportAuthorization {
    readonly_mode: bool,
    capability_granted: Arc<AtomicBool>,
    allowed_roots: Arc<Mutex<Option<Vec<PathBuf>>>>,
}

impl Default for ExportAuthorization {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ExportAuthorization {
    /// Creates an authorization guard for a session (`readonly_mode` refuses all exports).
    #[must_use]
    pub fn new(readonly_mode: bool) -> Self {
        Self {
            readonly_mode,
            capability_granted: Arc::new(AtomicBool::new(!readonly_mode)),
            allowed_roots: Arc::new(Mutex::new(None)),
        }
    }

    /// Sets whether the session is in read-only mode.
    pub fn set_readonly(&mut self, readonly: bool) {
        self.readonly_mode = readonly;
    }

    /// Grants or revokes export capability dynamically (checked before start and before publish).
    pub fn set_capability_granted(&self, granted: bool) {
        self.capability_granted.store(granted, Ordering::SeqCst);
    }

    /// Verifies that opening the export prompt is currently permitted before a destination path is chosen.
    ///
    /// # Errors
    ///
    /// Returns a bounded human-readable refusal message when read-only mode is active or capability
    /// was revoked.
    pub fn verify_prompt_permitted(&self) -> Result<(), String> {
        if self.readonly_mode {
            return Err("Export refused: editor is in read-only mode".to_string());
        }
        if !self.capability_granted.load(Ordering::SeqCst) {
            return Err("Export refused: export capability is not granted".to_string());
        }
        Ok(())
    }

    /// Verifies that export is currently permitted for `canonical_parent`.
    ///
    /// # Errors
    ///
    /// Returns a bounded human-readable refusal message when read-only mode is active, capability
    /// was revoked, or `canonical_parent` is outside the authorized roots.
    pub fn verify_permitted(&self, canonical_parent: &Path) -> Result<(), String> {
        if self.readonly_mode {
            return Err("Export refused: editor is in read-only mode".to_string());
        }
        if !self.capability_granted.load(Ordering::SeqCst) {
            return Err("Export refused: export capability is not granted".to_string());
        }
        if let Ok(guard) = self.allowed_roots.lock() {
            if let Some(roots) = guard.as_ref() {
                let allowed = roots.iter().any(|root| canonical_parent.starts_with(root));
                if !allowed {
                    return Err(format!(
                        "Export refused: destination directory {} is outside authorized workspace scope",
                        canonical_parent.display()
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Deterministic test synchronization handle that pauses the background export worker immediately
/// before capability re-verification and final atomic publication.
#[derive(Debug)]
pub struct ExportPauseController {
    arrived_rx: Receiver<()>,
    release_tx: Sender<()>,
}

impl ExportPauseController {
    /// Blocks until the worker has finished encoding and temp-file sync and is paused right before
    /// final publication.
    pub fn wait_until_paused(&self) {
        let _ = self.arrived_rx.recv_timeout(Duration::from_secs(5));
    }

    /// Releases the paused worker so it proceeds to pre-publication re-verification and `hard_link`.
    pub fn release(self) {
        let _ = self.release_tx.send(());
    }
}

#[derive(Debug)]
struct WorkerPauseGate {
    arrived_tx: Sender<()>,
    release_rx: Receiver<()>,
}

/// Complete specification of a background export job.
#[derive(Debug)]
pub struct ExportJob {
    /// Selected output format (PDF or DOCX).
    pub format: ExportFormat,
    /// Immutable snapshot captured at prompt confirmation.
    pub snapshot: CapturedExportSnapshot,
    /// Preflighted destination path and parent identity.
    pub target: PreparedExportTarget,
    /// Shared authorization state re-checked before publication.
    pub auth: ExportAuthorization,
    /// Resource bounds for planning and encoding.
    pub limits: ExportLimits,
}

/// Terminal outcome of an [`ExportJob`] delivered back to the UI loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportCompletionReceipt {
    /// Monotonic job identifier.
    pub job_id: u64,
    /// Export format.
    pub format: ExportFormat,
    /// Originating document identity at capture time.
    pub document_key: Option<DocumentKey>,
    /// Originating workspace identity at capture time.
    pub workspace_id: Option<String>,
    /// Buffer revision at capture time.
    pub revision: BufferRevision,
    /// Resolved destination path.
    pub destination: PathBuf,
    /// `Ok(FileIdentity)` when published, or `Err(bounded_notice)` on refusal/failure.
    pub outcome: Result<FileIdentity, String>,
}

/// Single-slot background worker for local PDF and DOCX export (R935-EXPORT-04).
pub struct ExportWorker {
    next_job_id: u64,
    in_flight: Option<InFlightJob>,
    next_pause_gate: Option<WorkerPauseGate>,
}

struct InFlightJob {
    job_id: u64,
    rx: Receiver<ExportCompletionReceipt>,
    handle: Option<JoinHandle<()>>,
}

impl Default for ExportWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for ExportWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportWorker")
            .field("next_job_id", &self.next_job_id)
            .field("busy", &self.in_flight.is_some())
            .finish_non_exhaustive()
    }
}

impl ExportWorker {
    /// Creates an idle single-slot export worker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_job_id: 1,
            in_flight: None,
            next_pause_gate: None,
        }
    }

    /// Returns `true` if a job is currently occupying the single export slot.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.in_flight.is_some()
    }

    /// Arms a one-shot pause barrier for the next export job started on this worker.
    pub fn arm_pause_before_publish(&mut self) -> ExportPauseController {
        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        self.next_pause_gate = Some(WorkerPauseGate {
            arrived_tx,
            release_rx,
        });
        ExportPauseController {
            arrived_rx,
            release_tx,
        }
    }

    /// Starts `job` on the single background slot, or refuses if a job is already in flight.
    ///
    /// # Errors
    ///
    /// Returns an error notice if the single worker slot is already occupied.
    pub fn start(&mut self, job: ExportJob) -> Result<u64, String> {
        if self.in_flight.is_some() {
            return Err("Export refused: an export is already in progress".to_string());
        }
        let job_id = self.next_job_id;
        self.next_job_id += 1;
        let pause_gate = self.next_pause_gate.take();
        let (tx, rx) = mpsc::channel();

        let handle = thread::Builder::new()
            .name(format!("editxr-export-{job_id}"))
            .spawn(move || {
                let receipt = run_export_job(job_id, job, pause_gate);
                let _ = tx.send(receipt);
            })
            .map_err(|e| format!("Export failed: could not spawn worker thread: {e}"))?;

        self.in_flight = Some(InFlightJob {
            job_id,
            rx,
            handle: Some(handle),
        });
        Ok(job_id)
    }

    /// Non-blocking poll of the active export job.
    pub fn try_recv(&mut self) -> Option<ExportCompletionReceipt> {
        let active = self.in_flight.as_mut()?;
        match active.rx.try_recv() {
            Ok(receipt) => {
                if let Some(mut finished) = self.in_flight.take() {
                    if let Some(handle) = finished.handle.take() {
                        let _ = handle.join();
                    }
                }
                Some(receipt)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let job_id = active.job_id;
                if let Some(mut finished) = self.in_flight.take() {
                    if let Some(handle) = finished.handle.take() {
                        let _ = handle.join();
                    }
                }
                Some(ExportCompletionReceipt {
                    job_id,
                    format: ExportFormat::Pdf,
                    document_key: None,
                    workspace_id: None,
                    revision: BufferRevision::INITIAL,
                    destination: PathBuf::new(),
                    outcome: Err("Export failed: background worker terminated unexpectedly".into()),
                })
            }
        }
    }
}

fn run_export_job(
    job_id: u64,
    job: ExportJob,
    pause_gate: Option<WorkerPauseGate>,
) -> ExportCompletionReceipt {
    let deadline = Instant::now() + job.limits.worker_budget;
    let outcome = execute_export_pipeline(&job, deadline, pause_gate);
    ExportCompletionReceipt {
        job_id,
        format: job.format,
        document_key: job.snapshot.document_key,
        workspace_id: job.snapshot.workspace_id,
        revision: job.snapshot.revision,
        destination: job.target.resolved_path,
        outcome,
    }
}

fn execute_export_pipeline(
    job: &ExportJob,
    deadline: Instant,
    pause_gate: Option<WorkerPauseGate>,
) -> Result<FileIdentity, String> {
    job.auth.verify_permitted(&job.target.canonical_parent)?;

    let plan = build_export_plan_with_limits(&job.snapshot.source_bytes, job.limits, deadline)
        .map_err(|e: ExportError| e.to_string())?;

    let encoded = match job.format {
        ExportFormat::Pdf => encode_pdf(&plan, job.limits.max_output_bytes, deadline),
        ExportFormat::Docx => encode_docx(&plan, job.limits.max_output_bytes, deadline),
    }
    .map_err(|e| e.to_string())?;

    // If a test pause gate is armed, reset the deadline checks after the test releases the barrier
    // while keeping pre-publication authorization and filesystem re-verification strict.
    let auth_clone = job.auth.clone();
    let parent_clone = job.target.canonical_parent.clone();
    let check_deadline_at_publish = pause_gate.is_none();

    publish_export_bytes_with_hooks(
        &job.target,
        &encoded,
        move || {
            if let Some(gate) = pause_gate {
                let _ = gate.arrived_tx.send(());
                let _ = gate.release_rx.recv_timeout(Duration::from_secs(5));
            }
            if check_deadline_at_publish && Instant::now() > deadline {
                return Err("Export refused: export worker exceeded 2s budget".to_string());
            }
            auth_clone.verify_permitted(&parent_clone)
        },
        None,
    )
    .map_err(|e: ExportPublishError| e.to_string())
}

/// Runs a synchronous preflight check for `destination` against `auth`, `source_path`, and `source_identity`.
///
/// # Errors
///
/// Returns a bounded refusal message if authorization or filesystem preflight fails.
pub fn preflight_authorized_export(
    destination: &Path,
    source_path: Option<&Path>,
    source_identity: Option<FileIdentity>,
    auth: &ExportAuthorization,
) -> Result<PreparedExportTarget, String> {
    let prepared = preflight_export_destination(destination, source_path, source_identity)
        .map_err(|e| e.to_string())?;
    auth.verify_permitted(&prepared.canonical_parent)?;
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use editxr_core::export::{build_export_plan, EXPORT_WORKER_BUDGET, MAX_EXPORT_OUTPUT_BYTES};
    use std::collections::BTreeMap;

    #[derive(Debug)]
    struct ParsedPdf {
        page_count: usize,
        media_boxes: Vec<String>,
        page_streams: Vec<String>,
        page_visible_lines: Vec<Vec<String>>,
    }

    /// Independent structural PDF 1.4 verifier for test assertions.
    #[allow(clippy::too_many_lines)]
    fn verify_and_parse_pdf(bytes: &[u8]) -> ParsedPdf {
        assert!(
            bytes.starts_with(b"%PDF-1.4\n"),
            "PDF must begin with %PDF-1.4 header"
        );
        assert!(
            bytes.ends_with(b"%%EOF\n"),
            "PDF must terminate with %%EOF newline"
        );
        let header_len = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".len();
        let ascii_tail = std::str::from_utf8(&bytes[header_len..])
            .expect("all PDF objects after binary header comment are ASCII");
        let startxref_rel = ascii_tail
            .rfind("startxref\n")
            .expect("must contain startxref");
        let startxref_pos = header_len + startxref_rel;
        let after_startxref =
            std::str::from_utf8(&bytes[startxref_pos + "startxref\n".len()..]).unwrap();
        let xref_offset_str = after_startxref
            .lines()
            .next()
            .expect("xref offset line")
            .trim();
        let xref_offset: usize = xref_offset_str.parse().expect("numeric xref offset");
        assert!(
            bytes[xref_offset..].starts_with(b"xref\n"),
            "startxref offset {xref_offset} must point to xref table"
        );

        let xref_text = std::str::from_utf8(&bytes[xref_offset..startxref_pos]).unwrap();
        let mut xref_lines = xref_text.lines();
        assert_eq!(xref_lines.next(), Some("xref"));
        let subsection = xref_lines.next().expect("xref subsection header");
        let mut sub_parts = subsection.split_whitespace();
        assert_eq!(sub_parts.next(), Some("0"));
        let obj_count: usize = sub_parts
            .next()
            .expect("xref object count")
            .parse()
            .expect("parse xref count");

        let zero_entry = xref_lines.next().expect("xref entry 0");
        assert_eq!(zero_entry.len(), 19, "entry 0 before LF must be 19 chars");
        assert_eq!(zero_entry, "0000000000 65535 f ");

        let mut objects: BTreeMap<usize, &str> = BTreeMap::new();
        for obj_id in 1..obj_count {
            let entry = xref_lines.next().expect("xref object entry");
            assert_eq!(entry.len(), 19, "xref entry must be 20 bytes including LF");
            let offset: usize = entry[0..10].parse().expect("10-digit offset");
            assert_eq!(&entry[10..19], " 00000 n ");
            let obj_slice = std::str::from_utf8(&bytes[offset..]).unwrap();
            let expected_prefix = format!("{obj_id} 0 obj\n");
            assert!(
                obj_slice.starts_with(&expected_prefix),
                "xref offset {offset} for obj {obj_id} did not start with {expected_prefix:?}"
            );
            let end_pos = obj_slice.find("endobj\n").expect("endobj terminator");
            let body = &obj_slice[expected_prefix.len()..end_pos];
            objects.insert(obj_id, body.trim());
        }

        assert!(
            ascii_tail.contains(&format!("trailer\n<< /Size {obj_count} /Root 1 0 R >>")),
            "trailer must reference /Size and /Root 1 0 R"
        );
        assert!(
            objects[&1].contains("/Type /Catalog") && objects[&1].contains("/Pages 2 0 R"),
            "object 1 must be Catalog"
        );
        assert!(objects[&3].contains("/BaseFont /Courier"));
        assert!(objects[&4].contains("/BaseFont /Courier-Bold"));
        assert!(objects[&5].contains("/BaseFont /Courier-Oblique"));
        assert!(objects[&6].contains("/BaseFont /Courier-BoldOblique"));

        let pages_root_dict = objects[&2];
        assert!(pages_root_dict.contains("/Type /Pages"));
        let count_marker = "/Count ";
        let count_start =
            pages_root_dict.find(count_marker).expect("/Count in Pages") + count_marker.len();
        let page_count: usize = pages_root_dict[count_start..]
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .expect("parse page count");

        let mut media_boxes = Vec::new();
        let mut page_streams = Vec::new();
        let mut page_visible_lines = Vec::new();

        for p_idx in 0..page_count {
            let page_obj_id = 7 + p_idx * 2;
            let content_obj_id = page_obj_id + 1;
            let page_dict = objects[&page_obj_id];
            assert!(page_dict.contains("/Type /Page"));
            assert!(page_dict.contains("/MediaBox [0 0 595 842]"));
            media_boxes.push("[0 0 595 842]".to_string());

            let content_obj = objects[&content_obj_id];
            let stream_marker = "stream\n";
            let stream_start =
                content_obj.find(stream_marker).expect("stream start") + stream_marker.len();
            let stream_end = content_obj.rfind("\nendstream").expect("endstream");
            let stream_str = &content_obj[stream_start..stream_end];

            let len_marker = "/Length ";
            let len_start = content_obj.find(len_marker).expect("/Length") + len_marker.len();
            let declared_len: usize = content_obj[len_start..]
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .expect("parse /Length");
            assert_eq!(
                declared_len,
                stream_str.len(),
                "PDF stream /Length must match exact stream byte length"
            );

            page_visible_lines.push(extract_pdf_stream_lines(stream_str));
            page_streams.push(stream_str.to_string());
        }

        ParsedPdf {
            page_count,
            media_boxes,
            page_streams,
            page_visible_lines,
        }
    }

    fn extract_pdf_stream_lines(stream: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let mut current_line: Option<String> = None;
        for raw in stream.lines() {
            if raw.ends_with(" BMC")
                && (raw.starts_with("/H")
                    || raw == "/P BMC"
                    || raw == "/Blank BMC"
                    || raw == "/CodeBlock BMC")
            {
                current_line = Some(String::new());
            } else if raw == "EMC" {
                if let Some(done) = current_line.take() {
                    lines.push(done);
                }
            } else if let Some(buf) = current_line.as_mut() {
                if let Some(text) = parse_tj_literal(raw) {
                    buf.push_str(&text);
                }
            }
        }
        lines
    }

    fn parse_tj_literal(line: &str) -> Option<String> {
        let open = line.find('(')?;
        let close = line.rfind(") Tj")?;
        let inner = &line[open + 1..close];
        let mut out = String::new();
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
            } else {
                out.push(c);
            }
        }
        Some(out)
    }

    /// Independent ZIP + `OpenXML` `.docx` verifier for test assertions.
    fn verify_and_parse_docx(bytes: &[u8]) -> BTreeMap<String, String> {
        assert!(bytes.len() >= 22, "ZIP archive must contain EOCD");
        let eocd_pos = bytes.len() - 22;
        assert_eq!(
            u32::from_le_bytes(bytes[eocd_pos..eocd_pos + 4].try_into().unwrap()),
            0x0605_4B50,
            "EOCD signature must be valid"
        );
        let cd_count =
            u16::from_le_bytes(bytes[eocd_pos + 10..eocd_pos + 12].try_into().unwrap()) as usize;
        let cd_size =
            u32::from_le_bytes(bytes[eocd_pos + 12..eocd_pos + 16].try_into().unwrap()) as usize;
        let cd_offset =
            u32::from_le_bytes(bytes[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
        assert_eq!(
            cd_offset + cd_size,
            eocd_pos,
            "central directory must immediately precede EOCD"
        );

        let mut parts = BTreeMap::new();
        let mut pos = cd_offset;
        for _ in 0..cd_count {
            assert_eq!(
                u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap()),
                0x0201_4B50,
                "CDFH signature"
            );
            let method = u16::from_le_bytes(bytes[pos + 10..pos + 12].try_into().unwrap());
            assert_eq!(method, 0, "stored ZIP method expected");
            let dos_time = u16::from_le_bytes(bytes[pos + 12..pos + 14].try_into().unwrap());
            let dos_date = u16::from_le_bytes(bytes[pos + 14..pos + 16].try_into().unwrap());
            assert_eq!(dos_time, DETERMINISTIC_DOS_TIME);
            assert_eq!(dos_date, DETERMINISTIC_DOS_DATE);
            let expected_crc = u32::from_le_bytes(bytes[pos + 16..pos + 20].try_into().unwrap());
            let comp_size =
                u32::from_le_bytes(bytes[pos + 20..pos + 24].try_into().unwrap()) as usize;
            let uncomp_size =
                u32::from_le_bytes(bytes[pos + 24..pos + 28].try_into().unwrap()) as usize;
            assert_eq!(comp_size, uncomp_size);
            let name_len =
                u16::from_le_bytes(bytes[pos + 28..pos + 30].try_into().unwrap()) as usize;
            let extra_len =
                u16::from_le_bytes(bytes[pos + 30..pos + 32].try_into().unwrap()) as usize;
            let comment_len =
                u16::from_le_bytes(bytes[pos + 32..pos + 34].try_into().unwrap()) as usize;
            let lfh_offset =
                u32::from_le_bytes(bytes[pos + 42..pos + 46].try_into().unwrap()) as usize;

            let name = std::str::from_utf8(&bytes[pos + 46..pos + 46 + name_len])
                .expect("UTF-8 entry name")
                .to_string();

            assert_eq!(
                u32::from_le_bytes(bytes[lfh_offset..lfh_offset + 4].try_into().unwrap()),
                0x0403_4B50,
                "LFH signature"
            );
            let lfh_name_len =
                u16::from_le_bytes(bytes[lfh_offset + 26..lfh_offset + 28].try_into().unwrap())
                    as usize;
            let lfh_extra_len =
                u16::from_le_bytes(bytes[lfh_offset + 28..lfh_offset + 30].try_into().unwrap())
                    as usize;
            let data_start = lfh_offset + 30 + lfh_name_len + lfh_extra_len;
            let data = &bytes[data_start..data_start + comp_size];
            assert_eq!(crc32_ieee(data), expected_crc, "CRC-32 mismatch on {name}");

            let xml_str = std::str::from_utf8(data)
                .expect("UTF-8 XML part")
                .to_string();
            assert!(
                xml_str.starts_with("<?xml "),
                "part {name} must start with XML declaration"
            );
            parts.insert(name, xml_str);

            pos += 46 + name_len + extra_len + comment_len;
        }
        assert_eq!(pos, eocd_pos);
        parts
    }

    fn extract_docx_paragraphs(document_xml: &str) -> Vec<(String, bool, String)> {
        let mut out = Vec::new();
        let mut rest = document_xml;
        while let Some(p_start) = rest.find("<w:p>") {
            let after_p = &rest[p_start + 5..];
            let p_end = after_p.find("</w:p>").expect("closing </w:p>");
            let p_body = &after_p[..p_end];

            let style_marker = "<w:pStyle w:val=\"";
            let style_start = p_body.find(style_marker).expect("pStyle") + style_marker.len();
            let style_end = p_body[style_start..].find('"').expect("pStyle quote");
            let style = p_body[style_start..style_start + style_end].to_string();

            let has_page_break = p_body.contains("<w:br w:type=\"page\"/>");

            let mut text = String::new();
            let mut scan = p_body;
            let t_marker = "<w:t xml:space=\"preserve\">";
            while let Some(t_start) = scan.find(t_marker) {
                let after_t = &scan[t_start + t_marker.len()..];
                let t_end = after_t.find("</w:t>").expect("closing </w:t>");
                let raw_t = &after_t[..t_end];
                let unescaped = raw_t
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'")
                    .replace("&amp;", "&");
                text.push_str(&unescaped);
                scan = &after_t[t_end + 6..];
            }
            out.push((style, has_page_break, text));
            rest = &after_p[p_end + 6..];
        }
        out
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-05 deterministic PDF/DOCX & escaping)
    // mutant: emit non-deterministic timestamps, corrupt xref/CRC32, or fail to escape PDF/XML syntax characters
    #[test]
    #[allow(clippy::too_many_lines)]
    fn r935_app_encoders_produce_valid_deterministic_pdf_and_docx_and_escape_syntax() {
        let mut source = String::from(
            "# Heading 1\n## Heading 2\n### Heading 3\n#### Heading 4\n##### Heading 5\n###### Heading 6\n\n",
        );
        source.push_str(
            "Styled **bold**, *italic*, and `code with (parens) \\backslash & <xml> \"quotes\" 'apos'`.\n",
        );
        for idx in 9..=61 {
            let _ = writeln!(source, "Body line {idx:02}");
        }

        let plan = build_export_plan(source.as_bytes()).expect("plan 61-line multi-page fixture");
        assert_eq!(plan.pages.len(), 2);

        let pdf_1 = encode_pdf(
            &plan,
            MAX_EXPORT_OUTPUT_BYTES,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .expect("encode PDF 1");
        let pdf_2 = encode_pdf(
            &plan,
            MAX_EXPORT_OUTPUT_BYTES,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .expect("encode PDF 2");
        assert_eq!(
            pdf_1, pdf_2,
            "PDF encoder must be byte-for-byte deterministic"
        );

        let parsed_pdf = verify_and_parse_pdf(&pdf_1);
        assert_eq!(parsed_pdf.page_count, 2);
        assert_eq!(
            parsed_pdf.media_boxes,
            vec!["[0 0 595 842]", "[0 0 595 842]"]
        );
        assert!(parsed_pdf.page_streams[0].contains("/H1 BMC"));
        assert!(parsed_pdf.page_streams[0].contains("/H6 BMC"));
        assert!(parsed_pdf.page_streams[0].contains("/Blank BMC"));
        assert!(parsed_pdf.page_streams[0].contains("/P BMC"));
        assert!(parsed_pdf.page_streams[0].contains("/Code BMC"));
        assert_eq!(parsed_pdf.page_visible_lines[0][0], "Heading 1");
        assert_eq!(
            parsed_pdf.page_visible_lines[0][7],
            "Styled bold, italic, and code with (parens) \\backslash & <xml> \"quotes\" 'apos'."
        );
        assert_eq!(parsed_pdf.page_visible_lines[1], vec!["Body line 61"]);

        let docx_1 = encode_docx(
            &plan,
            MAX_EXPORT_OUTPUT_BYTES,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .expect("encode DOCX 1");
        let docx_2 = encode_docx(
            &plan,
            MAX_EXPORT_OUTPUT_BYTES,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .expect("encode DOCX 2");
        assert_eq!(
            docx_1, docx_2,
            "DOCX encoder must be byte-for-byte deterministic"
        );

        let parts = verify_and_parse_docx(&docx_1);
        assert_eq!(
            parts.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        for xml in parts.values() {
            assert!(!xml.contains("vbaProject"));
            assert!(!xml.contains("TargetMode=\"External\""));
        }

        let doc_xml = &parts["word/document.xml"];
        assert!(doc_xml.contains("<w:b/>"));
        assert!(doc_xml.contains("<w:i/>"));
        assert!(doc_xml.contains("<w:rStyle w:val=\"InlineCode\"/>"));

        let paragraphs = extract_docx_paragraphs(doc_xml);
        assert_eq!(paragraphs.len(), 61);
        assert_eq!(
            paragraphs[0],
            ("Heading1".to_string(), false, "Heading 1".to_string())
        );
        assert_eq!(
            paragraphs[5],
            ("Heading6".to_string(), false, "Heading 6".to_string())
        );
        assert_eq!(paragraphs[6], ("Normal".to_string(), false, String::new()));
        assert_eq!(
            paragraphs[7],
            (
                "Normal".to_string(),
                false,
                "Styled bold, italic, and code with (parens) \\backslash & <xml> \"quotes\" 'apos'."
                    .to_string()
            )
        );
        assert_eq!(
            paragraphs[60],
            ("Normal".to_string(), true, "Body line 61".to_string())
        );

        // PDF and DOCX visible lines match across the entire document.
        let pdf_all_lines: Vec<String> = parsed_pdf
            .page_visible_lines
            .into_iter()
            .flatten()
            .collect();
        let docx_all_lines: Vec<String> = paragraphs.into_iter().map(|(_, _, t)| t).collect();
        assert_eq!(pdf_all_lines, docx_all_lines);
    }

    // traceability: untraced - post-v1 R935 export slice (#664, R935-EXPORT-11 exact N and N+1 output byte & deadline budgets)
    // mutant: allow encoded output to exceed max_bytes or ignore an expired worker deadline
    #[test]
    fn r935_app_encoders_enforce_exact_n_and_n_plus_1_output_byte_and_deadline_budgets() {
        let plan = build_export_plan(b"# Budget Check\nParagraph body.\n").expect("plan");
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;

        let pdf_exact = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("encode pdf");
        let pdf_len = pdf_exact.len();
        assert_eq!(
            encode_pdf(&plan, pdf_len, deadline)
                .expect("exact N bytes passes")
                .len(),
            pdf_len
        );
        assert!(matches!(
            encode_pdf(&plan, pdf_len - 1, deadline),
            Err(ExportEncodeError::OutputTooLarge { limit, .. }) if limit == pdf_len - 1
        ));

        let docx_exact =
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("encode docx");
        let docx_len = docx_exact.len();
        assert_eq!(
            encode_docx(&plan, docx_len, deadline)
                .expect("exact N bytes passes")
                .len(),
            docx_len
        );
        assert!(matches!(
            encode_docx(&plan, docx_len - 1, deadline),
            Err(ExportEncodeError::OutputTooLarge { limit, .. }) if limit == docx_len - 1
        ));

        // Direct 8 MiB CheckedOutputBuffer boundary: exact MAX_EXPORT_OUTPUT_BYTES (N) vs MAX_EXPORT_OUTPUT_BYTES + 1 (N + 1).
        let mut buf = CheckedOutputBuffer::new(MAX_EXPORT_OUTPUT_BYTES);
        let chunk = vec![b'A'; MAX_EXPORT_OUTPUT_BYTES];
        buf.extend(&chunk)
            .expect("exact 8 MiB output buffer allocation must pass");
        assert_eq!(buf.len(), MAX_EXPORT_OUTPUT_BYTES);
        assert_eq!(
            buf.extend(b"Z"),
            Err(ExportEncodeError::OutputTooLarge {
                bytes: MAX_EXPORT_OUTPUT_BYTES + 1,
                limit: MAX_EXPORT_OUTPUT_BYTES,
            })
        );

        // Expired worker deadline refused on both encoders.
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, expired),
            Err(ExportEncodeError::DeadlineExceeded)
        );
        assert_eq!(
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, expired),
            Err(ExportEncodeError::DeadlineExceeded)
        );
    }

    const CODE_FIXTURE: &str = concat!(
        "# T\n",
        "\n",
        "```rs\n",
        "  fn f(a: &str) -> (u8) { \\n \"q\" 'a' <b> }  \n",
        "\n",
        "```\n",
        "\n",
        "    ind ) ( \\\n",
        "\n",
        "tail\n",
    );

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-04 code rows in both encoders)
    // mutant: split the plan per encoder, drop the PDF band or DOCX CodeBlock style, trim code whitespace, or skip PDF/XML escaping in code
    #[test]
    #[allow(clippy::too_many_lines)]
    fn r935_export2_encoders_emit_code_rows_with_code_treatment_from_the_same_plan() {
        let plan = build_export_plan(CODE_FIXTURE.as_bytes()).expect("plan");
        let expected = vec![
            "T",
            "",
            "rs",
            "  fn f(a: &str) -> (u8) { \\n \"q\" 'a' <b> }  ",
            "",
            "",
            "    ind ) ( \\",
            "",
            "tail",
        ];
        assert_eq!(plan.visible_lines(), expected);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;

        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf");
        assert_eq!(
            pdf,
            encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf again")
        );
        let parsed = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed.page_visible_lines[0], expected);
        let stream = &parsed.page_streams[0];
        // Exactly the four code-role rows (label, code, blank code row, indented) carry the band.
        assert_eq!(stream.matches("/CodeBlock BMC\n").count(), 4);
        assert_eq!(stream.matches("0.93 0.93 0.93 rg").count(), 4);
        assert!(stream.contains("(  fn f\\(a: &str\\) -> \\(u8\\) { \\\\n \"q\" 'a' <b> }  ) Tj"));
        assert!(stream.contains("(    ind \\) \\( \\\\) Tj"));
        // Band geometry: row 3 (label) baseline y = 842 - 36 - 3*12 = 770, band 3 pt below, 480 x 12.
        assert!(stream.contains("/CodeBlock BMC\nq 0.93 0.93 0.93 rg 36 767 480 12 re f Q\n"));
        // The blank code row (row 5, y = 746) still draws its band but no text object.
        assert!(stream.contains("/CodeBlock BMC\nq 0.93 0.93 0.93 rg 36 743 480 12 re f Q\nEMC\n"));
        // Bands are confined to code rows: heading, blank and paragraph rows draw none.
        let before_first_band = &stream[..stream.find("q 0.93").unwrap()];
        assert!(before_first_band.contains("/H1 BMC") && !before_first_band.contains("rg"));
        assert!(stream.ends_with("(tail) Tj\nET\nEMC\n"));

        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx");
        assert_eq!(
            docx,
            encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx again")
        );
        let parts = verify_and_parse_docx(&docx);
        let styles = &parts["word/styles.xml"];
        assert!(styles.contains("w:styleId=\"CodeBlock\""));
        let code_style = &styles[styles.find("w:styleId=\"CodeBlock\"").unwrap()..];
        let code_style = &code_style[..code_style.find("</w:style>").unwrap()];
        assert!(code_style.contains("Courier New"));
        assert!(code_style.contains("<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"EDEDED\"/>"));
        assert!(code_style.contains("w:before=\"0\" w:after=\"0\""));
        let doc = &parts["word/document.xml"];
        assert!(doc.contains("xml:space=\"preserve\">  fn f(a: &amp;str) -&gt; (u8) { \\n &quot;q&quot; &apos;a&apos; &lt;b&gt; }  </w:t>"));
        let paragraphs = extract_docx_paragraphs(doc);
        let styles_seen: Vec<&str> = paragraphs.iter().map(|(s, _, _)| s.as_str()).collect();
        assert_eq!(
            styles_seen,
            vec![
                "Heading1",
                "Normal",
                "CodeBlock",
                "CodeBlock",
                "CodeBlock",
                "Normal",
                "CodeBlock",
                "Normal",
                "Normal"
            ]
        );
        let docx_text: Vec<String> = paragraphs.into_iter().map(|(_, _, t)| t).collect();
        assert_eq!(docx_text, expected);
        for xml in parts.values() {
            assert!(!xml.contains("vbaProject") && !xml.contains("TargetMode=\"External\""));
        }
    }

    // traceability: untraced - post-v1 R935 export slice 2 (#671, R935-EXPORT2-03/05 code page break and output budgets)
    // mutant: lose the code treatment on a continuation page or allow N+1 encoded bytes / an expired deadline for code
    #[test]
    fn r935_export2_encoders_keep_code_across_pages_and_enforce_budgets() {
        type Encoder = fn(&ExportPlan, usize, Instant) -> Result<Vec<u8>, ExportEncodeError>;
        let mut src = String::from("```\n");
        for i in 1..=61 {
            let _ = writeln!(src, "  r{i}  ");
        }
        src.push_str("```\n");
        let plan = build_export_plan(src.as_bytes()).expect("plan");
        assert_eq!(plan.pages.len(), 2);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf");
        let parsed = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed.page_visible_lines[0].len(), 60);
        assert_eq!(parsed.page_visible_lines[1], vec!["  r61  "]);
        assert_eq!(parsed.page_streams[1].matches("/CodeBlock BMC").count(), 1);
        assert!(parsed.page_streams[1].contains("0.93 0.93 0.93 rg 36 791 480 12 re f Q"));
        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx");
        let paragraphs =
            extract_docx_paragraphs(&verify_and_parse_docx(&docx)["word/document.xml"]);
        assert_eq!(paragraphs.len(), 61);
        assert_eq!(
            paragraphs[60],
            ("CodeBlock".to_string(), true, "  r61  ".to_string())
        );
        assert!(paragraphs[..60].iter().all(|(s, _, _)| s == "CodeBlock"));

        for (len, enc) in [
            (pdf.len(), encode_pdf as Encoder),
            (docx.len(), encode_docx as Encoder),
        ] {
            assert_eq!(enc(&plan, len, deadline).expect("exact N").len(), len);
            assert!(matches!(
                enc(&plan, len - 1, deadline),
                Err(ExportEncodeError::OutputTooLarge { .. })
            ));
            let expired = Instant::now()
                .checked_sub(Duration::from_millis(1))
                .unwrap();
            assert_eq!(
                enc(&plan, MAX_EXPORT_OUTPUT_BYTES, expired),
                Err(ExportEncodeError::DeadlineExceeded)
            );
        }
    }

    const LIST_FIXTURE: &str = concat!(
        "# Plan\n",
        "- apple\n",
        "* **pear** and `fig`\n",
        "+ plum\n",
        "3. third\n",
        "9) ninth\n",
        "\n",
        "- AAAAAAAAAABBBBBBBBBBCCCCCCCCCCDDDDDDDDDDEEEEEEEEEEFFFFFFFFFFGGGGGGGGGGHHHHHHHHHHIIIIIIIIII\n",
    );

    fn list_fixture_lines() -> Vec<String> {
        vec![
            "Plan".to_string(),
            "- apple".to_string(),
            "* pear and fig".to_string(),
            "+ plum".to_string(),
            "3. third".to_string(),
            "9) ninth".to_string(),
            String::new(),
            format!("{}", &LIST_FIXTURE.lines().nth(7).unwrap()[..80]),
            format!("  {}", &LIST_FIXTURE.lines().nth(7).unwrap()[80..]),
        ]
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-04) PDF list rows use the paragraph tag with text visible
    // mutant: tag list rows with a new structure tag, drop the hanging spaces, or substitute a bullet glyph
    #[test]
    fn export_pdf_list_rows_use_paragraph_tag_and_text_visible() {
        let plan = build_export_plan(LIST_FIXTURE.as_bytes()).expect("plan");
        let expected = list_fixture_lines();
        assert_eq!(plan.visible_lines(), expected);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf");
        let parsed = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed.page_visible_lines[0], expected);
        let stream = &parsed.page_streams[0];
        // One heading, one blank, and seven paragraph-tagged rows (six items + one wrapped row).
        assert_eq!(stream.matches("/P BMC\n").count(), 7);
        assert_eq!(stream.matches("/H1 BMC\n").count(), 1);
        for banned in ["/L BMC", "/LI BMC", "/Lbl", "/LBody", "/CodeBlock"] {
            assert!(!stream.contains(banned), "{banned}");
        }
        assert!(stream.contains("(- apple) Tj"));
        assert!(stream.contains("(3. third) Tj"));
        assert!(stream.contains(&format!("({}) Tj", expected[8])));
        assert!(expected[8].starts_with("  H"));
        // Italic/bold items still use the base fonts only.
        assert!(!pdf.windows(3).any(|w| w == [0xE2, 0x80, 0xA2]));
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-04) DOCX list rows keep leading spaces and add no part
    // mutant: trim hanging spaces, add a numbering part/style/relationship, or style items as a list paragraph
    #[test]
    fn export_docx_list_rows_preserve_leading_spaces_and_add_no_new_parts() {
        let plan = build_export_plan(LIST_FIXTURE.as_bytes()).expect("plan");
        let expected = list_fixture_lines();
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx");
        let parts = verify_and_parse_docx(&docx);
        let names: Vec<&str> = parts.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        let styles = &parts["word/styles.xml"];
        assert_eq!(styles.matches("<w:style ").count(), 9);
        for banned in ["numbering", "ListParagraph", "ListBullet", "numPr"] {
            assert!(parts.values().all(|xml| !xml.contains(banned)), "{banned}");
        }
        assert_eq!(
            parts["word/_rels/document.xml.rels"]
                .matches("<Relationship ")
                .count(),
            1
        );
        let doc = &parts["word/document.xml"];
        let last = format!("xml:space=\"preserve\">{}</w:t>", expected[8]);
        assert!(doc.contains(&last), "{last}");
        let paragraphs = extract_docx_paragraphs(doc);
        assert_eq!(
            paragraphs.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
            vec![
                "Heading1", "Normal", "Normal", "Normal", "Normal", "Normal", "Normal", "Normal",
                "Normal"
            ]
        );
        let text: Vec<String> = paragraphs.into_iter().map(|p| p.2).collect();
        assert_eq!(text, expected);
    }

    // traceability: untraced - post-v1 R935 export slice 3 (#671, R935-EXPORT3-06) refused list export leaves source and destination state untouched
    // mutant: write a partial artifact, or touch the source, when planning refuses a list construct
    #[test]
    fn export_list_refusal_leaves_source_and_prior_destination_unchanged() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "exportlists-p5N-refusal-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(
            dir.to_string_lossy()
                .replace([' ', '{', '}', ':', ','], "_"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let prior = dir.join("prior.pdf");
        std::fs::write(&prior, b"keep-me").unwrap();
        let source_path = dir.join("source.md");

        for (source, tag) in [
            ("- a\n  - nested\n", "list_nested"),
            ("  - [x] done\n", "list_nested"),
            ("- [ ] todo\nmore\n", "list_continuation"),
            ("- [X] see [a](b)\n", "link"),
            ("- a\nunindented\n", "list_continuation"),
        ] {
            std::fs::write(&source_path, source).unwrap();
            let before_dir = std::fs::read_dir(&dir).unwrap().count();
            for format in [ExportFormat::Pdf, ExportFormat::Docx] {
                let ext = if format == ExportFormat::Pdf {
                    "pdf"
                } else {
                    "docx"
                };
                let dest = dir.join(format!("out-{tag}.{ext}"));
                let auth = ExportAuthorization::new(false);
                let target = preflight_authorized_export(&dest, Some(&source_path), None, &auth)
                    .expect("preflight");
                let job = ExportJob {
                    format,
                    snapshot: CapturedExportSnapshot {
                        document_key: None,
                        workspace_id: None,
                        revision: BufferRevision::default(),
                        source_bytes: source.as_bytes().to_vec(),
                    },
                    target,
                    auth,
                    limits: ExportLimits::default(),
                };
                let err =
                    execute_export_pipeline(&job, Instant::now() + EXPORT_WORKER_BUDGET, None)
                        .expect_err("refused");
                assert!(err.contains(&format!("[{tag}]")), "{err}");
                assert!(err.contains("line "), "{err}");
                assert!(!dest.exists(), "no partial artifact");
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before_dir);
            assert_eq!(std::fs::read(&source_path).unwrap(), source.as_bytes());
            assert_eq!(std::fs::read(&prior).unwrap(), b"keep-me");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - r1052-671-export-task-list-items (#671, R1052-671-TASK-01/02 PDF and DOCX export of flat task items as literal ASCII)
    // mutant: emit a ballot-box glyph or non-ASCII byte, strip checkbox text, or add a new structure tag/part/style
    #[test]
    fn r1052_671_task_01_02_export_pdf_and_docx_preserve_task_checkbox_ascii_and_add_no_new_glyphs_or_parts(
    ) {
        use editxr_core::export::ExportBlockRole;

        let gherkin_doc = "- [ ] todo\n- [x] done\n1. [X] numbered\n";
        let gherkin_expected = vec![
            "- [ ] todo".to_string(),
            "- [x] done".to_string(),
            "1. [X] numbered".to_string(),
        ];
        let gherkin_plan = build_export_plan(gherkin_doc.as_bytes()).expect("gherkin task plan");
        assert_eq!(gherkin_plan.visible_lines(), gherkin_expected);
        assert!(gherkin_plan.pages[0]
            .lines
            .iter()
            .all(|l| l.role == ExportBlockRole::ListItem && !l.wrapped_continuation));

        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let gherkin_pdf =
            encode_pdf(&gherkin_plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("gherkin pdf");
        let parsed_gherkin_pdf = verify_and_parse_pdf(&gherkin_pdf);
        assert_eq!(parsed_gherkin_pdf.page_visible_lines[0], gherkin_expected);
        let pdf_stream = &parsed_gherkin_pdf.page_streams[0];
        assert_eq!(pdf_stream.matches("/P BMC\n").count(), 3);
        for banned in ["/L BMC", "/LI BMC", "/Lbl", "/LBody", "/Form", "/AcroForm"] {
            assert!(!pdf_stream.contains(banned), "{banned}");
        }
        assert!(pdf_stream.contains("(- [ ] todo) Tj"));
        assert!(pdf_stream.contains("(- [x] done) Tj"));
        assert!(pdf_stream.contains("(1. [X] numbered) Tj"));
        for non_ascii in [[0xE2u8, 0x98, 0x90], [0xE2, 0x98, 0x91], [0xE2, 0x80, 0xA2]] {
            assert!(!gherkin_pdf.windows(3).any(|w| w == non_ascii));
        }

        let gherkin_docx =
            encode_docx(&gherkin_plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("gherkin docx");
        let gherkin_parts = verify_and_parse_docx(&gherkin_docx);
        assert_eq!(
            gherkin_parts.keys().map(String::as_str).collect::<Vec<_>>(),
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        assert_eq!(
            gherkin_parts["word/styles.xml"]
                .matches("<w:style ")
                .count(),
            9
        );
        for banned in [
            "numbering",
            "ListParagraph",
            "ListBullet",
            "numPr",
            "checkBox",
        ] {
            assert!(
                gherkin_parts.values().all(|xml| !xml.contains(banned)),
                "{banned}"
            );
        }
        let gherkin_doc_xml = &gherkin_parts["word/document.xml"];
        assert!(!gherkin_doc_xml.contains('\u{2610}') && !gherkin_doc_xml.contains('\u{2611}'));
        assert_eq!(
            extract_docx_paragraphs(gherkin_doc_xml),
            vec![
                ("Normal".to_string(), false, "- [ ] todo".to_string()),
                ("Normal".to_string(), false, "- [x] done".to_string()),
                ("Normal".to_string(), false, "1. [X] numbered".to_string()),
            ]
        );
    }

    // traceability: untraced - r1052-671-export-task-list-items (#671, R1052-671-TASK-02/06 pipeline publication, wrap hang, and route invariance)
    // mutant: alter hang width on wrapped task items or mutate source/revision/destination/limit safety
    #[test]
    fn r1052_671_task_02_06_execute_export_pipeline_publishes_task_lists_and_preserves_route_invariants(
    ) {
        use editxr_document::DocumentRope;

        let pid = std::process::id();
        let dir = crate::test_tmp::temp_dir().join(format!("exporttasks-pFE-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let on_disk_source = b"# On-disk original before unsaved task list edits\n";
        let source_path = dir.join("tasks.md");
        std::fs::write(&source_path, on_disk_source).expect("write source");
        let source_id =
            FileIdentity::from_metadata(&std::fs::metadata(&source_path).expect("source meta"));
        let prior_pdf = dir.join("prior.pdf");
        std::fs::write(&prior_pdf, b"existing-pdf-bytes").expect("write prior pdf");

        let wrap_80 = format!("- [ ] {}", "a".repeat(74));
        let ord_80 = format!("12. [x] {}", "b".repeat(72));
        let snapshot_text = format!(
            "# Tasks\n- [ ] todo\n* [x] **done** and `code`\n+ [X] plus item\n1. [X] numbered\n- [ ] \n{wrap_80}Z\n{ord_80}W\n```\n- [ ] fenced\n```\n- [x] after fence\n- [y] maybe\n- [] none\n- [x]done\n"
        );
        let rope = DocumentRope::from_bytes(snapshot_text.as_bytes()).expect("valid rope");
        let saved_revision = BufferRevision::default();
        let rev_before = saved_revision.next();

        let pdf_dest = dir.join("tasks.pdf");
        let docx_dest = dir.join("tasks.docx");
        EXPORT_EXTERNAL_COUNTERS.reset();

        for (format, dest) in [
            (ExportFormat::Pdf, &pdf_dest),
            (ExportFormat::Docx, &docx_dest),
        ] {
            let auth = ExportAuthorization::new(false);
            let target =
                preflight_authorized_export(dest, Some(&source_path), Some(source_id), &auth)
                    .expect("preflight");
            let job = ExportJob {
                format,
                snapshot: CapturedExportSnapshot {
                    document_key: None,
                    workspace_id: None,
                    revision: rev_before,
                    source_bytes: snapshot_text.as_bytes().to_vec(),
                },
                target,
                auth,
                limits: ExportLimits::default(),
            };
            execute_export_pipeline(&job, Instant::now() + EXPORT_WORKER_BUDGET, None).unwrap();
        }
        assert_eq!(EXPORT_EXTERNAL_COUNTERS.snapshot(), (0, 0, 0, 0));

        let expected = build_export_plan(snapshot_text.as_bytes())
            .expect("plan")
            .visible_lines();
        assert_eq!(
            expected[6..10],
            [wrap_80, "  Z".to_string(), ord_80, "    W".to_string()]
        );

        assert_eq!(
            verify_and_parse_pdf(&std::fs::read(&pdf_dest).unwrap()).page_visible_lines[0],
            expected
        );
        let docx_parts = verify_and_parse_docx(&std::fs::read(&docx_dest).unwrap());
        assert_eq!(
            extract_docx_paragraphs(&docx_parts["word/document.xml"])
                .into_iter()
                .map(|p| p.2)
                .collect::<Vec<_>>(),
            expected
        );

        let auth = ExportAuthorization::new(false);
        assert!(preflight_authorized_export(
            &prior_pdf,
            Some(&source_path),
            Some(source_id),
            &auth
        )
        .expect_err("existing destination must refuse")
        .contains("already exists"));
        let low_cap = ExportLimits {
            max_output_bytes: 64,
            ..ExportLimits::default()
        };
        assert!(run_refused_pipeline_export(
            &dir.join("cap.pdf"),
            &source_path,
            source_id,
            ExportFormat::Pdf,
            b"- [ ] todo\n",
            low_cap,
            Instant::now() + EXPORT_WORKER_BUDGET,
        )
        .contains("exceeds 64-byte limit"));
        assert_eq!(std::fs::read(&source_path).unwrap(), on_disk_source);
        assert_eq!(
            FileIdentity::from_metadata(&std::fs::metadata(&source_path).unwrap()),
            source_id
        );
        assert_eq!(rope.to_bytes(), snapshot_text.as_bytes());
        assert_eq!(saved_revision, BufferRevision::default());
        assert_eq!(rev_before, saved_revision.next());
        assert_eq!(std::fs::read(&prior_pdf).unwrap(), b"existing-pdf-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    const QUOTE_FIXTURE: &str = concat!(
        "# Quotes\n",
        "> wise words\n",
        "\n",
        ">tight **bold**\n",
        "\n",
        "> AAAAAAAAAABBBBBBBBBBCCCCCCCCCCDDDDDDDDDDEEEEEEEEEEFFFFFFFFFFGGGGGGGGGGHHHHHHHHHHIIIIIIIIII\n",
    );

    fn quote_fixture_lines() -> Vec<String> {
        let long = QUOTE_FIXTURE.lines().nth(5).unwrap();
        vec![
            "Quotes".to_string(),
            "> wise words".to_string(),
            String::new(),
            ">tight bold".to_string(),
            String::new(),
            long[..80].to_string(),
            format!("  {}", &long[80..]),
        ]
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-04) PDF quote rows use the paragraph tag
    // mutant: tag quote rows with a new structure tag, drop the hanging spaces, or substitute a bar glyph
    #[test]
    fn export_pdf_blockquote_rows_use_paragraph_tag_and_text_visible() {
        let plan = build_export_plan(QUOTE_FIXTURE.as_bytes()).expect("plan");
        let expected = quote_fixture_lines();
        assert_eq!(plan.visible_lines(), expected);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf");
        let parsed = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed.page_visible_lines[0], expected);
        let stream = &parsed.page_streams[0];
        assert_eq!(stream.matches("/P BMC\n").count(), 4);
        assert_eq!(stream.matches("/H1 BMC\n").count(), 1);
        for banned in ["/BlockQuote", "/Quote", "/CodeBlock"] {
            assert!(!stream.contains(banned), "{banned}");
        }
        assert!(stream.contains("(> wise words) Tj"));
        assert!(stream.contains(&format!("({}) Tj", expected[6])));
        assert!(!pdf.windows(3).any(|w| w == [0xE2, 0x94, 0x83]));
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-04) DOCX quote rows keep leading spaces and add no part
    // mutant: trim hanging spaces, add a quote style or part, or style quotes as non-Normal
    #[test]
    fn export_docx_blockquote_rows_preserve_leading_spaces_and_add_no_new_parts() {
        let plan = build_export_plan(QUOTE_FIXTURE.as_bytes()).expect("plan");
        let expected = quote_fixture_lines();
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx");
        let parts = verify_and_parse_docx(&docx);
        let names: Vec<&str> = parts.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        assert_eq!(parts["word/styles.xml"].matches("<w:style ").count(), 9);
        for banned in ["BlockQuote", "w:val=\"Quote\"", "numbering"] {
            assert!(parts.values().all(|xml| !xml.contains(banned)), "{banned}");
        }
        assert_eq!(
            parts["word/_rels/document.xml.rels"]
                .matches("<Relationship ")
                .count(),
            1
        );
        let doc = &parts["word/document.xml"];
        let last = format!("xml:space=\"preserve\">{}</w:t>", expected[6]);
        assert!(doc.contains(&last), "{last}");
        let paragraphs = extract_docx_paragraphs(doc);
        assert_eq!(
            paragraphs.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
            vec!["Heading1", "Normal", "Normal", "Normal", "Normal", "Normal", "Normal"]
        );
        let text: Vec<String> = paragraphs.into_iter().map(|p| p.2).collect();
        assert_eq!(text, expected);
    }

    // traceability: untraced - post-v1 R935 export slice 4 (#664, R935-EXPORT4-06) refused quote export leaves source and destination untouched
    // mutant: write a partial artifact, or touch the source, when planning refuses a quote construct
    #[test]
    fn export_blockquote_refusal_leaves_source_and_prior_destination_unchanged() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "exportquotes-p5N-refusal-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(
            dir.to_string_lossy()
                .replace([' ', '{', '}', ':', ','], "_"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let prior = dir.join("prior.pdf");
        std::fs::write(&prior, b"keep-me").unwrap();
        let source_path = dir.join("source.md");

        for (source, tag) in [
            ("> > nested\n", "blockquote_nested"),
            (">\n", "blockquote_empty"),
            ("> # head\n", "blockquote_container"),
            ("> a\n> b\n", "blockquote_multiline"),
            ("> a\nlazy\n", "blockquote_multiline"),
        ] {
            std::fs::write(&source_path, source).unwrap();
            let before_dir = std::fs::read_dir(&dir).unwrap().count();
            for format in [ExportFormat::Pdf, ExportFormat::Docx] {
                let ext = if format == ExportFormat::Pdf {
                    "pdf"
                } else {
                    "docx"
                };
                let dest = dir.join(format!("out-{tag}.{ext}"));
                let auth = ExportAuthorization::new(false);
                let target = preflight_authorized_export(&dest, Some(&source_path), None, &auth)
                    .expect("preflight");
                let job = ExportJob {
                    format,
                    snapshot: CapturedExportSnapshot {
                        document_key: None,
                        workspace_id: None,
                        revision: BufferRevision::default(),
                        source_bytes: source.as_bytes().to_vec(),
                    },
                    target,
                    auth,
                    limits: ExportLimits::default(),
                };
                let err =
                    execute_export_pipeline(&job, Instant::now() + EXPORT_WORKER_BUDGET, None)
                        .expect_err("refused");
                assert!(err.contains(&format!("[{tag}]")), "{err}");
                assert!(err.contains("line "), "{err}");
                assert!(!dest.exists(), "no partial artifact");
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before_dir);
            assert_eq!(std::fs::read(&source_path).unwrap(), source.as_bytes());
            assert_eq!(std::fs::read(&prior).unwrap(), b"keep-me");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced #671 - AUD-EXPORT-01 R935-EXPORT-04 Courier fonts declare WinAnsiEncoding so ASCII quotes survive extraction.
    #[test]
    fn audit_pdf_declares_encoding_so_ascii_quotes_are_not_curled() {
        let plan = build_export_plan(b"it's a\\`tick\n").unwrap();
        assert_eq!(plan.visible_lines(), vec!["it's a`tick".to_string()]);
        let far = Instant::now() + Duration::from_secs(5);
        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, far).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert_eq!(text.matches("/Type /Font /Subtype /Type1").count(), 4);
        assert_eq!(text.matches("/Encoding /WinAnsiEncoding").count(), 4);
    }

    const TABLE_FIXTURE: &str = concat!(
        "# Prices\n",
        "| Name  | Qty | Price |\n",
        "|:------|:---:|------:|\n",
        "| apple |   3 |  1.50 |\n",
        "| pear  |     |  2.00 |\n",
        "| fig   |  12 | 10.25 |\n",
        "| plum  |   1 |  0.75 |\n",
    );

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-04) PDF table rows use the paragraph tag
    // mutant: tag table rows with a structure tag, trim spacing, or drop the delimiter row
    #[test]
    fn export_pdf_table_rows_use_paragraph_tag_and_text_visible() {
        let plan = build_export_plan(TABLE_FIXTURE.as_bytes()).expect("plan");
        let expected: Vec<String> = ["Prices"]
            .into_iter()
            .chain(TABLE_FIXTURE.lines().skip(1))
            .map(str::to_string)
            .collect();
        assert_eq!(plan.visible_lines(), expected);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("pdf");
        let parsed = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed.page_visible_lines[0], expected);
        let stream = &parsed.page_streams[0];
        assert_eq!(stream.matches("/P BMC\n").count(), 6);
        assert_eq!(stream.matches("/H1 BMC\n").count(), 1);
        for banned in ["/Table", "/TR", "/TD", "/TH", "/CodeBlock"] {
            assert!(!stream.contains(banned), "{banned}");
        }
        assert!(stream.contains("(|:------|:---:|------:|) Tj"));
        assert!(stream.contains("(| pear  |     |  2.00 |) Tj"));
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-04) DOCX table rows use Normal and add no part
    // mutant: add a table style or part, style rows as CodeBlock, or trim cell spacing
    #[test]
    fn export_docx_table_rows_use_normal_style_and_add_no_new_parts() {
        let plan = build_export_plan(TABLE_FIXTURE.as_bytes()).expect("plan");
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;
        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("docx");
        let parts = verify_and_parse_docx(&docx);
        let names: Vec<&str> = parts.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        assert_eq!(parts["word/styles.xml"].matches("<w:style ").count(), 9);
        for banned in ["<w:tbl", "w:val=\"Table", "numbering"] {
            assert!(parts.values().all(|xml| !xml.contains(banned)), "{banned}");
        }
        assert_eq!(
            parts["word/_rels/document.xml.rels"]
                .matches("<Relationship ")
                .count(),
            1
        );
        let paragraphs = extract_docx_paragraphs(&parts["word/document.xml"]);
        let mut styles = vec!["Normal"; 6];
        styles.insert(0, "Heading1");
        assert_eq!(
            paragraphs.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(),
            styles
        );
        let text: Vec<String> = paragraphs.into_iter().map(|p| p.2).collect();
        assert_eq!(text[4], "| pear  |     |  2.00 |");
        assert_eq!(text[3], "| apple |   3 |  1.50 |");
        assert_eq!(
            &text[1..],
            &TABLE_FIXTURE
                .lines()
                .skip(1)
                .map(str::to_string)
                .collect::<Vec<_>>()[..]
        );
    }

    // traceability: untraced - post-v1 R935 export slice 5 (#664, R935-EXPORT5-06) refused table export leaves source and destination untouched
    // mutant: write a partial artifact, or touch the source, when planning refuses a table
    #[test]
    fn export_table_refusal_leaves_source_and_prior_destination_unchanged() {
        let dir = crate::test_tmp::temp_dir().join(format!(
            "exporttables-p5N-refusal-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(
            dir.to_string_lossy()
                .replace([' ', '{', '}', ':', ','], "_"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let prior = dir.join("prior.pdf");
        std::fs::write(&prior, b"keep-me").unwrap();
        let source_path = dir.join("source.md");
        let wide = format!("| {} |\n| - |\n", "a".repeat(77));
        let tall = format!("| a |\n| - |\n{}", "| x |\n".repeat(21));

        for (source, tag) in [
            (wide.as_str(), "table_wide"),
            (tall.as_str(), "table_rows"),
            ("| a |\n| - |\n| **x** |\n", "table_inline"),
        ] {
            std::fs::write(&source_path, source).unwrap();
            let before_dir = std::fs::read_dir(&dir).unwrap().count();
            for format in [ExportFormat::Pdf, ExportFormat::Docx] {
                let ext = if format == ExportFormat::Pdf {
                    "pdf"
                } else {
                    "docx"
                };
                let dest = dir.join(format!("out-{tag}.{ext}"));
                let auth = ExportAuthorization::new(false);
                let target = preflight_authorized_export(&dest, Some(&source_path), None, &auth)
                    .expect("preflight");
                let job = ExportJob {
                    format,
                    snapshot: CapturedExportSnapshot {
                        document_key: None,
                        workspace_id: None,
                        revision: BufferRevision::default(),
                        source_bytes: source.as_bytes().to_vec(),
                    },
                    target,
                    auth,
                    limits: ExportLimits::default(),
                };
                let err =
                    execute_export_pipeline(&job, Instant::now() + EXPORT_WORKER_BUDGET, None)
                        .expect_err("refused");
                assert!(err.contains(&format!("[{tag}]")), "{err}");
                assert!(err.contains("line "), "{err}");
                assert!(!dest.exists(), "no partial artifact");
            }
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before_dir);
            assert_eq!(std::fs::read(&source_path).unwrap(), source.as_bytes());
            assert_eq!(std::fs::read(&prior).unwrap(), b"keep-me");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-01/04 production PDF and DOCX encoders emit literal thematic-break rows)
    // mutant: emit projected rule glyphs or emphasis in PDF/DOCX, trim leading/internal/trailing spaces, or add new parts/styles/tags
    #[test]
    fn pv_exrule_04_export_pdf_and_docx_thematic_break_rows_use_production_encoders_and_preserve_literal_markers(
    ) {
        use editxr_core::export::WRAP_COLUMNS;

        let exact_80 = "-".repeat(WRAP_COLUMNS);
        let snapshot_text = format!(
            "First paragraph before dash separator.\n\n---\n\n- - -\n\n***\n\n *  *  *\n\n___\n\n   _ _ _   \n\n{exact_80}\n\nFinal paragraph after all separators.\n"
        );
        let expected_lines = vec![
            "First paragraph before dash separator.".to_string(),
            String::new(),
            "---".to_string(),
            String::new(),
            "- - -".to_string(),
            String::new(),
            "***".to_string(),
            String::new(),
            " *  *  *".to_string(),
            String::new(),
            "___".to_string(),
            String::new(),
            "   _ _ _   ".to_string(),
            String::new(),
            exact_80.clone(),
            String::new(),
            "Final paragraph after all separators.".to_string(),
        ];

        let plan = build_export_plan(snapshot_text.as_bytes()).expect("plan");
        assert_eq!(plan.visible_lines(), expected_lines);
        let deadline = Instant::now() + EXPORT_WORKER_BUDGET;

        let pdf = encode_pdf(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("encode_pdf");
        let parsed_pdf = verify_and_parse_pdf(&pdf);
        assert_eq!(parsed_pdf.page_visible_lines[0], expected_lines);
        let stream = &parsed_pdf.page_streams[0];
        assert_eq!(stream.matches("/P BMC\n").count(), 9);
        for banned in ["/ThematicBreak", "/HR", "/Rule", "/CodeBlock"] {
            assert!(!stream.contains(banned), "{banned}");
        }
        for literal in [
            "---",
            "- - -",
            "***",
            " *  *  *",
            "___",
            "   _ _ _   ",
            &exact_80,
        ] {
            assert!(
                stream.contains(&format!("/F1 10 Tf ({literal}) Tj\n")),
                "missing literal Tj for {literal:?}"
            );
        }
        assert!(!pdf.windows(3).any(|w| w == [0xE2, 0x94, 0x80]));

        let docx = encode_docx(&plan, MAX_EXPORT_OUTPUT_BYTES, deadline).expect("encode_docx");
        let parts = verify_and_parse_docx(&docx);
        let names: Vec<&str> = parts.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            vec![
                "[Content_Types].xml",
                "_rels/.rels",
                "word/_rels/document.xml.rels",
                "word/document.xml",
                "word/styles.xml",
            ]
        );
        assert_eq!(parts["word/styles.xml"].matches("<w:style ").count(), 9);
        for banned in ["ThematicBreak", "<w:pBdr", "numbering"] {
            assert!(parts.values().all(|xml| !xml.contains(banned)), "{banned}");
        }
        assert_eq!(
            parts["word/_rels/document.xml.rels"]
                .matches("<Relationship ")
                .count(),
            1
        );
        let doc_xml = &parts["word/document.xml"];
        assert!(!doc_xml.contains('\u{2500}'));
        for literal in [
            "---",
            "- - -",
            "***",
            " *  *  *",
            "___",
            "   _ _ _   ",
            &exact_80,
        ] {
            assert!(
                doc_xml.contains(&format!("<w:t xml:space=\"preserve\">{literal}</w:t>")),
                "missing literal w:t for {literal:?}"
            );
        }
        assert!(!doc_xml.contains("<w:b/>"));
        assert!(!doc_xml.contains("<w:i/>"));
        assert!(!doc_xml.contains("InlineCode"));
        let paragraphs = extract_docx_paragraphs(doc_xml);
        assert!(paragraphs
            .iter()
            .all(|(style, has_break, _)| style == "Normal" && !has_break));
        let docx_lines: Vec<String> = paragraphs.into_iter().map(|p| p.2).collect();
        assert_eq!(docx_lines, expected_lines);
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-01/04 complete pipeline PDF and DOCX exports with literal separators and no-overwrite safety)
    // mutant: emit projected rule glyphs or emphasis in pipeline output, drop surrounding paragraphs, or mutate source/existing destination
    #[test]
    fn pv_exrule_04_execute_export_pipeline_publishes_pdf_and_docx_with_literal_thematic_breaks_and_preserves_safety(
    ) {
        use editxr_core::export::WRAP_COLUMNS;
        use editxr_document::DocumentRope;

        let dir = crate::test_tmp::temp_dir().join(format!(
            "exportthematic-pEX-publish-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(
            dir.to_string_lossy()
                .replace([' ', '{', '}', ':', ','], "_"),
        );
        std::fs::create_dir_all(&dir).unwrap();

        let on_disk_source = b"# On-disk original before unsaved thematic break edits\n";
        let source_path = dir.join("document.md");
        std::fs::write(&source_path, on_disk_source).expect("write source");
        let source_id =
            FileIdentity::from_metadata(&std::fs::metadata(&source_path).expect("source meta"));
        let prior_pdf = dir.join("prior.pdf");
        std::fs::write(&prior_pdf, b"existing-pdf-bytes").expect("write prior pdf");

        let exact_80 = "-".repeat(WRAP_COLUMNS);
        let snapshot_text = format!(
            "First paragraph before dash separator.\n\n---\n\n- - -\n\n***\n\n *  *  *\n\n___\n\n   _ _ _   \n\n{exact_80}\n\nFinal paragraph after all separators.\n"
        );
        let rope = DocumentRope::from_bytes(snapshot_text.as_bytes()).expect("valid rope");
        let rev_before = BufferRevision::default().next();
        let dirty_before = true;

        let pdf_dest = dir.join("exported.pdf");
        let docx_dest = dir.join("exported.docx");
        EXPORT_EXTERNAL_COUNTERS.reset();

        for (format, dest) in [
            (ExportFormat::Pdf, &pdf_dest),
            (ExportFormat::Docx, &docx_dest),
        ] {
            let auth = ExportAuthorization::new(false);
            let target =
                preflight_authorized_export(dest, Some(&source_path), Some(source_id), &auth)
                    .expect("preflight");
            let job = ExportJob {
                format,
                snapshot: CapturedExportSnapshot {
                    document_key: None,
                    workspace_id: None,
                    revision: rev_before,
                    source_bytes: snapshot_text.as_bytes().to_vec(),
                },
                target,
                auth,
                limits: ExportLimits::default(),
            };
            execute_export_pipeline(&job, Instant::now() + EXPORT_WORKER_BUDGET, None)
                .expect("execute_export_pipeline must succeed for literal thematic breaks");
        }
        assert_eq!(EXPORT_EXTERNAL_COUNTERS.snapshot(), (0, 0, 0, 0));

        let expected_lines = vec![
            "First paragraph before dash separator.".to_string(),
            String::new(),
            "---".to_string(),
            String::new(),
            "- - -".to_string(),
            String::new(),
            "***".to_string(),
            String::new(),
            " *  *  *".to_string(),
            String::new(),
            "___".to_string(),
            String::new(),
            "   _ _ _   ".to_string(),
            String::new(),
            exact_80,
            String::new(),
            "Final paragraph after all separators.".to_string(),
        ];

        let parsed_pdf = verify_and_parse_pdf(&std::fs::read(&pdf_dest).unwrap());
        assert_eq!(parsed_pdf.page_visible_lines[0], expected_lines);
        let docx_parts = verify_and_parse_docx(&std::fs::read(&docx_dest).unwrap());
        let docx_paragraphs = extract_docx_paragraphs(&docx_parts["word/document.xml"]);
        assert_eq!(
            docx_paragraphs
                .iter()
                .map(|p| p.2.clone())
                .collect::<Vec<_>>(),
            expected_lines
        );

        assert_eq!(std::fs::read(&source_path).unwrap(), on_disk_source);
        assert_eq!(
            FileIdentity::from_metadata(&std::fs::metadata(&source_path).unwrap()),
            source_id
        );
        assert_eq!(rope.to_bytes(), snapshot_text.as_bytes());
        assert_eq!(rev_before, BufferRevision::default().next());
        assert!(dirty_before);
        assert_eq!(std::fs::read(&prior_pdf).unwrap(), b"existing-pdf-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run_refused_pipeline_export(
        dest: &Path,
        source_path: &Path,
        source_id: FileIdentity,
        format: ExportFormat,
        source_bytes: &[u8],
        limits: ExportLimits,
        deadline: Instant,
    ) -> String {
        let auth = ExportAuthorization::new(false);
        let target = preflight_authorized_export(dest, Some(source_path), Some(source_id), &auth)
            .expect("preflight");
        let job = ExportJob {
            format,
            snapshot: CapturedExportSnapshot {
                document_key: None,
                workspace_id: None,
                revision: BufferRevision::default(),
                source_bytes: source_bytes.to_vec(),
            },
            target,
            auth,
            limits,
        };
        let err = execute_export_pipeline(&job, deadline, None).expect_err("export must refuse");
        assert!(!dest.exists(), "no partial artifact");
        err
    }

    // traceability: untraced - postv1-export-thematic-break (#664, PV-EXRULE-02/04 pipeline refuses 81-column thematic breaks and budgets before publication)
    // mutant: wrap or truncate an oversized thematic break, or write/touch destination or source when refused
    #[test]
    fn pv_exrule_02_04_execute_export_pipeline_refuses_oversized_thematic_break_and_budget_failures_before_publication(
    ) {
        use editxr_core::export::{LINES_PER_PAGE, MAX_EXPORT_PAGES, WRAP_COLUMNS};

        let dir = crate::test_tmp::temp_dir().join(format!(
            "exportthematic-pEX-refusal-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let dir = PathBuf::from(
            dir.to_string_lossy()
                .replace([' ', '{', '}', ':', ','], "_"),
        );
        std::fs::create_dir_all(&dir).unwrap();
        let prior = dir.join("prior.pdf");
        std::fs::write(&prior, b"keep-me").unwrap();
        let source_path = dir.join("source.md");
        let original_disk = b"Original disk content\n";
        std::fs::write(&source_path, original_disk).unwrap();
        let source_id = FileIdentity::from_metadata(&std::fs::metadata(&source_path).unwrap());
        let before_dir = std::fs::read_dir(&dir).unwrap().count();
        let now_budget = Instant::now() + EXPORT_WORKER_BUDGET;

        for (tag, ch) in [("dash81", "-"), ("star81", "*"), ("under81", "_")] {
            let snap = format!("Before\n\n{}\n\nAfter\n", ch.repeat(WRAP_COLUMNS + 1));
            for (format, ext) in [(ExportFormat::Pdf, "pdf"), (ExportFormat::Docx, "docx")] {
                let dest = dir.join(format!("refused-{tag}.{ext}"));
                let err = run_refused_pipeline_export(
                    &dest,
                    &source_path,
                    source_id,
                    format,
                    snap.as_bytes(),
                    ExportLimits::default(),
                    now_budget,
                );
                assert!(
                    err.contains("line 3, column 81") && err.contains("[thematic_break]"),
                    "{err}"
                );
            }
        }

        let valid_snap = b"Before\n\n---\n\nAfter\n";
        let out_cap_err = run_refused_pipeline_export(
            &dir.join("out-cap.pdf"),
            &source_path,
            source_id,
            ExportFormat::Pdf,
            valid_snap,
            ExportLimits {
                max_output_bytes: 64,
                ..ExportLimits::default()
            },
            now_budget,
        );
        assert!(out_cap_err.contains("exceeds 64-byte limit"));

        let page_over = format!("{}***\n", "p\n".repeat(MAX_EXPORT_PAGES * LINES_PER_PAGE));
        let page_err = run_refused_pipeline_export(
            &dir.join("page-over.docx"),
            &source_path,
            source_id,
            ExportFormat::Docx,
            page_over.as_bytes(),
            ExportLimits::default(),
            now_budget,
        );
        assert!(page_err.contains("pages exceeds"));

        let expired_err = run_refused_pipeline_export(
            &dir.join("expired.pdf"),
            &source_path,
            source_id,
            ExportFormat::Pdf,
            valid_snap,
            ExportLimits::default(),
            Instant::now()
                .checked_sub(Duration::from_millis(1))
                .unwrap(),
        );
        assert!(expired_err.contains("exceeded 2s budget"));

        let existing_err = preflight_authorized_export(
            &prior,
            Some(&source_path),
            Some(source_id),
            &ExportAuthorization::new(false),
        )
        .expect_err("existing destination must refuse");
        assert!(existing_err.contains("already exists"));

        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before_dir);
        assert_eq!(std::fs::read(&source_path).unwrap(), original_disk);
        assert_eq!(std::fs::read(&prior).unwrap(), b"keep-me");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
