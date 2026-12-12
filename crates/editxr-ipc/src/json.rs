//! Bounded, dependency-free JSON representation and parser (spec §19, §19A).
//!
//! Provides a safe, minimal JSON parser and serializer without external
//! dependencies (preserving `deny.toml` and workspace policy).

use core::fmt;

use crate::limits::Limits;

/// A parsed JSON value.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    /// JSON null.
    Null,
    /// JSON boolean (`true` or `false`).
    Bool(bool),
    /// JSON integer or floating point number.
    Number(f64),
    /// JSON string.
    String(String),
    /// JSON array of values.
    Array(Vec<JsonValue>),
    /// JSON object key-value pairs. Key order is preserved.
    Object(Vec<(String, JsonValue)>),
}

/// Why JSON parsing failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    /// Unexpected end of input while parsing.
    UnexpectedEof,
    /// Unexpected character at byte offset.
    UnexpectedChar {
        /// Character encountered.
        found: char,
        /// Byte offset in source string.
        offset: usize,
    },
    /// Invalid escape sequence in string literal.
    InvalidEscape {
        /// Byte offset of the escape.
        offset: usize,
    },
    /// Invalid numeric literal.
    InvalidNumber {
        /// Byte offset of the number.
        offset: usize,
    },
    /// Trailing characters after root value.
    TrailingCharacters {
        /// Byte offset of first trailing character.
        offset: usize,
    },
    /// Arrays and objects nest deeper than the configured bound.
    DepthExceeded {
        /// Byte offset of the container that went past the bound.
        offset: usize,
        /// The bound, as [`Limits::max_depth`].
        max_depth: usize,
    },
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of JSON input"),
            Self::UnexpectedChar { found, offset } => {
                write!(f, "unexpected character {found:?} at byte offset {offset}")
            }
            Self::InvalidEscape { offset } => {
                write!(f, "invalid escape sequence at byte offset {offset}")
            }
            Self::InvalidNumber { offset } => {
                write!(f, "invalid number literal at byte offset {offset}")
            }
            Self::TrailingCharacters { offset } => {
                write!(
                    f,
                    "trailing characters after JSON value at byte offset {offset}"
                )
            }
            Self::DepthExceeded { offset, max_depth } => {
                write!(
                    f,
                    "JSON nesting deeper than {max_depth} levels at byte offset {offset}"
                )
            }
        }
    }
}

impl std::error::Error for JsonError {}

impl JsonValue {
    /// Parses a complete JSON string into a [`JsonValue`].
    ///
    /// # Errors
    ///
    /// Returns [`JsonError`] if the input is malformed, contains trailing
    /// characters, or nests deeper than [`Limits::DEFAULT_MAX_DEPTH`].
    pub fn parse(input: &str) -> Result<Self, JsonError> {
        Self::parse_with_limits(input, &Limits::default())
    }

    /// Parses like [`JsonValue::parse`], with the nesting bound taken from
    /// `limits.max_depth` (INV-011, spec §19.3).
    ///
    /// A container at nesting level `max_depth` is accepted; one level past it
    /// is [`JsonError::DepthExceeded`]. Scalars do not count as a level.
    /// `max_depth` is clamped to [`Limits::MAX_DEPTH_CEILING`] first.
    ///
    /// # Errors
    ///
    /// Returns [`JsonError`] if the input is malformed, contains trailing
    /// characters, or nests deeper than `limits.max_depth`.
    pub fn parse_with_limits(input: &str, limits: &Limits) -> Result<Self, JsonError> {
        let mut parser = Parser::new(input, limits.effective_max_depth());
        let val = parser.parse_value(0)?;
        parser.skip_whitespace();
        if !parser.is_eof() {
            return Err(JsonError::TrailingCharacters {
                offset: parser.offset(),
            });
        }
        Ok(val)
    }

