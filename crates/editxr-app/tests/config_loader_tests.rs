//! Tests for F-032 config file loading (#422, ADR-390-003 O2) and its F-045 trust interaction.

#[path = "../../editxr-testkit/src/test_tmp.rs"]
mod test_tmp;

use editxr_app::config_loader::{
    load_config_layers, load_open_configuration, user_config_candidates, workspace_config_path,
    ConfigEnv,
};
use editxr_app::OpenOptions;
use editxr_core::{ConfigSourceLayer, Theme, WorkspaceTrust};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir()
            .join(format!("editxr-config-test-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, text).expect("write");
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn env(os: &str, home: &Path) -> ConfigEnv {
    ConfigEnv {
        os: os.to_string(),
        home: Some(home.to_path_buf()),
        xdg_config_home: None,
        appdata: Some(home.join("AppData")),
    }
}

fn options(root: &Path) -> OpenOptions {
    OpenOptions {
        path: root.join("doc.md"),
        readonly: false,
        line: None,
        workspace_root: Some(root.to_path_buf()),
    }
}

// traceability: F-032-UBI-02 - config discovery order is Application Support then XDG on macOS, XDG on Linux, APPDATA on Windows.
#[test]
fn config_paths_follow_apple_and_xdg_precedence() {
    let dir = Dir::new();
    let home = dir.0.join("home");
    let home = home.as_path();
    let mac = user_config_candidates(&env("macos", home));
    assert_eq!(
        mac[0],
        home.join("Library/Application Support/editxr/config.toml")
    );
    assert_eq!(mac[1], home.join(".config/editxr/config.toml"));
    assert_eq!(
        user_config_candidates(&env("linux", home)),
        vec![home.join(".config/editxr/config.toml")]
    );
    let mut xdg = env("linux", home);
    let xdg_root = dir.0.join("xdg");
    xdg.xdg_config_home = Some(xdg_root.clone());
    assert_eq!(
        user_config_candidates(&xdg),
        vec![xdg_root.join("editxr/config.toml")]
    );
    xdg.xdg_config_home = Some(PathBuf::from("relative"));
    assert_eq!(
        user_config_candidates(&xdg),
        vec![home.join(".config/editxr/config.toml")]
    );
    assert_eq!(
        user_config_candidates(&env("windows", home)),
        vec![home.join("AppData/editxr/config.toml")]
    );
    let mut missing_appdata = env("windows", home);
    missing_appdata.appdata = None;
    assert!(user_config_candidates(&missing_appdata).is_empty());
}

// traceability: F-032-EVT-01 - user layer loads before the workspace layer and the first existing candidate wins.
#[test]
fn config_loader_loads_user_then_workspace_layers() {
    let dir = Dir::new();
    dir.write(
        "home/Library/Application Support/editxr/config.toml",
        "theme = \"light\"\n",
    );
    dir.write(
        "home/.config/editxr/config.toml",
        "theme = \"high-contrast\"\n",
    );
    dir.write("ws/.editxr/config.toml", "tab_width = 2\n");
    let loaded = load_config_layers(&env("macos", &dir.0.join("home")), Some(&dir.0.join("ws")));
    assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
    let kinds: Vec<_> = loaded.layers.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(
        kinds,
        vec![ConfigSourceLayer::User, ConfigSourceLayer::Workspace]
    );
    assert_eq!(loaded.layers[0].1.theme, Some(Theme::Light));
    assert_eq!(loaded.sources[1], workspace_config_path(&dir.0.join("ws")));
}

// traceability: F-045-UBI-01 - a restricted open loads the workspace file but its settings are not applied.
#[test]
fn restricted_open_ignores_the_workspace_file_and_trusted_open_applies_it() {
    let dir = Dir::new();
    dir.write("home/.config/editxr/config.toml", "tab_width = 3\n");
    dir.write(
        "ws/.editxr/config.toml",
        "tab_width = 9\ntheme = \"light\"\n",
    );
    let e = env("linux", &dir.0.join("home"));
    let opts = options(&dir.0.join("ws"));
    let restricted = load_open_configuration(&opts, WorkspaceTrust::Restricted, &e);
    assert_eq!(restricted.manager.active().tab_width, 3);
    assert_eq!(restricted.manager.active().theme, Theme::Dark);
    assert_eq!(restricted.manager.security_diagnostics().len(), 2);
    let trusted = load_open_configuration(&opts, WorkspaceTrust::Trusted, &e);
    assert_eq!(trusted.manager.active().tab_width, 9);
    assert_eq!(trusted.manager.active().theme, Theme::Light);
}

// traceability: F-032-STA-01 - an invalid or oversize file is skipped and reported, and the open continues on the remaining layers.
#[test]
fn invalid_config_file_is_reported_and_defaults_continue() {
    let dir = Dir::new();
    dir.write(
        "home/.config/editxr/config.toml",
        "tab_width = 99\ncolour = 1\n",
    );
    dir.write("ws/.editxr/config.toml", &"#".repeat(1024 * 1024 + 1));
    let opts = options(&dir.0.join("ws"));
    let result = load_open_configuration(
        &opts,
        WorkspaceTrust::Trusted,
        &env("linux", &dir.0.join("home")),
    );
    assert_eq!(result.problems.len(), 2, "{:?}", result.problems);
    assert!(result.sources.is_empty());
    assert_eq!(result.manager.active().tab_width, 4);
}

// traceability: F-032-STA-01 - a file that parses but fails merged validation falls back to defaults, never partially activates.
#[test]
fn merged_validation_failure_falls_back_to_defaults() {
    let dir = Dir::new();
    dir.write(
        "home/.config/editxr/config.toml",
        "tab_width = 32\ntheme = \"light\"\n",
    );
    let opts = options(&dir.0.join("ws"));
    let result = load_open_configuration(
        &opts,
        WorkspaceTrust::Restricted,
        &env("linux", &dir.0.join("home")),
    );
    assert_eq!(result.manager.active().theme, Theme::Dark);
    assert_eq!(result.manager.active().tab_width, 4);
    assert!(result
        .problems
        .iter()
        .any(|p| p.contains("merged configuration rejected")));
}

// traceability: F-032-STA-01 - rejecting a later workspace layer preserves the validated user layer.
#[test]
fn invalid_workspace_layer_preserves_valid_user_configuration() {
    let dir = Dir::new();
    dir.write("home/.config/editxr/config.toml", "theme = \"light\"\n");
    dir.write("ws/.editxr/config.toml", "tab_width = 32\n");
    let opts = options(&dir.0.join("ws"));
    let result = load_open_configuration(
        &opts,
        WorkspaceTrust::Trusted,
        &env("linux", &dir.0.join("home")),
    );
    assert_eq!(result.manager.active().theme, Theme::Light);
    assert_eq!(result.manager.active().tab_width, 4);
    assert!(
        result
            .problems
            .iter()
            .any(|problem| problem.contains("workspace") || problem.contains("tab_width")),
        "invalid workspace layer must be reported: {:?}",
        result.problems
    );
}

// traceability: F-032-UNW-01 - a network setting in an untrusted workspace file never takes effect (E19: the file is refused at load).
#[test]
fn untrusted_workspace_file_cannot_enable_remote_agents() {
    let dir = Dir::new();
    dir.write(
        "ws/.editxr/config.toml",
        "allow_insecure_remote_agents = true\na2a_network_listener = true\n",
    );
    let opts = options(&dir.0.join("ws"));
    let e = env("linux", &dir.0.join("nohome"));
    let default_tier = load_open_configuration(&opts, WorkspaceTrust::Default, &e);
    assert!(!default_tier.manager.active().a2a_network_listener);
    assert!(!default_tier.manager.active().allow_insecure_remote_agents);
    assert!(
        default_tier
            .problems
            .iter()
            .any(|p| p.contains("network A2A is not available in this build")),
        "{:?}",
        default_tier.problems
    );
}

#[cfg(unix)]
fn make_fifo(path: &Path) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    // The crate forbids unsafe code, so create the FIFO with the system mkfifo.
    let status = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed: {status}");
}

/// Runs the load on a thread and fails (instead of hanging the runner) after 5 s.
#[cfg(unix)]
fn load_bounded(e: ConfigEnv, root: PathBuf) -> editxr_app::config_loader::LoadedConfig {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(load_config_layers(&e, Some(&root)));
    });
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("config load must return within 5 s on a FIFO config path")
}

