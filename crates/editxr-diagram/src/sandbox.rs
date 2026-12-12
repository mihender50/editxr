//! Sandbox abstraction for the external Mermaid renderer (#474, #485).
//!
//! One abstraction, two backends. The renderer is only ever launched through a
//! sandbox binary resolved from a fixed absolute path (never `PATH`). When no
//! working sandbox exists, [`Sandbox::detect`] returns `None` and the caller
//! fails closed; there is no unsandboxed fallback anywhere in this module.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Which sandbox mechanism confines the renderer.
#[allow(dead_code)] // each platform constructs only its own variant
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SandboxKind {
    /// macOS `sandbox-exec` with a deny-network profile.
    MacSandboxExec,
    /// Linux bubblewrap with all namespaces unshared (no network).
    LinuxBwrap,
}

/// A resolved, usable sandbox: its kind plus the fixed absolute binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sandbox {
    kind: SandboxKind,
    binary: PathBuf,
}

/// Fixed absolute `bwrap` locations. Never resolved through `PATH`.
#[allow(dead_code)] // consumed by the Linux probe and tests only
pub(crate) const BWRAP_CANDIDATES: [&str; 2] = ["/usr/bin/bwrap", "/bin/bwrap"];

/// Locations an opted-in runtime directory may never be, contain, or sit under.
const FORBIDDEN_RUNTIME_PREFIXES: [&str; 11] = [
    "/home", "/root", "/etc", "/var", "/run", "/mnt", "/media", "/tmp", "/proc", "/sys", "/dev",
];

/// Validates an opt-in read-only runtime directory for the sandbox.
///
/// Rejects relative paths, `..`, `/`, and any path that is, contains or sits
/// under a forbidden prefix or `home` (the user's `$HOME`).
pub(crate) fn validate_runtime_dir(path: &Path, home: Option<&Path>) -> Result<(), String> {
    use std::path::Component;
    if !path.is_absolute() {
        return Err(format!(
            "sandbox runtime dir must be absolute: {}",
            path.display()
        ));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(format!(
            "sandbox runtime dir must be normalized: {}",
            path.display()
        ));
    }
    if path.parent().is_none() {
        return Err("sandbox runtime dir must not be /".to_string());
    }
    let overlaps = |f: &Path| path.starts_with(f) || f.starts_with(path);
    if let Some(h) = home {
        if h.is_absolute() && h.parent().is_some() && overlaps(h) {
            return Err(format!(
                "sandbox runtime dir {} overlaps the home directory",
                path.display()
            ));
        }
    }
    for f in FORBIDDEN_RUNTIME_PREFIXES {
        if overlaps(Path::new(f)) {
            return Err(format!(
                "sandbox runtime dir {} overlaps forbidden location {f}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Resolves symlinks first, then validates the CANONICAL path against the
/// denylist and the (canonical) home directory. Returns the canonical path,
/// which is what gets bound.
pub(crate) fn canonical_runtime_dir(path: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "sandbox runtime dir must be absolute: {}",
            path.display()
        ));
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| format!("sandbox runtime dir {} unusable: {e}", path.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "sandbox runtime dir {} is not a directory",
            path.display()
        ));
    }
    let home_canonical = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    validate_runtime_dir(&canonical, home_canonical.as_deref())?;
    Ok(canonical)
}

/// Canonical-path check for absolute renderer file arguments: sensitive
/// system/home locations are refused (shared scratch dirs /tmp and /var/tmp
/// are allowed because renderer stubs and inputs live there).
pub(crate) fn canonical_arg_path(path: &Path, home: Option<&Path>) -> Result<PathBuf, String> {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return Ok(path.to_path_buf()); // nonexistent: bind-try is a no-op
    };
    let home_canonical = home.map(|h| std::fs::canonicalize(h).unwrap_or_else(|_| h.to_path_buf()));
    if let Some(h) = home_canonical.as_deref() {
        if h.parent().is_some() && canonical.starts_with(h) {
            return Err(format!(
                "renderer argument {} is under the home directory",
                path.display()
            ));
        }
    }
    // A temporary home still outranks the shared /tmp exception.
    if canonical.starts_with("/tmp") || canonical.starts_with("/var/tmp") {
        return Ok(canonical);
    }
    for f in FORBIDDEN_RUNTIME_PREFIXES {
        if canonical.starts_with(f) {
            return Err(format!(
                "renderer argument {} is under forbidden location {f}",
                path.display()
            ));
        }
    }
    Ok(canonical)
}

