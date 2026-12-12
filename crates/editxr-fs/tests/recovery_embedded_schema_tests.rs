//! #253 RES / R1001B: validate embedded JSON `schema_version` against the binary recovery preamble
//! and refuse binary records claiming undefined schema 0. Schema 2 requires an exact `u32` integer
//! equal to the binary preamble; legacy schema 1 keeps absent `schema_version` readable while
//! requiring any present value to be `1`; binary schema 0 is refused with a named reason; future
//! binary preambles retain `IncompatibleSchema`. Public file API only; private unique fixture dirs.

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

/// Private unique fixture directory removed on drop; owns a valid sibling checkpoint and neighbor file.
struct Scratch {
    root: PathBuf,
    neighbor_checkpoint: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "res-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("neighbor.txt"), b"neighbor bytes stay intact\n").unwrap();
        let neighbor_checkpoint = root.join("neighbor.checkpoint");
        let neighbor_payload = b"valid sibling checkpoint payload\n";
        let neighbor_hdr = sample_header("/res/neighbor.md", neighbor_payload);
        write_recovery_envelope(&neighbor_checkpoint, &neighbor_hdr, neighbor_payload).unwrap();
        Self {
            root,
            neighbor_checkpoint,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sample_header(path: &str, payload: &[u8]) -> RecoveryEnvelopeHeader {
    RecoveryEnvelopeHeader {
        session_id: "res-session".into(),
        editor_version: "0.2.0".into(),
        schema_version: CURRENT_SCHEMA_VERSION,
        canonical_path: PathBuf::from(path),
        buffer_revision: 7,
        saved_revision: 3,
        base_disk_len: 64,
        base_disk_modified_secs: Some(1_700_000_000),
        base_disk_checksum: Some(checksum(b"res-base")),
        base_disk_sha256: Some(sha256(b"res-base")),
        payload_bytes: payload.len() as u64,
        payload_checksum: format!("{:016x}", checksum(payload)),
        timestamp_ms: 1_700_000_000_500,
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
    binary_schema: u32,
    json_bytes: &[u8],
    payload: &[u8],
) -> Vec<u8> {
    let mut file = fs::File::create(path).unwrap();
    file.write_all(RECOVERY_MAGIC).unwrap();
    file.write_all(&binary_schema.to_le_bytes()).unwrap();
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

fn build_envelope_json(
    use_schema_two_path: bool,
    raw_path: &str,
    session_id: &str,
    embedded_schema_clause: Option<&str>,
    payload: &[u8],
) -> String {
    let path_fields = if use_schema_two_path {
        let (platform, hex) = encode_platform_path(raw_path);
        format!("\"path_platform\":\"{platform}\",\"path_hex\":\"{hex}\"")
    } else {
        format!("\"canonical_path\":\"{raw_path}\"")
    };
    let schema_part = embedded_schema_clause
        .map(|clause| format!("{clause},"))
        .unwrap_or_default();
    let sha = hex_encode_32(&sha256(b"res-base"));
    let payload_sum = format!("{:016x}", checksum(payload));
    format!(
        "{{\"session_id\":\"{session_id}\",\"editor_version\":\"0.2.0\",\
         {schema_part}{path_fields},\
         \"buffer_revision\":7,\"saved_revision\":3,\"base_disk_len\":64,\
         \"base_disk_modified_secs\":1700000000,\"base_disk_checksum\":42,\
         \"base_disk_sha256\":\"{sha}\",\"payload_bytes\":{},\
         \"payload_checksum\":\"{payload_sum}\",\"timestamp_ms\":1700000000500}}",
        payload.len()
    )
}

fn check_corrupt_and_preserved(
    tag: &str,
    binary_schema: u32,
    json: &str,
    payload: &[u8],
    failures: &mut Vec<String>,
) {
    let scratch = Scratch::new(tag);
    let record = scratch.root.join("candidate.checkpoint");
    let raw_bytes = write_raw_envelope(&record, binary_schema, json.as_bytes(), payload);
    let before = entries(&scratch.root);

    let result = read_recovery_envelope(&record);
    if !matches!(result, Err(RecoveryError::CorruptRecord(_))) {
        failures.push(format!(
            "{tag} (preamble {binary_schema}): expected CorruptRecord, got {result:?}"
        ));
    }
    assert_eq!(
        fs::read(&record).unwrap(),
        raw_bytes,
        "input bytes must remain untouched for {tag}"
    );
    assert_eq!(
        entries(&scratch.root),
        before,
        "directory entries and neighbor files must remain untouched for {tag}"
    );
    let sibling = read_recovery_envelope(&scratch.neighbor_checkpoint)
        .expect("sibling valid checkpoint must remain readable");
    assert_eq!(sibling.payload, b"valid sibling checkpoint payload\n");
}

const SCHEMA_TWO_INVALID_CLAUSES: &[(&str, Option<&str>)] = &[
    ("mismatch-zero", Some("\"schema_version\":0")),
    ("mismatch-one", Some("\"schema_version\":1")),
    ("mismatch-spaced-one", Some("\"schema_version\" : 1")),
    ("mismatch-three", Some("\"schema_version\":3")),
    ("mismatch-99", Some("\"schema_version\":99")),
    ("mismatch-u32-max", Some("\"schema_version\":4294967295")),
    (
        "out-of-range-u32-max-plus-1",
        Some("\"schema_version\":4294967296"),
    ),
    (
        "out-of-range-u64-max",
        Some("\"schema_version\":18446744073709551615"),
    ),
    (
        "out-of-range-u64-overflow",
        Some("\"schema_version\":18446744073709551616"),
    ),
    ("negative-one", Some("\"schema_version\":-1")),
    ("negative-two", Some("\"schema_version\":-2")),
    ("negative-zero", Some("\"schema_version\":-0")),
    ("fraction-2.0", Some("\"schema_version\":2.0")),
    ("fraction-2.5", Some("\"schema_version\":2.5")),
    ("fraction-1.0", Some("\"schema_version\":1.0")),
    ("exponent-2e0", Some("\"schema_version\":2e0")),
    ("exponent-2E0", Some("\"schema_version\":2E0")),
    ("exponent-2e+0", Some("\"schema_version\":2e+0")),
    ("exponent-2e1", Some("\"schema_version\":2e1")),
    ("leading-zero-02", Some("\"schema_version\":02")),
    ("leading-plus", Some("\"schema_version\":+2")),
    ("null-val", Some("\"schema_version\":null")),
    ("bool-true", Some("\"schema_version\":true")),
    ("bool-false", Some("\"schema_version\":false")),
    ("quoted-2", Some("\"schema_version\":\"2\"")),
    ("quoted-1", Some("\"schema_version\":\"1\"")),
    ("quoted-empty", Some("\"schema_version\":\"\"")),
    ("nested-obj", Some("\"schema_version\":{}")),
    ("nested-arr", Some("\"schema_version\":[]")),
    (
        "duplicate-same",
        Some("\"schema_version\":2,\"schema_version\":2"),
    ),
    (
        "duplicate-diff",
        Some("\"schema_version\":2,\"schema_version\":1"),
    ),
    ("escaped-key", Some("\"schema_\\u0076ersion\":2")),
];

// traceability: untraced - #253 RES-01/02 schema-2 envelopes require embedded schema_version to be an exact u32 equal to the binary preamble, returning CorruptRecord and preserving input and neighbor bytes on missing, mismatched or malformed values (EX-253).
#[test]
fn res_01_schema_two_mismatch_is_corrupt() {
    let payload = b"schema-two unsaved payload\r\nexact bytes\n";

    // Gherkin Scenario 1 (kills RES-M1): writer-emitted schema-2 envelope with JSON schema_version patched to 1.
    let scratch_mismatch = Scratch::new("gherkin-s2-mismatch");
    let patched = scratch_mismatch.root.join("patched.checkpoint");
    write_recovery_envelope(
        &patched,
        &sample_header("/res/patched.md", payload),
        payload,
    )
    .unwrap();
    let mut disk_bytes = fs::read(&patched).unwrap();
    let needle = b"\"schema_version\":2,";
    let pos = disk_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("writer JSON carries schema_version:2");
    disk_bytes[pos + b"\"schema_version\":".len()] = b'1';
    fs::write(&patched, &disk_bytes).unwrap();
    let before_mismatch = entries(&scratch_mismatch.root);

    let mismatch_res = read_recovery_envelope(&patched);
    assert!(
        matches!(mismatch_res, Err(RecoveryError::CorruptRecord(ref msg)) if msg.contains("schema_version")),
        "mismatched embedded schema_version=1 in binary schema-2 must return CorruptRecord naming schema_version, got: {mismatch_res:?}"
    );
    assert_eq!(fs::read(&patched).unwrap(), disk_bytes);
    assert_eq!(entries(&scratch_mismatch.root), before_mismatch);
    assert_eq!(
        read_recovery_envelope(&scratch_mismatch.neighbor_checkpoint)
            .unwrap()
            .payload,
        b"valid sibling checkpoint payload\n"
    );

    // Missing embedded field in schema 2 (kills RES-M2 directly).
    let scratch_missing = Scratch::new("s2-missing-field");
    let missing_path = scratch_missing.root.join("missing.checkpoint");
    let missing_json = build_envelope_json(true, "/res/missing.md", "res-s2", None, payload);
    let missing_bytes = write_raw_envelope(
        &missing_path,
        CURRENT_SCHEMA_VERSION,
        missing_json.as_bytes(),
        payload,
    );
    let before_missing = entries(&scratch_missing.root);
    let missing_res = read_recovery_envelope(&missing_path);
    assert!(
        matches!(missing_res, Err(RecoveryError::CorruptRecord(ref msg)) if msg.contains("schema_version")),
        "missing embedded schema_version in schema-2 envelope must return CorruptRecord naming schema_version, got: {missing_res:?}"
    );
    assert_eq!(fs::read(&missing_path).unwrap(), missing_bytes);
    assert_eq!(entries(&scratch_missing.root), before_missing);

    let mut failures = Vec::new();
    for (label, clause) in SCHEMA_TWO_INVALID_CLAUSES {
        let json = build_envelope_json(true, "/res/matrix.md", "res-s2", *clause, payload);
        check_corrupt_and_preserved(
            &format!("s2-{label}"),
            CURRENT_SCHEMA_VERSION,
            &json,
            payload,
            &mut failures,
        );
    }
    assert!(
        failures.is_empty(),
        "schema-2 invalid embedded schema_version cases were not all rejected cleanly: {failures:#?}"
    );
}

const LEGACY_INVALID_CLAUSES: &[(&str, &str)] = &[
    ("mismatch-two", "\"schema_version\":2"),
    ("mismatch-zero", "\"schema_version\":0"),
    ("mismatch-99", "\"schema_version\":99"),
    ("mismatch-u32-max", "\"schema_version\":4294967295"),
    (
        "out-of-range-u32-max-plus-1",
        "\"schema_version\":4294967296",
    ),
    ("negative-one", "\"schema_version\":-1"),
    ("fraction-1.0", "\"schema_version\":1.0"),
    ("exponent-1e0", "\"schema_version\":1e0"),
    ("null-val", "\"schema_version\":null"),
    ("bool-true", "\"schema_version\":true"),
    ("bool-false", "\"schema_version\":false"),
    ("quoted-1", "\"schema_version\":\"1\""),
    ("duplicate-1-2", "\"schema_version\":1,\"schema_version\":2"),
];

// traceability: untraced - #253 RES-03 legacy schema-1 envelopes keep absent embedded schema_version readable with literal strings, accept present 1, and reject mismatched or malformed present values as CorruptRecord without mutating bytes (EX-253).
#[test]
fn res_02_legacy_presence_and_absence() {
    let payload = b"legacy schema-1 payload\nline two\r\n";

    // Gherkin Scenario 2 (kills RES-M3): legacy schema-1 omits embedded schema_version and preserves literal raw string semantics.
    let scratch_absent = Scratch::new("legacy-absent");
    let absent_path = scratch_absent.root.join("legacy-absent.checkpoint");
    let literal_path = r"/legacy/raw\tpath\u0041.md";
    let literal_session = r"legacy\nsession";
    let absent_json = build_envelope_json(false, literal_path, literal_session, None, payload);
    let absent_bytes = write_raw_envelope(&absent_path, 1, absent_json.as_bytes(), payload);
    let absent_env = read_recovery_envelope(&absent_path)
        .expect("legacy schema-1 envelope without embedded schema_version must remain readable");
    assert_eq!(absent_env.header.schema_version, 1);
    assert_eq!(
        absent_env.header.canonical_path,
        PathBuf::from(literal_path)
    );
    assert_eq!(absent_env.header.session_id, literal_session);
    assert_eq!(absent_env.payload, payload);
    assert_eq!(fs::read(&absent_path).unwrap(), absent_bytes);

    // Present matching embedded schema_version=1 (plain and whitespace-padded) succeeds in schema 1.
    for (tag, clause) in [
        ("legacy-present-1", "\"schema_version\":1"),
        ("legacy-present-spaced-1", "\"schema_version\" : 1"),
    ] {
        let scratch = Scratch::new(tag);
        let path = scratch.root.join("legacy-one.checkpoint");
        let json = build_envelope_json(false, literal_path, literal_session, Some(clause), payload);
        write_raw_envelope(&path, 1, json.as_bytes(), payload);
        let loaded = read_recovery_envelope(&path)
            .expect("legacy schema-1 envelope with embedded schema_version=1 must load");
        assert_eq!(loaded.header.schema_version, 1);
        assert_eq!(loaded.header.canonical_path, PathBuf::from(literal_path));
        assert_eq!(loaded.payload, payload);
    }

    // Present mismatched or malformed embedded schema_version in schema 1 fails with CorruptRecord.
    let mut failures = Vec::new();
    for (label, clause) in LEGACY_INVALID_CLAUSES {
        let json = build_envelope_json(false, "/legacy/doc.md", "s1", Some(clause), payload);
        check_corrupt_and_preserved(&format!("s1-{label}"), 1, &json, payload, &mut failures);
    }
    assert!(
        failures.is_empty(),
        "legacy schema-1 invalid present schema_version cases were not all rejected as CorruptRecord: {failures:#?}"
    );
}

// traceability: untraced - #253 RES-01/03 matching embedded versions 1 and 2 load cleanly while future binary preambles retain exact IncompatibleSchema before header field rejection (EX-253).
#[test]
fn res_03_matching_versions_and_future_preamble() {
    let payload = b"matching control payload\n";

    // Public writer -> reader schema-2 roundtrip control, plus raw whitespace-padded schema_version:2.
    let scratch = Scratch::new("matching-controls");
    let written = scratch.root.join("written-s2.checkpoint");
    let hdr = sample_header("/res/written.md", payload);
    write_recovery_envelope(&written, &hdr, payload).unwrap();
    let loaded_s2 = read_recovery_envelope(&written).expect("writer schema-2 record must load");
    assert_eq!(loaded_s2.header, hdr);
    assert_eq!(loaded_s2.payload, payload);

    let spaced_s2 = scratch.root.join("spaced-s2.checkpoint");
    let spaced_json = build_envelope_json(
        true,
        "/res/spaced.md",
        "res-spaced",
        Some("\"schema_version\"  :  2"),
        payload,
    );
    write_raw_envelope(
        &spaced_s2,
        CURRENT_SCHEMA_VERSION,
        spaced_json.as_bytes(),
        payload,
    );
    let loaded_spaced =
        read_recovery_envelope(&spaced_s2).expect("spaced schema_version:2 must load");
    assert_eq!(loaded_spaced.header.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(loaded_spaced.payload, payload);

    let raw_s1 = scratch.root.join("matching-s1.checkpoint");
    let s1_json = build_envelope_json(
        false,
        "/res/s1.md",
        "res-s1",
        Some("\"schema_version\":1"),
        payload,
    );
    write_raw_envelope(&raw_s1, 1, s1_json.as_bytes(), payload);
    let loaded_s1 = read_recovery_envelope(&raw_s1).expect("matching schema-1 record must load");
    assert_eq!(loaded_s1.header.schema_version, 1);
    assert_eq!(loaded_s1.payload, payload);

    // Future binary preambles retain exact IncompatibleSchema regardless of embedded schema_version token.
    for future_ver in [CURRENT_SCHEMA_VERSION + 1, 99, u32::MAX] {
        let matching_clause = format!("\"schema_version\":{future_ver}");
        for (sub, clause) in [
            ("matching-future", Some(matching_clause.as_str())),
            ("mismatch-2", Some("\"schema_version\":2")),
            ("missing", None),
            ("malformed-str", Some("\"schema_version\":\"future\"")),
        ] {
            let f_scratch = Scratch::new(&format!("future-{future_ver}-{sub}"));
            let f_path = f_scratch.root.join("future.checkpoint");
            let json = build_envelope_json(true, "/res/future.md", "res-f", clause, payload);
            let raw_bytes = write_raw_envelope(&f_path, future_ver, json.as_bytes(), payload);
            let before = entries(&f_scratch.root);
            let err = read_recovery_envelope(&f_path)
                .expect_err("future binary preamble must be rejected");
            assert!(
                matches!(err, RecoveryError::IncompatibleSchema(v) if v == future_ver),
                "future preamble {future_ver} ({sub}) must return IncompatibleSchema({future_ver}), got {err:?}"
            );
            assert_eq!(fs::read(&f_path).unwrap(), raw_bytes);
            assert_eq!(entries(&f_scratch.root), before);
        }
    }
}

// traceability: untraced - #253 R1001B-01/02 binary recovery envelopes claiming schema 0 are refused as CorruptRecord naming schema 0 without mutating candidate or sibling files, while defined schemas 1 and 2 keep existing behavior (EX-253).
#[test]
fn res_04_binary_schema_zero_is_refused() {
    let payload = b"schema-zero planted payload\nsecond line\r\n";

    // Gherkin Scenario (R1001B-01): binary preamble 0 with matching embedded schema_version:0
    // (accepted on r1001's code via the non-schema-2 canonical_path branch; must now be refused naming schema 0).
    for (tag, use_s2_path, clause) in [
        (
            "zero-matching-legacy-path",
            false,
            Some("\"schema_version\":0"),
        ),
        (
            "zero-spaced-legacy-path",
            false,
            Some("\"schema_version\" : 0"),
        ),
        ("zero-matching-s2-path", true, Some("\"schema_version\":0")),
        ("zero-absent-legacy-path", false, None),
        ("zero-absent-s2-path", true, None),
        ("zero-mismatch-one", false, Some("\"schema_version\":1")),
        ("zero-mismatch-two", true, Some("\"schema_version\":2")),
        (
            "zero-malformed-str",
            false,
            Some("\"schema_version\":\"0\""),
        ),
        (
            "zero-malformed-null",
            false,
            Some("\"schema_version\":null"),
        ),
        ("zero-malformed-neg", false, Some("\"schema_version\":-1")),
    ] {
        let scratch = Scratch::new(tag);
        let record_path = scratch.root.join("zero.checkpoint");
        let json = build_envelope_json(use_s2_path, "/res/zero.md", "res-zero", clause, payload);
        let raw_bytes = write_raw_envelope(&record_path, 0, json.as_bytes(), payload);
        let before = entries(&scratch.root);

        let result = read_recovery_envelope(&record_path);
        let err = match result {
            Err(err) => err,
            Ok(env) => panic!(
                "binary schema 0 case '{tag}' must be refused, but loaded header={:?}",
                env.header
            ),
        };
        let display = err.to_string();
        assert!(
            matches!(
                err,
                RecoveryError::CorruptRecord(ref reason)
                    if reason.contains("schema_version") && reason.contains("schema 0")
            ),
            "binary schema 0 case '{tag}' must return CorruptRecord naming schema_version and schema 0, got: {err:?}"
        );
        assert!(
            display.contains("schema 0"),
            "Display output for '{tag}' must name schema 0, got: {display}"
        );
        assert_eq!(
            fs::read(&record_path).unwrap(),
            raw_bytes,
            "candidate bytes must remain untouched for '{tag}'"
        );
        assert_eq!(
            entries(&scratch.root),
            before,
            "directory entries must remain untouched for '{tag}'"
        );
        let sibling = read_recovery_envelope(&scratch.neighbor_checkpoint)
            .expect("valid sibling checkpoint must remain readable");
        assert_eq!(sibling.payload, b"valid sibling checkpoint payload\n");
    }

    // Boundary controls (R1001B-02): adjacent defined schemas 1 and 2 still load, and 3 remains IncompatibleSchema(3).
    let control_scratch = Scratch::new("r1001b-defined-controls");
    let s1_path = control_scratch.root.join("defined-s1.checkpoint");
    let s1_json = build_envelope_json(false, "/res/s1-ok.md", "res-s1-ok", None, payload);
    write_raw_envelope(&s1_path, 1, s1_json.as_bytes(), payload);
    let loaded_s1 = read_recovery_envelope(&s1_path).expect("defined schema 1 must keep loading");
    assert_eq!(loaded_s1.header.schema_version, 1);
    assert_eq!(loaded_s1.payload, payload);

    let s2_path = control_scratch.root.join("defined-s2.checkpoint");
    let s2_hdr = sample_header("/res/s2-ok.md", payload);
    write_recovery_envelope(&s2_path, &s2_hdr, payload).unwrap();
    let loaded_s2 = read_recovery_envelope(&s2_path).expect("defined schema 2 must keep loading");
    assert_eq!(loaded_s2.header, s2_hdr);
    assert_eq!(loaded_s2.payload, payload);

    let s3_path = control_scratch.root.join("future-s3.checkpoint");
    let s3_json = build_envelope_json(
        true,
        "/res/s3.md",
        "res-s3",
        Some("\"schema_version\":3"),
        payload,
    );
    write_raw_envelope(&s3_path, 3, s3_json.as_bytes(), payload);
    assert!(matches!(
        read_recovery_envelope(&s3_path),
        Err(RecoveryError::IncompatibleSchema(3))
    ));
}
