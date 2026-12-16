//! Session-local socket credentials. Only the private runtime file contains
//! the credentials; neither RPC replies nor Debug output reveal them.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::capability::{AgentRole, SessionRole};

static HELD_TOKENS: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

pub(super) struct Credentials {
    editor: String,
    reviewer: String,
    proposer: String,
    /// Set once by Global Stop Agents (F-027); never cleared.
    revoked: AtomicBool,
}

impl Credentials {
    pub(super) fn session_role(&self, claim: Option<&str>, token: Option<&str>) -> SessionRole {
        if self.role(claim, token) == AgentRole::Editor {
            SessionRole::Editor
        } else if claim == Some("proposer")
            && !self.is_revoked()
            && token.is_some_and(|token| same_token(token, &self.proposer))
        {
            SessionRole::Proposer
        } else {
            SessionRole::Reviewer
        }
    }

    pub(super) fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
    }

    pub(super) fn is_revoked(&self) -> bool {
        self.revoked.load(Ordering::SeqCst)
    }

    pub(super) fn role(&self, claim: Option<&str>, token: Option<&str>) -> AgentRole {
        match (claim, token) {
            (Some("editor"), Some(token))
                if !self.is_revoked() && same_token(token, &self.editor) =>
            {
                AgentRole::Editor
            }
            // Matching Reviewer credentials, missing credentials, invalid
            // credentials and unsupported roles all have the same ceiling.
            _ => AgentRole::Reviewer,
        }
    }
}

fn same_token(candidate: &str, expected: &str) -> bool {
    candidate.len() == expected.len()
        && candidate
            .bytes()
            .zip(expected.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

pub(super) struct SessionTokens {
    path: PathBuf,
    identity: (u64, u64),
    /// Pins the registered inode even after revocation unlinks its path.
    file: File,
    /// Set by the first removal. A freed inode number can be handed to a
    /// later file at the same path, so the identity check alone must never
    /// authorise a second removal.
    removed: AtomicBool,
    pub(super) credentials: Arc<Credentials>,
}

impl std::fmt::Debug for SessionTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionTokens")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SessionTokens {
    /// The socket has already established its owner-only runtime directory.
    /// Exclusive creation refuses existing paths except an unheld, private
    /// credential file for our current PID. PID uniqueness makes that file
    /// stale; the registry excludes credentials this process already holds.
    /// Failure disables this listener, never authentication.
    pub(super) fn create(socket: &Path) -> io::Result<Self> {
        let mut entropy = [0_u8; 96];
        File::open("/dev/urandom")?.read_exact(&mut entropy)?;
        let hex = |bytes: &[u8]| {
            let mut text = String::with_capacity(bytes.len() * 2);
            for byte in bytes {
                write!(&mut text, "{byte:02x}").expect("format hex");
            }
            text
        };
        let credentials = Arc::new(Credentials {
            editor: hex(&entropy[..32]),
            reviewer: hex(&entropy[32..64]),
            proposer: hex(&entropy[64..]),
            revoked: AtomicBool::new(false),
        });
        let path = socket.with_extension("tokens");
        let mut held = HELD_TOKENS
            .lock()
            .map_err(|_| io::Error::other("IPC credential registry poisoned"))?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o600);
        let file = match options.open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let pid = std::process::id();
                let name = socket
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                let xdg_name = format!("{pid}.sock");
                if name != xdg_name && !name.starts_with("editxr.") {
                    return Err(error);
                }
                let socket_meta = fs::symlink_metadata(socket)?;
                if !socket_meta.file_type().is_socket()
                    || (name != xdg_name
                        && name != format!("editxr.{}.{pid}.sock", socket_meta.uid()))
                {
                    return Err(error);
                }
                reclaim_token_file(&path, socket_meta.uid(), &held)?;
                options.open(&path)?
            }
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        let mut tokens = Self {
            path,
            identity: (meta.dev(), meta.ino()),
            file,
            removed: AtomicBool::new(false),
            credentials,
        };
        held.push(tokens.identity);
        drop(held);
        // Keep the cleanup guard alive if writing fails. No credentials in
        // error strings, log output, document sidecars or editor state.
        writeln!(
            tokens.file,
            "{{\"editor\":\"{}\",\"reviewer\":\"{}\",\"proposer\":\"{}\"}}",
            tokens.credentials.editor, tokens.credentials.reviewer, tokens.credentials.proposer
        )?;
        Ok(tokens)
    }
}

