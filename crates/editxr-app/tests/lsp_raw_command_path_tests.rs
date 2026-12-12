//! R1125-253 (`LCD-01`..`LCD-03`, `#253`): reject raw explicit dot or parent
//! components in configured LSP executable paths while preserving normalized
//! absolute paths, source-layer authority, and existing safety refusals.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_app::config_loader::{
    load_config_layers, load_open_configuration, validate_lsp_server_spec, ConfigEnv,
    LspServerSpec, MAX_LSP_ARGS, MAX_LSP_ARG_BYTES,
};
use editxr_app::OpenOptions;
use editxr_core::{ConfigSourceLayer, Theme, WorkspaceTrust};

static NEXT: AtomicU64 = AtomicU64::new(0);

const NORMALIZED_PATH_ERR: &str = "LSP refused: executable path must be a normalized absolute path";
const WORKSPACE_LAYER_ERR: &str =
    "LSP refused: workspace configuration cannot define or override language server command";

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-r1125-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("create private fixture directory");
        Self(root)
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("mkdir fixture parent");
        fs::write(&path, text).expect("write fixture file");
        path
    }

    fn snapshot(&self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn visit(root: &Path, path: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            let mut entries: Vec<_> = fs::read_dir(path)
                .expect("read fixture directory")
                .map(|entry| entry.expect("fixture entry").path())
                .collect();
            entries.sort();
            for entry in entries {
                let relative = entry.strip_prefix(root).expect("owned path").to_path_buf();
                if entry.is_dir() {
                    out.push((relative, None));
                    visit(root, &entry, out);
                } else {
                    out.push((relative, Some(fs::read(&entry).expect("fixture bytes"))));
                }
            }
        }
        let mut result = Vec::new();
        visit(&self.0, &self.0, &mut result);
        result
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn valid_user_spec(command: impl Into<PathBuf>) -> LspServerSpec {
    LspServerSpec {
        language_id: "markdown".to_owned(),
        command: command.into(),
        args: vec!["--stdio".to_owned()],
        transport: "stdio".to_owned(),
    }
}

fn linux_env(home: &Path) -> ConfigEnv {
    ConfigEnv {
        os: "linux".to_owned(),
        home: Some(home.to_path_buf()),
        xdg_config_home: None,
        appdata: None,
    }
}

// traceability: untraced - LCD-01 user LSP executable path with raw dot or parent component is refused with normalized-absolute-path error (EX-253)
// mutant: M1 restore components-only validation
#[test]
fn lcd_01_internal_raw_dot_is_not_hidden_by_components() {
    let fixture = Fixture::new("lcd01");
    let before = fixture.snapshot();

    // Primary unchanged-source counterexample: internal /./ hidden by Path::components().
    let counterexample = valid_user_spec("/fixture/bin/./mock-lsp");
    assert_eq!(
        validate_lsp_server_spec(&counterexample, ConfigSourceLayer::User),
        Err(NORMALIZED_PATH_ERR.to_owned()),
        "internal raw dot component /fixture/bin/./mock-lsp must be refused"
    );

    #[cfg(not(windows))]
    let host_dot_and_parent_cases = [
        "/fixture/bin/./mock-lsp",
        "/fixture/./bin/mock-lsp",
        "/fixture/./bin/./mock-lsp",
        "/fixture/bin/mock-lsp/.",
        "/fixture/bin/mock-lsp/./",
        "/fixture/bin//./mock-lsp",
        "/./fixture/bin/mock-lsp",
        "/fixture/bin/../mock-lsp",
        "/fixture/../bin/mock-lsp",
        "/fixture/bin/mock-lsp/..",
        "/fixture/bin/mock-lsp/../",
    ];
    #[cfg(windows)]
    let host_dot_and_parent_cases = [
        r"C:\fixture\bin\.\mock-lsp.exe",
        r"C:\fixture\.\bin\mock-lsp.exe",
        r"C:\fixture\.\bin\.\mock-lsp.exe",
        r"C:\fixture\bin\mock-lsp.exe\.",
        r"C:\fixture\bin\mock-lsp.exe\.\",
        r"C:/fixture/bin/./mock-lsp.exe",
        r"C:\fixture\bin\..\mock-lsp.exe",
        r"C:\fixture\bin\mock-lsp.exe\..",
    ];

    for bad_cmd in host_dot_and_parent_cases {
        let spec = valid_user_spec(bad_cmd);
        assert_eq!(
            validate_lsp_server_spec(&spec, ConfigSourceLayer::User),
            Err(NORMALIZED_PATH_ERR.to_owned()),
            "raw dot or parent component in {bad_cmd:?} must be refused with NORMALIZED_PATH_ERR"
        );
    }

    assert_eq!(
        fixture.snapshot(),
        before,
        "validation must perform zero filesystem I/O or process launch"
    );

    // Also verify the config_loader pipeline refuses raw internal dot components in user config.toml
    // while preserving core layer settings.
    #[cfg(not(windows))]
    let raw_dot_cmd_in_toml = "/fixture/bin/./mock-lsp";
    #[cfg(windows)]
    let raw_dot_cmd_in_toml = "C:/fixture/bin/./mock-lsp.exe";

    let home = fixture.0.join("home");
    let ws = fixture.0.join("ws");
    fixture.write(
        "home/.config/editxr/config.toml",
        &format!(
            "theme = \"light\"\n\n[lsp.markdown]\ncommand = \"{raw_dot_cmd_in_toml}\"\nargs = [\"--stdio\"]\ntransport = \"stdio\"\n"
        ),
    );
    let after_write = fixture.snapshot();
    let loaded = load_config_layers(&linux_env(&home), Some(&ws));
    assert!(
        loaded.lsp_servers.is_empty(),
        "raw dot command in user config.toml must not register an LspServerSpec: {:?}",
        loaded.lsp_servers
    );
    assert_eq!(loaded.lsp_refusals.len(), 1, "{:?}", loaded.lsp_refusals);
    assert!(
        loaded.lsp_refusals[0].contains(NORMALIZED_PATH_ERR),
        "expected normalized-path refusal diagnostic, got: {:?}",
        loaded.lsp_refusals
    );
    assert_eq!(loaded.layers.len(), 1);
    assert_eq!(loaded.layers[0].1.theme, Some(Theme::Light));
    assert_eq!(
        fixture.snapshot(),
        after_write,
        "config loading must not create or launch the configured command path"
    );
}

// traceability: untraced - LCD-02 normalized absolute user LSP executable paths including spaces and dot-prefixed filenames are preserved without I/O or launch (EX-253)
// mutant: M2 reject every command or ordinary spaces
#[test]
fn lcd_02_normalized_absolute_with_spaces_is_preserved() {
    let fixture = Fixture::new("lcd02");
    let before = fixture.snapshot();

    #[cfg(not(windows))]
    let valid_paths = [
        "/fixture dir/bin/mock-lsp",
        "/fixture/.server/bin/mock.lsp",
        "/fixture/..server/bin/mock..lsp",
        "/fixture/.hidden.dir/sub dir/rust-analyzer-v1.2.3",
    ];
    #[cfg(windows)]
    let valid_paths = [
        r"C:\fixture dir\bin\mock-lsp.exe",
        r"C:\fixture\.server\bin\mock.lsp.exe",
        r"C:\fixture\..server\bin\mock..lsp.exe",
        r"C:/fixture dir/.server/bin/mock.lsp.exe",
    ];

    for cmd in valid_paths {
        let spec = LspServerSpec {
            language_id: "rust_lang-1".to_owned(),
            command: PathBuf::from(cmd),
            args: vec!["--stdio".to_owned(), "--log-level=info".to_owned()],
            transport: "stdio".to_owned(),
        };
        assert_eq!(
            validate_lsp_server_spec(&spec, ConfigSourceLayer::User),
            Ok(()),
            "normalized absolute path {cmd:?} must be accepted"
        );
        assert!(
            !Path::new(cmd).exists(),
            "validation must not require or create {cmd:?} on disk"
        );
    }

    // Already-green relative and parent-traversal controls.
    for relative_or_parent in ["mock-lsp", "./bin/mock-lsp", "../mock-lsp", "bin/mock-lsp"] {
        let spec = valid_user_spec(relative_or_parent);
        assert_eq!(
            validate_lsp_server_spec(&spec, ConfigSourceLayer::User),
            Err(NORMALIZED_PATH_ERR.to_owned()),
            "relative or parent path {relative_or_parent:?} must remain refused"
        );
    }

    assert_eq!(fixture.snapshot(), before);

    // Verify full user-layer load preserves both spaced and dot-prefixed normalized paths unchanged.
    #[cfg(not(windows))]
    let (cmd_spaces, cmd_dots) = ("/fixture dir/bin/mock-lsp", "/fixture/.server/bin/mock.lsp");
    #[cfg(windows)]
    let (cmd_spaces, cmd_dots) = (
        "C:/fixture dir/bin/mock-lsp.exe",
        "C:/fixture/.server/bin/mock.lsp.exe",
    );

    let home = fixture.0.join("home");
    let ws = fixture.0.join("ws");
    fixture.write(
        "home/.config/editxr/config.toml",
        &format!(
            "theme = \"light\"\n\n[lsp.markdown]\ncommand = \"{cmd_spaces}\"\nargs = [\"--stdio\"]\ntransport = \"stdio\"\n\n[lsp.rust]\ncommand = \"{cmd_dots}\"\nargs = [\"--stdio\", \"--check\"]\n"
        ),
    );
    let after_write = fixture.snapshot();
    let opts = OpenOptions {
        path: ws.join("README.md"),
        readonly: false,
        line: None,
        workspace_root: Some(ws),
    };
    let open = load_open_configuration(&opts, WorkspaceTrust::Default, &linux_env(&home));
    assert!(open.problems.is_empty(), "{:?}", open.problems);
    assert!(open.lsp_refusals.is_empty(), "{:?}", open.lsp_refusals);
    assert_eq!(
        open.lsp_servers,
        vec![
            LspServerSpec {
                language_id: "markdown".to_owned(),
                command: PathBuf::from(cmd_spaces),
                args: vec!["--stdio".to_owned()],
                transport: "stdio".to_owned(),
            },
            LspServerSpec {
                language_id: "rust".to_owned(),
                command: PathBuf::from(cmd_dots),
                args: vec!["--stdio".to_owned(), "--check".to_owned()],
                transport: "stdio".to_owned(),
            },
        ]
    );
    assert_eq!(open.manager.active().theme, Theme::Light);
    assert_eq!(fixture.snapshot(), after_write);
}

// traceability: untraced - LCD-03 workspace source layer, shell wrappers, plugins, network transports, control bytes and argv bounds continue to refuse with unchanged configuration (EX-253)
// mutant: M3 drop source-layer authority while repairing the predicate
#[test]
#[allow(clippy::range_plus_one)]
fn lcd_03_nonuser_and_existing_unsafe_specs_still_refuse() {
    #[cfg(not(windows))]
    let base_cmd = "/fixture/bin/mock-lsp";
    #[cfg(windows)]
    let base_cmd = r"C:\fixture\bin\mock-lsp.exe";

    let valid = valid_user_spec(base_cmd);
    assert_eq!(
        validate_lsp_server_spec(&valid, ConfigSourceLayer::User),
        Ok(())
    );

    // 1. Source-layer authority: non-User source layers must refuse even when the command is valid.
    for non_user in [
        ConfigSourceLayer::Workspace,
        ConfigSourceLayer::BuiltinDefaults,
        ConfigSourceLayer::System,
        ConfigSourceLayer::Environment,
        ConfigSourceLayer::Cli,
    ] {
        assert_eq!(
            validate_lsp_server_spec(&valid, non_user),
            Err(WORKSPACE_LAYER_ERR.to_owned()),
            "non-user source {non_user:?} must be refused"
        );
    }

    // 2. Language ID validation.
    for bad_lang in ["", "rust/lsp", "rust lsp", &"a".repeat(65)] {
        let spec = LspServerSpec {
            language_id: (*bad_lang).to_owned(),
            ..valid.clone()
        };
        assert_eq!(
            validate_lsp_server_spec(&spec, ConfigSourceLayer::User),
            Err("LSP refused: invalid language identifier".to_owned())
        );
    }

    // 3. Transport validation.
    let tcp_spec = LspServerSpec {
        transport: "tcp".to_owned(),
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&tcp_spec, ConfigSourceLayer::User),
        Err("LSP refused: network or non-stdio transport \"tcp\" is not permitted".to_owned())
    );

    // 4. Control bytes and command byte-length boundaries (N = MAX_LSP_ARG_BYTES, N+1).
    let control_cmd = LspServerSpec {
        command: PathBuf::from(format!("{base_cmd}\n")),
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&control_cmd, ConfigSourceLayer::User),
        Err(
            "LSP refused: executable path is empty, oversized, or contains control characters"
                .to_owned()
        )
    );

    #[cfg(not(windows))]
    let prefix = "/a/";
    #[cfg(windows)]
    let prefix = r"C:\a\";

    let exact_cmd = format!("{prefix}{}", "b".repeat(MAX_LSP_ARG_BYTES - prefix.len()));
    assert_eq!(exact_cmd.len(), MAX_LSP_ARG_BYTES);
    assert_eq!(
        validate_lsp_server_spec(&valid_user_spec(&exact_cmd), ConfigSourceLayer::User),
        Ok(())
    );

    let over_cmd = format!(
        "{prefix}{}",
        "b".repeat(MAX_LSP_ARG_BYTES + 1 - prefix.len())
    );
    assert_eq!(over_cmd.len(), MAX_LSP_ARG_BYTES + 1);
    assert_eq!(
        validate_lsp_server_spec(&valid_user_spec(&over_cmd), ConfigSourceLayer::User),
        Err(
            "LSP refused: executable path is empty, oversized, or contains control characters"
                .to_owned()
        )
    );

    // 5. Shell wrappers, plugins, network args, and argv count/byte bounds.
    assert_shell_plugin_network_and_argv_refusals(&valid);
}

