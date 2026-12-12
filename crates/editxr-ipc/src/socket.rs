//! Socket path determination, lifecycle, and cleanup (spec §19.1, F-018).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Determines the owner-restricted Unix domain socket path per spec §19.1.
#[must_use]
pub fn determine_socket_path(env_xdg_runtime_dir: Option<&Path>, uid: u32, pid: u32) -> PathBuf {
    if let Some(xdg) = env_xdg_runtime_dir {
        xdg.join("editxr").join(format!("{pid}.sock"))
    } else {
        PathBuf::from(format!("/tmp/editxr.{uid}.{pid}.sock"))
    }
}

/// Socket endpoint managing path creation and cleanup on drop.
#[derive(Debug)]
pub struct SocketEndpoint {
    path: PathBuf,
    active: bool,
}

impl SocketEndpoint {
    /// Creates a new socket endpoint for the specified path.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    /// Derives the standard socket endpoint from environment and process identifiers.
    #[must_use]
    pub fn for_process(env_xdg: Option<&Path>, uid: u32, pid: u32) -> Self {
        let path = determine_socket_path(env_xdg, uid, pid);
        Self::new(path)
    }

    /// Returns the socket filesystem path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this endpoint is currently active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Prepares the parent directory for the socket endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`std::io::Error`] if directory creation fails.
    pub fn prepare_parent_dir(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    /// Explicitly shuts down and unlinks the socket file.
    pub fn cleanup(&mut self) {
        if self.active {
            self.active = false;
            if self.path.exists() {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

impl Drop for SocketEndpoint {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(unix)]
pub use bound::BoundSocket;

#[cfg(unix)]
mod bound {
    use std::fs::{self, DirBuilder, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};

    /// A listening socket this process created, at a private path (spec §19.1).
    ///
    /// Unlike [`super::SocketEndpoint`], dropping it unlinks the path **only**
    /// while the path still names the socket that was bound here, compared by
    /// `(dev, ino)`. A file someone else put at the path is never removed.
    #[derive(Debug)]
    pub struct BoundSocket {
        listener: UnixListener,
        path: PathBuf,
        identity: (u64, u64),
    }

    impl BoundSocket {
        /// Binds `<xdg>/editxr/<pid>.sock`, owner-only inside an owner-only
        /// directory.
        ///
        /// `xdg` must be an absolute, existing, real directory; it is never
        /// created. `<xdg>/editxr` is created `0700` if absent, tightened to
        /// `0700` if it is ours and looser, and refused if it is a symlink or
        /// belongs to another user. A file already at the socket path is
        /// reclaimed only when it is a socket nobody is listening on; anything
        /// else is refused and left in place.
        ///
        /// Binds the process socket under XDG when set, otherwise `/tmp` (G3 S2).
        pub fn bind_for_process(xdg: Option<&Path>, pid: u32) -> io::Result<Self> {
            if let Some(xdg) = xdg.filter(|dir| !dir.as_os_str().is_empty()) {
                Self::bind_xdg(xdg, pid)
            } else {
                Self::bind_tmp(pid)
            }
        }

        /// Binds `<xdg>/editxr/<pid>.sock`, owner-only inside an owner-only
        /// directory.
        ///
        /// # Errors
        ///
        /// Any refusal above, or the underlying bind error (which, for an
        /// over-long path, names the path's length).
        pub fn bind_xdg(xdg: &Path, pid: u32) -> io::Result<Self> {
            if !xdg.is_absolute() {
                return Err(refused(&format!(
                    "XDG_RUNTIME_DIR {} is not absolute",
                    xdg.display()
                )));
            }
            let runtime = fs::symlink_metadata(xdg).map_err(|error| {
                with_context(&error, &format!("XDG_RUNTIME_DIR {}", xdg.display()))
            })?;
            if !runtime.file_type().is_dir() {
                return Err(refused(&format!(
                    "XDG_RUNTIME_DIR {} is not a real directory",
                    xdg.display()
                )));
            }

            let dir = xdg.join("editxr");
            let dir_meta = private_dir(&dir)?;
            let path = dir.join(format!("{pid}.sock"));
            reclaim_stale(&path, dir_meta.uid())?;

            let listener = UnixListener::bind(&path).map_err(|error| {
                with_context(
                    &error,
                    &format!("bind {} ({} bytes)", path.display(), path.as_os_str().len()),
                )
            })?;
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) => {
                    drop(listener);
                    return Err(with_context(&error, &format!("stat {}", path.display())));
                }
            };
            let bound = Self {
                listener,
                path,
                identity: (meta.dev(), meta.ino()),
            };
            fs::set_permissions(&bound.path, Permissions::from_mode(0o600))?;
            // The socket was created by this process, so its owner is our
            // effective uid; a directory owned by anyone else is not private.
            if meta.uid() != dir_meta.uid() {
                return Err(refused(&format!(
                    "{} belongs to uid {}, not to this process (uid {})",
                    dir.display(),
                    dir_meta.uid(),
                    meta.uid()
                )));
            }
            Ok(bound)
        }

        /// Binds `/tmp/editxr.<uid>.<pid>.sock` via a private staging directory.
        pub fn bind_tmp(pid: u32) -> io::Result<Self> {
            verify_tmp_fallback()?;
            let stage = unique_staging_dir()?;
            let uid = fs::metadata(&stage)
                .map_err(|error| with_context(&error, "stat staging dir"))?
                .uid();
            let path = PathBuf::from(format!("/tmp/editxr.{uid}.{pid}.sock"));
            if let Err(error) = reclaim_stale(&path, uid) {
                let _ = fs::remove_dir_all(&stage);
                return Err(error);
            }

            let stage_socket = stage.join("s");
            let listener = UnixListener::bind(&stage_socket).map_err(|error| {
                let _ = fs::remove_dir_all(&stage);
                with_context(
                    &error,
                    &format!(
                        "bind {} ({} bytes)",
                        stage_socket.display(),
                        stage_socket.as_os_str().len()
                    ),
                )
            })?;
            fs::set_permissions(&stage_socket, Permissions::from_mode(0o600))?;
            if let Err(error) = fs::rename(&stage_socket, &path) {
                drop(listener);
                let _ = fs::remove_dir_all(&stage);
                return Err(with_context(
                    &error,
                    &format!("rename {} -> {}", stage_socket.display(), path.display()),
                ));
            }
            let _ = fs::remove_dir(&stage);
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(error) => {
                    drop(listener);
                    let _ = fs::remove_file(&path);
                    return Err(with_context(&error, &format!("stat {}", path.display())));
                }
            };
            if meta.uid() != uid {
                drop(listener);
                let _ = fs::remove_file(&path);
                return Err(refused(&format!(
                    "{} belongs to uid {}, not to this process (uid {uid})",
                    path.display(),
                    meta.uid()
                )));
            }
            Ok(Self {
                listener,
                path,
                identity: (meta.dev(), meta.ino()),
            })
        }

        /// The bound socket's path.
        #[must_use]
        pub fn path(&self) -> &Path {
            &self.path
        }

        /// The listening socket.
        #[must_use]
        pub fn listener(&self) -> &UnixListener {
            &self.listener
        }
    }

    impl Drop for BoundSocket {
        fn drop(&mut self) {
            if let Ok(meta) = fs::symlink_metadata(&self.path) {
                if (meta.dev(), meta.ino()) == self.identity {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }

    /// Creates or validates `dir` as a real `0700` directory and returns its
    /// metadata.
    fn private_dir(dir: &Path) -> io::Result<fs::Metadata> {
        match DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(with_context(&error, &format!("mkdir {}", dir.display()))),
        }
        let meta = fs::symlink_metadata(dir)
            .map_err(|error| with_context(&error, &format!("stat {}", dir.display())))?;
        if !meta.file_type().is_dir() {
            return Err(refused(&format!(
                "{} is not a real directory",
                dir.display()
            )));
        }
        if meta.mode() & 0o077 != 0 {
            // Only the owner may chmod, so this also refuses a loose
            // directory that belongs to someone else, before anything is
            // bound inside it.
            fs::set_permissions(dir, Permissions::from_mode(0o700)).map_err(|error| {
                with_context(
                    &error,
                    &format!(
                        "{} is mode {:o} and could not be made 0700",
                        dir.display(),
                        meta.mode() & 0o777
                    ),
                )
            })?;
        }
        Ok(meta)
    }

    /// Unlinks a socket at `path` that the directory's owner left behind and
    /// nobody is listening on. Anything else at the path is refused.
    fn reclaim_stale(path: &Path, owner: u32) -> io::Result<()> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(with_context(&error, &format!("stat {}", path.display()))),
        };
        if !meta.file_type().is_socket() || meta.uid() != owner {
            return Err(refused(&format!(
                "{} already exists and is not a stale editxr socket; left in place",
                path.display()
            )));
        }
        match UnixStream::connect(path) {
            Ok(_) => Err(refused(&format!(
                "{} is a live socket; another process is listening",
                path.display()
            ))),
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                crate::authentication::reclaim_stale_tokens(path, owner).map_err(|error| {
                    with_context(
                        &error,
                        &format!("reclaim credentials for {}", path.display()),
                    )
                })?;
                fs::remove_file(path)
                    .map_err(|error| with_context(&error, &format!("unlink {}", path.display())))
            }
            Err(error) => Err(with_context(
                &error,
                &format!("probe {} before reclaiming", path.display()),
            )),
        }
    }

    fn refused(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::PermissionDenied, message)
    }

