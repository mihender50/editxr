//! Tests for r1191-253-lsp-config-duplicate-assignment-refusal (LCD-01..LCD-03).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use editxr_core::{Theme, WorkspaceTrust};

use super::{load_open_configuration, ConfigEnv, LspServerSpec, OpenConfig};
use crate::cli::OpenOptions;

static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

struct OwnedScratch {
    root: PathBuf,
}

impl OwnedScratch {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = crate::test_tmp::temp_dir()
            .join(format!("editxr-r1191-{label}-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).expect("create owned test scratch directory");
        Self { root }
    }

    fn write_file(&self, rel: &str, body: &str) -> PathBuf {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().expect("parent directory")).expect("create parent dir");
        fs::write(&path, body).expect("write fixture file");
        path
    }

    fn load_open(
        &self,
        user_toml: &str,
        workspace_toml: Option<&str>,
        trust: WorkspaceTrust,
    ) -> (PathBuf, OpenConfig) {
        let home = self.root.join("home");
        let ws = self.root.join("ws");
        let user_cfg = self.write_file("home/.config/editxr/config.toml", user_toml);
        if let Some(ws_body) = workspace_toml {
            self.write_file("ws/.editxr/config.toml", ws_body);
        }
        let doc = self.write_file("ws/doc.md", "# Title\nbody\n");
        let env = ConfigEnv {
            os: "linux".to_owned(),
            home: Some(home),
            xdg_config_home: None,
            appdata: None,
        };
        let opts = OpenOptions {
            path: doc,
            readonly: false,
            line: None,
            workspace_root: Some(ws),
        };
        let open = load_open_configuration(&opts, trust, &env);
        (user_cfg, open)
    }
}

impl Drop for OwnedScratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn assert_duplicate_refusal(open: &OpenConfig, cfg_path: &Path, key: &str, context: &str) {
    let path_str = cfg_path.display().to_string();
    assert!(
        open.lsp_servers.is_empty(),
        "{context}: repeated {key:?} must expose no launchable LSP server, got {:?}",
        open.lsp_servers
    );
    assert!(
        open.lsp_refusals.iter().any(|msg| {
            msg.contains(&path_str)
                && msg.to_ascii_lowercase().contains("duplicate")
                && msg.contains(key)
        }),
        "{context}: expected duplicate refusal naming path {path_str:?} and key {key:?}, got {:?}",
        open.lsp_refusals
    );
}

// traceability: untraced - LCD-01 live in r1191-253-lsp-config-duplicate-assignment-refusal slice spec (#253); spec/ manifests are outside Touches
#[test]
fn lcd_01_repeated_consumed_fields_refuse_even_identical() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "conflicting-command",
            "command",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ncommand = \"/usr/bin/other-lsp\"\n",
        ),
        (
            "identical-command",
            "command",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ncommand = \"/usr/bin/marksman\"\n",
        ),
        (
            "malformed-first-valid-second-command",
            "command",
            "[lsp.markdown]\ncommand = unquoted_bad\ncommand = \"/usr/bin/marksman\"\n",
        ),
        (
            "conflicting-language-id",
            "language_id",
            "[lsp]\nlanguage_id = \"markdown\"\nlanguage_id = \"rust\"\ncommand = \"/usr/bin/marksman\"\n",
        ),
        (
            "identical-language-id",
            "language_id",
            "[lsp]\nlanguage_id = \"markdown\"\nlanguage_id = \"markdown\"\ncommand = \"/usr/bin/marksman\"\n",
        ),
        (
            "malformed-first-valid-second-language-id",
            "language_id",
            "[lsp]\nlanguage_id = 123\nlanguage_id = \"markdown\"\ncommand = \"/usr/bin/marksman\"\n",
        ),
        (
            "conflicting-args",
            "args",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = [\"--a\"]\nargs = [\"--b\"]\n",
        ),
        (
            "identical-args",
            "args",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = [\"--stdio\"]\nargs = [\"--stdio\"]\n",
        ),
        (
            "malformed-first-valid-second-args",
            "args",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = \"not-an-array\"\nargs = [\"--stdio\"]\n",
        ),
        (
            "conflicting-transport",
            "transport",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ntransport = \"tcp\"\ntransport = \"stdio\"\n",
        ),
        (
            "identical-transport",
            "transport",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ntransport = \"stdio\"\ntransport = \"stdio\"\n",
        ),
        (
            "duplicate-plugin",
            "plugin",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nplugin = \"a.dylib\"\nplugin = \"b.dylib\"\n",
        ),
        (
            "duplicate-in-first-stanza-blocks-layer",
            "command",
            "[lsp.markdown]\ncommand = \"/usr/bin/a\"\ncommand = \"/usr/bin/b\"\n\n[lsp.rust]\ncommand = \"/usr/bin/rust-analyzer\"\n",
        ),
        (
            "duplicate-in-last-stanza-blocks-layer",
            "command",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\n\n[lsp.rust]\ncommand = \"/usr/bin/ra-1\"\ncommand = \"/usr/bin/ra-2\"\n",
        ),
    ];

    for (label, key, toml) in cases {
        let scratch = OwnedScratch::new(label);
        let (cfg_path, open) = scratch.load_open(toml, None, WorkspaceTrust::Restricted);
        assert_duplicate_refusal(&open, &cfg_path, key, label);
    }
}

