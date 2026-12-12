//! E19: the CLI help and the config surface say only what the binary does.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

fn help_text() -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_editxr"))
        .arg("--help")
        .output()
        .expect("run help");
    assert!(output.status.success());
    String::from_utf8(output.stdout).expect("UTF-8 help")
}

/// Every `"--flag"` literal the parser matches on (the non-test part of cli.rs), minus the bare `--` separator.
fn parser_flags() -> BTreeSet<String> {
    let source = include_str!("../src/cli.rs");
    let production = source
        .split("#[cfg(test)]")
        .next()
        .expect("production part");
    let mut flags = BTreeSet::new();
    for piece in production.split('"').skip(1).step_by(2) {
        if piece.len() > 2
            && piece.starts_with("--")
            && piece[2..]
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '-')
        {
            flags.insert(piece.to_string());
        }
    }
    flags
}

// traceability: untraced - E19 (Refs #191) help lists every flag the parser accepts.
#[test]
fn e19_help_lists_every_flag_the_parser_accepts() {
    let help = help_text();
    let flags = parser_flags();
    for expected in ["--readonly", "--line", "--workspace", "--trust", "--policy"] {
        assert!(
            flags.contains(expected),
            "scanner missed {expected}: {flags:?}"
        );
    }
    let missing: Vec<_> = flags
        .iter()
        .filter(|f| !help.contains(f.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "flags the parser accepts but --help omits: {missing:?}\n{help}"
    );
}

// traceability: untraced - E19 (Refs #191) the linked-crates line prints names only, never a limit constant.
#[test]
fn e19_linked_crates_line_has_names_only() {
    let help = help_text();
    let line = help
        .lines()
        .find(|l| l.starts_with("Linked crates:"))
        .expect("linked crates line");
    assert!(!line.contains("256"), "{line}");
    for name in line["Linked crates:".len()..].split(',') {
        assert!(
            name.trim().starts_with("editxr-"),
            "not a crate name: {name:?} in {line}"
        );
    }
}

const REFUSAL: &str = "network A2A is not available in this build; A2A runs on the local socket";

fn open_with_user_config(config: &str) -> (bool, String) {
    let root = test_tmp::temp_dir().join(format!(
        "editxr-e19-{}-{}",
        std::process::id(),
        config.len()
    ));
    let xdg = root.join("xdg/editxr");
    fs::create_dir_all(&xdg).expect("config dir");
    fs::write(xdg.join("config.toml"), config).expect("config");
    let file = root.join("doc.md");
    fs::write(&file, "# e19\n").expect("doc");
    let output = Command::new(env!("CARGO_BIN_EXE_editxr"))
        .args(["open", file.to_str().expect("path")])
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("xdg"))
        .env_remove("APPDATA")
        .output()
        .expect("run open");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(&root);
    (output.status.success(), text)
}

// traceability: untraced - E19 (Refs #191) network A2A settings set to true are refused at config load.
#[test]
fn e19_true_network_a2a_settings_are_refused_with_the_clear_message() {
    for config in [
        "a2a_network_listener = true\n",
        "allow_insecure_remote_agents = true\n",
        "agent_binding = \"remote:0.0.0.0:9\"\n",
    ] {
        let (_, text) = open_with_user_config(config);
        assert!(text.contains(REFUSAL), "{config:?} not refused: {text}");
    }
}

// traceability: untraced - E19 (Refs #191) false/local stay accepted so migrate-config output loads.
#[test]
fn e19_false_and_local_stay_accepted() {
    let (_, text) = open_with_user_config(
        "a2a_network_listener = false\nallow_insecure_remote_agents = false\nagent_binding = \"local\"\n",
    );
    assert!(!text.contains(REFUSAL), "{text}");
}
