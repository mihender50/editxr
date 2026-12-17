//! R8 (`test-env-lock-shared1`, #1318): source scan over `crates/editxr-app/src`
//! refusing direct `std::env::set_var`, `std::env::remove_var`, and
//! `std::env::set_current_dir` calls outside `editxr-testkit::ProcessEnvLock`.
//!
//! It is a tripwire over tokens, not name resolution: besides the spelled-out
//! `std::env::set_var` it follows an `as` alias of the module and, once a file
//! glob-imports it, bare mutator calls and assignment values in that file.

use std::fs;
use std::path::{Path, PathBuf};

const FORBIDDEN_ITEMS: [&str; 3] = ["set_var", "remove_var", "set_current_dir"];

#[derive(Debug, PartialEq, Eq)]
struct Finding {
    file: String,
    line: usize,
    symbol: &'static str,
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn skip_block_comment(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    let len = bytes.len();
    let mut depth = 1usize;
    while i < len && depth > 0 {
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth -= 1;
            i += 2;
        } else {
            if bytes[i] == b'\n' {
                out.push('\n');
            }
            i += 1;
        }
    }
    i
}

fn try_skip_raw_string(bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    let len = bytes.len();
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let mut j = if bytes[i] == b'r' {
        i + 1
    } else if i + 1 < len && (bytes[i] == b'b' || bytes[i] == b'c') && bytes[i + 1] == b'r' {
        i + 2
    } else {
        return None;
    };
    let mut hashes = 0usize;
    while j < len && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if j >= len || bytes[j] != b'"' {
        return None;
    }
    out.push(' ');
    let mut k = j + 1;
    while k < len {
        if bytes[k] == b'"' {
            let mut closing = 0usize;
            while closing < hashes && k + 1 + closing < len && bytes[k + 1 + closing] == b'#' {
                closing += 1;
            }
            if closing == hashes {
                return Some(k + 1 + hashes);
            }
        }
        if bytes[k] == b'\n' {
            out.push('\n');
        }
        k += 1;
    }
    Some(len)
}

