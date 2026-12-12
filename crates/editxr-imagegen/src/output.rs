//! Safe output writer (ADR-471 D6 step 7): never overwrites, never follows a
//! symlink, and never lets user text into the file name.
//!
//! The name is generated: `<slug>-<8 hex of sha256(prompt, image)>.<ext>`.
//! Bytes go to a private temp file created with `create_new` (`O_EXCL`, which
//! refuses an existing path including a symlink) in the same directory, are
//! fsynced, then published with `hard_link`, which fails if the target exists
//! and does not follow a symlink at the target. If the filesystem cannot hard
//! link, the fallback creates the target with `create_new` and writes it
//! directly (still noclobber and symlink-safe; a crash mid-write can leave a
//! partial file, which is removed on any error we observe). Only std is used,
//! so the code is portable to Windows.

use crate::provider::GeneratedImage;
use sha2::{Digest, Sha256};
use std::fmt::{self, Write as _};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as IoWrite};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_SLUG_CHARS: usize = 40;
/// Tries `name`, then `name-2` .. `name-9`, before giving up.
const MAX_NAME_ATTEMPTS: u32 = 9;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Why the image was not written. Nothing is left behind in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputError {
    /// The directory is missing, not a directory, or a symlink.
    DirectoryNotUsable,
    /// Every candidate name already exists; nothing was overwritten.
    AllNamesTaken,
    /// An IO error (permissions, disk full, ...).
    Io(io::ErrorKind),
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DirectoryNotUsable => {
                f.write_str("the output directory is missing, not a directory, or a symlink")
            }
            Self::AllNamesTaken => {
                f.write_str("every candidate file name already exists; nothing was overwritten")
            }
            Self::Io(kind) => write!(f, "could not write the image ({kind})"),
        }
    }
}

impl std::error::Error for OutputError {}

impl From<io::Error> for OutputError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.kind())
    }
}

/// Lowercase ASCII slug of the prompt: runs of other characters become one
/// `-`, at most 40 characters, `image` when nothing usable remains.
#[must_use]
pub fn slug(prompt: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in prompt.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c.to_ascii_lowercase());
            if out.len() >= MAX_SLUG_CHARS {
                break;
            }
        } else {
            pending_dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() {
        "image".to_owned()
    } else {
        out
    }
}

fn short_hash(prompt: &str, bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prompt.as_bytes());
    hasher.update([0u8]);
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(8);
    for b in &digest[..4] {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// The first-choice file name for this prompt and image. Pure; no IO.
#[must_use]
pub fn output_name(prompt: &str, image: &GeneratedImage) -> String {
    format!(
        "{}-{}.{}",
        slug(prompt),
        short_hash(prompt, &image.bytes),
        image.info.format.extension()
    )
}

fn candidate(name: &str, attempt: u32) -> String {
    if attempt <= 1 {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}-{attempt}.{ext}"),
        None => format!("{name}-{attempt}"),
    }
}

fn open_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Removes its path on drop unless disarmed.
struct Cleanup(Option<PathBuf>);

