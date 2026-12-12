//! This lexical, function-local check is not Rust name or data-flow analysis.
//! Like the original script, it misses aliases, paths passed between functions,
//! indirect spawns, nonliteral modes, and operations outside recognized functions.
//! A later shared-writer call for the same name suppresses a finding even if it
//! is unrelated; executable modes set outside the chmod statement may be missed.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct Token<'a> {
    text: &'a str,
    start: usize,
}

fn tokens(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let mut result = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i..].starts_with(b"//") {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            i += 2;
            let mut depth = 1;
            while i < bytes.len() && depth > 0 {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            let raw = if bytes[i] == b'r' {
                Some(i + 1)
            } else if bytes[i..].starts_with(b"br") {
                Some(i + 2)
            } else {
                None
            };
            let mut quote = raw.unwrap_or(i);
            while quote < bytes.len() && bytes[quote] == b'#' {
                quote += 1;
            }
            if let Some(raw_start) = raw.filter(|_| bytes.get(quote) == Some(&b'"')) {
                let hashes = quote - raw_start;
                i = quote + 1;
                while i < bytes.len() {
                    if bytes[i] == b'"'
                        && bytes.get(i + 1..i + 1 + hashes) == Some(&bytes[quote - hashes..quote])
                    {
                        i += 1 + hashes;
                        break;
                    }
                    i += 1;
                }
            } else if bytes[i] == b'"' || bytes[i..].starts_with(b"b\"") {
                i += if bytes[i] == b'b' { 2 } else { 1 };
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            } else if bytes[i] == b'\''
                && ((bytes.get(i + 2) == Some(&b'\'') && bytes.get(i + 1) != Some(&b'\\'))
                    || (bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'')))
            {
                i += if bytes[i + 1] == b'\\' { 4 } else { 3 };
            } else if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' {
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                result.push(Token {
                    text: &source[start..i],
                    start,
                });
            } else {
                // Skip non-ASCII bytes together, so all string slices stay on UTF-8 boundaries.
                i += source[i..].chars().next().expect("character").len_utf8();
                result.push(Token {
                    text: &source[start..i],
                    start,
                });
            }
        }
    }
    result
}

fn matches_at(tokens: &[Token<'_>], index: usize, pattern: &[&str]) -> bool {
    tokens
        .get(index..index + pattern.len())
        .is_some_and(|slice| slice.iter().map(|t| t.text).eq(pattern.iter().copied()))
}

fn argument<'a>(tokens: &[Token<'a>], index: usize) -> Option<&'a str> {
    let index = index + usize::from(tokens.get(index)?.text == "&");
    let name = tokens.get(index)?.text;
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        .then_some(name)
}

