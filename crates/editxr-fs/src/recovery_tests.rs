use std::fs;
use std::path::PathBuf;

use crate::recovery::{
    checksum, read_payload_bounded, read_recovery_envelope, read_recovery_envelope_bounded,
    read_recovery_envelope_observed, sha256, write_recovery_envelope,
    write_recovery_envelope_with_remover, RecoveryEnvelopeHeader, RecoveryError,
    CURRENT_SCHEMA_VERSION, HEADER_REGION_SIZE, MAX_RECOVERY_PAYLOAD_BYTES,
};
use crate::testutil::ScratchDir;

fn sample_header(
    path: &str,
    buf_rev: u64,
    saved_rev: u64,
    payload: &[u8],
) -> RecoveryEnvelopeHeader {
    RecoveryEnvelopeHeader {
        session_id: "test-session-123".into(),
        editor_version: "0.1.0".into(),
        schema_version: CURRENT_SCHEMA_VERSION,
        canonical_path: PathBuf::from(path),
        buffer_revision: buf_rev,
        saved_revision: saved_rev,
        base_disk_len: 100,
        base_disk_modified_secs: Some(1_700_000_000),
        base_disk_checksum: Some(checksum(b"base")),
        base_disk_sha256: Some(sha256(b"base")),
        payload_bytes: payload.len() as u64,
        payload_checksum: format!("{:016x}", checksum(payload)),
        timestamp_ms: 1_700_000_000_000,
    }
}

#[cfg(unix)]
#[test]
fn checkpoint_write_preserves_existing_parent_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let scratch = ScratchDir::new("existing-parent-mode");
    let parent = scratch.path().join("shared");
    fs::create_dir(&parent).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
    let path = parent.join("checkpoint.exr");
    let payload = b"unsaved\n";
    write_recovery_envelope(&path, &sample_header("/tmp/doc", 1, 0, payload), payload).unwrap();
    assert_eq!(
        fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn recovery_envelope_round_trip() {
    let scratch = ScratchDir::new("roundtrip");
    let record_path = scratch.path().join("00000001.checkpoint");
    let payload = b"# Heading\n\nRecovered unsaved text.\n";
    let header = sample_header("/test/doc.md", 5, 2, payload);

    write_recovery_envelope(&record_path, &header, payload).unwrap();
    let envelope = read_recovery_envelope(&record_path).unwrap();

    assert_eq!(
        envelope.header.canonical_path,
        PathBuf::from("/test/doc.md")
    );
    assert_eq!(envelope.header.buffer_revision, 5);
    assert_eq!(envelope.header.saved_revision, 2);
    assert_eq!(envelope.payload, payload);
}

#[test]
fn incompatible_schema_rejected() {
    let scratch = ScratchDir::new("incompat");
    let record_path = scratch.path().join("future.checkpoint");
    let payload = b"content";
    let header = sample_header("/test/future.md", 2, 1, payload);

    // The writer admits only the current schema (#253), so the future-version file is a valid current record with
    // only its binary version word (bytes 8..12, after the 8-byte magic) patched to 99.
    write_recovery_envelope(&record_path, &header, payload).unwrap();
    let mut bytes = fs::read(&record_path).unwrap();
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    fs::write(&record_path, bytes).unwrap();
    let err = read_recovery_envelope(&record_path).unwrap_err();

    match err {
        RecoveryError::IncompatibleSchema(ver) => assert_eq!(ver, 99),
        other => panic!("expected IncompatibleSchema error, got {other:?}"),
    }
}

#[test]
fn corrupt_magic_rejected() {
    let scratch = ScratchDir::new("badmagic");
    let record_path = scratch.path().join("bad_magic.checkpoint");
    let payload = b"content";
    let header = sample_header("/test/doc.md", 2, 1, payload);

    write_recovery_envelope(&record_path, &header, payload).unwrap();

    // Corrupt the first byte
    let mut bytes = fs::read(&record_path).unwrap();
    bytes[0] = b'X';
    fs::write(&record_path, bytes).unwrap();

    let err = read_recovery_envelope(&record_path).unwrap_err();
    assert!(matches!(err, RecoveryError::CorruptRecord(_)));
}

#[test]
fn corrupt_checksum_rejected() {
    let scratch = ScratchDir::new("badsum");
    let record_path = scratch.path().join("bad_checksum.checkpoint");
    let payload = b"Original pristine text";
    let header = sample_header("/test/doc.md", 2, 1, payload);

    write_recovery_envelope(&record_path, &header, payload).unwrap();

    // Corrupt a byte in the payload area
    let mut bytes = fs::read(&record_path).unwrap();
    let payload_offset = HEADER_REGION_SIZE + 5;
    bytes[payload_offset] = b'X';
    fs::write(&record_path, bytes).unwrap();

    let err = read_recovery_envelope(&record_path).unwrap_err();
    assert!(matches!(err, RecoveryError::CorruptRecord(_)));
}

#[test]
fn truncated_envelope_rejected() {
    let scratch = ScratchDir::new("trunc");
    let record_path = scratch.path().join("truncated.checkpoint");
    fs::write(&record_path, b"short").unwrap();

    let err = read_recovery_envelope(&record_path).unwrap_err();
    assert!(matches!(err, RecoveryError::CorruptRecord(_)));
}

// traceability: F-015 - cryptographic SHA-256 digest roundtrips in recovery envelope (#448)
#[test]
fn recovery_envelope_cryptographic_digest_round_trip() {
    let scratch = ScratchDir::new("sha-roundtrip");
    let record_path = scratch.path().join("00000002.checkpoint");
    let payload = b"Unsaved changes for cryptographic digest verification.\n";
    let base_bytes = b"Base document bytes.\n";
    let mut header = sample_header("/test/crypto.md", 3, 1, payload);
    let expected_sha = crate::recovery::sha256(base_bytes);
    header.base_disk_sha256 = Some(expected_sha);

    write_recovery_envelope(&record_path, &header, payload).unwrap();
    let envelope = read_recovery_envelope(&record_path).unwrap();

    assert_eq!(envelope.header.base_disk_sha256, Some(expected_sha));
}

fn write_raw_envelope_with_json(path: &std::path::Path, json: &str, payload: &[u8]) {
    use std::io::Write;
    let mut file = fs::File::create(path).unwrap();
    file.write_all(b"EXRREC01").unwrap();
    file.write_all(&1u32.to_le_bytes()).unwrap();
    let json_bytes = json.as_bytes();
    file.write_all(
        &u32::try_from(json_bytes.len())
            .expect("json length fits u32")
            .to_le_bytes(),
    )
    .unwrap();
    file.write_all(json_bytes).unwrap();
    let padding_len = 65536 - (8 + 4 + 4 + json_bytes.len());
    file.write_all(&vec![0u8; padding_len]).unwrap();
    file.write_all(payload).unwrap();
}

// traceability: F-015 - present but malformed base_disk_sha256 is treated as corrupt envelope (#448)
#[test]
fn recovery_envelope_malformed_cryptographic_digest_is_corrupt_record() {
    let scratch = ScratchDir::new("malformed-sha");
    let record_path = scratch.path().join("corrupt.checkpoint");
    let payload = b"some unsaved content\n";
    let payload_checksum = format!("{:016x}", crate::recovery::checksum(payload));
    let json = format!(
        "{{\"session_id\":\"s1\",\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/doc.md\",\
         \"buffer_revision\":3,\"saved_revision\":1,\"base_disk_len\":10,\
         \"base_disk_modified_secs\":null,\"base_disk_checksum\":12345,\
         \"base_disk_sha256\":\"not_a_valid_hex_string\",\
         \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":1000}}",
        payload.len(),
        payload_checksum
    );

    write_raw_envelope_with_json(&record_path, &json, payload);
    let result = read_recovery_envelope(&record_path);

    match result {
        Err(RecoveryError::CorruptRecord(msg)) => {
            assert!(
                msg.contains("base_disk_sha256"),
                "expected corrupt record referencing base_disk_sha256, got: {msg}"
            );
        }
        other => {
            panic!("expected RecoveryError::CorruptRecord for malformed sha256, got: {other:?}")
        }
    }
}