fn skip_quoted_string(bytes: &[u8], mut i: usize, out: &mut String) -> usize {
    let len = bytes.len();
    out.push(' ');
    i += 1;
    while i < len {
        if bytes[i] == b'\\' {
            i += 1;
            if i < len {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'"' {
            return i + 1;
        }
        if bytes[i] == b'\n' {
            out.push('\n');
        }
        i += 1;
    }
    len
}

/// Strip Rust comments (`//`, nested `/* ... */`), normal/byte/c string
/// literals, raw string literals, and char literals while preserving `\n` so
/// every 1-based line number stays exact.
fn strip_comments_and_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;

    while i < len {
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            out.push(' ');
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            out.push(' ');
            i = skip_block_comment(bytes, i + 2, &mut out);
        } else if let Some(next) = try_skip_raw_string(bytes, i, &mut out) {
            i = next;
        } else if bytes[i] == b'"' {
            i = skip_quoted_string(bytes, i, &mut out);
        } else if bytes[i] == b'\'' {
            if let Some(end) = match_char_literal_end(bytes, i) {
                out.push(' ');
                i = end;
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            let ch = source[i..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

fn match_char_literal_end(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if start + 2 >= len || bytes[start] != b'\'' {
        return None;
    }
    if bytes[start + 1] == b'\\' {
        // Escaped char literal: scan up to the closing single quote on this line.
        let mut j = start + 2;
        if j < len {
            j += 1;
        }
        while j < len && bytes[j] != b'\n' && j - start <= 16 {
            if bytes[j] == b'\'' {
                return Some(j + 1);
            }
            j += 1;
        }
        return None;
    }
    // Single scalar character literal: '<scalar>'
    let rest = std::str::from_utf8(&bytes[start + 1..]).ok()?;
    let ch = rest.chars().next()?;
    if ch == '\n' || ch == '\'' {
        return None;
    }
    let after = start + 1 + ch.len_utf8();
    if after < len && bytes[after] == b'\'' {
        Some(after + 1)
    } else {
        None
    }
}

/// Token stream preserving 1-based line numbers for identifiers and key punctuation.
#[derive(Debug)]
enum Token {
    Ident(String, usize),
    ColonColon,
    LBrace,
    RBrace,
    Dot,
    LParen,
    Equals,
    Star,
    Other,
}

fn tokenize(stripped: &str) -> Vec<Token> {
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut line = 1usize;
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b':' if i + 1 < len && bytes[i + 1] == b':' => {
                tokens.push(Token::ColonColon);
                i += 2;
            }
            b'.' => {
                tokens.push(Token::Dot);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b'=' => {
                tokens.push(Token::Equals);
                i += 1;
            }
            b'*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            b'{' => {
                tokens.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                tokens.push(Token::RBrace);
                i += 1;
            }
            b if is_ident_start(b) => {
                let start = i;
                while i < len && is_ident_byte(bytes[i]) {
                    i += 1;
                }
                tokens.push(Token::Ident(stripped[start..i].to_owned(), line));
            }
            _ => {
                let ch = stripped[i..].chars().next().expect("valid utf-8 boundary");
                tokens.push(Token::Other);
                i += ch.len_utf8();
            }
        }
    }

    tokens
}

fn is_ident(token: Option<&Token>, text: &str) -> bool {
    matches!(token, Some(Token::Ident(name, _)) if name == text)
}

/// Index just past the `}` that closes the `{` at `open`, or the end of the stream.
fn group_end(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0usize;
    for (offset, token) in tokens[open..].iter().enumerate() {
        match token {
            Token::LBrace => depth += 1,
            Token::RBrace => {
                depth -= 1;
                if depth == 0 {
                    return open + offset + 1;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// The names that stand for `std::env` in this file: `env` itself and every
/// alias (`use std::env as e;`, `use std::{env as e};`, `use std::env::{self as e};`,
/// and an alias of an alias). A per-file name scan, not name resolution.
fn env_roots(tokens: &[Token]) -> Vec<String> {
    let mut roots = vec!["env".to_owned()];
    loop {
        let before = roots.len();
        for i in 0..tokens.len() {
            let Some(Token::Ident(root, _)) = tokens.get(i) else {
                continue;
            };
            if !roots.contains(root) {
                continue;
            }
            // `env as alias`
            let mut aliased = Vec::new();
            if is_ident(tokens.get(i + 1), "as") {
                if let Some(Token::Ident(alias, _)) = tokens.get(i + 2) {
                    aliased.push(alias.clone());
                }
            }
            // `env::{ ..., self as alias, ... }`
            if matches!(tokens.get(i + 1), Some(Token::ColonColon))
                && matches!(tokens.get(i + 2), Some(Token::LBrace))
            {
                let end = group_end(tokens, i + 2);
                for j in i + 3..end {
                    if is_ident(tokens.get(j), "self") && is_ident(tokens.get(j + 1), "as") {
                        if let Some(Token::Ident(alias, _)) = tokens.get(j + 2) {
                            aliased.push(alias.clone());
                        }
                    }
                }
            }
            for alias in aliased {
                if alias != "_" && !roots.contains(&alias) {
                    roots.push(alias);
                }
            }
        }
        if roots.len() == before {
            return roots;
        }
    }
}

/// Whether the file glob-imports the environment module: `use std::env::*;`,
/// `use e::*;` for an alias, or a `*` inside `env::{ ... }`.
fn has_glob_import(tokens: &[Token], roots: &[String]) -> bool {
    (0..tokens.len()).any(|i| {
        let Some(Token::Ident(root, _)) = tokens.get(i) else {
            return false;
        };
        if !roots.contains(root) || !matches!(tokens.get(i + 1), Some(Token::ColonColon)) {
            return false;
        }
        match tokens.get(i + 2) {
            Some(Token::Star) => true,
            Some(Token::LBrace) => {
                let end = group_end(tokens, i + 2);
                (i + 3..end).any(|j| matches!(tokens.get(j), Some(Token::Star)))
            }
            _ => false,
        }
    })
}

fn scan_source(rel_path: &str, source: &str) -> Vec<Finding> {
    let stripped = strip_comments_and_literals(source);
    let tokens = tokenize(&stripped);
    let roots = env_roots(&tokens);
    let mut findings = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        // Match `<env or alias> :: <forbidden>` (covers `std::env::set_var`, `::std::env::set_var`,
        // `env::set_var`, `use std::env::set_var;`, etc.) or `env :: { ... <forbidden> ... }`.
        if let Token::Ident(name, _) = &tokens[i] {
            if roots.contains(name) && matches!(tokens.get(i + 1), Some(Token::ColonColon)) {
                match tokens.get(i + 2) {
                    Some(Token::Ident(item, item_line)) => {
                        if let Some(&forbidden) = FORBIDDEN_ITEMS.iter().find(|&&f| f == item) {
                            findings.push(Finding {
                                file: rel_path.to_owned(),
                                line: *item_line,
                                symbol: forbidden,
                            });
                        }
                    }
                    Some(Token::LBrace) => {
                        let mut depth = 1usize;
                        let mut j = i + 3;
                        while j < tokens.len() && depth > 0 {
                            match &tokens[j] {
                                Token::LBrace => depth += 1,
                                Token::RBrace => depth -= 1,
                                Token::Ident(item, item_line) => {
                                    if let Some(&forbidden) =
                                        FORBIDDEN_ITEMS.iter().find(|&&f| f == item)
                                    {
                                        findings.push(Finding {
                                            file: rel_path.to_owned(),
                                            line: *item_line,
                                            symbol: forbidden,
                                        });
                                    }
                                }
                                Token::ColonColon
                                | Token::Dot
                                | Token::LParen
                                | Token::Equals
                                | Token::Star
                                | Token::Other => {}
                            }
                            j += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        i += 1;
    }

    // After a glob import, flag bare mutator calls and function values directly
    // after `=`. Exclude methods, other paths and function definitions as before;
    // this remains a per-file token tripwire, not lexical or type resolution.
    if has_glob_import(&tokens, &roots) {
        for (at, token) in tokens.iter().enumerate() {
            let Token::Ident(name, line) = token else {
                continue;
            };
            let Some(&forbidden) = FORBIDDEN_ITEMS.iter().find(|&&f| f == name) else {
                continue;
            };
            let previous = at.checked_sub(1).and_then(|p| tokens.get(p));
            let is_call = matches!(tokens.get(at + 1), Some(Token::LParen));
            let is_other_path = matches!(previous, Some(Token::ColonColon | Token::Dot));
            let is_function_value = matches!(previous, Some(Token::Equals));
            if (is_call || is_function_value) && !is_other_path && !is_ident(previous, "fn") {
                findings.push(Finding {
                    file: rel_path.to_owned(),
                    line: *line,
                    symbol: forbidden,
                });
            }
        }
    }

    findings.sort_by_key(|finding| finding.line);
    findings
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("read_dir {}: {err}", dir.display()))
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn scan_directory(src_root: &Path) -> (usize, Vec<Finding>) {
    let mut files = Vec::new();
    collect_rs_files(src_root, &mut files);
    let mut findings = Vec::new();
    for path in &files {
        let rel = path
            .strip_prefix(src_root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let label = format!("crates/editxr-app/src/{rel}");
        let content =
            fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        findings.extend(scan_source(&label, &content));
    }
    (files.len(), findings)
}

// traceability: untraced - ProcessEnvLock R8 source scan over editxr-app/src (test-env-lock-shared1); no features.yaml row owns test lock hygiene.
// mutant: restore a direct `std::env::set_var` call in `crates/editxr-app/src/ipc_host.rs` `EnvVarGuard`.
#[test]
fn scan_editxr_app_src_has_no_direct_env_or_cwd_mutators() {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let (scanned, findings) = scan_directory(&src_root);
    assert!(
        scanned > 0,
        "scan must inspect at least one .rs file under {}",
        src_root.display()
    );
    assert!(
        findings.is_empty(),
        "direct process-global env/cwd mutator(s) found outside editxr-testkit::ProcessEnvLock:\n{}",
        findings
            .iter()
            .map(|f| format!("  {}:{}: std::env::{}", f.file, f.line, f.symbol))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// traceability: untraced - negative control for R8 source scanner (test-env-lock-shared1).
// mutant: remove `set_var` from `FORBIDDEN_ITEMS` in `process_env_lock_scan.rs`.
#[test]
fn scan_catches_direct_set_var_remove_var_and_set_current_dir_with_file_and_line() {
    let sample = "\
fn bad_mutators() {
    std::env::set_var(\"PATH\", \"/evil\");
    ::std::env::remove_var(\"FOO\");
    env::set_current_dir(\"/\").unwrap();
    use std::env::{current_dir, set_var};
}
";
    let findings = scan_source("crates/editxr-app/src/example.rs", sample);
    assert_eq!(
        findings,
        vec![
            Finding {
                file: "crates/editxr-app/src/example.rs".to_owned(),
                line: 2,
                symbol: "set_var",
            },
            Finding {
                file: "crates/editxr-app/src/example.rs".to_owned(),
                line: 3,
                symbol: "remove_var",
            },
            Finding {
                file: "crates/editxr-app/src/example.rs".to_owned(),
                line: 4,
                symbol: "set_current_dir",
            },
            Finding {
                file: "crates/editxr-app/src/example.rs".to_owned(),
                line: 5,
                symbol: "set_var",
            },
        ]
    );
}

// traceability: untraced - positive control ensuring R8 scanner skips comments, strings, and ProcessEnvLock methods (test-env-lock-shared1).
// mutant: skip `strip_comments_and_literals` in `scan_source`.
#[test]
fn scan_ignores_comments_strings_and_lock_methods() {
    let sample = "\
// no std::env::set_current_dir here
/* std::env::set_var(\"A\", \"B\"); /* nested std::env::remove_var(\"C\"); */ */
fn ok<'a>(s: &'a str, mut lock: editxr_testkit::ProcessEnvLock) {
    let _doc = \"std::env::set_var and std::env::set_current_dir\";
    let _raw = r#\"std::env::remove_var(\"X\")\"#;
    let _ch = 'x';
    lock.set_var(\"FOO\", s);
    lock.remove_var(\"FOO\");
    let _ = lock.set_current_dir(\".\");
}
";
    let findings = scan_source("crates/editxr-app/src/clean.rs", sample);
    assert_eq!(findings, Vec::new());
}

fn finding(line: usize, symbol: &'static str) -> Finding {
    Finding {
        file: "crates/editxr-app/src/alias.rs".to_owned(),
        line,
        symbol,
    }
}

// traceability: untraced - PEL-01 (#1318 P3): the R8 scan also follows an aliased `std::env` module (test-env-lock-shared1).
// mutant: make `env_roots` return only `env` (the early return when no alias was added), so aliases are never followed.
#[test]
fn scan_catches_calls_through_an_aliased_env_module() {
    let sample = "\
use std::env as e;
use std::{env as environ, fs};
use std::env::{self as shell, var};
fn bad() {
    e::set_var(\"K\", \"V\");
    environ::remove_var(\"K\");
    shell::set_current_dir(\"/\").unwrap();
    e::{remove_var};
}
";
    let findings = scan_source("crates/editxr-app/src/alias.rs", sample);
    assert_eq!(
        findings,
        vec![
            finding(5, "set_var"),
            finding(6, "remove_var"),
            finding(7, "set_current_dir"),
            finding(8, "remove_var"),
        ]
    );
}

// traceability: untraced - PEL-01 (#1318 P3): the R8 scan also follows a glob import of `std::env` (test-env-lock-shared1).
// mutant: force the `has_glob_import` check in `scan_source` to false, so bare calls after `use std::env::*` are never flagged.
#[test]
fn scan_catches_bare_calls_after_a_glob_import_of_env() {
    let sample = "\
use std::env::*;
fn bad() {
    set_var(\"K\", \"V\");
    remove_var(\"K\");
    let _ = set_current_dir(\"/\");
}
";
    let findings = scan_source("crates/editxr-app/src/alias.rs", sample);
    assert_eq!(
        findings,
        vec![
            finding(3, "set_var"),
            finding(4, "remove_var"),
            finding(5, "set_current_dir"),
        ]
    );

    // The glob can also be written through an alias or inside a brace group.
    let through_alias = "use std::env as e;\nuse e::*;\nfn f() { set_var(\"K\", \"V\"); }\n";
    assert_eq!(
        scan_source("crates/editxr-app/src/alias.rs", through_alias),
        vec![finding(3, "set_var")]
    );
    let in_braces = "use std::env::{*};\nfn f() { remove_var(\"K\"); }\n";
    assert_eq!(
        scan_source("crates/editxr-app/src/alias.rs", in_braces),
        vec![finding(2, "remove_var")]
    );
}

// traceability: untraced - PEL-02 (#1318 P3): read-only env use, look-alike names and unrelated bare calls are not flagged (test-env-lock-shared1).
// mutant: drop the "previous token is a method dot" exclusion in `scan_source`, so `lock.set_var` is flagged after a glob import.
#[test]
fn scan_alias_and_glob_support_does_not_flag_reads_or_look_alikes() {
    // Only reads of the process environment, spelled out, aliased and globbed.
    let reads = "\
use std::env as e;
use std::env::*;
fn ok() {
    let _ = std::env::var(\"K\");
    let _ = e::var(\"K\");
    let _ = var(\"K\");
    let _ = e::current_dir();
}
";
    assert_eq!(
        scan_source("crates/editxr-app/src/alias.rs", reads),
        Vec::new()
    );

    // With a glob import in the file, methods, definitions and other paths named
    // like a mutator are still not the process-environment mutators.
    let look_alikes = "\
use std::env::*;
struct Guard;
impl Guard {
    fn set_var(&mut self, _k: &str, _v: &str) {}
}
fn ok(mut lock: editxr_testkit::ProcessEnvLock, mut guard: Guard) {
    lock.set_var(\"K\", \"V\");
    guard.set_var(\"K\", \"V\");
    config::remove_var(\"K\");
}
";
    assert_eq!(
        scan_source("crates/editxr-app/src/alias.rs", look_alikes),
        Vec::new()
    );

    // Without an env alias or glob, a bare `set_var(` is some other function and
    // an alias of another module is not followed.
    let unrelated = "\
use other::set_var;
use std::fs as e;
fn ok() {
    set_var(\"K\", \"V\");
    e::remove_var(\"K\");
}
";
    assert_eq!(
        scan_source("crates/editxr-app/src/alias.rs", unrelated),
        Vec::new()
    );
}

// traceability: untraced - EGF-P3-01 (#1350) source-tripwire fixtures for test environment-lock hygiene, not a product feature.
// mutant: restore the call-only is_call gate in scan_source, ignoring bare assignment values after an env glob. Or widen assignment-value context to include LParen.
#[test]
fn scan_catches_glob_mutator_function_values_and_retains_exclusions() {
    for glob in [
        "use std::env::*;",
        "use std::env as e; use e::*;",
        "use std::env::{*};",
    ] {
        let sample = format!(
            "{glob}\nfn bad() {{\nlet f =\nset_var; f(\"K\", \"V\");\nlet g = remove_var;\nlet h = set_current_dir;\n}}\n"
        );
        assert_eq!(
            scan_source("crates/editxr-app/src/alias.rs", &sample),
            vec![
                finding(4, "set_var"),
                finding(5, "remove_var"),
                finding(6, "set_current_dir"),
            ],
            "glob function-value references: {glob}"
        );
    }

    // An explicit import is reported once, plus the distinct assignment reference.
    assert_eq!(
        scan_source(
            "crates/editxr-app/src/alias.rs",
            "use std::env::{*, set_var};\nlet f = set_var;\n"
        ),
        vec![finding(1, "set_var"), finding(2, "set_var")]
    );
    // EAX-P3-01: bare argument values remain outside this source-token tripwire's
    // advertised assignment/call coverage; these source strings are never executed.
    let controls = r##"
use std::env::*;
fn set_var() {}
fn remove_var() {}
fn set_current_dir() {}
fn ok(mut lock: editxr_testkit::ProcessEnvLock) {
    consume(set_var);
    consume(remove_var);
    consume(set_current_dir);
    let a = lock.set_var;
    let b = lock.remove_var;
    let c = lock.set_current_dir;
    let d = other::set_var;
    let e = other::remove_var;
    let f = other::set_current_dir;
    let g = var;
    let h = current_dir;
    let s = "let f = set_var;";
    let r = r#"let f = remove_var;"#;
    // let f = set_current_dir;
    /* let f = set_var; */
}
"##;
    assert!(scan_source("crates/editxr-app/src/alias.rs", controls).is_empty());
    let no_glob = "let a = set_var;\nlet b = remove_var;\nlet c = set_current_dir;";
    assert!(scan_source("crates/editxr-app/src/alias.rs", no_glob).is_empty());
}