// traceability: untraced - R7 #253 hardening has no EARS row yet; a FIFO config path returns within a bounded time with a not-a-regular-file problem.
#[cfg(unix)]
#[test]
fn config_load_fifo_workspace_config_returns_with_problem() {
    let dir = Dir::new();
    let fifo = workspace_config_path(&dir.0.join("ws"));
    make_fifo(&fifo);
    let loaded = load_bounded(env("linux", &dir.0.join("home")), dir.0.join("ws"));
    assert_eq!(loaded.problems.len(), 1, "{:?}", loaded.problems);
    assert!(
        loaded.problems[0].contains("not a regular file"),
        "{:?}",
        loaded.problems
    );
    assert!(
        loaded.problems[0].contains(&fifo.display().to_string()),
        "{:?}",
        loaded.problems
    );
    assert!(loaded.layers.is_empty());
}

// traceability: untraced - R7 #253 hardening has no EARS row yet; a directory at the config path is skipped and reported by path.
#[test]
fn config_load_directory_at_config_path_is_a_problem() {
    let dir = Dir::new();
    let path = workspace_config_path(&dir.0.join("ws"));
    fs::create_dir_all(&path).expect("mkdir config.toml");
    let loaded = load_config_layers(&env("linux", &dir.0.join("home")), Some(&dir.0.join("ws")));
    assert_eq!(loaded.problems.len(), 1, "{:?}", loaded.problems);
    assert!(
        loaded.problems[0].contains(&path.display().to_string()),
        "{:?}",
        loaded.problems
    );
    assert!(loaded.layers.is_empty());
}