// traceability: F-015 - legacy envelope with absent base_disk_sha256 loads and preserves checksum (#448)
#[test]
fn recovery_envelope_legacy_absent_cryptographic_digest_loads_and_uses_fnv() {
    let scratch = ScratchDir::new("legacy-absent-sha");
    let record_path = scratch.path().join("legacy.checkpoint");
    let payload = b"legacy unsaved content\n";
    let payload_checksum = format!("{:016x}", crate::recovery::checksum(payload));
    let json = format!(
        "{{\"session_id\":\"s2\",\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/legacy.md\",\
         \"buffer_revision\":4,\"saved_revision\":2,\"base_disk_len\":20,\
         \"base_disk_modified_secs\":null,\"base_disk_checksum\":987654321,\
         \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":2000}}",
        payload.len(),
        payload_checksum
    );

    write_raw_envelope_with_json(&record_path, &json, payload);
    let envelope =
        read_recovery_envelope(&record_path).expect("legacy envelope must parse cleanly");

    assert_eq!(
        envelope.header.base_disk_sha256, None,
        "legacy envelope has absent sha256"
    );
    assert_eq!(
        envelope.header.base_disk_checksum,
        Some(987_654_321),
        "legacy envelope preserves base_disk_checksum"
    );
}

// traceability: F-015 - base_disk_sha256 with spaces around colon parses cleanly (#448)
#[test]
fn recovery_envelope_sha256_with_whitespace_around_colon_parses() {
    let scratch = ScratchDir::new("whitespace-colon-sha");
    let record_path = scratch.path().join("spaces.checkpoint");
    let payload = b"content\n";
    let payload_checksum = format!("{:016x}", crate::recovery::checksum(payload));
    let sha_hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let json = format!(
        "{{\"session_id\":\"s-spaces\",\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/doc.md\",\
         \"buffer_revision\":3,\"saved_revision\":1,\"base_disk_len\":10,\
         \"base_disk_modified_secs\":null,\"base_disk_checksum\":12345,\
         \"base_disk_sha256\"  :  \"{}\",\
         \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":1000}}",
        sha_hex,
        payload.len(),
        payload_checksum
    );

    write_raw_envelope_with_json(&record_path, &json, payload);
    let envelope =
        read_recovery_envelope(&record_path).expect("envelope with spaces around colon must parse");
    assert_eq!(
        envelope.header.base_disk_sha256,
        crate::sha256::hex_decode_32(sha_hex)
    );
}

// traceability: F-015 - base_disk_sha256 malformed cases reject as corrupt envelope (#448)
#[test]
fn recovery_envelope_sha256_malformed_cases_reject_as_corrupt() {
    let cases = [
        ("nulljunk", "nulljunk"),
        (
            "63 hex",
            "\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\"",
        ),
        (
            "65 hex",
            "\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0\"",
        ),
        (
            "uppercase hex",
            "\"0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef\"",
        ),
        (
            "trailing junk",
            "\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"junk",
        ),
    ];

    for (name, raw_val) in cases {
        let scratch = ScratchDir::new(&format!("malformed-case-{}", name.replace(' ', "-")));
        let record_path = scratch.path().join("case.checkpoint");
        let payload = b"content\n";
        let payload_checksum = format!("{:016x}", crate::recovery::checksum(payload));
        let json = format!(
            "{{\"session_id\":\"s-case\",\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/doc.md\",\
             \"buffer_revision\":3,\"saved_revision\":1,\"base_disk_len\":10,\
             \"base_disk_modified_secs\":null,\"base_disk_checksum\":12345,\
             \"base_disk_sha256\": {},\
             \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":1000}}",
            raw_val,
            payload.len(),
            payload_checksum
        );

        write_raw_envelope_with_json(&record_path, &json, payload);
        let result = read_recovery_envelope(&record_path);
        match result {
            Err(RecoveryError::CorruptRecord(msg)) => {
                assert!(
                    msg.contains("base_disk_sha256")
                        || msg.contains("trailing junk")
                        || msg.contains("malformed"),
                    "case '{name}' corrupt record msg: {msg}"
                );
            }
            other => panic!(
                "case '{name}' with value '{raw_val}' must fail with CorruptRecord, got: {other:?}"
            ),
        }
    }
}