#[allow(clippy::range_plus_one)]
fn assert_shell_plugin_network_and_argv_refusals(valid: &LspServerSpec) {
    #[cfg(not(windows))]
    let (shell_cmd, plugin_cmd) = ("/bin/sh", "/fixture/bin/liblsp.dylib");
    #[cfg(windows)]
    let (shell_cmd, plugin_cmd) = (r"C:\Windows\System32\cmd.exe", r"C:\fixture\bin\lsp.dll");

    assert_eq!(
        validate_lsp_server_spec(&valid_user_spec(shell_cmd), ConfigSourceLayer::User),
        Err("LSP refused: shell wrappers and command interpolation are not permitted".to_owned())
    );
    assert_eq!(
        validate_lsp_server_spec(&valid_user_spec(plugin_cmd), ConfigSourceLayer::User),
        Err("LSP refused: in-process plugins and dynamic libraries are not permitted".to_owned())
    );

    let shell_arg_spec = LspServerSpec {
        args: vec!["-c".to_owned()],
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&shell_arg_spec, ConfigSourceLayer::User),
        Err("LSP refused: shell command interpolation flags are not permitted".to_owned())
    );

    let net_arg_spec = LspServerSpec {
        args: vec!["--socket=127.0.0.1:9000".to_owned()],
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&net_arg_spec, ConfigSourceLayer::User),
        Err("LSP refused: network transports and socket flags are not permitted".to_owned())
    );

    let plugin_arg_spec = LspServerSpec {
        args: vec!["--plugin=extra.wasm".to_owned()],
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&plugin_arg_spec, ConfigSourceLayer::User),
        Err("LSP refused: in-process plugins are not permitted".to_owned())
    );

    let max_args_spec = LspServerSpec {
        args: (0..MAX_LSP_ARGS).map(|i| format!("--arg-{i}")).collect(),
        ..valid.clone()
    };
    assert_eq!(
        validate_lsp_server_spec(&max_args_spec, ConfigSourceLayer::User),
        Ok(())
    );

    let over_args_spec = LspServerSpec {
        args: (0..MAX_LSP_ARGS + 1)
            .map(|i| format!("--arg-{i}"))
            .collect(),
        ..valid.clone()
    };
    assert!(validate_lsp_server_spec(&over_args_spec, ConfigSourceLayer::User).is_err());
}
