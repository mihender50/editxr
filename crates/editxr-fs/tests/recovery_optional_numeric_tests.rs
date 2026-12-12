//! #253 RON: fail-closed parsing for optional base-disk numeric metadata (`base_disk_modified_secs`
//! and `base_disk_checksum`) in both supported recovery schemas, distinguishing absent/null from
//! malformed present values while preserving zero, extrema, and unaffected fields. Public file API
//! only; private unique fixture directories under the process temp dir; no live recovery roots.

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

/// Private unique fixture directory removed on drop; owns every file created in the test.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "ron-{label}-{}-{}-{}",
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

/// Builds a valid schema-1 or schema-2 header JSON string with caller-supplied raw JSON tokens
/// (or absence) for `base_disk_modified_secs` and `base_disk_checksum`.
fn envelope_json(
    schema_version: u32,
    modified_raw: Option<&str>,
    checksum_raw: Option<&str>,
    payload: &[u8],
) -> String {
    use std::fmt::Write as _;
    let path_fields = if schema_version >= 2 {
        let (platform, hex) = encode_platform_path("/ron/doc.md");
        format!("\"path_platform\":\"{platform}\",\"path_hex\":\"{hex}\"")
    } else {
        "\"canonical_path\":\"/ron/doc.md\"".into()
    };
    let mut optionals = String::new();
    if let Some(raw) = modified_raw {
        let _ = write!(optionals, ",\"base_disk_modified_secs\":{raw}");
    }
    if let Some(raw) = checksum_raw {
        let _ = write!(optionals, ",\"base_disk_checksum\":{raw}");
    }
    let sha = hex_encode_32(&sha256(b"ron-base"));
    let payload_sum = format!("{:016x}", checksum(payload));
    format!(
        "{{\"session_id\":\"ron-session\",\"editor_version\":\"0.2.0\",\
         \"schema_version\":{schema_version},{path_fields},\
         \"buffer_revision\":9,\"saved_revision\":4,\"base_disk_len\":128{optionals},\
         \"base_disk_sha256\":\"{sha}\",\"payload_bytes\":{},\
         \"payload_checksum\":\"{payload_sum}\",\"timestamp_ms\":1700000001234}}",
        payload.len()
    )
}

const COMMON_MALFORMED: &[(&str, &str)] = &[
    ("bool false", "false"),
    ("bool true", "true"),
    ("empty string", "\"\""),
    ("quoted zero", "\"0\""),
    ("quoted integer", "\"123\""),
    ("quoted negative", "\"-1\""),
    ("quoted null", "\"null\""),
    ("nested object", "{}"),
    ("nested array", "[]"),
    ("nulljunk", "nulljunk"),
    ("fraction 0.0", "0.0"),
    ("fraction 1.0", "1.0"),
    ("fraction -1.0", "-1.0"),
    ("fraction 1.5", "1.5"),
    ("fraction -1.5", "-1.5"),
    ("exponent 0e0", "0e0"),
    ("exponent 1e0", "1e0"),
    ("exponent 1e2", "1e2"),
    ("exponent 1E2", "1E2"),
    ("exponent 1e+2", "1e+2"),
    ("exponent -1e2", "-1e2"),
    ("leading plus", "+1"),
    ("leading zero 01", "01"),
    ("leading zero -01", "-01"),
    ("trailing dot", "1."),
    ("leading dot", ".5"),
    ("incomplete exponent", "1e"),
];

const MALFORMED_MODIFIED_ONLY: &[(&str, &str)] = &[
    ("i64::MIN - 1", "-9223372036854775809"),
    ("i64::MAX + 1", "9223372036854775808"),
    ("u64::MAX overflow", "18446744073709551615"),
];

const MALFORMED_CHECKSUM_ONLY: &[(&str, &str)] = &[
    ("negative -1", "-1"),
    ("negative zero -0", "-0"),
    ("i64::MIN negative", "-9223372036854775808"),
    ("u64::MAX + 1", "18446744073709551616"),
];

fn assert_corrupt_naming_field(
    tag: &str,
    schema_version: u32,
    field_name: &str,
    json: &str,
    payload: &[u8],
    failures: &mut Vec<String>,
) {
    let scratch = Scratch::new(tag);
    let record = scratch.root.join("bad.checkpoint");
    let bytes = write_raw_envelope(&record, schema_version, json.as_bytes(), payload);
    let before = entries(&scratch.root);

    let result = read_recovery_envelope(&record);
    match result {
        Err(RecoveryError::CorruptRecord(msg)) => {
            if !msg.contains(field_name) {
                failures.push(format!(
                    "{tag} (schema {schema_version}): CorruptRecord did not name '{field_name}': {msg}"
                ));
            }
        }
        other => failures.push(format!(
            "{tag} (schema {schema_version}, field {field_name}): expected CorruptRecord, got {other:?}"
        )),
    }
    assert_eq!(
        fs::read(&record).unwrap(),
        bytes,
        "refused record must stay byte-identical for {tag}"
    );
    assert_eq!(
        entries(&scratch.root),
        before,
        "parent directory must stay untouched for {tag}"
    );
}

