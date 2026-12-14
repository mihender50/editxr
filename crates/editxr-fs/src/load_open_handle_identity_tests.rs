//! LOI-01..04: deterministic public-load races, private fixture paths only.
use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use editxr_document::{Bom, DocumentRope, LineEnding, UTF8_BOM};

use super::{load, LoadedFile};
use crate::error::{FsError, NotAFileKind};
use crate::identity::{content_fingerprint, FileIdentity};
use crate::save::{save, Expected};
use crate::testutil::{bytes_at, ScratchDir};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    BeforeOpen,
    BeforeRead,
    AfterRead,
}
struct Hook {
    stage: Stage,
    action: Box<dyn FnOnce(&Path)>,
}
thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}
fn install(stage: Stage, action: impl FnOnce(&Path) + 'static) {
    HOOK.with(|slot| {
        assert!(slot.borrow().is_none(), "fixture hook already installed");
        *slot.borrow_mut() = Some(Hook {
            stage,
            action: Box::new(action),
        });
    });
}
pub(super) fn run_hook(stage: Stage, path: &Path) {
    let hook = HOOK.with(|slot| {
        let mut hook = slot.borrow_mut();
        if hook.as_ref().is_some_and(|hook| hook.stage == stage) {
            hook.take()
        } else {
            None
        }
    });
    // Take before invocation: a hook can schedule one later interleaving,
    // while each individual callback remains one-shot and thread-local.
    if let Some(hook) = hook {
        (hook.action)(path);
    }
}
pub(super) fn with_hook<T>(
    stage: Stage,
    hook: impl FnOnce(&Path) + 'static,
    action: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            HOOK.with(|slot| {
                slot.borrow_mut().take();
            });
        }
    }
    install(stage, hook);
    let _reset = Reset;
    action()
}
fn identity(path: &Path) -> FileIdentity {
    FileIdentity::from_metadata(&fs::metadata(path).expect("fixture metadata"))
        .with_content_sha256(Some(content_fingerprint(&bytes_at(path))))
}
fn named_change(error: FsError, path: &Path) {
    assert_eq!(error.path(), path);
    match error {
        FsError::Io { doing, source, .. } => {
            assert!(doing.contains("checking"), "unnamed operation: {doing}");
            assert!(
                source.to_string().contains("changed"),
                "unnamed change: {source}"
            );
        }
        other => panic!("expected named change refusal, got {other:?}"),
    }
}
fn original_or_refused(
    result: Result<LoadedFile, FsError>,
    path: &Path,
    original: &[u8],
    expected: FileIdentity,
) {
    match result {
        Ok(loaded) => {
            assert_eq!(
                loaded.rope().to_bytes(),
                original,
                "replacement bytes escaped"
            );
            assert_eq!(
                loaded.identity().content_sha256(),
                Some(content_fingerprint(original))
            );
            assert_eq!(
                loaded.identity(),
                expected,
                "identity must name the opened original"
            );
            assert_eq!(loaded.path(), path);
            assert_eq!(
                identity(loaded.resolved_path()),
                expected,
                "resolved path names different bytes"
            );
        }
        Err(error) => named_change(error, path),
    }
}

// traceability: untraced - LOI-01/04 handle metadata and decoder preservation, supplemental filesystem boundary (EX-253).
// mutant: corrupt the handle identity length before constructing LoadedFile.
#[test]
fn loi_01_ordinary_load_identity_and_decode_controls() {
    let dir = ScratchDir::new("loi-ordinary");
    for (index, bytes) in [
        Vec::new(),
        b"plain\n".to_vec(),
        [UTF8_BOM.as_slice(), b"a\r\nb\r\n"].concat(),
    ]
    .into_iter()
    .enumerate()
    {
        let path = dir.write(&format!("{index}.md"), &bytes);
        let expected = identity(&path);
        let loaded = load(&path).expect("ordinary load");
        assert_eq!(loaded.rope().to_bytes(), bytes);
        assert_eq!(
            loaded.identity().content_sha256(),
            Some(content_fingerprint(&bytes))
        );
        assert_eq!(loaded.identity(), expected);
        assert_eq!(loaded.identity().len(), u64::try_from(bytes.len()).unwrap());
        assert_eq!(loaded.path(), path);
        assert_eq!(loaded.resolved_path(), fs::canonicalize(&path).unwrap());
        if index == 2 {
            assert_eq!(loaded.rope().encoding().bom(), Bom::Present);
            assert_eq!(loaded.rope().line_endings().dominant(), LineEnding::CrLf);
        }
        assert_eq!(bytes_at(&path), bytes);
    }
}

