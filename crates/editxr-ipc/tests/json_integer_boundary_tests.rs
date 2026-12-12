//! Slice-local #253 hardening of the existing f64 JSON integer accessors.
//! No feature-manifest anchor is authorized; parser/storage precision is unchanged.

use editxr_ipc::json::JsonValue;

const SIGNED_UPPER: f64 = 9_223_372_036_854_775_808.0;
const UNSIGNED_UPPER: f64 = 18_446_744_073_709_551_616.0;

// traceability: untraced - B8-05-01, #253 accessor hardening outside an authorized feature-manifest row (EX-253).
// mutant: M1 restore the inclusive u64::MAX-as-f64 upper guard.
#[test]
fn unsigned_upper_is_exclusive_for_numbers_and_parsed_decimals() {
    for n in [UNSIGNED_UPPER, f64::from_bits(UNSIGNED_UPPER.to_bits() + 1)] {
        assert_eq!(JsonValue::Number(n).as_u64(), None, "unsigned upper {n}");
    }
    // u64::MAX itself rounds up in the intentional f64 storage model.
    for decimal in ["18446744073709551616", "18446744073709551615"] {
        let value = JsonValue::parse(decimal).expect("valid JSON decimal");
        assert_eq!(value, JsonValue::Number(UNSIGNED_UPPER));
        assert_eq!(value.as_u64(), None, "parsed unsigned upper {decimal}");
    }
}

// traceability: untraced - B8-05-02, #253 accessor hardening outside an authorized feature-manifest row (EX-253).
// mutant: M2 restore the inclusive i64::MAX-as-f64 upper guard.
#[test]
fn signed_upper_is_exclusive_for_numbers_and_parsed_decimals() {
    for n in [SIGNED_UPPER, f64::from_bits(SIGNED_UPPER.to_bits() + 1)] {
        assert_eq!(JsonValue::Number(n).as_i64(), None, "signed upper {n}");
    }
    for decimal in ["9223372036854775808", "9223372036854775807"] {
        let value = JsonValue::parse(decimal).expect("valid JSON decimal");
        assert_eq!(value, JsonValue::Number(SIGNED_UPPER));
        assert_eq!(value.as_i64(), None, "parsed signed upper {decimal}");
    }
}

// traceability: untraced - B8-05-01..03, #253 preserved conversion/rejection controls without feature-manifest authority (EX-253).
// mutant: M3 replace valid signed/unsigned conversions with None.
#[test]
fn valid_predecessor_and_existing_rejection_controls() {
    for (n, signed, unsigned) in [(0.0, 0_i64, 0_u64), (-0.0, 0, 0), (42.0, 42, 42)] {
        assert_eq!(JsonValue::Number(n).as_i64(), Some(signed));
        assert_eq!(JsonValue::Number(n).as_u64(), Some(unsigned));
    }
    let signed_predecessor = f64::from_bits(SIGNED_UPPER.to_bits() - 1);
    let unsigned_predecessor = f64::from_bits(UNSIGNED_UPPER.to_bits() - 1);
    assert_eq!(
        signed_predecessor.to_bits(),
        (SIGNED_UPPER - 1024.0).to_bits()
    );
    assert_eq!(
        unsigned_predecessor.to_bits(),
        (UNSIGNED_UPPER - 2048.0).to_bits()
    );
    assert_eq!(
        JsonValue::Number(signed_predecessor).as_i64(),
        Some(9_223_372_036_854_774_784)
    );
    assert_eq!(
        JsonValue::Number(signed_predecessor).as_u64(),
        Some(9_223_372_036_854_774_784)
    );
    assert_eq!(
        JsonValue::Number(unsigned_predecessor).as_u64(),
        Some(18_446_744_073_709_549_568)
    );
    assert_eq!(JsonValue::Number(unsigned_predecessor).as_i64(), None);
    assert_eq!(JsonValue::Number(-SIGNED_UPPER).as_i64(), Some(i64::MIN));
    assert_eq!(
        JsonValue::parse("-9223372036854775808").unwrap().as_i64(),
        Some(i64::MIN)
    );
    for (decimal, expected) in [
        ("9223372036854774784", 9_223_372_036_854_774_784_u64),
        ("18446744073709549568", 18_446_744_073_709_549_568),
    ] {
        assert_eq!(JsonValue::parse(decimal).unwrap().as_u64(), Some(expected));
    }
    let below_min = f64::from_bits((-SIGNED_UPPER).to_bits() + 1);
    assert!(below_min < -SIGNED_UPPER);
    assert_eq!(JsonValue::Number(below_min).as_i64(), None);
    assert_eq!(JsonValue::Number(-SIGNED_UPPER).as_u64(), None);
    assert_eq!(JsonValue::Number(-1.0).as_i64(), Some(-1));
    assert_eq!(JsonValue::Number(-1.0).as_u64(), None);
    for n in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.5, -0.5, 42.25] {
        assert_eq!(JsonValue::Number(n).as_i64(), None, "signed invalid {n}");
        assert_eq!(JsonValue::Number(n).as_u64(), None, "unsigned invalid {n}");
    }
    for value in [
        JsonValue::Null,
        JsonValue::Bool(false),
        JsonValue::Bool(true),
        JsonValue::String("42".into()),
        JsonValue::Array(vec![]),
        JsonValue::Object(vec![]),
    ] {
        assert_eq!(value.as_i64(), None);
        assert_eq!(value.as_u64(), None);
    }
}
