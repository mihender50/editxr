//! Crates.io publishability and `cargo metadata` contract for workspace packages.

use editxr_ipc::JsonValue;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const EXPECTED_VERSION: &str = "0.1.0";
const EXPECTED_LICENSE: &str = "MIT OR Apache-2.0";
const EXPECTED_REPOSITORY: &str = "https://github.com/mihender50/editxr";
const EXPECTED_HOMEPAGE: &str = "https://editxr.dev";
const EXPECTED_MSRV: &str = "1.86";

const EXPECTED_PUBLISHED: &[&str] = &[
    "editxr",
    "editxr-core",
    "editxr-diagram",
    "editxr-document",
    "editxr-fs",
    "editxr-imagegen",
    "editxr-ipc",
    "editxr-projection",
    "editxr-terminal",
    "editxr-web",
];

const ALLOWED_CRATES_IO_CATEGORIES: &[&str] = &[
    "api-bindings",
    "command-line-interface",
    "command-line-utilities",
    "development-tools",
    "filesystem",
    "network-programming",
    "parser-implementations",
    "text-editors",
    "text-processing",
    "web-programming",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonicalize workspace root")
}

fn load_cargo_metadata(root: &Path) -> JsonValue {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8 cargo metadata");
    JsonValue::parse(&stdout).expect("parse cargo metadata JSON")
}

fn field_str<'a>(obj: &'a JsonValue, key: &str, pkg_name: &str) -> &'a str {
    obj.get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("package {pkg_name} missing string field `{key}`"))
}

fn assert_valid_keywords_and_categories(pkg: &JsonValue, name: &str) {
    let keywords = pkg
        .get("keywords")
        .and_then(JsonValue::as_array)
        .unwrap_or_else(|| panic!("{name}: missing keywords array"));
    assert!(
        (1..=5).contains(&keywords.len()),
        "{name}: keywords count {} must be in 1..=5",
        keywords.len()
    );
    for kw_val in keywords {
        let kw = kw_val.as_str().expect("keyword string");
        assert!(
            (1..=20).contains(&kw.len())
                && kw.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
                && kw
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{name}: invalid crates.io keyword {kw:?}"
        );
    }

    let categories = pkg
        .get("categories")
        .and_then(JsonValue::as_array)
        .unwrap_or_else(|| panic!("{name}: missing categories array"));
    assert!(
        (1..=5).contains(&categories.len()),
        "{name}: categories count {} must be in 1..=5",
        categories.len()
    );
    for cat_val in categories {
        let slug = cat_val.as_str().expect("category slug string");
        assert!(
            ALLOWED_CRATES_IO_CATEGORIES.contains(&slug),
            "{name}: category slug {slug:?} is not in verified crates.io category set"
        );
    }
}

fn assert_package_dependencies(pkg: &JsonValue, name: &str, workspace_names: &BTreeSet<String>) {
    let deps = pkg
        .get("dependencies")
        .and_then(JsonValue::as_array)
        .expect("dependencies array");
    for dep in deps {
        let dep_name = field_str(dep, "name", name);
        if !workspace_names.contains(dep_name) {
            continue;
        }
        let kind = dep.get("kind").and_then(JsonValue::as_str);
        let req = field_str(dep, "req", name);
        let has_path = dep.get("path").and_then(JsonValue::as_str).is_some();
        assert!(
            has_path,
            "{name} -> {dep_name} missing workspace path dependency"
        );
        if dep_name == "editxr-testkit" {
            assert_eq!(
                kind,
                Some("dev"),
                "{name} must never depend on editxr-testkit outside dev-dependencies"
            );
            assert_eq!(
                req, "*",
                "{name} -> editxr-testkit must remain path-only so cargo package strips unpublished dev-dep"
            );
        } else {
            assert_eq!(
                req, "^0.1.0",
                "{name} -> {dep_name} path dependency must carry version = \"0.1.0\" (got req {req:?})"
            );
        }
    }
}

fn assert_published_package_metadata(pkg: &JsonValue, name: &str) {
    assert_eq!(field_str(pkg, "version", name), EXPECTED_VERSION, "{name}");
    assert_eq!(field_str(pkg, "license", name), EXPECTED_LICENSE, "{name}");
    assert_eq!(
        field_str(pkg, "repository", name),
        EXPECTED_REPOSITORY,
        "{name}"
    );
    assert_eq!(
        field_str(pkg, "homepage", name),
        EXPECTED_HOMEPAGE,
        "{name}"
    );
    assert_eq!(
        field_str(pkg, "rust_version", name),
        EXPECTED_MSRV,
        "{name}"
    );
    assert!(
        !field_str(pkg, "description", name).trim().is_empty(),
        "{name}: empty description"
    );
    assert!(
        !field_str(pkg, "readme", name).trim().is_empty(),
        "{name}: empty readme"
    );
    assert_valid_keywords_and_categories(pkg, name);
}