/// Minimal environment allow-list handed to a Linux-sandboxed renderer.
const LINUX_PATH: &str = "/usr/bin:/bin";

impl Sandbox {
    /// Resolves the sandbox for this platform, or `None` (caller fails closed).
    pub(crate) fn detect() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            crate::preview::system_sandbox_exec().map(|p| Self {
                kind: SandboxKind::MacSandboxExec,
                binary: p.to_path_buf(),
            })
        }
        #[cfg(target_os = "linux")]
        {
            // Cache success for the process; retry a failure after 60 s so a
            // transient probe failure does not disable rendering for good.
            static CACHE: std::sync::Mutex<(Option<PathBuf>, Option<std::time::Instant>)> =
                std::sync::Mutex::new((None, None));
            let mut guard = CACHE.lock().ok()?;
            if guard.0.is_none() {
                let stale = guard
                    .1
                    .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60));
                if stale {
                    guard.0 = linux_probe();
                    guard.1 = Some(std::time::Instant::now());
                }
            }
            guard.0.clone().map(|binary| Self {
                kind: SandboxKind::LinuxBwrap,
                binary,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            None
        }
    }

    /// The sandbox kind (test helper; only asserted on macOS/Linux detect paths).
    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    pub(crate) fn kind(&self) -> SandboxKind {
        self.kind
    }

    /// Builds the (not yet spawned) command that runs `program` + `args`
    /// inside the sandbox. `args` must already contain the `-i`/`-o` paths.
    ///
    /// # Errors
    ///
    /// Returns a reason when the tempdir or an opt-in runtime dir is unsafe.
    pub(crate) fn command(
        &self,
        program: &Path,
        args: &[&str],
        tempdir: &Path,
        runtime_dirs: &[PathBuf],
    ) -> Result<Command, String> {
        Ok(match self.kind {
            SandboxKind::MacSandboxExec => {
                let mut command = Command::new(&self.binary);
                command
                    .arg("-p")
                    .arg("(version 1) (allow default) (deny network*)");
                command.arg(program);
                command.args(args);
                scrub_proxy_env(&mut command);
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    command.process_group(0);
                }
                command
            }
            SandboxKind::LinuxBwrap => {
                let mut command = Command::new(&self.binary);
                command.args(bwrap_argv(program, args, tempdir, runtime_dirs)?);
                // bwrap itself gets an empty environment; the sandboxed
                // process gets only the allow-list set via --setenv.
                command.env_clear();
                // No process_group(0): bwrap --new-session calls setsid(),
                // which fails for a process-group leader. The new session's
                // group id equals bwrap's pid, so group kill still works.
                command
            }
        })
    }
}

fn scrub_proxy_env(command: &mut Command) {
    for key in [
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
    ] {
        command.env_remove(key);
    }
    command.env("http_proxy", "http://0.0.0.0:0");
    command.env("https_proxy", "http://0.0.0.0:0");
    command.env("all_proxy", "http://0.0.0.0:0");
    command.env("NO_PROXY", "*");
}

/// Isolation flags shared by the probe and the real run.
fn bwrap_isolation_args() -> Vec<OsString> {
    let mut v: Vec<OsString> = Vec::new();
    for a in [
        "--unshare-all",
        "--unshare-net",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/usr",
        "/usr",
        "--ro-bind-try",
        "/bin",
        "/bin",
        "--ro-bind-try",
        "/sbin",
        "/sbin",
        "--ro-bind-try",
        "/lib",
        "/lib",
        "--ro-bind-try",
        "/lib64",
        "/lib64",
        "--ro-bind-try",
        "/etc/ld.so.cache",
        "/etc/ld.so.cache",
        "--tmpfs",
        "/tmp",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
    ] {
        v.push(a.into());
    }
    v
}