// traceability: untraced - #253 RON-02/03 malformed present optional numeric metadata is CorruptRecord naming the field in both schemas without mutating bytes (EX-253).
#[test]
fn ron_01_present_malformed_optionals_are_corrupt() {
    let payload = b"ron-01 payload\n";

    // Gherkin scenario first: base_disk_checksum=false must fail closed naming base_disk_checksum.
    for schema in [1u32, CURRENT_SCHEMA_VERSION] {
        let scratch = Scratch::new(&format!("gherkin-false-s{schema}"));
        let record = scratch.root.join("false-checksum.checkpoint");
        let json = envelope_json(schema, Some("1700000000"), Some("false"), payload);
        let bytes = write_raw_envelope(&record, schema, json.as_bytes(), payload);
        let before = entries(&scratch.root);

        let err = read_recovery_envelope(&record)
            .expect_err("present base_disk_checksum:false must be refused as CorruptRecord");
        match err {
            RecoveryError::CorruptRecord(msg) => assert!(
                msg.contains("base_disk_checksum"),
                "schema {schema}: error must name base_disk_checksum, got: {msg}"
            ),
            other => panic!("schema {schema}: expected CorruptRecord, got {other:?}"),
        }
        assert_eq!(fs::read(&record).unwrap(), bytes);
        assert_eq!(entries(&scratch.root), before);
    }

    let mut failures = Vec::new();
    for schema in [1u32, CURRENT_SCHEMA_VERSION] {
        for (idx, (label, raw)) in COMMON_MALFORMED
            .iter()
            .chain(MALFORMED_MODIFIED_ONLY.iter())
            .enumerate()
        {
            let json = envelope_json(schema, Some(raw), Some("42"), payload);
            assert_corrupt_naming_field(
                &format!("mod-s{schema}-{idx}"),
                schema,
                "base_disk_modified_secs",
                &json,
                payload,
                &mut failures,
            );
            let _ = label;
        }
        for (idx, (label, raw)) in COMMON_MALFORMED
            .iter()
            .chain(MALFORMED_CHECKSUM_ONLY.iter())
            .enumerate()
        {
            let json = envelope_json(schema, Some("1700000000"), Some(raw), payload);
            assert_corrupt_naming_field(
                &format!("sum-s{schema}-{idx}"),
                schema,
                "base_disk_checksum",
                &json,
                payload,
                &mut failures,
            );
            let _ = label;
        }
    }

    assert!(
        failures.is_empty(),
        "malformed present optional numeric fields were not refused cleanly: {failures:#?}"
    );
}

type OptionalCase<'a> = (
    &'a str,
    Option<&'a str>,
    Option<&'a str>,
    Option<i64>,
    Option<u64>,
);

// traceability: untraced - #253 RON-01 absent and null remain None while zero and full i64/u64 extrema remain exact Some values in both schemas (EX-253).
#[test]
fn ron_02_absent_null_and_extrema_are_distinct() {
    let payload = b"ron-02 payload\n";
    let signed_min = i64::MIN.to_string();
    let signed_max = i64::MAX.to_string();
    let signed_max_as_u64 = (i64::MAX as u64).to_string();
    let above_signed_max = (i64::MAX as u64 + 1).to_string();
    let unsigned_max = u64::MAX.to_string();

    let cases: [OptionalCase<'_>; 11] = [
        ("both-absent", None, None, None, None),
        ("both-null", Some("null"), Some("null"), None, None),
        ("absent-and-null", None, Some("null"), None, None),
        ("null-and-absent", Some("null"), None, None, None),
        (
            "epoch-zero-and-checksum-zero",
            Some("0"),
            Some("0"),
            Some(0),
            Some(0),
        ),
        ("zero-and-null", Some("0"), Some("null"), Some(0), None),
        ("null-and-zero", Some("null"), Some("0"), None, Some(0)),
        (
            "i64-min-and-zero",
            Some(&signed_min),
            Some("0"),
            Some(i64::MIN),
            Some(0),
        ),
        ("neg-one-and-one", Some("-1"), Some("1"), Some(-1), Some(1)),
        (
            "i64-max-and-above-i64-max",
            Some(&signed_max),
            Some(&above_signed_max),
            Some(i64::MAX),
            Some(i64::MAX as u64 + 1),
        ),
        (
            "i64-max-and-u64-max",
            Some(&signed_max),
            Some(&unsigned_max),
            Some(i64::MAX),
            Some(u64::MAX),
        ),
    ];

    for schema in [1u32, CURRENT_SCHEMA_VERSION] {
        for (name, mod_raw, sum_raw, exp_mod, exp_sum) in cases {
            let scratch = Scratch::new(&format!("ok-s{schema}-{name}"));
            let record = scratch.root.join("ok.checkpoint");
            let json = envelope_json(schema, mod_raw, sum_raw, payload);
            let bytes = write_raw_envelope(&record, schema, json.as_bytes(), payload);
            let before = entries(&scratch.root);

            let env = read_recovery_envelope(&record)
                .unwrap_or_else(|e| panic!("schema {schema} case '{name}' must load: {e:?}"));
            assert_eq!(
                env.header.base_disk_modified_secs, exp_mod,
                "schema {schema} case '{name}' base_disk_modified_secs"
            );
            assert_eq!(
                env.header.base_disk_checksum, exp_sum,
                "schema {schema} case '{name}' base_disk_checksum"
            );
            assert_eq!(fs::read(&record).unwrap(), bytes);
            assert_eq!(entries(&scratch.root), before);
        }

        // Also check i64::MAX as u64 boundary directly.
        let scratch = Scratch::new(&format!("ok-s{schema}-i64max-u64"));
        let record = scratch.root.join("ok.checkpoint");
        let json = envelope_json(schema, Some(&signed_min), Some(&signed_max_as_u64), payload);
        write_raw_envelope(&record, schema, json.as_bytes(), payload);
        let env = read_recovery_envelope(&record).unwrap();
        assert_eq!(env.header.base_disk_modified_secs, Some(i64::MIN));
        assert_eq!(env.header.base_disk_checksum, Some(i64::MAX as u64));
    }
}

