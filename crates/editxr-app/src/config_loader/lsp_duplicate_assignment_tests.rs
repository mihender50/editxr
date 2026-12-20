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

fn refusal_reasons(open: &OpenConfig, cfg_path: &Path) -> Vec<String> {
    let prefix = format!("{}: ", cfg_path.display());
    open.lsp_refusals
        .iter()
        .map(|msg| {
            msg.strip_prefix(&prefix)
                .unwrap_or_else(|| panic!("expected refusal prefixed with {prefix:?}, got {msg:?}"))
                .to_owned()
        })
        .collect()
}

// traceability: untraced - R1191C-01 (#253) pins SeenLspKeys::PLUGIN duplicate tracking in parse_lsp_assignment and end-to-end refusal reasons without path-substring false positives; post-v1 slice-local witness outside features.yaml.
// mutant: M5 drop plugin tracking in SeenLspKeys::mark_if_consumed (remove "plugin" => Self::PLUGIN or set PLUGIN = 0) in crates/editxr-app/src/config_loader.rs.
#[test]
fn r1191c_01_plugin_tracking_pins_duplicate_refusal_on_m5() {
    use super::{
        flush_lsp_table, parse_lsp_assignment, ConfigSourceLayer, LspStanzaState, SeenLspKeys,
        StagedLspSection,
    };

    // 1. Direct bitmask boundary: 1st plugin marks without duplicate, 2nd reports duplicate.
    let mut seen = SeenLspKeys::default();
    assert_eq!(seen.mark_if_consumed("plugin"), Some(false));
    assert_eq!(seen.mark_if_consumed("plugin"), Some(true));

    // 2. Direct parse_lsp_assignment + flush_lsp_table boundary across 1 vs 2 plugin assignments.
    let path = Path::new("/tmp/r1191c-cfg.toml");
    let mut staged = StagedLspSection::default();
    let mut stanza = LspStanzaState {
        lang: Some("markdown".to_owned()),
        ..LspStanzaState::default()
    };
    parse_lsp_assignment("plugin = \"a.dylib\"", path, &mut staged, &mut stanza);
    assert!(
        staged.refusals.is_empty(),
        "first plugin assignment must not emit a duplicate refusal: {:?}",
        staged.refusals
    );
    assert_eq!(stanza.transport, "plugin");

    parse_lsp_assignment("plugin = \"b.dylib\"", path, &mut staged, &mut stanza);
    assert_eq!(
        staged.refusals,
        vec!["/tmp/r1191c-cfg.toml: LSP refused: duplicate [lsp] key \"plugin\"".to_owned()],
        "second plugin assignment in the same stanza must emit duplicate plugin refusal"
    );

    // Flushing resets PLUGIN tracking for the next stanza (1st plugin in stanza 2 is not duplicate).
    flush_lsp_table(&mut staged, ConfigSourceLayer::User, path, &mut stanza);
    stanza.lang = Some("rust".to_owned());
    let refusals_before_second_stanza = staged.refusals.len();
    parse_lsp_assignment("plugin = \"c.dylib\"", path, &mut staged, &mut stanza);
    assert_eq!(
        staged.refusals.len(),
        refusals_before_second_stanza,
        "first plugin in a fresh stanza must not trigger duplicate refusal: {:?}",
        staged.refusals
    );

    // 3. End-to-end check using `refusal_reasons` (strips the full `<cfg_path>: ` prefix so
    // any caller-provided TMPDIR — including one containing "duplicate" or "plugin" — works
    // cleanly without false-positive path-substring matches):
    // 1 plugin emits only non-stdio transport; 2 plugins also emit exact duplicate key "plugin".
    for (single_label, pair_label) in [
        ("r1191c-m5-one", "r1191c-m5-two"),
        ("duplicate-plugin-one", "duplicate-plugin-two"),
    ] {
        let single_scratch = OwnedScratch::new(single_label);
        let (single_path, single_open) = single_scratch.load_open(
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nplugin = \"a.dylib\"\n",
            None,
            WorkspaceTrust::Restricted,
        );
        assert!(single_open.lsp_servers.is_empty());
        let single_reasons = refusal_reasons(&single_open, &single_path);
        assert!(
            !single_reasons
                .iter()
                .any(|reason| reason.contains("duplicate")),
            "{single_label}: single plugin line must not emit duplicate refusal: {single_reasons:?}"
        );
        assert!(
            single_reasons
                .iter()
                .any(|reason| reason.contains("non-stdio transport")),
            "{single_label}: single plugin line must still emit non-stdio transport refusal: {single_reasons:?}"
        );

        let pair_scratch = OwnedScratch::new(pair_label);
        let (pair_path, pair_open) = pair_scratch.load_open(
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nplugin = \"a.dylib\"\nplugin = \"b.dylib\"\n",
            None,
            WorkspaceTrust::Restricted,
        );
        assert!(pair_open.lsp_servers.is_empty());
        let pair_reasons = refusal_reasons(&pair_open, &pair_path);
        assert!(
            pair_reasons
                .iter()
                .any(|reason| reason == "LSP refused: duplicate [lsp] key \"plugin\""),
            "{pair_label}: two plugin lines must emit exact duplicate plugin refusal reason (not path match), got {pair_reasons:?}"
        );
    }
}