fn function_body(tokens: &[Token<'_>], start: usize) -> Option<(usize, usize)> {
    if tokens.get(start)?.text != "fn" {
        return None;
    }
    let mut index = start + 2;
    while tokens.get(index)?.text != "(" {
        if matches!(tokens[index].text, "{" | "}" | ";") {
            return None;
        }
        index += 1;
    }
    while tokens.get(index)?.text != "{" {
        if matches!(tokens[index].text, "}" | ";") {
            return None;
        }
        index += 1;
    }
    let body = index + 1;
    let mut depth = 1;
    index += 1;
    while index < tokens.len() && depth > 0 {
        match tokens[index].text {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    Some((body, index))
}

fn octal_executable(text: &str) -> bool {
    text.strip_prefix("0o").is_some_and(|digits| {
        u32::from_str_radix(&digits.replace('_', ""), 8).is_ok_and(|mode| mode & 0o111 != 0)
    })
}

fn findings(path: &Path, source: &str) -> Vec<String> {
    let tokens = tokens(source);
    let mut issues = Vec::new();
    for function in 0..tokens.len() {
        let Some((start, end)) = function_body(&tokens, function) else {
            continue;
        };
        let body = &tokens[start..end];
        for i in 0..body.len() {
            let write_arg = if matches_at(body, i, &["fs", ":", ":", "write", "("])
                || matches_at(body, i, &["File", ":", ":", "create", "("])
            {
                Some(i + 5)
            } else if matches_at(body, i, &["OpenOptions", ":", ":", "new", "(", ")"]) {
                let limit = (i + 5..body.len())
                    .find(|&j| body[j].text == ";")
                    .unwrap_or(body.len());
                let writable = (i + 5..limit).any(|j| {
                    ["write", "append", "create", "create_new"]
                        .iter()
                        .any(|method| matches_at(body, j, &[".", method, "(", "true", ")"]))
                });
                (i + 5..limit)
                    .find(|&j| matches_at(body, j, &[".", "open", "("]))
                    .filter(|_| writable)
                    .map(|j| j + 3)
            } else {
                None
            };
            let Some(name) = write_arg.and_then(|arg| argument(body, arg)) else {
                continue;
            };
            let after_write = write_arg.expect("matched write") + 1;
            let mut spawn = None;
            let mut chmod = None;
            for j in after_write..body.len() {
                if spawn.is_none()
                    && (matches_at(body, j, &["Command", ":", ":", "new", "("])
                        || (body.get(j + 1).is_some_and(|t| t.text == ":")
                            && matches_at(body, j + 1, &[":", ":", "spawn", "("])))
                    && argument(body, j + 5) == Some(name)
                {
                    spawn = Some(j);
                }
                if chmod.is_none()
                    && matches_at(body, j, &["fs", ":", ":", "set_permissions", "("])
                    && argument(body, j + 5) == Some(name)
                {
                    chmod = Some(j);
                }
            }
            let executable = chmod.is_some_and(|j| {
                let statement_end = (j..body.len())
                    .find(|&k| body[k].text == ";")
                    .unwrap_or(body.len());
                body[j..statement_end]
                    .iter()
                    .any(|token| octal_executable(token.text))
                    || (after_write..j).any(|k| {
                        matches_at(body, k, &[".", "set_mode", "("])
                            && body.get(k + 3).is_some_and(|t| octal_executable(t.text))
                    })
            });
            let Some(limit) = spawn.or_else(|| chmod.filter(|_| executable)) else {
                continue;
            };
            let safe = (after_write..limit).any(|j| {
                matches_at(
                    body,
                    j,
                    &["stub_writer", ":", ":", "write_executable_stub", "("],
                ) && argument(body, j + 5) == Some(name)
            });
            if !safe {
                let prefix = if i >= 3 && matches_at(body, i - 3, &["std", ":", ":"]) {
                    i - 3
                } else if i >= 3 && matches_at(body, i - 3, &["fs", ":", ":"]) {
                    if i >= 6 && matches_at(body, i - 6, &["std", ":", ":"]) {
                        i - 6
                    } else {
                        i - 3
                    }
                } else {
                    i
                };
                let line = source[..body[prefix].start]
                    .bytes()
                    .filter(|b| *b == b'\n')
                    .count()
                    + 1;
                issues.push(format!(
                    "{}:{line}: executable file {name} bypasses the shared writer",
                    path.display()
                ));
            }
        }
    }
    issues
}

fn has_test_attribute(source: &str) -> bool {
    let bytes = source.as_bytes();
    let skip_space = |mut i: usize| {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        i
    };
    let word = |i: usize, text: &[u8]| {
        bytes.get(i..i + text.len()) == Some(text)
            && !bytes
                .get(i + text.len())
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    };
    bytes.iter().enumerate().any(|(i, byte)| {
        if *byte != b'#' {
            return false;
        }
        let bracket = skip_space(i + 1);
        if bytes.get(bracket) != Some(&b'[') {
            return false;
        }
        let attribute = skip_space(bracket + 1);
        if word(attribute, b"test") {
            return true;
        }
        if !word(attribute, b"cfg") || bytes.get(skip_space(attribute + 3)) != Some(&b'(') {
            return false;
        }
        let end = bytes[attribute..]
            .iter()
            .position(|b| *b == b']')
            .map_or(bytes.len(), |offset| attribute + offset);
        (attribute + 3..end).any(|j| {
            word(j, b"test")
                && (j == 0 || !(bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_'))
        })
    })
}

fn collect_sources(dir: &Path, paths: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let entry = entry.expect("directory entry");
        let file_type = entry.file_type().expect("directory entry type");
        let path = entry.path();
        if file_type.is_dir() {
            collect_sources(&path, paths);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            paths.push(path);
        }
    }
}

// traceability: untraced - FET2-03 scans test-bearing Rust files for unsafe stub publication (EX-253).
#[test]
fn flake_etxtbsy2_check_accepts_repository() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut paths = Vec::new();
    collect_sources(&root.join("crates"), &mut paths);
    paths.sort();
    let mut issues = Vec::new();
    for path in paths {
        let source =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        if path.components().any(|part| part.as_os_str() == "tests")
            || path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with("_tests.rs"))
            || has_test_attribute(&source)
        {
            issues.extend(findings(&path, &source));
        }
    }
    assert!(issues.is_empty(), "{}", issues.join("\n"));
}

// traceability: untraced - FET2-03 reports direct writes and unsafe executable helpers with locations (EX-253).
#[test]
fn flake_etxtbsy2_check_rejects_direct_stub_spawn() {
    let fixtures = [
        "fn test() {\n    std::fs::write(&stub, \"#!/bin/sh\");\n    Command::new(&stub).spawn();\n}\n",
        "fn write_stub(stub: &Path) {\n    std::fs::write(stub, \"x\");\n    std::fs::set_permissions(stub, Permissions::from_mode(0o755));\n}\n",
        "fn test() {\n    let file = std::fs::File::create(&stub);\n    Command::new(&stub).spawn();\n}\n",
        "fn test() {\n    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&stub);\n    Command::new(&stub).spawn();\n}\n",
    ];
    for fixture in fixtures {
        assert_eq!(
            findings(Path::new("fixture.rs"), fixture),
            ["fixture.rs:2: executable file stub bypasses the shared writer"]
        );
    }
    assert!(findings(Path::new("safe.rs"), "fn test() { fs::write(&stub, \"x\"); stub_writer::write_executable_stub(&stub); Command::new(&stub); }").is_empty());
    assert!(findings(
        Path::new("comments.rs"),
        "fn test() { /* fs::write(&stub, 0); Command::new(&stub); */ let x = r#\"fs::write(&stub, 0); Command::new(&stub);\"#; }"
    )
    .is_empty());
    assert_eq!(
        findings(
            Path::new("multiple.rs"),
            "fn test() {\n fs::write(&one, 0); Command::new(&one);\n fs::write(&two, 0); Command::new(&two);\n}"
        ),
        [
            "multiple.rs:2: executable file one bypasses the shared writer",
            "multiple.rs:3: executable file two bypasses the shared writer"
        ]
    );
}