// traceability: untraced - LCD-02 live in r1191-253-lsp-config-duplicate-assignment-refusal slice spec (#253); spec/ manifests are outside Touches
#[test]
fn lcd_02_stanza_boundaries_comments_and_valid_controls() {
    // Blank lines and comments inside a stanza must NOT reset duplicate detection.
    let separated_scratch = OwnedScratch::new("blank-comment-separated");
    let (sep_path, sep_open) = separated_scratch.load_open(
        "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\n\n# comment line\n\ncommand = \"/usr/bin/marksman\"\n",
        None,
        WorkspaceTrust::Restricted,
    );
    assert_duplicate_refusal(&sep_open, &sep_path, "command", "blank-comment-separated");

    // Distinct stanzas keep independent key sets and preserve exact argv/language/transport.
    let distinct_scratch = OwnedScratch::new("distinct-stanzas");
    let (_, distinct_open) = distinct_scratch.load_open(
        "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = [\"server\", \"--stdio\"]\ntransport = \"stdio\"\n\n[lsp.rust]\nlanguage_id = \"rust\"\ncommand = \"/usr/bin/rust-analyzer\"\nargs = [\"--log-file\", \"ra.log\"]\ntransport = \"stdio\"\n",
        None,
        WorkspaceTrust::Restricted,
    );
    assert!(
        distinct_open.lsp_refusals.is_empty(),
        "distinct valid stanzas must not refuse: {:?}",
        distinct_open.lsp_refusals
    );
    assert_eq!(
        distinct_open.lsp_servers,
        vec![
            LspServerSpec {
                language_id: "markdown".to_owned(),
                command: PathBuf::from("/usr/bin/marksman"),
                args: vec!["server".to_owned(), "--stdio".to_owned()],
                transport: "stdio".to_owned(),
            },
            LspServerSpec {
                language_id: "rust".to_owned(),
                command: PathBuf::from("/usr/bin/rust-analyzer"),
                args: vec!["--log-file".to_owned(), "ra.log".to_owned()],
                transport: "stdio".to_owned(),
            },
        ]
    );

    // Cross-stanza language replacement policy is preserved when each stanza assigns keys once.
    let replace_scratch = OwnedScratch::new("cross-stanza-replacement");
    let (_, replace_open) = replace_scratch.load_open(
        "[lsp.markdown]\ncommand = \"/usr/bin/old-md\"\nargs = [\"--old\"]\n\n[lsp.markdown]\ncommand = \"/usr/bin/new-md\"\nargs = [\"--new\"]\n",
        None,
        WorkspaceTrust::Restricted,
    );
    assert!(
        replace_open.lsp_refusals.is_empty(),
        "cross-stanza replacement must not refuse: {:?}",
        replace_open.lsp_refusals
    );
    assert_eq!(
        replace_open.lsp_servers,
        vec![LspServerSpec {
            language_id: "markdown".to_owned(),
            command: PathBuf::from("/usr/bin/new-md"),
            args: vec!["--new".to_owned()],
            transport: "stdio".to_owned(),
        }]
    );

    // Interleaved non-LSP table boundaries reset tracking cleanly across 2 and 3 stanzas.
    let interleaved_scratch = OwnedScratch::new("interleaved-table");
    let (_, interleaved_open) = interleaved_scratch.load_open(
        "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\n\n[keybindings]\n\n[lsp.rust]\ncommand = \"/usr/bin/rust-analyzer\"\n\n[lsp.python]\ncommand = \"/usr/bin/pyright-langserver\"\n",
        None,
        WorkspaceTrust::Restricted,
    );
    assert!(
        interleaved_open.lsp_refusals.is_empty(),
        "interleaved table boundary must reset tracking: {:?}",
        interleaved_open.lsp_refusals
    );
    assert_eq!(distinct_open.lsp_servers.len(), 2);
    assert_eq!(interleaved_open.lsp_servers.len(), 3);
}