// traceability: untraced - #253 RON-01/03 valid metadata fields, revisions, and payload survive unchanged across public round-trip and legacy fixtures (EX-253).
#[test]
fn ron_03_valid_metadata_and_payload_survive() {
    let payload = b"# Title\n\nRecovered text with UTF-8 \xc3\xa9 and CRLF\r\n";
    let payload_sum = format!("{:016x}", checksum(payload));
    let base_sha = sha256(b"ron-base");

    for (idx, (mtime, sum)) in [
        (None, None),
        (Some(0), Some(0)),
        (Some(i64::MIN), Some(u64::MAX)),
        (Some(i64::MAX), Some(42)),
    ]
    .into_iter()
    .enumerate()
    {
        let scratch = Scratch::new(&format!("roundtrip-{idx}"));
        let record = scratch.root.join("roundtrip.checkpoint");
        let header = RecoveryEnvelopeHeader {
            session_id: "ron-session-rt".into(),
            editor_version: "0.2.0".into(),
            schema_version: CURRENT_SCHEMA_VERSION,
            canonical_path: PathBuf::from("/ron/roundtrip.md"),
            buffer_revision: 17,
            saved_revision: 11,
            base_disk_len: 4096,
            base_disk_modified_secs: mtime,
            base_disk_checksum: sum,
            base_disk_sha256: Some(base_sha),
            payload_bytes: payload.len() as u64,
            payload_checksum: payload_sum.clone(),
            timestamp_ms: 1_700_000_009_999,
        };
        write_recovery_envelope(&record, &header, payload).unwrap();
        let bytes = fs::read(&record).unwrap();
        let loaded = read_recovery_envelope(&record).unwrap();
        assert_eq!(loaded.header, header);
        assert_eq!(loaded.payload, payload);
        assert_eq!(fs::read(&record).unwrap(), bytes);
    }

    // Legacy schema-1 fixture without base_disk_sha256 preserves every unaffected field.
    let scratch = Scratch::new("legacy-s1-preserve");
    let record = scratch.root.join("legacy.checkpoint");
    let json = format!(
        "{{\"session_id\":\"legacy-s1\",\"editor_version\":\"0.1.0\",\"schema_version\":1,\
         \"canonical_path\":\"/ron/legacy.md\",\"buffer_revision\":8,\"saved_revision\":3,\
         \"base_disk_len\":512,\"base_disk_modified_secs\":0,\"base_disk_checksum\":{},\
         \"payload_bytes\":{},\"payload_checksum\":\"{payload_sum}\",\"timestamp_ms\":4242}}",
        u64::MAX,
        payload.len()
    );
    let bytes = write_raw_envelope(&record, 1, json.as_bytes(), payload);
    let loaded = read_recovery_envelope(&record).unwrap();
    assert_eq!(loaded.header.session_id, "legacy-s1");
    assert_eq!(loaded.header.editor_version, "0.1.0");
    assert_eq!(loaded.header.schema_version, 1);
    assert_eq!(
        loaded.header.canonical_path,
        PathBuf::from("/ron/legacy.md")
    );
    assert_eq!(loaded.header.buffer_revision, 8);
    assert_eq!(loaded.header.saved_revision, 3);
    assert_eq!(loaded.header.base_disk_len, 512);
    assert_eq!(loaded.header.base_disk_modified_secs, Some(0));
    assert_eq!(loaded.header.base_disk_checksum, Some(u64::MAX));
    assert_eq!(loaded.header.base_disk_sha256, None);
    assert_eq!(loaded.header.payload_bytes, payload.len() as u64);
    assert_eq!(loaded.header.payload_checksum, payload_sum);
    assert_eq!(loaded.header.timestamp_ms, 4242);
    assert_eq!(loaded.payload, payload);
    assert_eq!(fs::read(&record).unwrap(), bytes);
}