    fn with_context(error: &io::Error, context: &str) -> io::Error {
        io::Error::new(error.kind(), format!("{context}: {error}"))
    }

    fn verify_tmp_fallback() -> io::Result<()> {
        let tmp = Path::new("/tmp");
        let meta = fs::metadata(tmp).map_err(|error| with_context(&error, "stat /tmp"))?;
        if !meta.is_dir() {
            return Err(refused("/tmp is not a directory"));
        }
        if meta.uid() != 0 {
            return Err(refused("/tmp is not owned by root"));
        }
        if meta.mode() & 0o1000 == 0 {
            return Err(refused("/tmp sticky bit is not set"));
        }
        Ok(())
    }

    fn unique_staging_dir() -> io::Result<PathBuf> {
        let pid = std::process::id();
        for n in 0..32_u32 {
            let stage = PathBuf::from(format!("/tmp/editxr-stage.{pid}.{n}"));
            if let Err(error) = DirBuilder::new().mode(0o700).create(&stage) {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    continue;
                }
                return Err(with_context(&error, &format!("mkdir {}", stage.display())));
            }
            return Ok(stage);
        }
        Err(refused(
            "could not allocate a private staging directory under /tmp",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    // traceability: untraced - socket path determination unit test
    #[test]
    fn socket_path_prefers_xdg_runtime_dir() {
        let xdg = Path::new("/run/user/1000");
        let p = determine_socket_path(Some(xdg), 1000, 4242);
        assert_eq!(p, PathBuf::from("/run/user/1000/editxr/4242.sock"));
    }

    // traceability: untraced - socket path fallback unit test
    #[test]
    fn socket_path_falls_back_to_tmp() {
        let p = determine_socket_path(None, 1000, 4242);
        assert_eq!(p, PathBuf::from("/tmp/editxr.1000.4242.sock"));
    }

    // traceability: untraced - socket endpoint cleanup unit test
    #[test]
    fn socket_endpoint_cleans_up_on_drop() {
        let tmp_file = crate::test_tmp::temp_dir().join("editxr_test_cleanup.sock");
        File::create(&tmp_file).expect("create dummy socket file");
        assert!(tmp_file.exists());

        {
            let _endpoint = SocketEndpoint::new(tmp_file.clone());
            assert!(tmp_file.exists());
        }

        assert!(
            !tmp_file.exists(),
            "socket file should be cleaned up on drop"
        );
    }
}