// traceability: untraced - LOI-04 ordinary symlink reports caller path and actual target, supplemental (EX-253).
// mutant: return the caller's unresolved symlink as resolved_path.
#[cfg(unix)]
#[test]
fn loi_04_ordinary_symlink_keeps_both_paths_and_identity() {
    let dir = ScratchDir::new("loi-link");
    let target = dir.write("target.md", b"original target\n");
    let link = dir.path().join("link.md");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let loaded = load(&link).expect("load symlink");
    assert_eq!(loaded.path(), link);
    assert_eq!(loaded.resolved_path(), fs::canonicalize(&target).unwrap());
    assert_eq!(loaded.identity(), identity(&target));
    assert_eq!(loaded.rope().to_bytes(), bytes_at(&target));
    assert!(fs::symlink_metadata(&link)
        .unwrap()
        .file_type()
        .is_symlink());
}

// traceability: untraced - LOI-01 initial pathname metadata cannot stand in for opened-handle metadata (EX-253).
// mutant: construct returned identity from preliminary pathname metadata.
#[test]
fn loi_01_preopen_replacement_uses_the_file_actually_opened() {
    let dir = ScratchDir::new("loi-preopen");
    let path = dir.write("doc.md", b"A\n");
    let aside = dir.path().join("original.md");
    let moved = aside.clone();
    let result = with_hook(
        Stage::BeforeOpen,
        move |path| {
            fs::rename(path, &moved).unwrap();
            fs::write(path, b"replacement B is longer\n").unwrap();
        },
        || load(&path),
    );
    match result {
        Ok(loaded) => {
            assert_eq!(loaded.rope().to_bytes(), b"replacement B is longer\n");
            assert_eq!(loaded.identity(), identity(&path));
            assert_eq!(loaded.resolved_path(), fs::canonicalize(&path).unwrap());
        }
        Err(error) => named_change(error, &path),
    }
    assert_eq!(bytes_at(&aside), b"A\n");
    assert_eq!(bytes_at(&path), b"replacement B is longer\n");
}

// traceability: untraced - LOI-02 regular replacement and ABA cannot mix identity and bytes through public load (EX-253).
// mutant: reopen the pathname for reading, or bypass the protected public load algorithm.
#[test]
fn loi_02_regular_replacement_and_aba_preserve_opened_identity() {
    for aba in [false, true] {
        let dir = ScratchDir::new("loi-replace");
        let path = dir.write("doc.md", b"A original\n");
        let expected = identity(&path);
        let aside = dir.path().join("original.md");
        let replacement = dir.path().join("replacement.md");
        let moved = aside.clone();
        let replaced = replacement.clone();
        let result = with_hook(
            Stage::BeforeRead,
            move |path| {
                fs::rename(path, &moved).unwrap();
                fs::write(path, b"B replacement is substantially longer\n").unwrap();
                if aba {
                    install(Stage::AfterRead, move |path| {
                        fs::rename(path, &replaced).unwrap();
                        fs::rename(&moved, path).unwrap();
                    });
                }
            },
            || load(&path),
        );
        original_or_refused(result, &path, b"A original\n", expected);
        let (original_path, replacement_path) = if aba {
            (&path, &replacement)
        } else {
            (&aside, &path)
        };
        assert_eq!(bytes_at(original_path), b"A original\n");
        assert_eq!(
            bytes_at(replacement_path),
            b"B replacement is substantially longer\n"
        );
    }
}