// traceability: F-015 - escaped keys in recovery envelope are rejected as corrupt (#448)
#[test]
fn recovery_envelope_escaped_key_rejects_as_corrupt() {
    let cases = [
        (
            "escaped sha256 key with valid digest",
            "\"base_disk_sha\\u0032\\u0035\\u0036\": \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"",
        ),
        (
            "escaped sha256 key with malformed digest",
            "\"base_disk_sha\\u0032\\u0035\\u0036\": \"malformed_hex\"",
        ),
        (
            "escaped session_id key",
            "\"\\u0073ession_id\": \"s-escaped\"",
        ),
    ];

    for (name, key_and_val) in cases {
        let scratch = ScratchDir::new(&format!("escaped-key-{}", name.replace(' ', "-")));
        let record_path = scratch.path().join("case.checkpoint");
        let payload = b"content\n";
        let payload_checksum = format!("{:016x}", crate::recovery::checksum(payload));
        let json = if name.contains("session_id") {
            format!(
                "{{{},\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/doc.md\",\
                 \"buffer_revision\":3,\"saved_revision\":1,\"base_disk_len\":10,\
                 \"base_disk_modified_secs\":null,\"base_disk_checksum\":12345,\
                 \"base_disk_sha256\":null,\
                 \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":1000}}",
                key_and_val,
                payload.len(),
                payload_checksum
            )
        } else {
            format!(
                "{{\"session_id\":\"s-case\",\"editor_version\":\"0.1.0\",\"canonical_path\":\"/test/doc.md\",\
                 \"buffer_revision\":3,\"saved_revision\":1,\"base_disk_len\":10,\
                 \"base_disk_modified_secs\":null,\"base_disk_checksum\":12345,\
                 {},\
                 \"payload_bytes\":{},\"payload_checksum\":\"{}\",\"timestamp_ms\":1000}}",
                key_and_val,
                payload.len(),
                payload_checksum
            )
        };

        write_raw_envelope_with_json(&record_path, &json, payload);
        let result = read_recovery_envelope(&record_path);
        match result {
            Err(RecoveryError::CorruptRecord(msg)) => {
                assert!(
                    msg.contains("escaped key") || msg.contains("not permitted"),
                    "case '{name}' corrupt record msg: {msg}"
                );
            }
            other => panic!("case '{name}' must fail with CorruptRecord, got: {other:?}"),
        }
    }
}

