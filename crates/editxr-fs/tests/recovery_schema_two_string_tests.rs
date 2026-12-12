//! #253 RSS: strict JSON string-value validation and single-pass decoding for schema-2 recovery
//! envelopes while preserving schema-1 literal raw strings and flat envelope grammar. Public file
//! API only; private unique fixture directories under the process temp dir; no live recovery roots.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_fs::recovery::{checksum, hex_encode_32, sha256};
use editxr_fs::{
    read_recovery_envelope, write_recovery_envelope, RecoveryEnvelopeHeader, RecoveryError,
    CURRENT_SCHEMA_VERSION, HEADER_REGION_SIZE, RECOVERY_MAGIC,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A private fixture directory removed when dropped. Every test creates and owns its own paths.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "rss-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("neighbor"), b"neighbor bytes must stay unchanged").unwrap();
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn entries(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect()
}

fn encode_platform_path(path: &str) -> (&'static str, String) {
    use std::fmt::Write as _;
    let mut hex = String::new();
    #[cfg(unix)]
    {
        for byte in path.as_bytes() {
            let _ = write!(hex, "{byte:02x}");
        }
        ("unix", hex)
    }
    #[cfg(windows)]
    {
        for unit in path.encode_utf16() {
            let _ = write!(hex, "{unit:04x}");
        }
        ("windows", hex)
    }
}

fn write_raw_envelope(
    path: &Path,
    schema_version: u32,
    json_bytes: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let mut file = fs::File::create(path).unwrap();
    file.write_all(RECOVERY_MAGIC).unwrap();
    file.write_all(&schema_version.to_le_bytes()).unwrap();
    let json_len = u32::try_from(json_bytes.len()).expect("json length fits u32");
    file.write_all(&json_len.to_le_bytes()).unwrap();
    file.write_all(json_bytes).unwrap();
    let padding_len = HEADER_REGION_SIZE - (8 + 4 + 4 + json_bytes.len());
    file.write_all(&vec![0u8; padding_len]).unwrap();
    file.write_all(payload).unwrap();
    file.flush().unwrap();
    drop(file);
    fs::read(path).unwrap()
}

#[derive(Clone)]
struct SchemaTwoSpec {
    session_id: String,
    editor_version: String,
    path_platform: String,
    path_hex: String,
    base_disk_sha256_json: String,
    payload_checksum: String,
    extra_fields: String,
    payload_len: usize,
}

impl SchemaTwoSpec {
    fn valid(path: &str, payload: &[u8], base_bytes: &[u8]) -> Self {
        let (platform, path_hex) = encode_platform_path(path);
        let valid_sha = hex_encode_32(&sha256(base_bytes));
        Self {
            session_id: "sess".into(),
            editor_version: "0.1.0".into(),
            path_platform: platform.into(),
            path_hex,
            base_disk_sha256_json: format!("\"{valid_sha}\""),
            payload_checksum: format!("{:016x}", checksum(payload)),
            extra_fields: String::new(),
            payload_len: payload.len(),
        }
    }

    fn to_json(&self) -> String {
        let extra = if self.extra_fields.is_empty() {
            String::new()
        } else {
            format!(",{}", self.extra_fields)
        };
        format!(
            "{{\"session_id\":\"{}\",\"editor_version\":\"{}\",\
             \"schema_version\":2,\"path_platform\":\"{}\",\"path_hex\":\"{}\",\
             \"buffer_revision\":5,\"saved_revision\":2,\"base_disk_len\":10,\
             \"base_disk_modified_secs\":1700000000,\"base_disk_checksum\":null,\
             \"base_disk_sha256\":{},\"payload_bytes\":{},\"payload_checksum\":\"{}\",\
             \"timestamp_ms\":1700000000000{extra}}}",
            self.session_id,
            self.editor_version,
            self.path_platform,
            self.path_hex,
            self.base_disk_sha256_json,
            self.payload_len,
            self.payload_checksum
        )
    }
}

const INVALID_SCHEMA_TWO_STRINGS: &[(&str, &str)] = &[
    ("unknown escape \\q", r"bad\q"),
    ("unknown escape \\a", r"bad\a"),
    ("unknown escape \\'", r"bad\'"),
    ("unknown escape \\0", r"bad\0"),
    ("unknown escape \\x41", r"bad\x41"),
    ("unknown escape \\U", r"bad\U0001F600"),
    ("unknown escape multibyte", "bad\\é"),
    ("incomplete \\u", r"bad\u"),
    ("incomplete \\u1", r"bad\u1"),
    ("incomplete \\u12", r"bad\u12"),
    ("incomplete \\u123", r"bad\u123"),
    ("malformed hex \\u00x0", r"bad\u00x0"),
    ("malformed hex \\u00g0", r"bad\u00g0"),
    ("malformed hex \\u+041", r"bad\u+041"),
    ("malformed hex \\u-041", r"bad\u-041"),
    ("lone high surrogate min", r"bad\uD800"),
    ("lone high surrogate emoji", r"bad\ud83d"),
    ("lone high surrogate max", r"bad\udbff"),
    ("high surrogate then plain char", r"bad\ud83dx"),
    ("high surrogate then \\n", r"bad\ud83d\n"),
    ("high surrogate then escaped slash-u", r"bad\ud83d\\ude00"),
    ("high surrogate then uppercase \\U", r"bad\ud83d\Ude00"),
    ("high surrogate then BMP escape", r"bad\ud83d\u0041"),
    (
        "high surrogate then second high surrogate",
        r"bad\ud83d\ud83d",
    ),
    ("high surrogate then 0xdcff+1 (0xe000)", r"bad\ud83d\ue000"),
    ("high surrogate then truncated low", r"bad\ud83d\ude0"),
    ("lone low surrogate min", r"bad\uDC00"),
    ("lone low surrogate emoji", r"bad\ude00"),
    ("lone low surrogate max", r"bad\udfff"),
    ("reversed surrogate pair", r"bad\ude00\ud83d"),
    ("raw NUL 0x00", "raw\u{0000}ctrl"),
    ("raw SOH 0x01", "raw\u{0001}ctrl"),
    ("raw BS 0x08", "raw\u{0008}ctrl"),
    ("raw TAB 0x09", "raw\tctrl"),
    ("raw LF 0x0a", "raw\nctrl"),
    ("raw FF 0x0c", "raw\u{000c}ctrl"),
    ("raw CR 0x0d", "raw\rctrl"),
    ("raw US 0x1f boundary", "raw\u{001f}ctrl"),
    ("backslash then raw LF", "bad\\\n"),
    ("backslash then raw NUL", "bad\\\u{0000}"),
];

fn check_corrupt_case(
    tag: &str,
    label: &str,
    json: &str,
    payload: &[u8],
    accepted: &mut Vec<String>,
) {
    let scratch = Scratch::new(tag);
    let record = scratch.root.join("case.checkpoint");
    let bytes = write_raw_envelope(&record, CURRENT_SCHEMA_VERSION, json.as_bytes(), payload);
    let before = entries(&scratch.root);
    let result = read_recovery_envelope(&record);
    if !matches!(result, Err(RecoveryError::CorruptRecord(_))) {
        accepted.push(format!("{label} -> {result:?}"));
    }
    assert_eq!(
        fs::read(&record).unwrap(),
        bytes,
        "rejected record must stay byte-identical for {label}"
    );
    assert_eq!(
        entries(&scratch.root),
        before,
        "parent directory must stay untouched for {label}"
    );
}

fn build_other_field_corrupt_cases(
    base: &SchemaTwoSpec,
    valid_sha: &str,
) -> Vec<(&'static str, String)> {
    let mut bad_platform = base.clone();
    bad_platform.path_platform = format!(r"{}\q", base.path_platform);

    let mut bad_path_hex = base.clone();
    bad_path_hex.path_hex = format!("{}\u{0001}", base.path_hex);

    let mut bad_sha = base.clone();
    bad_sha.base_disk_sha256_json = format!("\"{}\\uD800\"", &valid_sha[..58]);

    let mut bad_checksum = base.clone();
    bad_checksum.payload_checksum = format!(r"{}\q", base.payload_checksum);

    vec![
        ("path_platform bad escape", bad_platform.to_json()),
        ("path_hex raw control", bad_path_hex.to_json()),
        ("base_disk_sha256 lone surrogate", bad_sha.to_json()),
        ("payload_checksum bad escape", bad_checksum.to_json()),
    ]
}

fn escape_first_ascii(text: &str) -> String {
    format!(r"\u{:04x}{}", text.as_bytes()[0], &text[1..])
}

// traceability: untraced - #253 RSS-02 schema-2 rejects invalid JSON escapes, raw controls and unpaired surrogates in recognized and extension strings without mutating bytes (EX-253).
#[test]
fn rss_01_schema_two_rejects_invalid_strings() {
    let payload = b"schema-2 payload\n";
    let base = SchemaTwoSpec::valid("/rss/doc.md", payload, b"base");
    let valid_sha = hex_encode_32(&sha256(b"base"));

    // Positive control: U+0020 space, U+007F DEL, and valid extension string are accepted.
    let mut control_spec = base.clone();
    control_spec.session_id = "space \u{007f} ok".into();
    control_spec.extra_fields = r#""extra":"valid \n\t\"\\\/\ud83d\ude00 \u007f""#.into();
    let scratch = Scratch::new("s2-control");
    let control = scratch.root.join("control.checkpoint");
    let control_bytes = write_raw_envelope(
        &control,
        CURRENT_SCHEMA_VERSION,
        control_spec.to_json().as_bytes(),
        payload,
    );
    let control_before = entries(&scratch.root);
    let envelope = read_recovery_envelope(&control).expect("valid schema-2 control must load");
    assert_eq!(envelope.header.session_id, "space \u{007f} ok");
    assert_eq!(envelope.payload, payload);
    assert_eq!(fs::read(&control).unwrap(), control_bytes);
    assert_eq!(entries(&scratch.root), control_before);

    let mut accepted = Vec::new();
    for (idx, (label, bad)) in INVALID_SCHEMA_TWO_STRINGS.iter().enumerate() {
        let mut s_sess = base.clone();
        s_sess.session_id = (*bad).into();
        let mut s_ver = base.clone();
        s_ver.editor_version = (*bad).into();
        let mut s_ext = base.clone();
        s_ext.extra_fields = format!("\"extra\":\"{bad}\"");
        let mut s_note = base.clone();
        s_note.extra_fields = format!("\"ok_ext\":\"good\",\"note\":\"{bad}\"");

        for (field, spec) in [
            ("session_id", s_sess),
            ("editor_version", s_ver),
            ("extension_extra", s_ext),
            ("extension_note_after_valid", s_note),
        ] {
            check_corrupt_case(
                &format!("s2-bad-{idx}-{field}"),
                &format!("{field}/{label} ({bad:?})"),
                &spec.to_json(),
                payload,
                &mut accepted,
            );
        }
    }

    for (idx, (label, json)) in build_other_field_corrupt_cases(&base, &valid_sha)
        .iter()
        .enumerate()
    {
        check_corrupt_case(
            &format!("s2-other-{idx}"),
            label,
            json,
            payload,
            &mut accepted,
        );
    }

    assert!(
        accepted.is_empty(),
        "schema-2 reader accepted invalid JSON strings: {accepted:#?}"
    );
}

// traceability: untraced - #253 RSS-01 schema-2 decodes valid escapes and paired surrogates into exact Unicode scalars once (EX-253).
#[test]
fn rss_02_schema_two_unicode_decodes_once() {
    let payload = b"unicode payload\n";
    let valid_sha = hex_encode_32(&sha256(b"base-unicode"));
    let mut spec = SchemaTwoSpec::valid("/rss/unicode.md", payload, b"base-unicode");
    spec.session_id = concat!(
        r"\ud83d\ude00|\uD83D\uDE00|\uD83d\udE00|\ud800\udc00|\udbff\udfff|",
        r"\u0041\u96ea\u0000\u001f\ud7ff\ue000\uffff|",
        r#"\/\\\"\b\f\n\r\t|"#,
        r"\\u0041\\ud83d\\ude00\\n",
    )
    .into();
    spec.editor_version = r#"v\u0031\/\\\"\u96ea\ud83d\ude00"#.into();
    spec.extra_fields = r#""extra":"ok\ud83d\ude00\\u0041""#.into();

    let expected_session = concat!(
        "\u{1F600}|\u{1F600}|\u{1F600}|\u{10000}|\u{10FFFF}|",
        "A\u{96ea}\u{0000}\u{001f}\u{d7ff}\u{e000}\u{ffff}|",
        "/\\\"\u{8}\u{c}\n\r\t|",
        r"\u0041\ud83d\ude00\n",
    );

    let scratch = Scratch::new("s2-unicode");
    let record = scratch.root.join("unicode.checkpoint");
    let bytes = write_raw_envelope(
        &record,
        CURRENT_SCHEMA_VERSION,
        spec.to_json().as_bytes(),
        payload,
    );
    let before = entries(&scratch.root);

    let envelope = read_recovery_envelope(&record).expect("valid schema-2 escapes must decode");
    assert_eq!(
        envelope.header.session_id, expected_session,
        "paired surrogates (U+1F600), BMP escapes, and single-pass literals must decode exactly once"
    );
    assert_eq!(envelope.header.editor_version, "v1/\\\"\u{96ea}\u{1F600}");
    assert_eq!(
        envelope.header.canonical_path,
        PathBuf::from("/rss/unicode.md")
    );
    assert_eq!(
        envelope.header.base_disk_sha256,
        Some(sha256(b"base-unicode"))
    );
    assert_eq!(envelope.header.payload_checksum, spec.payload_checksum);
    assert_eq!(envelope.payload, payload);
    assert_eq!(fs::read(&record).unwrap(), bytes);
    assert_eq!(entries(&scratch.root), before);

    // Single-pass decoding across escaped path_platform, path_hex, base_disk_sha256, and payload_checksum.
    let mut escaped = SchemaTwoSpec::valid("/rss/unicode.md", payload, b"base-unicode");
    escaped.session_id = r"\ud83d\ude00".into();
    escaped.path_platform = escape_first_ascii(&escaped.path_platform);
    escaped.path_hex = escape_first_ascii(&escaped.path_hex);
    escaped.base_disk_sha256_json = format!("\"{}\"", escape_first_ascii(&valid_sha));
    escaped.payload_checksum = escape_first_ascii(&escaped.payload_checksum);
    escaped.extra_fields = r#""extra":"ok\ud83d\ude00""#.into();

    let escaped_record = scratch.root.join("unicode-other-fields.checkpoint");
    let escaped_bytes = write_raw_envelope(
        &escaped_record,
        CURRENT_SCHEMA_VERSION,
        escaped.to_json().as_bytes(),
        payload,
    );
    let loaded = read_recovery_envelope(&escaped_record)
        .expect("escaped recognized schema-2 string fields must decode once");
    assert_eq!(loaded.header.session_id, "\u{1F600}");
    assert_eq!(
        loaded.header.canonical_path,
        PathBuf::from("/rss/unicode.md")
    );
    assert_eq!(
        loaded.header.base_disk_sha256,
        Some(sha256(b"base-unicode"))
    );
    assert_eq!(loaded.header.payload_checksum, spec.payload_checksum);
    assert_eq!(fs::read(&escaped_record).unwrap(), escaped_bytes);

    // Public writer -> reader round-trip with emoji, literal backslash-u text, quotes, and controls.
    let roundtrip = scratch.root.join("roundtrip.checkpoint");
    let controls: String = (0..32).map(|n| char::from_u32(n).unwrap()).collect();
    let header = RecoveryEnvelopeHeader {
        session_id: format!(r#"😀/\"\\u0041\ud83d\ude00{controls}"#),
        editor_version: r"0.1.0\u0041😀".into(),
        schema_version: CURRENT_SCHEMA_VERSION,
        canonical_path: PathBuf::from("/rss/roundtrip.md"),
        buffer_revision: 7,
        saved_revision: 3,
        base_disk_len: 10,
        base_disk_modified_secs: Some(1_700_000_000),
        base_disk_checksum: Some(checksum(b"base")),
        base_disk_sha256: Some(sha256(b"base")),
        payload_bytes: payload.len() as u64,
        payload_checksum: spec.payload_checksum,
        timestamp_ms: 1_700_000_000_000,
    };
    write_recovery_envelope(&roundtrip, &header, payload).unwrap();
    let roundtrip_loaded = read_recovery_envelope(&roundtrip).unwrap();
    assert_eq!(roundtrip_loaded.header, header);
    assert_eq!(roundtrip_loaded.payload, payload);
}

fn check_schema_two_grammar_preservation(payload: &[u8]) {
    let mut base = SchemaTwoSpec::valid("/rss/grammar.md", payload, b"base");
    base.base_disk_sha256_json = "null".into();
    let base_ok = base.to_json();

    let mut nested_obj = base.clone();
    nested_obj.extra_fields = r#""extra":{"nested":1}"#.into();
    let mut nested_arr = base.clone();
    nested_arr.extra_fields = r#""extra":[1,2]"#.into();
    let mut bad_num = base.clone();
    bad_num.extra_fields = r#""extra":01"#.into();

    let cases = [
        (
            "escaped key",
            base_ok.replacen(r#""session_id""#, r#""\u0073ession_id""#, 1),
        ),
        (
            "duplicate key",
            base_ok.replacen(
                r#""session_id":"sess""#,
                r#""session_id":"sess","session_id":"other""#,
                1,
            ),
        ),
        ("nested extension object", nested_obj.to_json()),
        ("nested extension array", nested_arr.to_json()),
        ("malformed extension number", bad_num.to_json()),
    ];
    let mut accepted = Vec::new();
    for (idx, (label, json)) in cases.iter().enumerate() {
        check_corrupt_case(
            &format!("s2-gram-{idx}"),
            label,
            json,
            payload,
            &mut accepted,
        );
    }
    assert!(
        accepted.is_empty(),
        "schema-2 grammar controls accepted malformed envelopes: {accepted:#?}"
    );
}

// traceability: untraced - #253 RSS-03 schema-1 raw strings remain byte-for-byte literal and flat schema-2 grammar stays unchanged (EX-253).
#[test]
fn rss_03_schema_one_stays_literal() {
    let payload = b"legacy schema-1 payload\n";
    let payload_sum = format!("{:016x}", checksum(payload));

    for (idx, (session, editor, path, ext)) in [
        (
            r"s\n\t\u0041\ud83d\ude00",
            r"0.1.0\r\u0031",
            r"C:\b\f\n\r\t\u0041\/doc.md",
            r"ext\n\u0041",
        ),
        (
            r"s\n\t\u0041\ud83d\ude00\q\uD800",
            r"0.1.0\r\u0031\q",
            r"C:\temp\new\u0041\ud83d\ude00\q\uD800\/doc.md",
            r"ext\q\uD800",
        ),
        (
            "s\u{0001}raw\nctrl\\q",
            r"0.1.0\r\u0031\q",
            r"/legacy/literal\u00e9\n.md",
            "ext\u{0001}raw",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let scratch = Scratch::new(&format!("s1-literal-{idx}"));
        let record = scratch.root.join("legacy.checkpoint");
        let json = format!(
            "{{\"session_id\":\"{session}\",\"editor_version\":\"{editor}\",\
             \"schema_version\":1,\"canonical_path\":\"{path}\",\
             \"buffer_revision\":3,\"saved_revision\":2,\"base_disk_len\":100,\
             \"base_disk_modified_secs\":null,\"base_disk_checksum\":null,\
             \"base_disk_sha256\":null,\"payload_bytes\":{},\
             \"payload_checksum\":\"{payload_sum}\",\"timestamp_ms\":1,\
             \"extra\":\"{ext}\"}}",
            payload.len()
        );
        let bytes = write_raw_envelope(&record, 1, json.as_bytes(), payload);
        let before = entries(&scratch.root);

        let envelope = read_recovery_envelope(&record)
            .expect("legacy schema-1 literal strings must continue to load");
        assert_eq!(envelope.header.schema_version, 1);
        assert_eq!(envelope.header.session_id, session);
        assert_eq!(envelope.header.editor_version, editor);
        assert_eq!(envelope.header.canonical_path, PathBuf::from(path));
        assert_eq!(envelope.payload, payload);
        assert_eq!(fs::read(&record).unwrap(), bytes);
        assert_eq!(entries(&scratch.root), before);
    }

    check_schema_two_grammar_preservation(payload);
}