impl SessionTokens {
    /// Revokes the Editor and Proposer credentials for this session and removes the token
    /// file, but only if it is still the file this session created.
    pub(super) fn revoke(&self) {
        self.credentials.revoke();
        self.remove_own_file();
    }

    fn remove_own_file(&self) {
        if self.removed.swap(true, Ordering::SeqCst) {
            return;
        }
        let Ok(_held) = HELD_TOKENS.lock() else {
            // A damaged registry cannot authorize filesystem cleanup.
            return;
        };
        if fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            meta.file_type().is_file() && (meta.dev(), meta.ino()) == self.identity
        }) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Drop for SessionTokens {
    fn drop(&mut self) {
        self.remove_own_file();
        let Ok(mut held) = HELD_TOKENS.lock() else {
            return;
        };
        let position = held
            .iter()
            .position(|identity| *identity == self.identity)
            .expect("live IPC credentials are registered");
        held.swap_remove(position);
    }
}

/// Called only after the matching same-owner socket refused a connection.
pub(super) fn reclaim_stale_tokens(socket: &Path, owner: u32) -> io::Result<()> {
    let held = HELD_TOKENS
        .lock()
        .map_err(|_| io::Error::other("IPC credential registry poisoned"))?;
    let path = socket.with_extension("tokens");
    reclaim_token_file(&path, owner, &held)
}