/// Pure builder for the full `bwrap` argv (excluding argv[0]).
///
/// `args` are the renderer's own arguments (already containing `-i`/`-o`
/// file paths, never document text). Only the renderer program file and
/// absolute file arguments are bound read-only by default; extra runtime
/// directories need an explicit, validated opt-in via `runtime_dirs`.
///
/// # Errors
///
/// Returns a reason for an empty/relative/root tempdir or a rejected runtime dir.
pub(crate) fn bwrap_argv(
    program: &Path,
    args: &[&str],
    tempdir: &Path,
    runtime_dirs: &[PathBuf],
) -> Result<Vec<OsString>, String> {
    if tempdir.as_os_str().is_empty() || !tempdir.is_absolute() || tempdir.parent().is_none() {
        return Err("sandbox tempdir must be a non-root absolute path".to_string());
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut v = bwrap_isolation_args();

    let mut ro: Vec<PathBuf> = vec![program.to_path_buf()];
    for a in args {
        let p = Path::new(a);
        if p.is_absolute() && !p.starts_with(tempdir) {
            ro.push(canonical_arg_path(p, home.as_deref())?);
        }
    }
    for d in runtime_dirs {
        ro.push(canonical_runtime_dir(d, home.as_deref())?);
    }
    for p in ro {
        if p.starts_with("/usr") || p.starts_with(tempdir) || p.parent().is_none() {
            continue;
        }
        v.push("--ro-bind-try".into());
        v.push(p.clone().into_os_string());
        v.push(p.into_os_string());
    }

    // Private rw tempdir last so it wins over any earlier mount.
    v.push("--bind".into());
    v.push(tempdir.as_os_str().to_os_string());
    v.push(tempdir.as_os_str().to_os_string());
    v.push("--chdir".into());
    v.push(tempdir.as_os_str().to_os_string());

    v.push("--clearenv".into());
    for (k, val) in [
        ("PATH", LINUX_PATH),
        ("LANG", "C"),
        ("http_proxy", "http://0.0.0.0:0"),
        ("https_proxy", "http://0.0.0.0:0"),
        ("all_proxy", "http://0.0.0.0:0"),
        ("NO_PROXY", "*"),
    ] {
        v.push("--setenv".into());
        v.push(k.into());
        v.push(val.into());
    }
    for k in ["HOME", "TMPDIR"] {
        v.push("--setenv".into());
        v.push(k.into());
        v.push(tempdir.as_os_str().to_os_string());
    }

    v.push("--".into());
    v.push(program.as_os_str().to_os_string());
    for a in args {
        v.push((*a).into());
    }
    Ok(v)
}

/// Returns the first fixed-path `bwrap` that exists and can create the
/// sandbox (user namespace permitted). Any failure means unavailable.
#[cfg(target_os = "linux")]
fn linux_probe() -> Option<PathBuf> {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let bwrap = BWRAP_CANDIDATES
        .iter()
        .map(Path::new)
        .find(|p| p.is_file())?;
    // Same argv builder as the real run (tempdir bind, chdir, clearenv).
    let probe_dir = crate::preview::TempDir::new().ok()?;
    let args = bwrap_argv(Path::new("/bin/true"), &[], probe_dir.path(), &[]).ok()?;
    let mut child = Command::new(bwrap)
        .args(args)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return status.success().then(|| bwrap.to_path_buf());
            }
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn argv(program: &str, args: &[&str], tempdir: &str, dirs: &[&str]) -> Vec<String> {
        let dirs: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
        strs(&bwrap_argv(Path::new(program), args, Path::new(tempdir), &dirs).unwrap())
    }

    const STD_ARGS: [&str; 4] = ["-i", "/tmp/t/in.mmd", "-o", "/tmp/t/out.png"];

    // traceability: untraced - issue #485 bwrap argv builder unshares everything and never shares net
    #[test]
    fn bwrap_argv_unshares_all_and_never_shares_net() {
        let argv = argv("/opt/mmdc/bin/mmdc", &STD_ARGS, "/tmp/t", &[]);
        for flag in [
            "--unshare-all",
            "--unshare-net",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
        ] {
            assert!(argv.iter().any(|a| a == flag), "missing {flag}");
        }
        assert!(!argv.iter().any(|a| a == "--share-net"));
    }

    // traceability: untraced - issue #485 bwrap argv binds the private tempdir and tmpfs /tmp in order
    #[test]
    fn bwrap_argv_binds_tempdir_after_tmpfs() {
        let argv = argv("/opt/mmdc/bin/mmdc", &STD_ARGS, "/tmp/t", &[]);
        let tmpfs = argv.iter().position(|a| a == "--tmpfs").unwrap();
        let bind = argv.iter().position(|a| a == "--bind").unwrap();
        assert!(tmpfs < bind, "tempdir bind must come after tmpfs /tmp");
        assert_eq!(&argv[bind + 1..bind + 3], ["/tmp/t", "/tmp/t"]);
        assert!(argv.windows(2).any(|w| w == ["--proc", "/proc"]));
        assert!(argv.windows(2).any(|w| w == ["--dev", "/dev"]));
    }

    // traceability: untraced - issue #485 bwrap argv carries no document text and a minimal env
    #[test]
    fn bwrap_argv_has_no_document_text_and_minimal_env() {
        let argv = argv("/opt/mmdc/bin/mmdc", &STD_ARGS, "/tmp/t", &[]);
        assert!(!argv.iter().any(|a| a.contains("SECRET_NODE")));
        for (i, k) in argv.iter().enumerate() {
            if i > 0 && argv[i - 1] == "--setenv" {
                assert!(
                    [
                        "PATH",
                        "LANG",
                        "HOME",
                        "TMPDIR",
                        "http_proxy",
                        "https_proxy",
                        "all_proxy",
                        "NO_PROXY"
                    ]
                    .contains(&k.as_str()),
                    "unexpected env var {k}"
                );
            }
        }
        let sep = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(argv[sep + 1], "/opt/mmdc/bin/mmdc");
    }

    // traceability: untraced - issue #485 bwrap is only ever resolved from fixed absolute paths
    #[test]
    fn bwrap_candidates_are_fixed_absolute_paths() {
        for c in BWRAP_CANDIDATES {
            assert!(Path::new(c).is_absolute());
        }
        assert_eq!(BWRAP_CANDIDATES, ["/usr/bin/bwrap", "/bin/bwrap"]);
    }

    // traceability: untraced - issue #485 only the renderer file is bound, never its parent directory
    #[test]
    fn bwrap_argv_binds_only_the_program_file_by_default() {
        for program in [
            "/home/alice/bin/mmdc",
            "/home/alice/mmdc",
            "/root/bin/mmdc",
            "/etc/mmdc",
            "/var/lib/mmdc/run",
            "/opt/mmdc/bin/mmdc",
            "/tmp/stub.sh",
        ] {
            let argv = argv(program, &STD_ARGS, "/tmp/t", &[]);
            let binds: Vec<&String> = argv
                .iter()
                .enumerate()
                .filter(|(i, _)| *i > 0 && argv[*i - 1] == "--ro-bind-try")
                .map(|(_, a)| a)
                .collect();
            assert!(
                binds.iter().any(|b| b.as_str() == program),
                "{program} not bound"
            );
            let parent = Path::new(program).parent().unwrap();
            assert!(
                !binds.iter().any(|b| Path::new(b.as_str()) == parent),
                "parent of {program} must not be bound"
            );
        }
    }

    // traceability: untraced - issue #485 opt-in runtime dirs reject sensitive prefixes and $HOME
    #[test]
    fn runtime_dir_rejects_sensitive_locations() {
        let home = Path::new(concat!("/Users", "/bob"));
        for bad in [
            "/",
            "relative/dir",
            "/opt/../etc",
            "/home",
            "/home/alice",
            "/home/alice/bin",
            "/root",
            "/root/bin",
            "/etc",
            "/etc/ssl",
            "/var",
            "/var/lib/x",
            "/run",
            "/run/user/1000",
            "/mnt",
            "/mnt/data",
            "/media",
            "/media/usb",
            "/tmp",
            "/tmp/x",
            "/proc",
            "/proc/1",
            "/sys",
            "/sys/fs",
            "/dev",
            "/dev/shm",
            concat!("/Users", "/bob"),
            concat!("/Users", "/bob/.ssh"),
            "/Users",
        ] {
            assert!(
                validate_runtime_dir(Path::new(bad), Some(home)).is_err(),
                "{bad} must be rejected"
            );
        }
        for good in ["/opt/mmdc/node_modules", "/srv/mmdc", "/usr/local/lib/mmdc"] {
            assert!(
                validate_runtime_dir(Path::new(good), Some(home)).is_ok(),
                "{good} should be allowed"
            );
        }
    }

    // traceability: untraced - issue #485 bwrap_argv rejects bad runtime dirs and degenerate tempdirs
    #[test]
    fn bwrap_argv_rejects_bad_tempdir_and_runtime_dir() {
        let p = Path::new("/opt/mmdc/bin/mmdc");
        for t in ["", "/", "relative"] {
            assert!(
                bwrap_argv(p, &[], Path::new(t), &[]).is_err(),
                "tempdir {t:?}"
            );
        }
        assert!(bwrap_argv(p, &[], Path::new("/tmp/t"), &[PathBuf::from("/home/alice")]).is_err());
        assert!(bwrap_argv(p, &[], Path::new("/tmp/t"), &[PathBuf::from("/usr/share")]).is_ok());
    }

    // traceability: untraced - issue #485 host output validation rejects symlinks, non-PNG and oversize
    #[cfg(unix)]
    #[test]
    fn output_validation_rejects_symlink_non_png_and_oversize() {
        use crate::preview::validate_output_png_for_tests as validate;
        let dir = crate::preview::TempDir::new().unwrap();
        let secret = dir.path().join("secret");
        std::fs::write(
            &secret,
            [&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..], b"x"].concat(),
        )
        .unwrap();
        let link = dir.path().join("out.png");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert!(
            validate(&link).is_err(),
            "symlink must be rejected even to a PNG"
        );
        assert!(secret.exists(), "link target must not be deleted");

        let junk = dir.path().join("junk.png");
        std::fs::write(&junk, b"not a png at all").unwrap();
        assert!(validate(&junk).is_err());

        let good = dir.path().join("good.png");
        std::fs::write(&good, [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1]).unwrap();
        assert!(validate(&good).is_ok());

        let big = dir.path().join("big.png");
        let mut data = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        data.resize(1024 * 1024 + 1, 0);
        std::fs::write(&big, data).unwrap();
        assert!(validate(&big).is_err());
    }

    // traceability: untraced - issue #485 runtime dirs are canonicalized so symlinks cannot reach $HOME
    #[cfg(unix)]
    #[test]
    fn runtime_dir_symlink_into_home_is_rejected_after_canonicalization() {
        let root = crate::preview::TempDir::new().unwrap();
        let fake_home = root.path().join("home-bob");
        std::fs::create_dir_all(fake_home.join(".ssh")).unwrap();
        let link = root.path().join("innocent");
        std::os::unix::fs::symlink(fake_home.join(".ssh"), &link).unwrap();
        let err = canonical_runtime_dir(&link, Some(&fake_home)).unwrap_err();
        assert!(err.contains("home directory"), "{err}");
        // A symlink to the home dir itself is rejected as well.
        let link2 = root.path().join("home-link");
        std::os::unix::fs::symlink(&fake_home, &link2).unwrap();
        assert!(canonical_runtime_dir(&link2, Some(&fake_home)).is_err());
        // A non-directory and a relative path are rejected.
        assert!(canonical_runtime_dir(Path::new("rel"), None).is_err());
        assert!(canonical_runtime_dir(&root.path().join("missing"), None).is_err());
    }

    // traceability: untraced - issue #485 absolute renderer args under home or system dirs are refused
    #[cfg(unix)]
    #[test]
    fn absolute_args_under_home_or_system_dirs_are_refused() {
        let root = crate::preview::TempDir::new().unwrap();
        let fake_home = root.path().join("home-bob");
        std::fs::create_dir_all(&fake_home).unwrap();
        let secret = fake_home.join("id_ed25519");
        std::fs::write(&secret, "k").unwrap();
        let link = root.path().join("cfg.json");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert!(canonical_arg_path(&link, Some(&fake_home)).is_err());
        #[cfg(target_os = "linux")]
        assert!(canonical_arg_path(Path::new("/etc/passwd"), None).is_err());
    }

    // traceability: untraced - issue #485 linux backend uses SandboxKind::LinuxBwrap and macOS stays sandbox-exec
    #[test]
    fn detect_returns_platform_kind_or_none() {
        if let Some(s) = Sandbox::detect() {
            #[cfg(target_os = "macos")]
            assert_eq!(s.kind(), SandboxKind::MacSandboxExec);
            #[cfg(target_os = "linux")]
            {
                assert_eq!(s.kind(), SandboxKind::LinuxBwrap);
                assert!(BWRAP_CANDIDATES.iter().any(|c| Path::new(c) == s.binary));
            }
            assert!(s.binary.is_absolute());
        }
    }
}