// traceability: F-015 - recovery header tokenizer rejects ambiguous or non-flat JSON (#448)
// Keep the malformed-header matrix together so each parser case is reviewed as one contract.
#[allow(clippy::too_many_lines)]
#[test]
fn recovery_envelope_tokenizer_contract_rejects_ambiguous_json() {
    let payload = b"content\n";
    let checksum = format!("{:016x}", crate::recovery::checksum(payload));
    let sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let valid = format!(
        r#"{{"session_id":"s","editor_version":"0.1.0","canonical_path":"/test/doc.md","buffer_revision":3,"saved_revision":1,"base_disk_len":10,"base_disk_modified_secs":null,"base_disk_checksum":12345,"base_disk_sha256":"{sha}","payload_bytes":{},"payload_checksum":"{checksum}","timestamp_ms":1000}}"#,
        payload.len()
    );
    let digest_field = format!(r#""base_disk_sha256":"{sha}""#);
    let with_extra = |value: &str| {
        valid.replacen(
            r#""timestamp_ms":1000"#,
            &format!(r#""extra":{value},"timestamp_ms":1000"#),
            1,
        )
    };
    let cases: Vec<(&str, String, bool, Option<&str>)> = vec![
        ("valid", valid.clone(), true, None),
        ("unknown boolean scalar", with_extra("true"), true, None),
        ("unknown numeric scalar", with_extra("-2.3e4"), true, None),
        (
            "whitespace around digest colon",
            valid.replacen(
                &digest_field,
                &format!("\"base_disk_sha256\" \t : \n \"{sha}\""),
                1,
            ),
            true,
            None,
        ),
        (
            "duplicate digest with two valid values",
            valid.replacen(
                &digest_field,
                &format!(r#"{digest_field},"base_disk_sha256":"{sha}""#),
                1,
            ),
            false,
            Some("duplicate"),
        ),
        (
            "duplicate digest null then malformed",
            valid.replacen(
                &digest_field,
                r#""base_disk_sha256":null,"base_disk_sha256":nulljunk"#,
                1,
            ),
            false,
            Some("duplicate"),
        ),
        (
            "duplicate other schema key",
            valid.replacen(
                r#""session_id":"s""#,
                r#""session_id":"s","session_id":"other""#,
                1,
            ),
            false,
            Some("duplicate"),
        ),
        (
            "duplicate unknown key",
            valid.replacen(
                r#""timestamp_ms":1000"#,
                r#""extra":1,"extra":2,"timestamp_ms":1000"#,
                1,
            ),
            false,
            Some("duplicate"),
        ),
        (
            "escaped key",
            valid.replacen(r#""session_id""#, r#""\u0073ession_id""#, 1),
            false,
            None,
        ),
        (
            "nulljunk digest",
            valid.replacen(&digest_field, r#""base_disk_sha256":nulljunk"#, 1),
            false,
            None,
        ),
        (
            "63-byte hex",
            valid.replacen(
                &digest_field,
                &format!(r#""base_disk_sha256":"{}""#, &sha[..63]),
                1,
            ),
            false,
            None,
        ),
        (
            "65-byte hex",
            valid.replacen(&digest_field, &format!(r#""base_disk_sha256":"{sha}0""#), 1),
            false,
            None,
        ),
        (
            "uppercase hex",
            valid.replacen(
                &digest_field,
                &format!(r#""base_disk_sha256":"{}""#, sha.to_uppercase()),
                1,
            ),
            false,
            None,
        ),
        (
            "trailing digest junk",
            valid.replacen(
                &digest_field,
                &format!(r#""base_disk_sha256":"{sha}"junk"#),
                1,
            ),
            false,
            None,
        ),
        (
            "nested object in unknown field",
            with_extra(r#"{"x":1}"#),
            false,
            None,
        ),
        (
            "nested array in unknown field",
            with_extra("[1]"),
            false,
            None,
        ),
        (
            "nulljunk in unknown field",
            with_extra("nulljunk"),
            false,
            None,
        ),
        ("invalid leading-zero number", with_extra("01"), false, None),
        ("invalid exponent", with_extra("1e"), false, None),
        ("leading comma", valid.replacen('{', "{,", 1), false, None),
        ("doubled comma", valid.replacen(',', ",,", 1), false, None),
        (
            "truncated object",
            valid[..valid.len() - 1].to_string(),
            false,
            None,
        ),
        (
            "trailing comma",
            format!("{},}}", &valid[..valid.len() - 1]),
            false,
            None,
        ),
    ];

    for (index, (name, json, accepted, expected_error)) in cases.into_iter().enumerate() {
        let scratch = ScratchDir::new(&format!("tokenizer-contract-{index}"));
        let record = scratch.path().join("case.checkpoint");
        write_raw_envelope_with_json(&record, &json, payload);
        match (accepted, read_recovery_envelope(&record)) {
            (true, Ok(envelope)) => assert_eq!(envelope.payload, payload, "case '{name}'"),
            (false, Err(RecoveryError::CorruptRecord(message))) => {
                if let Some(fragment) = expected_error {
                    assert!(
                        message.contains(fragment),
                        "case '{name}' expected '{fragment}' in error, got: {message}"
                    );
                }
            }
            (_, other) => panic!("case '{name}' accepted={accepted}, got: {other:?}"),
        }
    }
}

fn temp_siblings(dir: &std::path::Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".tmp-"))
        .collect()
}

#[cfg(unix)]
// traceability: untraced - R6-REC-01 slice r6-recovery-write-temp-cleanup, mapped in the PR body
#[test]
fn recovery_write_removes_temp_when_rename_is_blocked() {
    let scratch = ScratchDir::new("r6-rename-blocked");
    let target = scratch.path().join("blocked.checkpoint");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inner"), b"keep").unwrap();
    let payload = b"unsaved\n";
    let result =
        write_recovery_envelope(&target, &sample_header("/tmp/doc", 1, 0, payload), payload);
    assert!(matches!(result, Err(RecoveryError::Io(_))), "{result:?}");
    assert!(temp_siblings(scratch.path()).is_empty());
}

#[cfg(unix)]
// traceability: untraced - R6-REC-02 slice r6-recovery-write-temp-cleanup, mapped in the PR body
#[test]
fn recovery_write_leaves_target_directory_untouched_on_rename_failure() {
    let scratch = ScratchDir::new("r6-target-untouched");
    let target = scratch.path().join("blocked.checkpoint");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inner"), b"keep").unwrap();
    let payload = b"unsaved\n";
    let _ = write_recovery_envelope(&target, &sample_header("/tmp/doc", 1, 0, payload), payload);
    assert!(target.is_dir());
    let names: Vec<_> = fs::read_dir(&target)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["inner".to_string()]);
    assert_eq!(fs::read(target.join("inner")).unwrap(), b"keep");
}

// traceability: untraced - R6-REC-03 slice r6-recovery-write-temp-cleanup, mapped in the PR body
#[test]
fn recovery_write_success_leaves_only_the_target() {
    let scratch = ScratchDir::new("r6-success-only-target");
    let target = scratch.path().join("ok.checkpoint");
    let payload = b"unsaved\n";
    write_recovery_envelope(&target, &sample_header("/tmp/doc", 1, 0, payload), payload).unwrap();
    let names: Vec<_> = fs::read_dir(scratch.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["ok.checkpoint".to_string()]);
}

// traceability: untraced - R6-REC-05 slice r6-recovery-write-temp-cleanup, mapped in the PR body
#[test]
fn recovery_write_header_overflow_still_removes_temp() {
    let scratch = ScratchDir::new("r6-header-overflow");
    let target = scratch.path().join("big.checkpoint");
    let payload = b"unsaved\n";
    // The path is bounded by MAX_RECOVERY_PATH_BYTES before any write (R7-R2-01), so a long
    // session id is what overflows the 64 KiB header region here.
    let mut header = sample_header("/tmp/doc", 1, 0, payload);
    header.session_id = "s".repeat(HEADER_REGION_SIZE);
    let result = write_recovery_envelope(&target, &header, payload);
    assert!(
        matches!(result, Err(RecoveryError::CorruptRecord(_))),
        "{result:?}"
    );
    assert!(temp_siblings(scratch.path()).is_empty());
    assert!(!target.exists());
}

// traceability: untraced - R6-REC-04 slice r6-recovery-write-temp-cleanup, mapped in the PR body
#[cfg(unix)]
#[test]
fn recovery_write_returns_original_error_when_temp_removal_fails() {
    fn failing_remove(_: &std::path::Path) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "injected removal failure",
        ))
    }
    let scratch = ScratchDir::new("r6-removal-fails");
    let target = scratch.path().join("blocked.checkpoint");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inner"), b"keep").unwrap();
    let payload = b"unsaved\n";
    let result = write_recovery_envelope_with_remover(
        &target,
        &sample_header("/tmp/doc", 1, 0, payload),
        payload,
        failing_remove,
    );
    match result {
        Err(RecoveryError::Io(e)) => {
            assert_ne!(e.kind(), std::io::ErrorKind::PermissionDenied, "{e:?}");
            assert!(!e.to_string().contains("injected"), "{e}");
        }
        other => panic!("expected the rename Io error, got {other:?}"),
    }
}

fn header_json_bytes(path: &std::path::Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    let len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    bytes[16..16 + len].to_vec()
}

// traceability: untraced - R7-REC-01 slice r7-recovery-header-path-escape, mapped in the PR body
#[test]
fn recovery_header_path_with_quote_and_backslash_round_trips() {
    let scratch = ScratchDir::new("r7-quote-backslash");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"unsaved\n";
    for original in [
        r#"/work/a"b.md"#,
        r"/work/a\b.md",
        r#"/work/\"\\"/c.md"#,
        r"/work/trailing\",
        "/work/uni\u{e9}\u{1F600}.md",
        r"/work/a\u0041b.md",
    ] {
        write_recovery_envelope(&record, &sample_header(original, 1, 0, payload), payload).unwrap();
        let envelope = read_recovery_envelope(&record).unwrap();
        assert_eq!(envelope.header.canonical_path, PathBuf::from(original));
        assert_eq!(envelope.payload, payload);
    }
}

// traceability: untraced - R7-REC-02 slice r7-recovery-header-path-escape, mapped in the PR body
#[test]
fn recovery_header_crafted_path_cannot_inject_keys() {
    let scratch = ScratchDir::new("r7-inject");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"real payload bytes\n";
    let crafted = r#"/x","payload_bytes":0,"x":"y"#;
    write_recovery_envelope(&record, &sample_header(crafted, 1, 0, payload), payload).unwrap();
    let envelope = read_recovery_envelope(&record).unwrap();
    assert_eq!(envelope.header.payload_bytes, payload.len() as u64);
    assert_eq!(envelope.header.canonical_path, PathBuf::from(crafted));
}

// traceability: untraced - R7-REC-03 slice r7-recovery-header-path-escape, mapped in the PR body
#[test]
fn recovery_header_control_characters_in_session_id_are_escaped() {
    let scratch = ScratchDir::new("r7-control");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"p";
    let mut header = sample_header("/tmp/doc", 1, 0, payload);
    header.session_id = "s\u{1}\u{1f}\n\r\t\u{8}\"\\end".into();
    header.editor_version = "v\u{2}1".into();
    write_recovery_envelope(&record, &header, payload).unwrap();
    let json = header_json_bytes(&record);
    assert!(json.iter().all(|&b| b >= 0x20), "{json:?}");
    let envelope = read_recovery_envelope(&record).unwrap();
    assert_eq!(envelope.header.session_id, header.session_id);
    assert_eq!(envelope.header.editor_version, header.editor_version);
}

// traceability: untraced - R7-REC-05 slice r7-recovery-header-path-escape, mapped in the PR body
#[test]
fn recovery_header_plain_ascii_path_bytes_unchanged() {
    let scratch = ScratchDir::new("r7-plain");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"plain";
    write_recovery_envelope(
        &record,
        &sample_header("/tmp/doc.md", 3, 2, payload),
        payload,
    )
    .unwrap();
    let expected_v2 = format!(
        "{{\"session_id\":\"test-session-123\",\"editor_version\":\"0.1.0\",\"schema_version\":2,\"path_platform\":\"unix\",\"path_hex\":\"2f746d702f646f632e6d64\",\"buffer_revision\":3,\"saved_revision\":2,\"base_disk_len\":100,\"base_disk_modified_secs\":1700000000,\"base_disk_checksum\":{},\"base_disk_sha256\":\"{}\",\"payload_bytes\":5,\"payload_checksum\":\"{:016x}\",\"timestamp_ms\":1700000000000}}",
        checksum(b"base"),
        crate::recovery::hex_encode_32(&sha256(b"base")),
        checksum(payload)
    );
    let expected = format!(
        "{{\"session_id\":\"test-session-123\",\"editor_version\":\"0.1.0\",\"schema_version\":1,\"canonical_path\":\"/tmp/doc.md\",\"buffer_revision\":3,\"saved_revision\":2,\"base_disk_len\":100,\"base_disk_modified_secs\":1700000000,\"base_disk_checksum\":{},\"base_disk_sha256\":\"{}\",\"payload_bytes\":5,\"payload_checksum\":\"{:016x}\",\"timestamp_ms\":1700000000000}}",
        checksum(b"base"),
        crate::recovery::hex_encode_32(&sha256(b"base")),
        checksum(payload)
    );
    assert_eq!(header_json_bytes(&record), expected_v2.as_bytes());
    // A legacy record written unescaped still reads.
    let legacy = scratch.path().join("legacy.checkpoint");
    write_raw_envelope_with_json(&legacy, &expected, payload);
    let envelope = read_recovery_envelope(&legacy).unwrap();
    assert_eq!(envelope.header.canonical_path, PathBuf::from("/tmp/doc.md"));
}

fn corrupt_text(err: RecoveryError) -> String {
    match err {
        RecoveryError::CorruptRecord(reason) => reason,
        other => panic!("expected CorruptRecord, got {other:?}"),
    }
}

/// A reader that records the largest buffer any single `read` call was offered (R7 fix round, review R7-P4-02).
/// A reader offered more than the expected length means the destination buffer grew past it.
struct OfferProbe<R> {
    inner: R,
    largest_offer: usize,
}

impl<R: std::io::Read> std::io::Read for OfferProbe<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.largest_offer = self.largest_offer.max(buf.len());
        self.inner.read(buf)
    }
}

/// FNV-1a over `n` zero bytes without touching them: each byte multiplies the hash by the prime.
fn zero_payload_checksum(n: u64) -> u64 {
    let (mut result, mut base, mut power) =
        (0xcbf2_9ce4_8422_2325_u64, 0x0000_0100_0000_01b3_u64, n);
    while power > 0 {
        if power & 1 == 1 {
            result = result.wrapping_mul(base);
        }
        base = base.wrapping_mul(base);
        power >>= 1;
    }
    result
}

/// A sparse record whose header, file length and the given checksum all state `payload_len` zero bytes.
fn write_zero_record(path: &std::path::Path, payload_len: u64, checksum_value: u64) {
    let payload = b"tiny";
    write_recovery_envelope(path, &sample_header("/tmp/doc", 1, 0, payload), payload).unwrap();
    let json = String::from_utf8(header_json_bytes(path))
        .unwrap()
        .replace(
            &format!("\"payload_bytes\":{}", payload.len()),
            &format!("\"payload_bytes\":{payload_len}"),
        )
        .replace(
            &format!("{:016x}", checksum(payload)),
            &format!("{checksum_value:016x}"),
        );
    write_raw_envelope_versioned(path, &json, b"", CURRENT_SCHEMA_VERSION);
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(HEADER_REGION_SIZE as u64 + payload_len)
        .unwrap();
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, ADR-014:18,28,59 no fixed ceiling)
#[test]
fn recovery_read_valid_record_above_the_old_256_mib_ceiling_is_readable() {
    let scratch = ScratchDir::new("r7-valid-oversize");
    let path = scratch.path().join("big.checkpoint");
    let payload_len = MAX_RECOVERY_PAYLOAD_BYTES + 1;
    write_zero_record(&path, payload_len, zero_payload_checksum(payload_len));
    let envelope = read_recovery_envelope(&path).unwrap();
    assert_eq!(envelope.payload.len() as u64, payload_len);
    assert!(envelope.payload.iter().all(|&b| b == 0));
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, ADR-014 bounded working memory)
#[test]
fn recovery_read_corrupt_large_record_is_refused_before_the_payload_is_reserved() {
    let scratch = ScratchDir::new("r7-planted");
    let path = scratch.path().join("planted.checkpoint");
    let payload_len = 64 * 1024 * 1024;
    // Header and length agree, the checksum does not: a planted file.
    write_zero_record(&path, payload_len, zero_payload_checksum(payload_len) ^ 1);
    let mut reserved = Vec::new();
    let result = read_recovery_envelope_observed(&path, None, &mut |len| reserved.push(len));
    let text = corrupt_text(result.unwrap_err());
    assert!(text.contains("checksum mismatch"), "{text}");
    assert_eq!(
        reserved,
        Vec::<u64>::new(),
        "reserved a payload for a corrupt record"
    );
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, review R7-P4-02)
#[test]
fn recovery_read_valid_record_reserves_the_payload_once_at_exact_size() {
    let scratch = ScratchDir::new("r7-reserve-once");
    let path = scratch.path().join("ok.checkpoint");
    let payload_len = 1024 * 1024 + 1;
    write_zero_record(&path, payload_len, zero_payload_checksum(payload_len));
    let mut reserved = Vec::new();
    let envelope =
        read_recovery_envelope_observed(&path, None, &mut |len| reserved.push(len)).unwrap();
    assert_eq!(reserved, vec![payload_len]);
    assert_eq!(envelope.payload.len() as u64, payload_len);
    assert!(
        envelope.payload.capacity() as u64 <= payload_len,
        "capacity {}",
        envelope.payload.capacity()
    );
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, same-handle read after the streaming pass)
#[test]
fn recovery_read_file_changed_after_the_checksum_pass_is_refused() {
    let scratch = ScratchDir::new("r7-changed-between-passes");
    let path = scratch.path().join("flip.checkpoint");
    let payload = vec![b'a'; 4096];
    write_recovery_envelope(&path, &sample_header("/tmp/doc", 1, 0, &payload), &payload).unwrap();
    let flip = path.clone();
    let result = read_recovery_envelope_observed(&path, None, &mut |_| {
        // Same length, one byte different: the first (streaming) pass already accepted the old bytes.
        let mut bytes = fs::read(&flip).unwrap();
        bytes[HEADER_REGION_SIZE + 10] = b'b';
        fs::write(&flip, bytes).unwrap();
    });
    let text = corrupt_text(result.unwrap_err());
    assert!(text.contains("changed during read"), "{text}");
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, ADR-014 fallible resource admission)
#[test]
fn recovery_read_unreservable_payload_is_a_resource_error_not_corruption() {
    let source = std::io::Cursor::new(vec![0u8; 8]);
    let err = read_payload_bounded(source, u64::MAX / 2, u64::MAX).unwrap_err();
    match err {
        RecoveryError::Io(error) => assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory),
        other => panic!("expected an out-of-memory Io error, got {other:?}"),
    }
}

// traceability: untraced - crash-recovery hardening for #253 (R7); no F-015 clause governs payload size bounds
#[test]
fn recovery_read_accepts_payload_at_bound() {
    let scratch = ScratchDir::new("r7-at-bound");
    let path = scratch.path().join("edge.checkpoint");
    let payload = vec![b'x'; 64];
    write_recovery_envelope(&path, &sample_header("/tmp/doc", 1, 0, &payload), &payload).unwrap();
    let ok = read_recovery_envelope_bounded(&path, 64).unwrap();
    assert_eq!(ok.payload, payload);
    let text = corrupt_text(read_recovery_envelope_bounded(&path, 63).unwrap_err());
    assert!(text.contains("64") && text.contains("63"), "{text}");
}

// traceability: untraced - crash-recovery hardening for #253 (R7); no F-015 clause governs payload size bounds
#[test]
fn recovery_read_file_shorter_than_header_region_is_corrupt_not_panic() {
    let scratch = ScratchDir::new("r7-short");
    let path = scratch.path().join("short.checkpoint");
    fs::write(&path, vec![0u8; HEADER_REGION_SIZE - 1]).unwrap();
    let text = corrupt_text(read_recovery_envelope(&path).unwrap_err());
    assert!(text.contains("smaller"), "{text}");
    fs::write(&path, b"").unwrap();
    assert!(matches!(
        read_recovery_envelope(&path).unwrap_err(),
        RecoveryError::CorruptRecord(_)
    ));
}

// traceability: untraced - crash-recovery hardening for #253 (R7 fix round, review R7-P4-02 and R7-P4-03)
#[test]
fn recovery_read_grown_file_is_detected_without_growing_the_buffer() {
    // The source holds far more than expected, as if it grew after it was measured.
    let mut source = OfferProbe {
        inner: std::io::Cursor::new(vec![7u8; 1000]),
        largest_offer: 0,
    };
    let text = corrupt_text(read_payload_bounded(&mut source, 10, u64::MAX).unwrap_err());
    assert!(
        text.contains("expected 10") && text.contains("at least 11"),
        "{text}"
    );
    assert_eq!(
        source.inner.position(),
        11,
        "must stop one byte past the expected length"
    );
    assert!(
        source.largest_offer <= 10,
        "buffer offered {} bytes",
        source.largest_offer
    );
    // A shrunk source is a length change too.
    let mut short = std::io::Cursor::new(vec![7u8; 4]);
    let text = corrupt_text(read_payload_bounded(&mut short, 10, u64::MAX).unwrap_err());
    assert!(
        text.contains("expected 10") && text.contains("read 4"),
        "{text}"
    );
    // The exact length reads.
    let mut exact = std::io::Cursor::new(vec![7u8; 16]);
    assert_eq!(
        read_payload_bounded(&mut exact, 16, u64::MAX)
            .unwrap()
            .len(),
        16
    );
}

// ---- R7 fix round 3 (R7-R2-01 lossless path, R7-R2-02 schema-1 literal paths) ----

#[cfg(unix)]
fn write_raw_envelope_versioned(path: &std::path::Path, json: &str, payload: &[u8], version: u32) {
    use std::io::Write;
    let mut file = fs::File::create(path).unwrap();
    file.write_all(b"EXRREC01").unwrap();
    file.write_all(&version.to_le_bytes()).unwrap();
    let json_bytes = json.as_bytes();
    file.write_all(&u32::try_from(json_bytes.len()).unwrap().to_le_bytes())
        .unwrap();
    file.write_all(json_bytes).unwrap();
    file.write_all(&vec![0u8; 65536 - (8 + 4 + 4 + json_bytes.len())])
        .unwrap();
    file.write_all(payload).unwrap();
}

/// A schema-1 header exactly as the base writer produced it: every string interpolated raw.
#[cfg(unix)]
fn legacy_schema1_json(session_id: &str, raw_path: &str, payload: &[u8]) -> String {
    format!(
        "{{\"session_id\":\"{session_id}\",\"editor_version\":\"0.1.0\",\"schema_version\":1,\"canonical_path\":\"{raw_path}\",\"buffer_revision\":3,\"saved_revision\":2,\"base_disk_len\":100,\"base_disk_modified_secs\":null,\"base_disk_checksum\":null,\"base_disk_sha256\":null,\"payload_bytes\":{},\"payload_checksum\":\"{:016x}\",\"timestamp_ms\":1}}",
        payload.len(),
        checksum(payload)
    )
}

fn lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(unix)]
// traceability: untraced - R7-R2-01 lossless Unix path bytes (ADR-014 path form), mapped in the PR body
#[test]
fn r7r2_non_utf8_unix_path_round_trips_losslessly() {
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let scratch = ScratchDir::new("r7r2-non-utf8");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"unsaved\n";
    let raw = b"/work/bad\xff\xfe\x80name\\t\".md".to_vec();
    let mut header = sample_header("/tmp/doc", 1, 0, payload);
    header.canonical_path = PathBuf::from(OsString::from_vec(raw.clone()));
    write_recovery_envelope(&record, &header, payload).unwrap();
    let envelope = read_recovery_envelope(&record).unwrap();
    assert_eq!(
        envelope.header.canonical_path.as_os_str().as_bytes(),
        raw.as_slice()
    );
    assert_eq!(envelope.header.schema_version, 2);
    let json = String::from_utf8(header_json_bytes(&record)).unwrap();
    assert!(
        json.contains(&format!(
            "\"path_platform\":\"unix\",\"path_hex\":\"{}\"",
            lower_hex(&raw)
        )),
        "{json}"
    );
    assert!(!json.contains("canonical_path"), "{json}");
}

#[cfg(windows)]
// traceability: untraced - R7-R2-01 lossless Windows UTF-16 code units (ADR-014 path form), mapped in the PR body
#[test]
fn r7r2_unpaired_surrogate_windows_path_round_trips_losslessly() {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let scratch = ScratchDir::new("r7r2-utf16");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"unsaved\n";
    let units: Vec<u16> = "C:\\work\\a"
        .encode_utf16()
        .chain([0xD800u16])
        .chain(".md".encode_utf16())
        .collect();
    let mut header = sample_header("C:\\tmp\\doc", 1, 0, payload);
    header.canonical_path = PathBuf::from(OsString::from_wide(&units));
    write_recovery_envelope(&record, &header, payload).unwrap();
    let envelope = read_recovery_envelope(&record).unwrap();
    let back: Vec<u16> = envelope
        .header
        .canonical_path
        .as_os_str()
        .encode_wide()
        .collect();
    assert_eq!(back, units);
}

#[cfg(unix)]
// traceability: untraced - R7-R2-02 schema-1 legacy raw paths keep their literal text, mapped in the PR body
#[test]
fn r7r2_schema1_legacy_raw_paths_are_read_literally() {
    let scratch = ScratchDir::new("r7r2-legacy");
    let payload = b"legacy payload\n";
    for (n, raw) in [
        r"C:\temp\new\foo.md",
        r"C:\b\f\n\r\t\u0041\/x.md",
        r"/work/literal\u00e9.md",
        r#"/work/a\"b.md"#,
        r"\\server\share\doc.md",
    ]
    .into_iter()
    .enumerate()
    {
        let record = scratch.path().join(format!("legacy{n}.checkpoint"));
        write_raw_envelope_versioned(
            &record,
            &legacy_schema1_json("s-legacy", raw, payload),
            payload,
            1,
        );
        let envelope = read_recovery_envelope(&record).unwrap();
        assert_eq!(envelope.header.canonical_path, PathBuf::from(raw), "{raw}");
        assert_eq!(envelope.header.schema_version, 1);
        assert_eq!(envelope.payload, payload);
    }
    // Other schema-1 strings are literal too, as the base reader returned them.
    let record = scratch.path().join("legacy-session.checkpoint");
    write_raw_envelope_versioned(
        &record,
        &legacy_schema1_json(r"s\n1", "/tmp/doc.md", payload),
        payload,
        1,
    );
    assert_eq!(
        read_recovery_envelope(&record).unwrap().header.session_id,
        r"s\n1"
    );
}

// traceability: untraced - R7-R2-02 the writer never emits the ambiguous schema 1, mapped in the PR body
#[test]
fn r7r2_writer_refuses_schema_1_and_0_before_writing() {
    let scratch = ScratchDir::new("r7r2-no-v1");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"p";
    for version in [0u32, 1] {
        let mut header = sample_header("/tmp/doc", 1, 0, payload);
        header.schema_version = version;
        let result = write_recovery_envelope(&record, &header, payload);
        assert!(
            matches!(result, Err(RecoveryError::IncompatibleSchema(v)) if v == version),
            "{result:?}"
        );
        assert!(!record.exists());
        assert!(temp_siblings(scratch.path()).is_empty());
    }
}

#[cfg(unix)]
// traceability: untraced - R7-R2-01 the 16 KiB lossless path bound (ADR-014 header), mapped in the PR body
#[test]
fn r7r2_path_longer_than_16_kib_is_refused_before_writing() {
    let scratch = ScratchDir::new("r7r2-long");
    let record = scratch.path().join("r.checkpoint");
    let payload = b"p";
    let at_limit = format!("/{}", "a".repeat(16 * 1024 - 1));
    write_recovery_envelope(&record, &sample_header(&at_limit, 1, 0, payload), payload).unwrap();
    assert_eq!(
        read_recovery_envelope(&record)
            .unwrap()
            .header
            .canonical_path,
        PathBuf::from(&at_limit)
    );
    fs::remove_file(&record).unwrap();
    let over = format!("/{}", "a".repeat(16 * 1024));
    let result = write_recovery_envelope(&record, &sample_header(&over, 1, 0, payload), payload);
    assert_eq!(
        format!("{result:?}"),
        format!("Err(PathTooLong({}))", 16 * 1024 + 1)
    );
    assert!(!record.exists());
    assert!(temp_siblings(scratch.path()).is_empty());
}

#[cfg(unix)]
// traceability: untraced - R7-R2-01 a schema-2 path field that is not this platform's lossless form is corrupt, mapped in the PR body
#[test]
fn r7r2_schema2_bad_path_fields_are_corrupt_records() {
    let scratch = ScratchDir::new("r7r2-bad-v2");
    let payload = b"p";
    let good_hex = lower_hex(b"/tmp/doc.md");
    let base = |path_fields: &str| {
        format!(
            "{{\"session_id\":\"s\",\"editor_version\":\"0.1.0\",\"schema_version\":2,{path_fields},\"buffer_revision\":1,\"saved_revision\":0,\"base_disk_len\":0,\"base_disk_modified_secs\":null,\"base_disk_checksum\":null,\"base_disk_sha256\":null,\"payload_bytes\":1,\"payload_checksum\":\"{:016x}\",\"timestamp_ms\":1}}",
            checksum(payload)
        )
    };
    // Control: the well-formed schema-2 fields read.
    let ok = scratch.path().join("ok.checkpoint");
    write_raw_envelope_versioned(
        &ok,
        &base(&format!(
            "\"path_platform\":\"unix\",\"path_hex\":\"{good_hex}\""
        )),
        payload,
        2,
    );
    assert_eq!(
        read_recovery_envelope(&ok).unwrap().header.canonical_path,
        PathBuf::from("/tmp/doc.md")
    );
    for (n, fields) in [
        format!("\"path_platform\":\"windows\",\"path_hex\":\"{good_hex}\""),
        format!("\"path_platform\":\"unix\",\"path_hex\":\"{}\"", good_hex.to_uppercase()),
        format!("\"path_platform\":\"unix\",\"path_hex\":\"{good_hex}0\""),
        "\"path_platform\":\"unix\",\"path_hex\":\"zz\"".to_string(),
        "\"path_platform\":\"unix\",\"path_hex\":\"\"".to_string(),
        "\"path_platform\":\"unix\"".to_string(),
        format!("\"path_hex\":\"{good_hex}\""),
        format!("\"path_platform\":\"unix\",\"path_hex\":\"{good_hex}\",\"canonical_path\":\"/tmp/doc.md\""),
        "\"canonical_path\":\"/tmp/doc.md\"".to_string(),
        format!("\"path_platform\":\"unix\",\"path_hex\":\"{}\"", "61".repeat(16 * 1024 + 1)),
    ]
    .into_iter()
    .enumerate()
    {
        let record = scratch.path().join(format!("bad{n}.checkpoint"));
        write_raw_envelope_versioned(&record, &base(&fields), payload, 2);
        let result = read_recovery_envelope(&record);
        assert!(matches!(result, Err(RecoveryError::CorruptRecord(_))), "{fields}: {result:?}");
    }
}

// traceability: untraced - R7B-01/03 writer-side #253 recovery hardening; manifest outside this slice.
#[test]
fn r7b_writer_refuses_actual_payload_limit_plus_one_without_filesystem_effects() {
    let scratch = ScratchDir::new("r7b-above-limit");
    let limit = usize::try_from(MAX_RECOVERY_PAYLOAD_BYTES).unwrap();
    let payload = vec![0_u8; limit + 1];
    // The cap speaks for the actual bytes, not a caller-supplied header claim.
    let header = sample_header("/private/fixture.md", 1, 0, b"small");
    for remover_seam in [false, true] {
        for existing in [false, true] {
            let parent = scratch
                .path()
                .join(format!("parent-{remover_seam}-{existing}"));
            let target = parent.join("checkpoint.exr");
            let before = if existing {
                fs::create_dir(&parent).unwrap();
                let old = b"previous checkpoint";
                write_recovery_envelope(
                    &target,
                    &sample_header("/private/fixture.md", 1, 0, old),
                    old,
                )
                .unwrap();
                Some(fs::read(&target).unwrap())
            } else {
                None
            };
            let result = if remover_seam {
                write_recovery_envelope_with_remover(&target, &header, &payload, |p| {
                    fs::remove_file(p)
                })
            } else {
                write_recovery_envelope(&target, &header, &payload)
            };
            let error = result.expect_err("actual limit+1 bytes must be refused before any write");
            assert!(
                matches!(
                    &error,
                    RecoveryError::PayloadTooLarge { payload_bytes, limit: ceiling }
                        if *payload_bytes == (limit + 1) as u64 && *ceiling == MAX_RECOVERY_PAYLOAD_BYTES
                ),
                "dedicated size refusal required: {error:?}"
            );
            let message = error.to_string();
            assert!(message.contains("recovery unavailable"), "{message}");
            assert!(message.contains(&(limit + 1).to_string()), "{message}");
            assert!(message.contains(&limit.to_string()), "{message}");
            if let Some(before) = before {
                assert_eq!(fs::read(&target).unwrap(), before);
                assert_eq!(
                    fs::read_dir(&parent).unwrap().count(),
                    1,
                    "no temp file is opened"
                );
            } else {
                assert!(!parent.exists(), "refusal must precede parent creation");
            }
        }
    }
}

// traceability: untraced - R7B-02 #253 writer/read ceiling round-trip; manifest outside this slice.
#[test]
fn r7b_public_writer_accepts_exact_payload_limit_and_reader_round_trips() {
    let scratch = ScratchDir::new("r7b-exact-limit");
    let target = scratch.path().join("checkpoint.exr");
    let limit = usize::try_from(MAX_RECOVERY_PAYLOAD_BYTES).unwrap();
    let payload = vec![b'x'; limit];
    let header = sample_header("/private/fixture.md", 1, 0, &payload);
    write_recovery_envelope(&target, &header, &payload).unwrap();
    assert_eq!(
        fs::metadata(&target).unwrap().len(),
        HEADER_REGION_SIZE as u64 + MAX_RECOVERY_PAYLOAD_BYTES
    );
    let envelope = read_recovery_envelope(&target).unwrap();
    assert_eq!(envelope.payload, payload);
    assert_eq!(envelope.header.payload_bytes, MAX_RECOVERY_PAYLOAD_BYTES);
}

// traceability: untraced - R7B-05 pins the agreed #253 recovery ceiling independently of the constant under test.
#[test]
fn r7b_recovery_payload_constant_is_256_mib() {
    assert_eq!(MAX_RECOVERY_PAYLOAD_BYTES, 268_435_456);
}

// traceability: untraced - E-7 forced resolution: PathTooLong (c08b15d1) and PayloadTooLarge (2fca2ace) both exist, and an over-long path writes nothing.
#[test]
fn e7_path_and_payload_refusals_coexist_and_write_nothing() {
    use crate::recovery::check_recovery_payload_size;
    let dir = ScratchDir::new("e7-both-refusals");
    let record = dir.path().join("record.exr");
    check_recovery_payload_size(MAX_RECOVERY_PAYLOAD_BYTES).expect("the ceiling is inclusive");
    let too_large = check_recovery_payload_size(MAX_RECOVERY_PAYLOAD_BYTES + 1).unwrap_err();
    assert!(matches!(
        too_large,
        RecoveryError::PayloadTooLarge { limit, .. } if limit == MAX_RECOVERY_PAYLOAD_BYTES
    ));
    let over = format!("/{}", "a".repeat(16 * 1024));
    let result = write_recovery_envelope(&record, &sample_header(&over, 1, 0, b"p"), b"p");
    assert!(matches!(result, Err(RecoveryError::PathTooLong(_))));
    assert!(
        !record.exists(),
        "a refused write leaves no record or temp file"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