fn reclaim_token_file(path: &Path, owner: u32, held: &[(u64, u64)]) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !meta.file_type().is_file()
        || meta.uid() != owner
        || meta.nlink() != 1
        || meta.mode() & 0o7777 != 0o600
        || held.contains(&(meta.dev(), meta.ino()))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not an unheld private same-owner token file; left in place",
                path.display()
            ),
        ));
    }
    fs::remove_file(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let path = crate::test_tmp::temp_dir().join(format!(
                    "exauth-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => panic!("scratch: {e}"),
                }
            }
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // mutant: restore poisoned-registry expect calls in remove_own_file and Drop.
    // traceability: untraced - CB-AUTH-POISON-01 isolated teardown poison regression (#1350); no feature mapping change authorized.
    #[test]
    fn cb_auth_poisoned_registry_cleanup() {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        const MODE: &str = "EDITXR_AUTH_POISON_CHILD";
        const MARKER: &str = "AUTH_POISON_ASSERTIONS_COMPLETE";
        if let Ok(mode) = std::env::var(MODE) {
            assert!(["revoke", "drop", "unwind"].contains(&mode.as_str()));
            let scratch = Scratch::new();
            let socket = scratch.0.join("own.sock");
            let own = SessionTokens::create(&socket).unwrap();
            let own_path = socket.with_extension("tokens");
            let original = fs::read(&own_path).unwrap();
            let replacement_socket = scratch.0.join("replacement.sock");
            let replacement = SessionTokens::create(&replacement_socket).unwrap();
            let replacement_path = replacement_socket.with_extension("tokens");
            let retained = scratch.0.join("retained");
            fs::rename(&replacement_path, &retained).unwrap();
            let retained_bytes = fs::read(&retained).unwrap();
            fs::write(&replacement_path, b"sentinel").unwrap();
            let credentials = Arc::clone(&own.credentials);
            assert_eq!(
                credentials.session_role(Some("editor"), Some(&credentials.editor)),
                SessionRole::Editor
            );
            assert_eq!(
                credentials.session_role(Some("proposer"), Some(&credentials.proposer)),
                SessionRole::Proposer
            );
            assert!(std::panic::catch_unwind(|| {
                let _guard = HELD_TOKENS.lock().unwrap();
                panic!("deliberate registry poison");
            })
            .is_err());
            assert!(HELD_TOKENS.is_poisoned());
            assert!(SessionTokens::create(&scratch.0.join("new.sock")).is_err());
            assert!(!scratch.0.join("new.tokens").exists());
            let owner = fs::metadata(&own_path).unwrap().uid();
            assert!(reclaim_stale_tokens(&socket, owner).is_err());
            assert!(reclaim_stale_tokens(&replacement_socket, owner).is_err());
            match mode.as_str() {
                "revoke" => {
                    own.revoke();
                    replacement.revoke();
                    assert!(credentials.is_revoked());
                    assert_eq!(
                        credentials.session_role(Some("editor"), Some(&credentials.editor)),
                        SessionRole::Reviewer
                    );
                    assert_eq!(
                        credentials.session_role(Some("proposer"), Some(&credentials.proposer)),
                        SessionRole::Reviewer
                    );
                    drop((own, replacement));
                }
                "drop" => drop((own, replacement)),
                "unwind" => {
                    assert!(std::panic::catch_unwind(move || {
                        let _tokens = (own, replacement);
                        panic!("deliberate outer unwind");
                    })
                    .is_err());
                }
                _ => unreachable!(),
            }
            assert!(HELD_TOKENS.is_poisoned());
            assert!(
                fs::read(&own_path).unwrap() == original,
                "own artifact changed"
            );
            assert_eq!(fs::read(&replacement_path).unwrap(), b"sentinel");
            assert!(
                fs::read(&retained).unwrap() == retained_bytes,
                "retained artifact changed"
            );
            println!("{MARKER}:{mode}");
            return;
        }
        let scratch = Scratch::new();
        let mut failures = Vec::new();
        for mode in ["revoke", "drop", "unwind"] {
            let output_path = scratch.0.join(mode);
            let output = File::create(&output_path).unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "authentication::tests::cb_auth_poisoned_registry_cleanup",
                    "--exact",
                    "--nocapture",
                ])
                .env(MODE, mode)
                .stdout(Stdio::from(output.try_clone().unwrap()))
                .stderr(Stdio::from(output))
                .spawn()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break Some(status);
                }
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let output = fs::read_to_string(output_path).unwrap();
            if !status.is_some_and(|status| status.success())
                || !output.contains(&format!("{MARKER}:{mode}"))
            {
                failures.push(format!(
                    "{mode}: status={status:?}, completion marker missing={}\n{output}",
                    !output.contains(&format!("{MARKER}:{mode}"))
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    // mutant: omit current-PID fallback-name reclamation.
    // traceability: untraced - IPCT1-04 token-only fallback credentials are recovered only for our uid and PID (#253).
    #[test]
    fn token_only_fallback_names_are_reclaimed_only_for_our_uid_and_pid() {
        let scratch = Scratch::new();
        let owner = fs::metadata(&scratch.0).unwrap().uid();
        let pid = std::process::id();
        for (name, reclaim) in [
            (format!("editxr.{owner}.{pid}.sock"), true),
            (
                format!("editxr.{}.{pid}.sock", owner.wrapping_add(1)),
                false,
            ),
            (
                format!("editxr.{owner}.{}.sock", pid.wrapping_add(1)),
                false,
            ),
        ] {
            let socket = scratch.0.join(name);
            let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let path = socket.with_extension("tokens");
            fs::write(&path, b"orphaned").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let result = SessionTokens::create(&socket);
            assert_eq!(result.is_ok(), reclaim, "{socket:?}");
            if !reclaim {
                assert_eq!(fs::read(&path).unwrap(), b"orphaned");
            }
            drop(result);
            drop(listener);
        }
    }

    // mutant: reclaim current-PID credentials without checking this process's held-file registry.
    // traceability: untraced - IPCT1-04 a second host cannot steal credentials this process still holds (#253).
    #[test]
    fn current_process_held_tokens_are_refused_even_without_a_live_socket() {
        let scratch = Scratch::new();
        let socket = scratch.0.join(format!("{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let first = SessionTokens::create(&socket).unwrap();
        let path = socket.with_extension("tokens");
        let original = fs::read(&path).unwrap();
        drop(listener);
        assert!(SessionTokens::create(&socket).is_err());
        let owner = fs::symlink_metadata(&path).unwrap().uid();
        assert!(reclaim_stale_tokens(&socket, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        drop(first);
    }

    // mutant: reclaim credentials with unexpected permissions.
    // traceability: untraced - IPCT1-04 only mode-0600 orphan credentials may be reclaimed (#253).
    #[test]
    fn stale_token_recovery_refuses_unexpected_permissions() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("stale.sock");
        let path = socket.with_extension("tokens");
        fs::write(&path, b"keep").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let owner = fs::symlink_metadata(&path).unwrap().uid();
        assert!(reclaim_stale_tokens(&socket, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
    }

    // mutant: ignore the credential file's owner during stale-session recovery.
    // traceability: untraced - IPCT1-04 foreign-owner credential files survive recovery (#253).
    #[test]
    fn stale_token_recovery_refuses_foreign_owners_and_non_files() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("stale.sock");
        let path = socket.with_extension("tokens");
        fs::write(&path, b"foreign").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let owner = fs::symlink_metadata(&path).unwrap().uid();
        let error = reclaim_stale_tokens(&socket, owner.wrapping_add(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), b"foreign");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            reclaim_stale_tokens(&socket, owner).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(path.is_dir());
    }

    // mutant: reclaim a credential file that is hard-linked to another path.
    // traceability: untraced - IPCT1-04 recovery only removes a private credential file (#253).
    #[test]
    fn stale_token_recovery_refuses_hard_links() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("stale.sock");
        let path = socket.with_extension("tokens");
        fs::write(&path, b"keep").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let other = scratch.0.join("other");
        fs::hard_link(&path, &other).unwrap();
        let owner = fs::symlink_metadata(&path).unwrap().uid();
        assert!(reclaim_stale_tokens(&socket, owner).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(fs::read(&other).unwrap(), b"keep");
    }

    // mutant: omit the independent Proposer credential from the private session file.
    // traceability: F-023-EVT-01 - explicit Proposer credentials are separate from Editor and Reviewer credentials.
    #[test]
    fn proposer_session_credential_is_private_distinct_and_not_logged() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("proposer.sock");
        let tokens = SessionTokens::create(&socket).unwrap();
        let bytes = fs::read_to_string(socket.with_extension("tokens")).unwrap();
        let object = crate::JsonValue::parse(&bytes).unwrap();
        let proposer = object.get("proposer").and_then(crate::JsonValue::as_str);
        assert!(
            proposer.is_some(),
            "private Proposer session credential missing"
        );
        let proposer = proposer.unwrap();
        assert_eq!(proposer.len(), 64);
        assert!(proposer.bytes().all(|byte| byte.is_ascii_hexdigit()));
        // A failed comparison must report no credential operands.
        let independent =
            proposer != tokens.credentials.editor && proposer != tokens.credentials.reviewer;
        assert!(
            independent,
            "Proposer must have an independent role credential"
        );
        assert!(!format!("{tokens:?}").contains(proposer));
        assert_eq!(
            fs::metadata(socket.with_extension("tokens"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    // traceability: F-023-UNW-01 - claims, credentials and session identity cannot be substituted; stop revokes Proposer forever.
    // mutant: accept a Proposer claim without matching its session token or ignore revocation.
    #[test]
    fn proposer_authentication_refuses_cross_role_foreign_session_and_revoked_tokens() {
        let scratch = Scratch::new();
        let first = SessionTokens::create(&scratch.0.join("first.sock")).unwrap();
        let other = SessionTokens::create(&scratch.0.join("other.sock")).unwrap();
        let c = &first.credentials;
        assert_eq!(
            c.session_role(Some("proposer"), Some(&c.proposer)),
            SessionRole::Proposer
        );
        let short = &c.proposer[..63];
        let long = format!("{}0", c.proposer);
        for (claim, token) in [
            (Some("proposer"), Some(c.editor.as_str())),
            (Some("proposer"), Some(c.reviewer.as_str())),
            (Some("proposer"), Some(other.credentials.proposer.as_str())),
            (Some("proposer"), Some(short)),
            (Some("proposer"), Some(long.as_str())),
            (Some("proposer"), Some("")),
            (Some("proposer"), None),
            (Some("editor"), Some(c.proposer.as_str())),
            (Some("reviewer"), Some(c.proposer.as_str())),
            (Some("admin"), Some(c.proposer.as_str())),
            (None, Some(c.proposer.as_str())),
        ] {
            assert_eq!(c.session_role(claim, token), SessionRole::Reviewer);
        }
        first.revoke();
        assert_eq!(
            c.session_role(Some("proposer"), Some(&c.proposer)),
            SessionRole::Reviewer
        );
        assert_eq!(
            c.session_role(Some("editor"), Some(&c.editor)),
            SessionRole::Reviewer
        );
        assert!(!scratch.0.join("first.tokens").exists());
        first.revoke();
        assert_eq!(
            c.session_role(Some("proposer"), Some(&c.proposer)),
            SessionRole::Reviewer
        );
    }

    // traceability: F-023 - session credentials are private, independent, role-bound and removed on drop (F-023-EVT-01, F-023-UNW-01).
    #[test]
    fn session_credentials_are_private_distinct_and_role_bound() {
        let scratch = Scratch::new();
        let path = scratch.0.join("one.sock");
        let first = SessionTokens::create(&path).expect("tokens");
        let second = SessionTokens::create(&scratch.0.join("two.sock")).expect("tokens");
        assert_eq!(
            fs::metadata(path.with_extension("tokens"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let c = &first.credentials;
        assert_eq!(c.editor.len(), 64);
        assert_eq!(c.reviewer.len(), 64);
        assert!(c
            .editor
            .bytes()
            .chain(c.reviewer.bytes())
            .all(|b| b.is_ascii_hexdigit()));
        assert!(c.editor != c.reviewer, "role credentials must differ");
        assert!(
            c.editor != second.credentials.editor,
            "sessions must differ"
        );
        assert_eq!(c.role(Some("editor"), Some(&c.editor)), AgentRole::Editor);
        let longer = format!("{}0", c.editor);
        for (claim, token) in [
            (Some("reviewer"), Some(c.reviewer.as_str())),
            (Some("editor"), Some(c.reviewer.as_str())),
            (Some("reviewer"), Some(c.editor.as_str())),
            (Some("admin"), Some(c.editor.as_str())),
            (Some("editor"), Some("bad")),
            (Some("editor"), Some("")),
            (Some("editor"), Some(&c.editor[..63])),
            (Some("editor"), Some(longer.as_str())),
            (None, None),
        ] {
            assert_eq!(c.role(claim, token), AgentRole::Reviewer);
        }
        assert_eq!(
            c.role(Some("editor"), Some(&second.credentials.editor)),
            AgentRole::Reviewer
        );
        let debug = format!("{first:?}");
        assert!(
            !debug.contains(&c.editor) && !debug.contains(&c.reviewer),
            "Debug must not expose tokens"
        );
        drop(first);
        assert!(!path.with_extension("tokens").exists());
    }

    // traceability: F-027-EVT-01 - revoking ends the Editor credential for good and removes only its own token file.
    #[test]
    fn revoke_ends_the_editor_credential_and_removes_only_its_own_file() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("rev.sock");
        let tokens = SessionTokens::create(&socket).expect("tokens");
        let c = Arc::clone(&tokens.credentials);
        assert_eq!(c.role(Some("editor"), Some(&c.editor)), AgentRole::Editor);
        assert!(!c.is_revoked());
        assert!(!tokens.removed.load(Ordering::SeqCst));
        tokens.revoke();
        assert!(c.is_revoked());
        assert!(
            tokens.removed.load(Ordering::SeqCst),
            "the first removal is recorded, so inode reuse cannot authorise another"
        );
        assert_eq!(c.role(Some("editor"), Some(&c.editor)), AgentRole::Reviewer);
        assert!(!socket.with_extension("tokens").exists());
        // Revoking twice is harmless, and a replacement file is not ours to remove.
        fs::write(socket.with_extension("tokens"), b"replacement").unwrap();
        tokens.revoke();
        assert_eq!(
            fs::read(socket.with_extension("tokens")).unwrap(),
            b"replacement"
        );
        // Even if the filesystem reused the freed inode number for the
        // replacement, neither a later revoke nor Drop may remove it.
        drop(tokens);
        assert_eq!(
            fs::read(socket.with_extension("tokens")).unwrap(),
            b"replacement"
        );
    }

    // traceability: F-023 - credential creation never overwrites a symlink and cleanup leaves replacement files intact (F-023-UBI-01).
    #[test]
    fn session_credentials_refuse_existing_paths_and_preserve_replacements() {
        let scratch = Scratch::new();
        let socket = scratch.0.join("one.sock");
        let path = socket.with_extension("tokens");
        let victim = scratch.0.join("victim");
        fs::write(&victim, b"unchanged").unwrap();
        symlink(&victim, &path).unwrap();
        assert!(SessionTokens::create(&socket).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"unchanged");
        fs::remove_file(&path).unwrap();
        let tokens = SessionTokens::create(&socket).unwrap();
        // Rename retains the original inode, so the replacement cannot reuse
        // it and mask an unsafe unconditional unlink in this test.
        fs::rename(&path, scratch.0.join("original")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        drop(tokens);
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }
}