// traceability: untraced - R1191C-02 (#253) pins the early return after duplicate detection in parse_lsp_assignment so duplicate assignments neither overwrite first-assigned stanza state nor emit fallthrough parse/validation refusals; post-v1 slice-local witness outside features.yaml.
// mutant: M10 remove the early `return;` after pushing duplicate [lsp] key refusal in parse_lsp_assignment in crates/editxr-app/src/config_loader.rs.
#[test]
fn r1191c_02_duplicate_assignment_early_return_preserves_first_stanza_state_on_m10() {
    use super::{parse_lsp_assignment, LspStanzaState, StagedLspSection};

    // 1. Direct stanza-state pin across all 5 consumed keys (language_id, command, args, transport, plugin).
    let path = Path::new("/tmp/r1191c-m10.toml");
    let mut staged = StagedLspSection::default();
    let mut stanza = LspStanzaState::default();

    parse_lsp_assignment("language_id = \"markdown\"", path, &mut staged, &mut stanza);
    parse_lsp_assignment(
        "command = \"/usr/bin/first-lsp\"",
        path,
        &mut staged,
        &mut stanza,
    );
    parse_lsp_assignment("args = [\"--first\"]", path, &mut staged, &mut stanza);
    parse_lsp_assignment("plugin = \"a.dylib\"", path, &mut staged, &mut stanza);
    parse_lsp_assignment("transport = \"stdio\"", path, &mut staged, &mut stanza);
    assert!(staged.refusals.is_empty(), "{:?}", staged.refusals);

    // Repeat every key with distinct or malformed values: early return must prevent state mutation
    // and prevent secondary malformed-value refusals.
    parse_lsp_assignment("language_id = \"rust\"", path, &mut staged, &mut stanza);
    parse_lsp_assignment("language_id = 123", path, &mut staged, &mut stanza);
    parse_lsp_assignment(
        "command = \"/usr/bin/second-lsp\"",
        path,
        &mut staged,
        &mut stanza,
    );
    parse_lsp_assignment("args = [\"--second\"]", path, &mut staged, &mut stanza);
    parse_lsp_assignment("args = \"not-an-array\"", path, &mut staged, &mut stanza);
    parse_lsp_assignment("transport = \"tcp\"", path, &mut staged, &mut stanza);
    parse_lsp_assignment("plugin = \"b.dylib\"", path, &mut staged, &mut stanza);

    assert_eq!(stanza.lang.as_deref(), Some("markdown"));
    assert_eq!(stanza.cmd.as_deref(), Some("/usr/bin/first-lsp"));
    assert_eq!(stanza.args, vec!["--first".to_owned()]);
    assert_eq!(stanza.transport, "stdio");
    assert_eq!(
        staged.refusals,
        vec![
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"language_id\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"language_id\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"command\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"args\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"args\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"transport\"".to_owned(),
            "/tmp/r1191c-m10.toml: LSP refused: duplicate [lsp] key \"plugin\"".to_owned(),
        ]
    );

    // 2. End-to-end pin: valid first + malformed/non-stdio second emits ONLY the duplicate refusal
    // (if early return is removed, fallthrough also emits malformed/non-stdio refusals).
    let e2e_cases: &[(&str, &str, &str)] = &[
        (
            "r1191c-m10-args",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\nargs = [\"--stdio\"]\nargs = \"bad\"\n",
            "LSP refused: duplicate [lsp] key \"args\"",
        ),
        (
            "r1191c-m10-transport",
            "[lsp.markdown]\ncommand = \"/usr/bin/marksman\"\ntransport = \"stdio\"\ntransport = \"tcp\"\n",
            "LSP refused: duplicate [lsp] key \"transport\"",
        ),
        (
            "r1191c-m10-lang",
            "[lsp]\nlanguage_id = \"markdown\"\nlanguage_id = 123\ncommand = \"/usr/bin/marksman\"\n",
            "LSP refused: duplicate [lsp] key \"language_id\"",
        ),
    ];

    for (label, toml, expected_reason) in e2e_cases {
        let scratch = OwnedScratch::new(label);
        let (cfg_path, open) = scratch.load_open(toml, None, WorkspaceTrust::Restricted);
        assert!(
            open.lsp_servers.is_empty(),
            "{label}: {:?}",
            open.lsp_servers
        );
        assert_eq!(
            refusal_reasons(&open, &cfg_path),
            vec![(*expected_reason).to_owned()],
            "{label}: early return must emit only the duplicate refusal without fallthrough refusals"
        );
    }
}
