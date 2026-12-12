//! Failing-first coverage for image-header path admission and handle identity.
//! traceability: untraced - B12-01 handle-safety hardening (#471), no existing F- contract (EX-471).

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::{
    header_of, pixel_size_of, read_header_with, ImageFormat, PixelSize, HEADER_BYTES, HEADER_LIMIT,
    HEADER_OPENS,
};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);
const FIFO_CHILD_ENV: &str = "EDITXR_IMAGE_HEADER_FIFO_CHILD";
const FIFO_PATH_ENV: &str = "EDITXR_IMAGE_HEADER_FIFO_PATH";

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let path = crate::test_tmp::temp_dir().join(format!(
            "editxr-image-header-{label}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create private fixture directory");
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13_u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0; 4]);
    bytes
}

fn replace_file(path: &Path, bytes: &[u8]) {
    let replacement = path.with_extension("replacement");
    fs::write(&replacement, bytes).expect("write replacement fixture");
    fs::rename(replacement, path).expect("atomically replace fixture path");
}

// traceability: untraced - B12-01 handle-safety hardening (#471), no existing F- contract (EX-471).
// B12-01-01: replacing an admitted regular image before open must not return
// the replacement image's otherwise-valid header.
#[test]
fn regular_file_replacement_before_open_is_refused() {
    let dir = Fixture::new("preopen");
    stable_regular_controls_keep_formats_symlinks_and_byte_cap(&dir);
    let path = dir.path("image.png");
    fs::write(&path, png_header(11, 7)).expect("write admitted image");

    let read_completed = Cell::new(false);
    let result = read_header_with(
        &path,
        || replace_file(&path, &png_header(91, 73)),
        || read_completed.set(true),
    );

    assert!(
        result.is_err(),
        "a substituted regular file was read: {result:?}"
    );
    assert!(
        !read_completed.get(),
        "the substituted regular file was read before refusal"
    );
}

// traceability: untraced - B12-01 handle-safety hardening (#471), no existing F- contract (EX-471).
// B12-01-01: the opened bytes must still name the admitted path after the
// bounded read, even if the path is replaced while the descriptor is in use.
#[test]
fn replacement_after_read_is_refused() {
    let dir = Fixture::new("postread");
    stable_regular_controls_keep_formats_symlinks_and_byte_cap(&dir);
    let path = dir.path("image.png");
    fs::write(&path, png_header(11, 7)).expect("write admitted image");

    let result = read_header_with(&path, || {}, || replace_file(&path, &png_header(91, 73)));

    assert!(
        result.is_err(),
        "path replacement after read was accepted: {result:?}"
    );
}

// traceability: untraced - B12-01 handle-safety hardening (#471), no existing F- contract (EX-471).
// B12-01-02: run the FIFO substitution in a child so the parent owns the
// deadline and can stop a broken blocking open without hanging the suite.
#[cfg(unix)]
#[test]
fn fifo_replacement_before_open_is_refused_without_waiting() {
    if std::env::var_os(FIFO_CHILD_ENV).is_some() {
        fifo_child_observes_refusal();
        return;
    }
    let dir = Fixture::new("fifo");
    let image = dir.path("image.png");
    let fifo = dir.path("image.fifo");
    fs::write(&image, png_header(11, 7)).expect("write admitted image");

    let mut child = Command::new(std::env::current_exe().expect("test executable"))
        .args([
            "--exact",
            "image_ref::image_header_handle_tests::fifo_replacement_before_open_is_refused_without_waiting",
            "--nocapture",
        ])
        .env(FIFO_CHILD_ENV, "1")
        .env(FIFO_PATH_ENV, &fifo)
        .env("EDITXR_IMAGE_HEADER_FIFO_IMAGE", &image)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start bounded FIFO probe child");

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(status) = child.try_wait().expect("poll FIFO probe child") {
            assert!(
                status.success(),
                "FIFO child failed instead of refusing: {status}"
            );
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let status = child.wait().expect("reap timed-out FIFO child");
            panic!("FIFO open did not refuse before the parent deadline: {status}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn fifo_child_observes_refusal() {
    let image =
        PathBuf::from(std::env::var_os("EDITXR_IMAGE_HEADER_FIFO_IMAGE").expect("image path"));
    let fifo = PathBuf::from(std::env::var_os(FIFO_PATH_ENV).expect("FIFO path"));
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("create private FIFO fixture");
    assert!(status.success(), "mkfifo failed: {status}");

    let result = read_header_with(
        &image,
        || fs::rename(&fifo, &image).expect("replace image path with FIFO"),
        || {},
    );
    assert!(result.is_err(), "FIFO was accepted as an image header");
    assert_eq!(
        HEADER_OPENS.load(Ordering::Relaxed),
        0,
        "nonregular descriptor reached the header read path"
    );
    assert_eq!(
        HEADER_BYTES.load(Ordering::Relaxed),
        0,
        "bytes were read from a nonregular descriptor"
    );
}

// B12-01-03: legacy format results, valid symlinks and the exact byte cap are
// controls for the new opener/validator path.
fn stable_regular_controls_keep_formats_symlinks_and_byte_cap(dir: &Fixture) {
    let png = dir.path("image.png");
    let jpeg = dir.path("image.jpg");
    fs::write(&png, png_header(23, 17)).expect("write PNG fixture");
    fs::write(&jpeg, [0xff, 0xd8, 0xff, 0xc0, 0, 7, 8, 0, 17, 0, 23]).expect("write JPEG fixture");

    assert_eq!(
        header_of(&png),
        (PixelSize::Known(23, 17), ImageFormat::Png)
    );
    assert_eq!(pixel_size_of(&jpeg), PixelSize::Known(23, 17));

    let directory = dir.path("directory");
    fs::create_dir(&directory).expect("create directory refusal control");
    assert_eq!(
        header_of(&directory),
        (PixelSize::Unavailable, ImageFormat::Unsupported)
    );

    #[cfg(unix)]
    {
        let link = dir.path("linked.png");
        std::os::unix::fs::symlink(&png, &link).expect("create valid image symlink");
        assert_eq!(
            header_of(&link),
            (PixelSize::Known(23, 17), ImageFormat::Png)
        );
    }

    let oversized = dir.path("oversized.png");
    let mut bytes = png_header(23, 17);
    bytes.resize(HEADER_LIMIT + 1, b'x');
    fs::write(&oversized, bytes).expect("write oversized private fixture");
    let read = read_header_with(&oversized, || {}, || {}).expect("read capped header");
    assert_eq!(read.len(), HEADER_LIMIT, "header read exceeded its cap");
}