// traceability: untraced - crates.io publishability contract: cargo metadata version, license, repository, homepage, binary name, and versioned path deps
#[test]
fn published_workspace_crates_carry_crates_io_metadata_and_versioned_path_deps() {
    // mutant: leaving publish = false on published crates, omitting homepage/keywords/categories/version="0.1.0", or keeping package name editxr-app fails this test.
    let root = workspace_root();
    let root_manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read root Cargo.toml");
    assert!(
        !root_manifest.contains("[package]"),
        "root Cargo.toml must remain a virtual workspace so package `editxr` does not clash"
    );

    let meta = load_cargo_metadata(&root);
    let packages = meta
        .get("packages")
        .and_then(JsonValue::as_array)
        .expect("packages array");
    let workspace_names: BTreeSet<String> = packages
        .iter()
        .map(|p| field_str(p, "name", "<workspace>").to_owned())
        .collect();

    let mut published = Vec::new();
    let mut unpublished = Vec::new();
    let mut saw_editxr_bin = false;

    for pkg in packages {
        let name = field_str(pkg, "name", "<pkg>");
        assert_eq!(field_str(pkg, "version", name), EXPECTED_VERSION, "{name}");
        match pkg.get("publish") {
            Some(JsonValue::Null) => {
                published.push(name.to_owned());
                assert_published_package_metadata(pkg, name);
                assert_package_dependencies(pkg, name, &workspace_names);
            }
            Some(JsonValue::Array(registries)) if registries.is_empty() => {
                unpublished.push(name.to_owned());
            }
            other => panic!("{name}: unexpected publish value {other:?}"),
        }
        if name == "editxr" {
            let targets = pkg
                .get("targets")
                .and_then(JsonValue::as_array)
                .expect("editxr targets");
            saw_editxr_bin = targets.iter().any(|t| {
                t.get("name").and_then(JsonValue::as_str) == Some("editxr")
                    && t.get("kind")
                        .and_then(JsonValue::as_array)
                        .is_some_and(|kinds| kinds.iter().any(|k| k.as_str() == Some("bin")))
            });
        }
    }

    published.sort();
    assert_eq!(
        published, EXPECTED_PUBLISHED,
        "exact set of crates.io-publishable packages"
    );
    assert_eq!(
        unpublished,
        vec!["editxr-testkit".to_owned()],
        "only dev-only editxr-testkit may remain publish = false"
    );
    assert!(
        saw_editxr_bin,
        "package `editxr` must ship the `editxr` binary for `cargo install editxr`"
    );
}

// traceability: untraced - crates.io package hygiene: every crate directory carries include rules, readme, and dual licence files matching root
#[test]
fn each_workspace_crate_bundles_readme_include_list_and_dual_licences() {
    // mutant: omitting include = [...], readme, LICENSE-MIT, or LICENSE-APACHE from any workspace crate fails this test.
    let root = workspace_root();
    let root_mit = fs::read(root.join("LICENSE-MIT")).expect("read root LICENSE-MIT");
    let root_apache = fs::read(root.join("LICENSE-APACHE")).expect("read root LICENSE-APACHE");

    let meta = load_cargo_metadata(&root);
    let packages = meta
        .get("packages")
        .and_then(JsonValue::as_array)
        .expect("packages array");

    for pkg in packages {
        let name = field_str(pkg, "name", "<pkg>");
        let manifest_path = PathBuf::from(field_str(pkg, "manifest_path", name));
        let crate_dir = manifest_path.parent().expect("crate dir");
        let manifest_src = fs::read_to_string(&manifest_path).expect("read crate Cargo.toml");
        let include_line = manifest_src
            .lines()
            .find(|ln| ln.trim_start().starts_with("include = ["))
            .unwrap_or_else(|| {
                panic!("{name}: Cargo.toml must declare an explicit `include = [...]` list")
            });
        assert!(
            !include_line.contains("\"README.md\""),
            "{name}: include pattern must be root-anchored (`/README.md`) so subdirectory READMEs under tests/ are excluded"
        );

        let readme_rel = field_str(pkg, "readme", name);
        let readme_path = crate_dir.join(readme_rel);
        let readme_bytes = fs::read(&readme_path)
            .unwrap_or_else(|e| panic!("{name}: readme {readme_path:?} unreadable: {e}"));
        assert!(!readme_bytes.is_empty(), "{name}: readme is empty");

        for (lic_name, expected) in [("LICENSE-MIT", &root_mit), ("LICENSE-APACHE", &root_apache)] {
            let lic_path = crate_dir.join(lic_name);
            let meta_fs = fs::symlink_metadata(&lic_path)
                .unwrap_or_else(|e| panic!("{name}: missing {lic_name}: {e}"));
            assert!(
                !meta_fs.file_type().is_symlink(),
                "{name}: {lic_name} must be a regular file, not a symlink"
            );
            let actual = fs::read(&lic_path).expect("read crate licence");
            assert_eq!(
                &actual, expected,
                "{name}: {lic_name} drifted from workspace root {lic_name}"
            );
        }
    }
}

// traceability: untraced - crates.io standalone packaging: embedded protocol JSON files inside editxr-ipc stay byte-identical to docs/protocol
#[test]
fn embedded_ipc_protocol_schemas_match_canonical_docs_protocol_bytes() {
    // mutant: editing docs/protocol/*.json without updating crates/editxr-ipc/protocol/*.json (or vice versa) fails this test.
    let root = workspace_root();
    for file_name in ["editor-control-service.schema.json", "mcp-resources.json"] {
        let canonical = root.join("docs/protocol").join(file_name);
        let packaged = root.join("crates/editxr-ipc/protocol").join(file_name);
        let meta_fs = fs::symlink_metadata(&packaged)
            .unwrap_or_else(|e| panic!("missing packaged {packaged:?}: {e}"));
        assert!(
            !meta_fs.file_type().is_symlink(),
            "{packaged:?} must be a regular file, not a symlink"
        );
        let canonical_bytes = fs::read(&canonical).expect("read canonical protocol JSON");
        let packaged_bytes = fs::read(&packaged).expect("read packaged protocol JSON");
        assert_eq!(
            packaged_bytes, canonical_bytes,
            "crates/editxr-ipc/protocol/{file_name} must match docs/protocol/{file_name}"
        );
    }
}
