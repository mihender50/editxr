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

/// The nine library packages (every published package except the `editxr` binary package).
fn library_crate_names() -> Vec<&'static str> {
    EXPECTED_PUBLISHED
        .iter()
        .copied()
        .filter(|name| *name != "editxr")
        .collect()
}

/// Every image reference in a Markdown/HTML README: `![alt](url)` targets and `<img ... src="url">`.
fn readme_image_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("![") {
        let after = &rest[at + 2..];
        match after.find("](") {
            Some(close) => {
                let target = &after[close + 2..];
                let end = target.find(')').unwrap_or(target.len());
                urls.push(target[..end].trim().to_owned());
                rest = &target[end..];
            }
            None => break,
        }
    }
    let mut rest = text;
    while let Some(at) = rest.find("<img") {
        let tag_rest = &rest[at..];
        let tag_end = tag_rest.find('>').unwrap_or(tag_rest.len());
        let tag = &tag_rest[..tag_end];
        if let Some(src_at) = tag.find("src=\"") {
            let value = &tag[src_at + 5..];
            let end = value.find('"').unwrap_or(value.len());
            urls.push(value[..end].to_owned());
        }
        rest = &tag_rest[tag_end..];
    }
    urls
}

// traceability: untraced - crates.io package README: the `editxr` package README is the root README copied in, so its images must resolve outside the repository tree (crates-preflight1 R2)
#[test]
fn editxr_package_readme_images_are_absolute_https_urls() {
    // mutant: a relative image path (docs/assets/...) or an http:// URL anywhere in the root README fails this test.
    let root = workspace_root();
    let manifest = fs::read_to_string(root.join("crates/editxr-app/Cargo.toml"))
        .expect("read editxr package manifest");
    assert!(
        manifest.contains("readme = \"../../README.md\""),
        "the editxr package must still copy the root README in"
    );
    let readme = fs::read_to_string(root.join("README.md")).expect("read root README.md");
    let urls = readme_image_urls(&readme);
    assert!(
        urls.len() >= 10,
        "image scan found only {} images; the scanner or the README changed shape",
        urls.len()
    );
    let bad: Vec<&String> = urls
        .iter()
        .filter(|url| !url.starts_with("https://"))
        .collect();
    assert!(
        bad.is_empty(),
        "root README images must be absolute https:// URLs so they render inside the crates.io package: {bad:?}"
    );
}

// traceability: untraced - crates.io library READMEs: each says it is an internal crate with no stability promise (crates-preflight1 R4)
#[test]
fn library_crate_readmes_state_internal_crate_without_stability_promise() {
    // mutant: dropping the internal-crate statement from any library README, or the no-stability wording, fails this test.
    let root = workspace_root();
    for name in library_crate_names() {
        let readme = fs::read_to_string(root.join("crates").join(name).join("README.md"))
            .unwrap_or_else(|e| panic!("{name}: README.md unreadable: {e}"));
        let lower = readme.to_lowercase();
        assert!(
            lower.contains("internal crate of editxr"),
            "{name}: README must state it is an internal crate of editxr"
        );
        assert!(
            lower.contains("no stability promise"),
            "{name}: README must state that it carries no stability promise"
        );
    }
}

// traceability: untraced - crates.io library dependency pins: every external dependency of the nine library crates stays an exact `=` pin (crates-preflight1 R3)
#[test]
fn library_crates_keep_exact_equals_dependency_pins() {
    // mutant: loosening any external dependency of a library crate to a caret or range requirement fails this test.
    let root = workspace_root();
    let meta = load_cargo_metadata(&root);
    let packages = meta
        .get("packages")
        .and_then(JsonValue::as_array)
        .expect("packages array");
    let workspace_names: BTreeSet<String> = packages
        .iter()
        .map(|p| field_str(p, "name", "<workspace>").to_owned())
        .collect();
    let libraries = library_crate_names();
    let mut external_pins = 0;
    for pkg in packages {
        let name = field_str(pkg, "name", "<pkg>");
        if !libraries.contains(&name) {
            continue;
        }
        let deps = pkg
            .get("dependencies")
            .and_then(JsonValue::as_array)
            .expect("dependencies array");
        for dep in deps {
            let dep_name = field_str(dep, "name", name);
            if workspace_names.contains(dep_name) {
                continue;
            }
            let req = field_str(dep, "req", name);
            assert!(
                req.starts_with('='),
                "{name} -> {dep_name}: external dependency must stay an exact `=` pin (got {req:?})"
            );
            external_pins += 1;
        }
    }
    assert!(
        external_pins >= 15,
        "only {external_pins} external pins seen; the check no longer covers the library crates"
    );
}