impl Cleanup {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

fn temp_file(dir: &Path) -> io::Result<(File, PathBuf)> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for _ in 0..32 {
        let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".editxr-image-{}-{n}-{nanos}.tmp",
            std::process::id()
        ));
        match open_new(&path) {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// Identity of the output directory, so a swap between check and use is seen.
///
/// On non-unix the identity has no fields (no portable inode API here); `verify`
/// still calls `of` and compares via `PartialEq` so `self` is used on every
/// target (avoids `clippy::unused_self` when the unix field comparison is cfg'd out).
#[derive(PartialEq, Eq)]
struct DirId {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl DirId {
    /// Reads the identity of `dir`, which must be a real directory (not a symlink).
    fn of(dir: &Path) -> Result<Self, OutputError> {
        let meta = fs::symlink_metadata(dir).map_err(|_| OutputError::DirectoryNotUsable)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(OutputError::DirectoryNotUsable);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(Self {
                dev: meta.dev(),
                ino: meta.ino(),
            })
        }
        #[cfg(not(unix))]
        {
            Ok(Self {})
        }
    }

    /// Fails if `dir` is no longer the same real directory.
    fn verify(&self, dir: &Path) -> Result<(), OutputError> {
        let now = Self::of(dir)?;
        if now != *self {
            return Err(OutputError::DirectoryNotUsable);
        }
        Ok(())
    }
}

/// Fails if `path` is no longer the regular file behind `file`.
fn verify_temp(path: &Path, file: &File) -> Result<(), OutputError> {
    let meta = fs::symlink_metadata(path).map_err(|_| OutputError::DirectoryNotUsable)?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return Err(OutputError::DirectoryNotUsable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let open = file.metadata()?;
        if open.dev() != meta.dev() || open.ino() != meta.ino() {
            return Err(OutputError::DirectoryNotUsable);
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

/// Writes `image` into `dir` under a generated name and returns the path.
///
/// # Errors
///
/// [`OutputError`]; on error no file from this call remains.
pub fn write_image(
    dir: &Path,
    prompt: &str,
    image: &GeneratedImage,
) -> Result<PathBuf, OutputError> {
    write_with(dir, prompt, image, &|from, to| fs::hard_link(from, to))
}

fn write_with(
    dir: &Path,
    prompt: &str,
    image: &GeneratedImage,
    link: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<PathBuf, OutputError> {
    // `std` has no openat, so the directory is pinned by identity instead:
    // reject a symlink as the final component, resolve every ancestor with
    // canonicalize (all later paths use the resolved directory), and re-verify
    // the directory and the temp file immediately before each publish. A
    // same-user attacker who can swap entries inside the window between the
    // last check and `link` is a residual risk (see DEP-010).
    DirId::of(dir)?;
    let dir = fs::canonicalize(dir).map_err(|_| OutputError::DirectoryNotUsable)?;
    let dir = dir.as_path();
    let id = DirId::of(dir)?;
    let name = output_name(prompt, image);

    let (mut file, tmp_path) = temp_file(dir)?;
    let mut tmp_guard = Cleanup(Some(tmp_path.clone()));
    file.write_all(&image.bytes)?;
    file.sync_all()?;

    for attempt in 1..=MAX_NAME_ATTEMPTS {
        let target = dir.join(candidate(&name, attempt));
        id.verify(dir)?;
        verify_temp(&tmp_path, &file)?;
        match link(&tmp_path, &target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => match publish_by_copy(&target, &image.bytes) {
                Ok(()) => return Ok(target),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            },
        }
    }
    tmp_guard.disarm();
    let _ = fs::remove_file(&tmp_path);
    Err(OutputError::AllNamesTaken)
}

fn publish_by_copy(target: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = open_new(target)?;
    let mut guard = Cleanup(Some(target.to_path_buf()));
    file.write_all(bytes)?;
    file.sync_all()?;
    guard.disarm();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_check::{ImageFormat, ImageInfo};

    fn image(bytes: &[u8]) -> GeneratedImage {
        GeneratedImage {
            bytes: bytes.to_vec(),
            info: ImageInfo {
                format: ImageFormat::Png,
                width: 1,
                height: 1,
            },
            model_version: None,
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = crate::test_tmp::temp_dir().join(format!(
                "editxr-imagegen-{tag}-{}-{}",
                std::process::id(),
                TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn entries(&self) -> Vec<String> {
            let mut v: Vec<String> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn name_ok(name: &str) -> bool {
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return false;
        };
        ext == "png"
            && stem.rsplit_once('-').is_some_and(|(slug, hash)| {
                !slug.is_empty()
                    && slug
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    && (hash.len() == 8 && hash.chars().all(|c| c.is_ascii_hexdigit())
                        || hash.parse::<u32>().is_ok())
            })
    }

    // F-059-UBI-03
    #[test]
    fn writes_a_generated_name_with_exact_bytes_and_no_leftovers() {
        let dir = TempDir::new("basic");
        let img = image(b"\x89PNG-bytes");
        let path = write_image(&dir.0, "A red fox, at dawn!", &img).unwrap();
        assert_eq!(fs::read(&path).unwrap(), img.bytes);
        assert_eq!(path.parent().unwrap(), fs::canonicalize(&dir.0).unwrap());
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with("a-red-fox-at-dawn-") && name_ok(name),
            "{name}"
        );
        assert_eq!(dir.entries(), vec![name.to_owned()], "temp file removed");
    }

    // F-059-UBI-03
    #[test]
    fn never_overwrites_an_existing_file() {
        let dir = TempDir::new("noclobber");
        let img = image(b"new-bytes");
        let first = dir.0.join(output_name("fox", &img));
        fs::write(&first, b"PRECIOUS").unwrap();
        let second = write_image(&dir.0, "fox", &img).unwrap();
        assert_ne!(second, first);
        assert_eq!(fs::read(&first).unwrap(), b"PRECIOUS");
        assert_eq!(fs::read(&second).unwrap(), b"new-bytes");
    }

    // F-059-UBI-03
    #[test]
    fn gives_up_cleanly_when_every_name_is_taken() {
        let dir = TempDir::new("taken");
        let img = image(b"new-bytes");
        let base = output_name("fox", &img);
        for attempt in 1..=MAX_NAME_ATTEMPTS {
            fs::write(dir.0.join(candidate(&base, attempt)), b"PRECIOUS").unwrap();
        }
        assert_eq!(
            write_image(&dir.0, "fox", &img).unwrap_err(),
            OutputError::AllNamesTaken
        );
        for entry in dir.entries() {
            assert_eq!(
                fs::read(dir.0.join(&entry)).unwrap(),
                b"PRECIOUS",
                "{entry}"
            );
        }
        assert_eq!(
            dir.entries().len(),
            MAX_NAME_ATTEMPTS as usize,
            "no temp file left"
        );
    }

    #[cfg(unix)]
    // F-059-UBI-03
    #[test]
    fn a_symlink_at_the_target_name_is_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new("symlink");
        let victim_dir = TempDir::new("victim");
        let victim = victim_dir.0.join("victim.txt");
        fs::write(&victim, b"VICTIM").unwrap();
        let img = image(b"new-bytes");
        let target = dir.0.join(output_name("fox", &img));
        symlink(&victim, &target).unwrap();
        let written = write_image(&dir.0, "fox", &img).unwrap();
        assert_ne!(written, target);
        assert_eq!(
            fs::read(&victim).unwrap(),
            b"VICTIM",
            "symlink target untouched"
        );

        // A dangling link must not be created through either.
        let dangling_dir = TempDir::new("dangling");
        let gone = victim_dir.0.join("does-not-exist");
        let target = dangling_dir.0.join(output_name("fox", &img));
        symlink(&gone, &target).unwrap();
        write_image(&dangling_dir.0, "fox", &img).unwrap();
        assert!(!gone.exists(), "write went through a dangling symlink");
    }

    #[cfg(unix)]
    // F-059-UBI-03
    #[test]
    fn create_new_refuses_a_planted_symlink() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new("plant");
        let victim = dir.0.join("victim.txt");
        fs::write(&victim, b"VICTIM").unwrap();
        let planted = dir.0.join("planted.tmp");
        symlink(&victim, &planted).unwrap();
        assert_eq!(
            open_new(&planted).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&victim).unwrap(), b"VICTIM");
    }

    #[cfg(unix)]
    // F-059-UBI-03
    #[test]
    fn a_symlinked_output_directory_is_rejected() {
        use std::os::unix::fs::symlink;
        let real = TempDir::new("real");
        let holder = TempDir::new("holder");
        let link = holder.0.join("assets");
        symlink(&real.0, &link).unwrap();
        assert_eq!(
            write_image(&link, "fox", &image(b"x")).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
        assert!(real.entries().is_empty());
    }

    // F-059-UBI-03
    #[test]
    fn missing_or_non_directory_outputs_are_rejected_without_creating_anything() {
        let dir = TempDir::new("missing");
        let gone = dir.0.join("nope");
        assert_eq!(
            write_image(&gone, "fox", &image(b"x")).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
        assert!(!gone.exists());
        let file = dir.0.join("file");
        fs::write(&file, b"f").unwrap();
        assert_eq!(
            write_image(&file, "fox", &image(b"x")).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
    }

    // F-059-UBI-03
    #[test]
    fn hostile_prompts_cannot_reach_the_path() {
        let dir = TempDir::new("hostile");
        let long = "x".repeat(10_000);
        let prompts = [
            "../../etc/passwd",
            "..\\..\\windows\\system32",
            "con",
            "nul.txt",
            "a\0b",
            "💥💥💥",
            "<>:\"|?*",
            "/absolute/path",
            "   ",
            "",
            "-----",
            long.as_str(),
            "résumé café",
        ];
        for prompt in prompts {
            let path = write_image(&dir.0, prompt, &image(prompt.as_bytes())).unwrap();
            assert_eq!(
                path.parent().unwrap(),
                fs::canonicalize(&dir.0).unwrap(),
                "{prompt:?} escaped"
            );
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(name_ok(name), "{prompt:?} -> {name}");
            assert!(name.len() < 60);
        }
        assert_eq!(slug("   "), "image");
        assert_eq!(slug("Hello, World!"), "hello-world");
    }

    // F-059-UBI-03
    #[test]
    fn filesystems_without_hard_links_use_the_noclobber_copy_fallback() {
        let dir = TempDir::new("nolink");
        let no_link = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::Unsupported));
        let img = image(b"new-bytes");
        let first = dir.0.join(output_name("fox", &img));
        fs::write(&first, b"PRECIOUS").unwrap();
        let path = write_with(&dir.0, "fox", &img, &no_link).unwrap();
        assert_ne!(path, first);
        assert_eq!(fs::read(&first).unwrap(), b"PRECIOUS");
        assert_eq!(fs::read(&path).unwrap(), b"new-bytes");
        assert_eq!(
            dir.entries().len(),
            2,
            "temp file removed: {:?}",
            dir.entries()
        );
    }

    #[cfg(unix)]
    // F-059-UBI-03
    #[test]
    fn a_directory_swapped_for_a_symlink_after_the_first_check_is_detected() {
        use std::os::unix::fs::symlink;
        let holder = TempDir::new("swap");
        let dir = holder.0.join("assets");
        fs::create_dir(&dir).unwrap();
        let id = DirId::of(&dir).unwrap();
        assert!(id.verify(&dir).is_ok());
        let elsewhere = TempDir::new("swap-target");
        fs::remove_dir(&dir).unwrap();
        symlink(&elsewhere.0, &dir).unwrap();
        assert_eq!(
            id.verify(&dir).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
        // A different real directory at the same path is caught by identity.
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        let other = DirId::of(&dir).unwrap();
        let moved = holder.0.join("moved");
        fs::rename(&dir, &moved).unwrap();
        fs::create_dir(&dir).unwrap();
        assert_eq!(
            other.verify(&dir).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
    }

    #[cfg(unix)]
    // F-059-UBI-03
    #[test]
    fn a_temp_path_swapped_for_a_symlink_before_publishing_is_detected() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new("tmpswap");
        let (file, path) = temp_file(&dir.0).unwrap();
        assert!(verify_temp(&path, &file).is_ok());
        let victim = dir.0.join("victim");
        fs::write(&victim, b"V").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&victim, &path).unwrap();
        assert_eq!(
            verify_temp(&path, &file).unwrap_err(),
            OutputError::DirectoryNotUsable
        );
    }

    // F-059-UBI-03
    #[test]
    fn the_returned_path_is_under_the_canonical_directory() {
        let dir = TempDir::new("canon");
        let path = write_image(&dir.0, "fox", &image(b"x")).unwrap();
        assert!(path.starts_with(fs::canonicalize(&dir.0).unwrap()));
    }
}