// traceability: untraced - LOI-02 symlink retarget and ABA preserve the opened original or refuse (EX-253).
// mutant: read through the retargeted pathname instead of the pinned File.
#[cfg(unix)]
#[test]
fn loi_02_symlink_retarget_and_aba_never_read_the_replacement() {
    for aba in [false, true] {
        let dir = ScratchDir::new("loi-retarget");
        let a = dir.write("a.md", b"A\n");
        let b = dir.write("b.md", b"B longer target\n");
        let link = dir.path().join("link.md");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let expected = identity(&a);
        let original = a.clone();
        let target = b.clone();
        let result = with_hook(
            Stage::BeforeRead,
            move |path| {
                fs::remove_file(path).unwrap();
                std::os::unix::fs::symlink(&target, path).unwrap();
                if aba {
                    install(Stage::AfterRead, move |path| {
                        fs::remove_file(path).unwrap();
                        std::os::unix::fs::symlink(&original, path).unwrap();
                    });
                }
            },
            || load(&link),
        );
        original_or_refused(result, &link, b"A\n", expected);
        assert_eq!(bytes_at(&a), b"A\n");
        assert_eq!(bytes_at(&b), b"B longer target\n");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}

// traceability: untraced - LOI-03 type classification uses the actual opened handle (EX-253).
// mutant: omit the opened-handle regular-file check, keeping only the preliminary pathname check.
#[cfg(unix)]
#[test]
fn loi_03_opened_directory_is_not_a_file_after_precheck() {
    let dir = ScratchDir::new("loi-opened-dir");
    let path = dir.write("doc.md", b"original\n");
    let aside = dir.path().join("original.md");
    let moved = aside.clone();
    let error = with_hook(
        Stage::BeforeOpen,
        move |path| {
            fs::rename(path, &moved).unwrap();
            fs::create_dir(path).unwrap();
        },
        || load(&path),
    )
    .expect_err("opened directory must refuse");
    assert!(
        matches!(
            error,
            FsError::NotAFile {
                kind: NotAFileKind::Directory,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.path(), path);
    assert_eq!(bytes_at(&aside), b"original\n");
    assert!(path.is_dir());
}

// traceability: untraced - LOI-03 an observed same-handle size change during reading is a named refusal (EX-253).
// mutant: skip the before/after handle-identity comparison.
#[test]
fn loi_03_detected_handle_change_before_or_after_read_refuses() {
    for stage in [Stage::BeforeRead, Stage::AfterRead] {
        let dir = ScratchDir::new("loi-change");
        let path = dir.write("doc.md", b"A\n");
        let error = with_hook(
            stage,
            |path| {
                fs::write(path, b"changed longer content\n").unwrap();
            },
            || load(&path),
        )
        .expect_err("detected change must refuse");
        named_change(error, &path);
        assert_eq!(bytes_at(&path), b"changed longer content\n");
    }
}

// traceability: untraced - LOI-04 existing missing/directory/encoding error categories stay distinct (EX-253).
// mutant: bypass DocumentRope's decoding by substituting an empty decoded document.
#[test]
fn loi_04_error_and_encoding_categories_stay_distinct() {
    let dir = ScratchDir::new("loi-errors");
    let missing = dir.path().join("missing.md");
    let error = load(&missing).expect_err("missing");
    assert!(matches!(error, FsError::NotFound { .. }));
    assert_eq!(error.path(), missing);
    let error = load(dir.path()).expect_err("directory");
    assert!(matches!(
        error,
        FsError::NotAFile {
            kind: NotAFileKind::Directory,
            ..
        }
    ));
    let bad = dir.write("bad.md", b"x\xff\n");
    let error = load(&bad).expect_err("invalid UTF-8");
    assert!(matches!(error, FsError::Rejected { .. }));
    assert_eq!(error.path(), bad);
    assert_eq!(bytes_at(&bad), b"x\xff\n");
}

// traceability: untraced - LOI-04 loaded identity still permits ordinary save and refuses a substituted target (EX-253).
// mutant: corrupt the returned load identity so an unchanged expected-existing save conflicts.
#[test]
fn loi_04_existing_save_accepts_original_and_refuses_substitution() {
    let dir = ScratchDir::new("loi-save");
    let path = dir.write("doc.md", b"original\n");
    let loaded = load(&path).expect("load original");
    let replacement_rope = DocumentRope::from_bytes(b"saved\n").unwrap();
    save(
        &path,
        &replacement_rope,
        Expected::Existing(loaded.identity()),
    )
    .expect("unchanged target save");
    let loaded = load(&path).unwrap();
    let aside = dir.path().join("saved.md");
    fs::rename(&path, &aside).unwrap();
    fs::write(&path, b"external replacement\n").unwrap();
    let error = save(&path, loaded.rope(), Expected::Existing(loaded.identity()))
        .expect_err("substitution must conflict");
    assert!(matches!(error, FsError::Conflict { .. }), "{error:?}");
    assert_eq!(bytes_at(&path), b"external replacement\n");
    assert_eq!(bytes_at(&aside), b"saved\n");
    assert_eq!(
        dir.entries(),
        vec!["doc.md".to_string(), "saved.md".to_string()]
    );
}

// traceability: untraced - private interleaving harness must be one-shot and isolated from parallel load callers (EX-253).
// mutant: bypass the public entry's pre-read hook call.
#[test]
fn loi_hook_is_thread_local_and_one_shot_through_public_load() {
    let dir = ScratchDir::new("loi-hook");
    let path = dir.write("doc.md", b"fixture\n");
    let calls = Rc::new(Cell::new(0));
    let observed = Rc::clone(&calls);
    let child_path: PathBuf = path.clone();
    with_hook(
        Stage::BeforeRead,
        move |_| {
            observed.set(observed.get() + 1);
        },
        || {
            std::thread::spawn(move || {
                load(child_path).unwrap();
            })
            .join()
            .unwrap();
            assert_eq!(calls.get(), 0, "another thread consumed this hook");
            load(&path).unwrap();
            assert_eq!(calls.get(), 1);
            load(&path).unwrap();
            assert_eq!(calls.get(), 1, "hook ran twice");
        },
    );
}

#[path = "load_nonregular_open_tests.rs"]
mod load_nonregular_open_tests;