    /// Returns string slice if this is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns `i64` if this is a numeric value that fits in `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            #[allow(clippy::cast_possible_truncation)]
            Self::Number(n)
                if n.fract() == 0.0
                    && *n >= (i64::MIN as f64)
                    && *n < 9_223_372_036_854_775_808.0 =>
            {
                Some(*n as i64)
            }
            _ => None,
        }
    }

    /// Returns `u64` if this is a non-negative integer value that fits in `u64`.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Self::Number(n)
                if n.fract() == 0.0 && *n >= 0.0 && *n < 18_446_744_073_709_551_616.0 =>
            {
                Some(*n as u64)
            }
            _ => None,
        }
    }

    /// Returns `bool` if this is a boolean.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns slice of values if this is an array.
    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    /// Returns key-value pairs if this is an object.
    pub fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            Self::Object(obj) => Some(obj.as_slice()),
            _ => None,
        }
    }

    /// Looks up a key in an object.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            Self::Object(pairs) => {
                for (k, v) in pairs {
                    if k == key {
                        return Some(v);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Serializes value to a compact JSON string.
    pub fn serialize(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(n) => {
                if n.fract() == 0.0 {
                    #[allow(clippy::cast_possible_truncation)]
                    let i = *n as i64;
                    out.push_str(&i.to_string());
                } else {
                    out.push_str(&n.to_string());
                }
            }
            Self::String(s) => escape_string_into(s, out),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(pairs) => {
                out.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    escape_string_into(k, out);
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

/// Escapes a string slice into a valid JSON string literal and appends to `out`.
pub fn escape_string_into(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Escapes a string slice into a new JSON string literal.
pub fn escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    escape_string_into(s, &mut out);
    out
}

struct Parser<'a> {
    chars: Vec<(usize, char)>,
    pos: usize,
    input_len: usize,
    max_depth: usize,
    _marker: core::marker::PhantomData<&'a str>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str, max_depth: usize) -> Self {
        Self {
            chars: input.char_indices().collect(),
            pos: 0,
            input_len: input.len(),
            max_depth,
            _marker: core::marker::PhantomData,
        }
    }

    fn offset(&self) -> usize {
        if self.pos < self.chars.len() {
            self.chars[self.pos].0
        } else {
            self.input_len
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.chars.len()
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).map(|&(_, c)| c)
    }

    fn advance(&mut self) -> Option<char> {
        if self.pos < self.chars.len() {
            let c = self.chars[self.pos].1;
            self.pos += 1;
            Some(c)
        } else {
            None
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(c) = self.peek() {
            if c == ' ' || c == '\t' || c == '\n' || c == '\r' {
                self.advance();
            } else {
                break;
            }
        }
    }

    /// `depth` is how many arrays and objects enclose this value: 0 at the root.
    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.skip_whitespace();
        let Some(c) = self.peek() else {
            return Err(JsonError::UnexpectedEof);
        };

        match c {
            'n' => self.parse_null(),
            't' | 'f' => self.parse_bool(),
            '"' => self.parse_string().map(JsonValue::String),
            '[' => self.parse_array(depth),
            '{' => self.parse_object(depth),
            '-' | '0'..='9' => self.parse_number(),
            other => Err(JsonError::UnexpectedChar {
                found: other,
                offset: self.offset(),
            }),
        }
    }

    fn parse_null(&mut self) -> Result<JsonValue, JsonError> {
        let offset = self.offset();
        for expected in ['n', 'u', 'l', 'l'] {
            if self.advance() != Some(expected) {
                return Err(JsonError::UnexpectedChar {
                    found: self.peek().unwrap_or('\0'),
                    offset,
                });
            }
        }
        Ok(JsonValue::Null)
    }

    fn parse_bool(&mut self) -> Result<JsonValue, JsonError> {
        let offset = self.offset();
        if self.peek() == Some('t') {
            for expected in ['t', 'r', 'u', 'e'] {
                if self.advance() != Some(expected) {
                    return Err(JsonError::UnexpectedChar {
                        found: self.peek().unwrap_or('\0'),
                        offset,
                    });
                }
            }
            Ok(JsonValue::Bool(true))
        } else {
            for expected in ['f', 'a', 'l', 's', 'e'] {
                if self.advance() != Some(expected) {
                    return Err(JsonError::UnexpectedChar {
                        found: self.peek().unwrap_or('\0'),
                        offset,
                    });
                }
            }
            Ok(JsonValue::Bool(false))
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        let quote_offset = self.offset();
        let Some(first) = self.advance() else {
            return Err(JsonError::UnexpectedEof);
        };
        if first != '"' {
            return Err(JsonError::UnexpectedChar {
                found: first,
                offset: quote_offset,
            });
        }

        let mut s = String::new();
        while let Some(c) = self.advance() {
            match c {
                '"' => return Ok(s),
                '\\' => {
                    let esc_offset = self.offset().saturating_sub(1);
                    let esc = self.advance().ok_or(JsonError::UnexpectedEof)?;
                    match esc {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        '/' => s.push('/'),
                        'b' => s.push('\x08'),
                        'f' => s.push('\x0C'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        'u' => {
                            let unit = self.parse_u16_hex(esc_offset)?;
                            let ch = match unit {
                                0xD800..=0xDBFF => {
                                    if self.peek() != Some('\\') {
                                        return Err(if self.is_eof() {
                                            JsonError::UnexpectedEof
                                        } else {
                                            JsonError::InvalidEscape { offset: esc_offset }
                                        });
                                    }
                                    self.advance();
                                    match self.advance() {
                                        Some('u') => {}
                                        Some(_) => {
                                            return Err(JsonError::InvalidEscape {
                                                offset: esc_offset,
                                            });
                                        }
                                        None => return Err(JsonError::UnexpectedEof),
                                    }
                                    let low = self.parse_u16_hex(esc_offset)?;
                                    if !(0xDC00..=0xDFFF).contains(&low) {
                                        return Err(JsonError::InvalidEscape {
                                            offset: esc_offset,
                                        });
                                    }
                                    let code_point = 0x10000
                                        + ((u32::from(unit) - 0xD800) << 10)
                                        + (u32::from(low) - 0xDC00);
                                    char::from_u32(code_point)
                                        .ok_or(JsonError::InvalidEscape { offset: esc_offset })?
                                }
                                0xDC00..=0xDFFF => {
                                    return Err(JsonError::InvalidEscape { offset: esc_offset });
                                }
                                _ => char::from_u32(u32::from(unit))
                                    .ok_or(JsonError::InvalidEscape { offset: esc_offset })?,
                            };
                            s.push(ch);
                        }
                        _ => return Err(JsonError::InvalidEscape { offset: esc_offset }),
                    }
                }
                c => s.push(c),
            }
        }
        Err(JsonError::UnexpectedEof)
    }

    fn parse_u16_hex(&mut self, esc_offset: usize) -> Result<u16, JsonError> {
        let mut hex = String::with_capacity(4);
        for _ in 0..4 {
            let ch = self.advance().ok_or(JsonError::UnexpectedEof)?;
            if !ch.is_ascii_hexdigit() {
                return Err(JsonError::InvalidEscape { offset: esc_offset });
            }
            hex.push(ch);
        }
        u16::from_str_radix(&hex, 16).map_err(|_| JsonError::InvalidEscape { offset: esc_offset })
    }

    /// Fails when the nesting level this container opens is past the bound.
    fn enter_container(&self, depth: usize) -> Result<(), JsonError> {
        if depth >= self.max_depth {
            return Err(JsonError::DepthExceeded {
                offset: self.offset(),
                max_depth: self.max_depth,
            });
        }
        Ok(())
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.enter_container(depth)?;
        self.advance(); // consume '['
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(']') {
            self.advance();
            return Ok(JsonValue::Array(items));
        }

        loop {
            let item = self.parse_value(depth + 1)?;
            items.push(item);
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.advance();
                }
                Some(']') => {
                    self.advance();
                    break;
                }
                Some(other) => {
                    return Err(JsonError::UnexpectedChar {
                        found: other,
                        offset: self.offset(),
                    });
                }
                None => return Err(JsonError::UnexpectedEof),
            }
        }
        Ok(JsonValue::Array(items))
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        self.enter_container(depth)?;
        self.advance(); // consume '{'
        let mut pairs = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some('}') {
            self.advance();
            return Ok(JsonValue::Object(pairs));
        }

        loop {
            self.skip_whitespace();
            let Some(c) = self.peek() else {
                return Err(JsonError::UnexpectedEof);
            };
            if c != '"' {
                return Err(JsonError::UnexpectedChar {
                    found: c,
                    offset: self.offset(),
                });
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            let Some(sep) = self.advance() else {
                return Err(JsonError::UnexpectedEof);
            };
            if sep != ':' {
                return Err(JsonError::UnexpectedChar {
                    found: sep,
                    offset: self.offset().saturating_sub(1),
                });
            }
            let val = self.parse_value(depth + 1)?;
            pairs.push((key, val));
            self.skip_whitespace();
            match self.peek() {
                Some(',') => {
                    self.advance();
                }
                Some('}') => {
                    self.advance();
                    break;
                }
                Some(other) => {
                    return Err(JsonError::UnexpectedChar {
                        found: other,
                        offset: self.offset(),
                    });
                }
                None => return Err(JsonError::UnexpectedEof),
            }
        }
        Ok(JsonValue::Object(pairs))
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let offset = self.offset();
        let mut num_str = String::new();

        if self.peek() == Some('-') {
            num_str.push(self.advance().unwrap());
        }

        let mut has_digits = false;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                num_str.push(self.advance().unwrap());
                has_digits = true;
            } else {
                break;
            }
        }

        if !has_digits {
            return Err(JsonError::InvalidNumber { offset });
        }

        if self.peek() == Some('.') {
            num_str.push(self.advance().unwrap());
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    num_str.push(self.advance().unwrap());
                } else {
                    break;
                }
            }
        }

        if let Some('e' | 'E') = self.peek() {
            num_str.push(self.advance().unwrap());
            if let Some('+' | '-') = self.peek() {
                num_str.push(self.advance().unwrap());
            }
            while let Some(c) = self.peek() {
                if c.is_ascii_digit() {
                    num_str.push(self.advance().unwrap());
                } else {
                    break;
                }
            }
        }

        let val: f64 = num_str
            .parse()
            .map_err(|_| JsonError::InvalidNumber { offset })?;
        Ok(JsonValue::Number(val))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // traceability: untraced - unit test for zero-dependency JSON parser primitives
    #[test]
    fn parse_and_serialize_primitives() {
        let v = JsonValue::parse("null").unwrap();
        assert_eq!(v, JsonValue::Null);
        assert_eq!(v.serialize(), "null");

        let v = JsonValue::parse("true").unwrap();
        assert_eq!(v, JsonValue::Bool(true));
        assert_eq!(v.serialize(), "true");

        let v = JsonValue::parse("123").unwrap();
        assert_eq!(v.as_u64(), Some(123));
        assert_eq!(v.as_i64(), Some(123));
        assert_eq!(v.serialize(), "123");

        let v = JsonValue::parse("\"hello \\\"world\\\"\\n\"").unwrap();
        assert_eq!(v.as_str(), Some("hello \"world\"\n"));
    }

    // traceability: untraced - unit test for zero-dependency JSON parser nested structures
    #[test]
    fn parse_and_serialize_complex() {
        let src = r#"{"name":"editxr","revision":42,"tools":["editor_info","document_outline"]}"#;
        let v = JsonValue::parse(src).unwrap();
        assert_eq!(v.get("name").and_then(|x| x.as_str()), Some("editxr"));
        assert_eq!(v.get("revision").and_then(|x| x.as_u64()), Some(42));
        let tools = v.get("tools").and_then(|x| x.as_array()).unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].as_str(), Some("editor_info"));
        assert_eq!(v.serialize(), src);
    }

    // traceability: untraced - unit test for zero-dependency JSON parser error paths
    #[test]
    fn parse_errors() {
        assert!(matches!(
            JsonValue::parse("{"),
            Err(JsonError::UnexpectedEof)
        ));
        assert!(matches!(
            JsonValue::parse("xyz"),
            Err(JsonError::UnexpectedChar {
                found: 'x',
                offset: 0
            })
        ));
        assert!(matches!(
            JsonValue::parse("123 abc"),
            Err(JsonError::TrailingCharacters { offset: 4 })
        ));
    }

    /// `depth` nested arrays: `[[[...]]]`.
    fn nested_arrays(depth: usize) -> String {
        format!("{}{}", "[".repeat(depth), "]".repeat(depth))
    }

    /// `depth` nested objects: `{"a":{"a":...null...}}`.
    fn nested_objects(depth: usize) -> String {
        format!("{}null{}", "{\"a\":".repeat(depth), "}".repeat(depth))
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn arrays_nested_to_the_default_limit_parse() {
        assert_eq!(Limits::default().max_depth, 64);
        assert!(JsonValue::parse(&nested_arrays(64)).is_ok());
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn arrays_nested_one_past_the_default_limit_are_rejected() {
        assert_eq!(
            JsonValue::parse(&nested_arrays(65)),
            Err(JsonError::DepthExceeded {
                offset: 64,
                max_depth: 64
            })
        );
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn objects_nested_to_the_default_limit_parse() {
        assert!(JsonValue::parse(&nested_objects(64)).is_ok());
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn objects_nested_one_past_the_default_limit_are_rejected() {
        assert!(matches!(
            JsonValue::parse(&nested_objects(65)),
            Err(JsonError::DepthExceeded { max_depth: 64, .. })
        ));
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn arrays_and_objects_count_toward_one_shared_depth() {
        // 32 arrays inside 33 objects is 65 levels: one past the bound.
        let at_limit = format!(
            "{}{}null{}{}",
            "[{\"a\":".repeat(32),
            "{\"a\":",
            "}".repeat(33),
            "]".repeat(32)
        );
        assert!(matches!(
            JsonValue::parse(&at_limit),
            Err(JsonError::DepthExceeded { .. })
        ));
        let one_less = format!("{}null{}", "[{\"a\":".repeat(32), "}]".repeat(32));
        assert!(JsonValue::parse(&one_less).is_ok());
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn the_bound_is_read_from_the_limits_argument() {
        let limits = Limits {
            max_depth: 3,
            ..Limits::default()
        };
        assert!(JsonValue::parse_with_limits(&nested_arrays(3), &limits).is_ok());
        assert!(matches!(
            JsonValue::parse_with_limits(&nested_arrays(4), &limits),
            Err(JsonError::DepthExceeded { max_depth: 3, .. })
        ));
        // The same input is fine under the default bound.
        assert!(JsonValue::parse(&nested_arrays(4)).is_ok());
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn a_max_depth_above_the_ceiling_is_clamped() {
        let limits = Limits {
            max_depth: usize::MAX,
            ..Limits::default()
        };
        assert_eq!(limits.effective_max_depth(), Limits::MAX_DEPTH_CEILING);
        assert!(
            JsonValue::parse_with_limits(&nested_arrays(Limits::MAX_DEPTH_CEILING), &limits)
                .is_ok()
        );
        assert!(matches!(
            JsonValue::parse_with_limits(&nested_arrays(Limits::MAX_DEPTH_CEILING + 1), &limits),
            Err(JsonError::DepthExceeded {
                max_depth: Limits::MAX_DEPTH_CEILING,
                ..
            })
        ));
        // A hostile megabyte under an unbounded setting is still an error.
        assert!(matches!(
            JsonValue::parse_with_limits(&"[".repeat(1024 * 1024), &limits),
            Err(JsonError::DepthExceeded { .. })
        ));
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn a_megabyte_of_open_brackets_is_an_error_and_not_a_stack_overflow() {
        // The reported input: about one million `[`. Before the bound this
        // recursed until the stack overflowed and the process aborted.
        let hostile = "[".repeat(1024 * 1024);
        assert!(matches!(
            JsonValue::parse(&hostile),
            Err(JsonError::DepthExceeded { .. })
        ));
    }

    // traceability: untraced - INV-011 bound on JSON nesting (editxr #255)
    #[test]
    fn the_depth_error_names_both_numbers() {
        let msg = JsonValue::parse(&nested_arrays(65))
            .unwrap_err()
            .to_string();
        assert!(msg.contains("64"), "the bound: {msg}");
        assert!(msg.contains("byte offset 64"), "the offset: {msg}");
        assert!(msg.contains("nesting"), "the cause: {msg}");
    }

    // traceability: F-060 - F-060-UBI-31 escaped UTF-16 surrogate pair decoding
    // mutant: reject surrogate pairs instead of combining high+low escapes
    #[test]
    fn valid_escaped_utf16_surrogate_pairs_decode_to_single_scalar() {
        let emoji = JsonValue::parse(r#""\uD83D\uDE00""#).expect("uppercase surrogate pair");
        assert_eq!(emoji.as_str(), Some("\u{1F600}"));
        assert_eq!(emoji.as_str().unwrap().chars().count(), 1);

        let lower = JsonValue::parse(r#""\ud83d\ude00""#).expect("lowercase surrogate pair");
        assert_eq!(lower.as_str(), Some("😀"));

        let min_astral = JsonValue::parse(r#""\uD800\uDC00""#).expect("U+10000 boundary");
        assert_eq!(min_astral.as_str(), Some("\u{10000}"));

        let max_astral = JsonValue::parse(r#""\uDBFF\uDFFF""#).expect("U+10FFFF boundary");
        assert_eq!(max_astral.as_str(), Some("\u{10FFFF}"));

        let multi = JsonValue::parse(r#"{"\uD83D\uDE00":"a\uD83D\uDE00\uD83C\uDF89\u0041"}"#)
            .expect("adjacent surrogate pairs and BMP in object");
        assert_eq!(multi.get("😀").and_then(JsonValue::as_str), Some("a😀🎉A"));
    }

    // traceability: F-060 - F-060-UNW-29 reject lone/reversed/malformed UTF-16 surrogates
    // mutant: M2 accept lone high surrogate or reversed surrogate pair in json.rs
    #[test]
    fn invalid_or_lone_utf16_surrogates_are_rejected() {
        let invalid_cases = [
            r#""\uD800""#,       // lone high surrogate at end
            r#""\uDBFF""#,       // lone high surrogate max
            r#""\uDC00""#,       // lone low surrogate min
            r#""\uDFFF""#,       // lone low surrogate max
            r#""\uDE00\uD83D""#, // reversed low then high
            r#""\uD83D\u0041""#, // high followed by BMP escape
            r#""\uD83D\uD83D""#, // two high surrogates
            r#""\uD83D\n""#,     // high followed by non-u escape
            r#""\uD83Dx""#,      // high followed by literal char
            r#""\u+041""#,       // plus sign in hex
        ];
        for raw in invalid_cases {
            assert!(
                matches!(JsonValue::parse(raw), Err(JsonError::InvalidEscape { .. })),
                "expected InvalidEscape for {raw}, got {:?}",
                JsonValue::parse(raw)
            );
        }
        assert!(matches!(
            JsonValue::parse(r#""\uD83D\uDE"#),
            Err(JsonError::UnexpectedEof)
        ));
    }

    // traceability: F-060 - F-060 A-12 surrogate-pair decoding preserves max_depth nesting limits
    // mutant: bypass max_depth check when parsing nested objects containing surrogate pairs
    #[test]
    fn surrogate_pairs_preserve_max_depth_limits() {
        let limits = Limits {
            max_depth: 3,
            ..Limits::default()
        };
        let ok_nested = r#"[[["\uD83D\uDE00"]]]"#;
        assert!(JsonValue::parse_with_limits(ok_nested, &limits).is_ok());
        let too_deep = r#"[[[["\uD83D\uDE00"]]]]"#;
        assert!(matches!(
            JsonValue::parse_with_limits(too_deep, &limits),
            Err(JsonError::DepthExceeded { max_depth: 3, .. })
        ));
    }
}