// traceability: untraced - LCD-03 live in r1191-253-lsp-config-duplicate-assignment-refusal slice spec (#253); spec/ manifests are outside Touches
#[test]
fn lcd_03_open_configuration_keeps_core_and_refuses_launch() {
    // Ambiguous user config refuses LSP launch while preserving unrelated valid core settings.
    let ambig_scratch = OwnedScratch::new("ambiguous-keeps-core");
    let (cfg_path, open) = ambig_scratch.load_open(
        "tab_width = 2\ntheme = \"light\"\n\n[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ncommand = \"/usr/bin/marksman-alt\"\n",
        None,
        WorkspaceTrust::Restricted,
    );
    assert!(open.problems.is_empty(), "{:?}", open.problems);
    assert_eq!(open.manager.active().tab_width, 2);
    assert_eq!(open.manager.active().theme, Theme::Light);
    assert_duplicate_refusal(&open, &cfg_path, "command", "ambiguous-keeps-core");

    // Retained GREEN controls: malformed command/args, non-stdio transport, plugin, and workspace table.
    let retained: &[(&str, &str, Option<&str>, &str)] = &[
        (
            "retained-malformed-command",
            "tab_width = 2\n[lsp.markdown]\ncommand = unquoted\n",
            None,
            "LSP refused",
        ),
        (
            "retained-malformed-args",
            "tab_width = 2\n[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = \"bad\"\n",
            None,
            "malformed args",
        ),
        (
            "retained-non-stdio-transport",
            "tab_width = 2\n[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ntransport = \"tcp\"\n",
            None,
            "non-stdio transport",
        ),
        (
            "retained-single-plugin",
            "tab_width = 2\n[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nplugin = \"evil.dylib\"\n",
            None,
            "non-stdio transport",
        ),
        (
            "retained-workspace-table",
            "tab_width = 2\n[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\n",
            Some("[lsp.markdown]\ncommand = \"/usr/bin/ws-lsp\"\n"),
            "workspace configuration",
        ),
    ];

    for (label, user_toml, ws_toml, needle) in retained {
        let scratch = OwnedScratch::new(label);
        let (_, open_cfg) = scratch.load_open(user_toml, *ws_toml, WorkspaceTrust::Trusted);
        assert_eq!(
            open_cfg.manager.active().tab_width,
            2,
            "{label}: core setting preserved"
        );
        assert!(
            open_cfg.lsp_servers.is_empty(),
            "{label}: no launchable server"
        );
        assert!(
            open_cfg.lsp_refusals.iter().any(|msg| msg.contains(needle)),
            "{label}: expected refusal containing {needle:?}, got {:?}",
            open_cfg.lsp_refusals
        );
    }
}