// traceability: untraced - R7 #253 hardening has no EARS row yet; the user layer is still applied when the workspace layer is a FIFO.
#[cfg(unix)]
#[test]
fn config_load_user_layer_survives_fifo_workspace_layer() {
    let dir = Dir::new();
    dir.write("home/.config/editxr/config.toml", "theme = \"light\"\n");
    make_fifo(&workspace_config_path(&dir.0.join("ws")));
    let loaded = load_bounded(env("linux", &dir.0.join("home")), dir.0.join("ws"));
    assert_eq!(loaded.problems.len(), 1, "{:?}", loaded.problems);
    assert_eq!(loaded.layers.len(), 1);
    assert_eq!(loaded.layers[0].0, ConfigSourceLayer::User);
    assert_eq!(loaded.layers[0].1.theme, Some(Theme::Light));
}

// traceability: untraced - R7 #253 hardening has no EARS row yet; a regular file is read as before, and the byte limit message is kept.
#[test]
fn config_load_regular_file_unchanged() {
    let dir = Dir::new();
    dir.write("home/.config/editxr/config.toml", "theme = \"light\"\n");
    dir.write("ws/.editxr/config.toml", &"#".repeat(1024 * 1024 + 1));
    let loaded = load_config_layers(&env("linux", &dir.0.join("home")), Some(&dir.0.join("ws")));
    assert_eq!(loaded.layers.len(), 1);
    assert_eq!(loaded.layers[0].1.theme, Some(Theme::Light));
    assert_eq!(loaded.problems.len(), 1, "{:?}", loaded.problems);
    assert!(
        loaded.problems[0].contains("byte limit"),
        "{:?}",
        loaded.problems
    );
    assert!(!loaded.problems[0].contains("not a regular file"));
}

// mutant: leave image_generation.provider to the core parser as an unknown key.
// traceability: untraced - R471-LIVE-01/03/05 startup provider opt-in; protected mapping is a later slice.
#[test]
fn r471_live_config_accepts_explicit_provider_without_rejecting_other_settings() {
    for config in [
        "tab_width = 3\n[image_generation]\nprovider = \"gemini\"\n",
        "image_generation.provider = \"gemini\"\ntab_width = 3\n",
    ] {
        let dir = Dir::new();
        dir.write("home/.config/editxr/config.toml", config);
        let loaded = load_open_configuration(
            &options(&dir.0.join("ws")),
            WorkspaceTrust::Restricted,
            &env("linux", &dir.0.join("home")),
        );
        assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);
        assert_eq!(loaded.manager.active().tab_width, 3);
        let layers = load_config_layers(&env("linux", &dir.0.join("home")), None);
        assert_eq!(
            layers.image_providers,
            vec![Some(editxr_imagegen::ProviderSelection::Gemini)]
        );
    }
}
