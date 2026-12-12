//! Real-binary opt-in and no-clobber witnesses for R805-413 / F-021.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_ipc::copilot::CopilotAgentTemplateKind;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);
const KINDS: [(&str, CopilotAgentTemplateKind); 4] = [
    ("spec-reviewer", CopilotAgentTemplateKind::SpecReviewer),
    (
        "security-reviewer",
        CopilotAgentTemplateKind::SecurityReviewer,
    ),
    ("test-designer", CopilotAgentTemplateKind::TestDesigner),
    (
        "architecture-adversary",
        CopilotAgentTemplateKind::ArchitectureAdversary,
    ),
];

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = crate::test_tmp::temp_dir().join(format!(
            "editxr-copilot-template-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("exclusive private fixture");
        for dir in ["home/.config", "workspace", "empty-path"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(
            root.join("home/.config/copilot.json"),
            b"owner configuration",
        )
        .unwrap();
        fs::write(root.join("workspace/keep.md"), b"unrelated source").unwrap();
        Self(root)
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_editxr"));
        cmd.current_dir(self.0.join("workspace"))
            .env("HOME", self.0.join("home"))
            .env("USERPROFILE", self.0.join("home"))
            .env("XDG_CONFIG_HOME", self.0.join("home/.config"))
            .env("APPDATA", self.0.join("home/.config"))
            .env("PATH", self.0.join("empty-path"));
        cmd
    }

    fn install(&self, kind: &str, dir: &Path) -> Output {
        self.command()
            .args([
                "integrations",
                "copilot",
                "install-template",
                kind,
                "--output-dir",
            ])
            .arg(dir)
            .output()
            .expect("run real binary")
    }

    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_symlink() {
                    files.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read_link(&path)
                            .unwrap()
                            .to_string_lossy()
                            .as_bytes()
                            .to_vec(),
                    );
                } else if meta.is_dir() {
                    walk(root, &path, files);
                } else {
                    files.insert(
                        path.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read(&path).unwrap(),
                    );
                }
            }
        }
        let mut files = BTreeMap::new();
        walk(&self.0, &self.0, &mut files);
        files
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// traceability: F-021-EVT-02 - R805-413-01 installs exactly the requested existing template through the binary.
// mutant: dispatch install-template as a successful no-op.
#[test]
fn copilot_template_cli_installs_only_each_requested_kind() {
    for (name, kind) in KINDS {
        let f = Fixture::new();
        let target = f.0.join("explicit output/agents");
        let mut expected = f.snapshot();
        let output = f.install(name, &target);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        expected.insert(
            PathBuf::from("explicit output/agents").join(kind.filename()),
            kind.content().into_bytes(),
        );
        assert_eq!(f.snapshot(), expected);
    }
}

// traceability: F-021-UNW-01 - R805-413-02 refuses existing files and directories without changing configuration.
// mutant: replace create_new with a truncating create.
#[test]
fn copilot_template_cli_refuses_existing_destinations() {
    for directory in [false, true] {
        let f = Fixture::new();
        let target = f.0.join("agents");
        fs::create_dir(&target).unwrap();
        let dest = target.join(CopilotAgentTemplateKind::SpecReviewer.filename());
        if directory {
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("keep"), b"existing directory contents").unwrap();
        } else {
            fs::write(&dest, b"existing template: do not overwrite").unwrap();
        }
        let before = f.snapshot();
        let output = f.install("spec-reviewer", &target);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("template installation failed"));
        assert_eq!(f.snapshot(), before);
    }
}

// traceability: F-021-UNW-01 - R805-413-02 refuses both live and dangling destination symlinks.
// mutant: unlink the destination symlink before the exclusive open.
#[cfg(unix)]
#[test]
fn copilot_template_cli_refuses_symlinks_without_following_or_replacing() {
    for dangling in [false, true] {
        let f = Fixture::new();
        let target = f.0.join("agents");
        fs::create_dir(&target).unwrap();
        let referent = f.0.join("owner-template");
        if !dangling {
            fs::write(&referent, b"owner template bytes").unwrap();
        }
        let dest = target.join(CopilotAgentTemplateKind::SpecReviewer.filename());
        std::os::unix::fs::symlink(&referent, &dest).unwrap();
        let before = f.snapshot();
        let output = f.install("spec-reviewer", &target);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(f.snapshot(), before);
        assert!(fs::symlink_metadata(&dest).unwrap().is_symlink());
    }
}