const PUBLIC_REPO_URL: &str = "https://github.com/mihender50/editxr";

/// Runs the real `scripts/public_export_scan.py` internal-string deny-list (the scan `public_export.py` runs before it
/// publishes) over a candidate directory that holds only `README.md` with the given text. Returns (exit ok, stderr).
fn deny_list_scan_of_readme(text: &str) -> (bool, String) {
    let root = workspace_root();
    let candidate =
        std::env::temp_dir().join(format!("editxr-publish-scan-{}", std::process::id()));
    let _ = fs::remove_dir_all(&candidate);
    fs::create_dir_all(&candidate).expect("create scan candidate dir");
    fs::write(candidate.join("README.md"), text).expect("write candidate README");
    let driver = "import sys\nfrom pathlib import Path\nsys.path.insert(0, sys.argv[1])\n\
        import public_export_scan as S\n\
        try:\n\
        \x20   S.run_denylist_scan(Path(sys.argv[2]), repo_url=sys.argv[3], handles=S.collect_internal_handles(sys.argv[3]))\n\
        except S.ScanRefusal as err:\n\
        \x20   sys.stderr.write(str(err))\n\
        \x20   sys.exit(2)\n";
    let output = Command::new("python3")
        .args(["-B", "-c", driver])
        .arg(root.join("scripts"))
        .arg(&candidate)
        .arg(PUBLIC_REPO_URL)
        .output()
        .expect("run python3 for the public export deny-list scan");
    let _ = fs::remove_dir_all(&candidate);
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

// traceability: untraced - public export: the README that is published must pass the real public_export_scan deny-list, so the post-merge export is not refused (crates-preflight1 R2, sentinel P1-1)
#[test]
fn root_readme_passes_the_real_public_export_deny_list() {
    // mutant: pointing any README image back at raw.githubusercontent.com/<owner>/... leaves the repo owner handle outside the allowed repository URL and fails this test.
    let root = workspace_root();
    let readme = fs::read_to_string(root.join("README.md")).expect("read root README.md");
    let (clean, stderr) = deny_list_scan_of_readme(&readme);
    assert!(
        clean,
        "the real public export deny-list refuses the root README: {stderr}"
    );

    // Control: the scan is not vacuous. The same README with one image moved to the raw host must be refused for the owner handle.
    let image_base = format!("{PUBLIC_REPO_URL}/raw/main/docs/assets/");
    assert!(
        readme.contains(&image_base),
        "README images must use {image_base}<file> (one redirect on github.com, stripped by the export scan)"
    );
    // The owner comes from the repository URL constant, so this file never carries a bare handle the export scan would refuse.
    let owner = PUBLIC_REPO_URL
        .trim_start_matches("https://github.com/")
        .split('/')
        .next()
        .expect("repository owner");
    let raw_host = readme.replacen(
        &image_base,
        &format!("https://raw.githubusercontent.com/{owner}/editxr/main/docs/assets/"),
        1,
    );
    let (clean, stderr) = deny_list_scan_of_readme(&raw_host);
    assert!(
        !clean && stderr.contains("deny-list:internal-handle"),
        "control failed: a raw.githubusercontent.com image URL must trip deny-list:internal-handle (got clean={clean}, stderr={stderr:?})"
    );
}