// traceability: F-021-EVT-02 - malformed or incomplete explicit commands cannot write any configuration.
// mutant: accept a trailing argument after the output directory.
#[test]
fn copilot_template_cli_rejects_invalid_arguments_without_writes() {
    let invalid: &[&[&str]] = &[
        &[],
        &["unknown", "--output-dir", "agents"],
        &["spec-reviewer"],
        &["spec-reviewer", "--output-dir"],
        &["spec-reviewer", "--output-dir", ""],
        &["spec-reviewer", "--other", "agents"],
        &["spec-reviewer", "--output-dir", "agents", "extra"],
        &[
            "spec-reviewer",
            "--output-dir",
            "agents",
            "--output-dir",
            "elsewhere",
        ],
    ];
    let f = Fixture::new();
    let before = f.snapshot();
    for args in invalid {
        let invoke = || {
            f.command()
                .args(["integrations", "copilot", "install-template"])
                .args(*args)
                .output()
                .unwrap()
        };
        let output = invoke();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).starts_with("editxr: "));
        assert_eq!(invoke().stderr, output.stderr, "deterministic CLI error");
        assert_eq!(f.snapshot(), before);
    }
}

// traceability: F-021-EVT-02 - help and spawn do not install templates or discover/write user config.
// mutant: omit install-template from the usage text.
#[test]
fn copilot_template_cli_help_and_spawn_do_not_write_configuration() {
    let f = Fixture::new();
    let before = f.snapshot();
    for args in [
        vec!["--help"],
        vec!["integrations", "copilot", "install-template", "--help"],
    ] {
        let output = f.command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(help.contains("install-template <kind> --output-dir <directory>"));
        for (name, _) in KINDS {
            assert!(help.contains(name));
        }
        assert_eq!(f.snapshot(), before);
    }
    // PATH contains only our empty private directory: no real Copilot/paid call.
    let output = f
        .command()
        .args(["integrations", "copilot", "spawn"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(f.snapshot(), before);
}

// traceability: F-021-UNW-01 - two real installers cannot both claim the same destination.
// mutant: replace exclusive creation with append/create so both installers succeed.
#[test]
fn copilot_template_cli_concurrent_install_has_one_winner() {
    let f = Fixture::new();
    let target = f.0.join("agents");
    fs::create_dir(&target).unwrap();
    let mut expected = f.snapshot();
    let command = || {
        let mut c = f.command();
        c.args([
            "integrations",
            "copilot",
            "install-template",
            "spec-reviewer",
            "--output-dir",
        ])
        .arg(&target)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        c
    };
    let first = command().spawn().unwrap();
    let second = command().spawn().unwrap();
    let mut codes = [
        first.wait_with_output().unwrap().status.code(),
        second.wait_with_output().unwrap().status.code(),
    ];
    codes.sort_unstable();
    assert_eq!(codes, [Some(0), Some(1)]);
    let kind = CopilotAgentTemplateKind::SpecReviewer;
    expected.insert(
        PathBuf::from("agents").join(kind.filename()),
        kind.content().into_bytes(),
    );
    assert_eq!(f.snapshot(), expected);
}

// traceability: F-021-UNW-01 - output-directory failures retain existing bytes and report an IO error.
// mutant: turn an installation IO error into success.
#[test]
fn copilot_template_cli_reports_output_directory_failure() {
    let f = Fixture::new();
    let target = f.0.join("not-a-directory");
    fs::write(&target, b"existing owner data").unwrap();
    let before = f.snapshot();
    let output = f.install("test-designer", &target);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("template installation failed"));
    assert_eq!(f.snapshot(), before);
}
