//! Palette job wiring for the static sandboxed HTML preview (R935, #669).
//!
//! Enforces:
//! - R935-HTML-01: capture one document-open identity, revision and whole-buffer snapshot after the
//!   ordinary palette validation, without saving, rebinding or editing the document.
//! - R935-HTML-06: a completion is attributed only to its captured identity and revision.
//! - R935-HTML-07/08: one job at a time, bounded input, capacity notice without another allocation.
//! - R935-HTML-09/10: bounded nonfatal status, artifact cleanup on failure, and a launch status
//!   that never claims the external handler rendered anything.
//!
//! Markdown is parsed once, in core. This module only moves bytes between the core builder, the fs
//! store and the bounded opener.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Instant;

use editxr_core::html_preview::{
    build_preview_wrapper, CapturedPreviewSnapshot, PreviewError, PreviewLimits,
    MAX_PREVIEW_SOURCE_BYTES, PREVIEW_GENERATION_BUDGET,
};
use editxr_core::state::DocumentKey;
use editxr_document::BufferRevision;
use editxr_fs::html_preview::{PreviewStore, PreviewStoreError, PreviewTarget};

use super::EditorApp;
use crate::link_opener::Pending;

/// Result of one background generation job.
struct JobResult {
    document_key: Option<DocumentKey>,
    revision: BufferRevision,
    outcome: Result<String, PreviewError>,
}

struct PendingLaunch {
    pending: Pending,
    target: PreviewTarget,
    document_key: Option<DocumentKey>,
    revision: BufferRevision,
}

/// What the last finished preview request produced, kept for inspection by tests and status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreviewReceipt {
    pub(crate) document_key: Option<DocumentKey>,
    pub(crate) revision: BufferRevision,
    pub(crate) artifact: Option<std::path::PathBuf>,
    pub(crate) status: String,
}

#[cfg(test)]
pub(crate) type DispatchHook = Box<dyn Fn(&std::path::Path) + Send>;

/// Preview state owned by one editor instance.
pub(crate) struct HtmlPreviewState {
    pub(crate) store: PreviewStore,
    job: Option<Receiver<JobResult>>,
    launch: Option<PendingLaunch>,
    pub(crate) last_receipt: Option<PreviewReceipt>,
    /// Test-only opener stub; production uses the platform opener.
    #[cfg(test)]
    pub(crate) opener_program: Option<std::ffi::OsString>,
    /// Test-only gate holding a generation job open until released.
    #[cfg(test)]
    pub(crate) hold: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Test-only hook run after the artifact is published and before the dispatch recheck.
    #[cfg(test)]
    pub(crate) before_dispatch: Option<DispatchHook>,
}

impl HtmlPreviewState {
    pub(crate) fn new() -> Self {
        Self {
            store: PreviewStore::new(),
            job: None,
            launch: None,
            last_receipt: None,
            #[cfg(test)]
            opener_program: None,
            #[cfg(test)]
            hold: None,
            #[cfg(test)]
            before_dispatch: None,
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.job.is_some() || self.launch.is_some()
    }

    #[cfg(test)]
    #[allow(clippy::unnecessary_wraps)]
    fn opener_program(&self) -> Option<std::ffi::OsString> {
        // A test can never reach the platform opener: no stub means a program that fails.
        Some(
            self.opener_program
                .clone()
                .unwrap_or_else(|| "false".into()),
        )
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn opener_program(&self) -> Option<std::ffi::OsString> {
        None
    }
}

fn label(key: Option<DocumentKey>, revision: BufferRevision) -> String {
    match key {
        Some(key) => format!(
            "snapshot of document {} revision {}",
            key.open_generation,
            revision.get()
        ),
        None => format!(
            "snapshot of an unbound document revision {}",
            revision.get()
        ),
    }
}

impl EditorApp {
    /// Palette entry `preview.html` (R935-HTML-01).
    pub(super) fn start_html_preview(&mut self) {
        if self.link_trust == editxr_core::WorkspaceTrust::Restricted {
            self.notification = Some("Preview blocked: restricted trust".into());
            return;
        }
        if self.html_preview.busy() {
            self.notification = Some("Preview busy: a preview is already in progress".into());
            return;
        }
        if let Err(err) = self.html_preview.store.check_capacity(0) {
            self.notification = Some(err.to_string());
            return;
        }
        // Check the size before copying the buffer (R935-HTML-07).
        let len = self.editor_state.document.rope().len_bytes();
        if len > MAX_PREVIEW_SOURCE_BYTES {
            self.notification = Some(
                PreviewError::SourceTooLarge {
                    bytes: len,
                    limit: MAX_PREVIEW_SOURCE_BYTES,
                }
                .to_string(),
            );
            return;
        }
        let snapshot = CapturedPreviewSnapshot {
            document_key: self.editor_state.document_key,
            revision: self.editor_state.document.revision(),
            source_bytes: self.editor_state.document.rope().to_bytes(),
        };
        let revision = snapshot.revision;
        let (sender, receiver) = mpsc::sync_channel(1);
        #[cfg(test)]
        let hold = self.html_preview.hold.clone();
        let spawned = std::thread::Builder::new()
            .name("editxr-html-preview".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(hold) = hold {
                    let give_up = Instant::now() + std::time::Duration::from_secs(20);
                    while hold.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < give_up
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                let deadline = Instant::now() + PREVIEW_GENERATION_BUDGET;
                let outcome = build_preview_wrapper(&snapshot, PreviewLimits::default(), deadline)
                    .map(|wrapper| wrapper.html);
                let _ = sender.send(JobResult {
                    document_key: snapshot.document_key,
                    revision: snapshot.revision,
                    outcome,
                });
            });
        if spawned.is_err() {
            self.notification = Some("Preview failed: worker unavailable".into());
            return;
        }
        self.html_preview.job = Some(receiver);
        self.notification = Some(format!(
            "Preview: generating snapshot of revision {}...",
            revision.get()
        ));
    }

    /// Reduces finished preview work. Never touches document bytes, revision, saved revision,
    /// dirty flag, path, selection or history (R935-HTML-06).
    pub(super) fn drain_html_preview(&mut self) {
        let finished = match self.html_preview.job.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => Some(Some(result)),
            Some(Err(TryRecvError::Disconnected)) => Some(None),
            _ => None,
        };
        if let Some(result) = finished {
            self.html_preview.job = None;
            match result {
                Some(result) => self.finish_html_preview_job(result),
                None => self.notification = Some("Preview failed: worker stopped".into()),
            }
        }
        self.poll_preview_launch();
    }

    fn record_preview(
        &mut self,
        key: Option<DocumentKey>,
        revision: BufferRevision,
        artifact: Option<std::path::PathBuf>,
        status: String,
    ) {
        self.notification = Some(status.clone());
        self.html_preview.last_receipt = Some(PreviewReceipt {
            document_key: key,
            revision,
            artifact,
            status,
        });
    }

    fn finish_html_preview_job(&mut self, result: JobResult) {
        let JobResult {
            document_key,
            revision,
            outcome,
        } = result;
        let snapshot = label(document_key, revision);
        let html = match outcome {
            Ok(html) => html,
            Err(err) => {
                self.record_preview(document_key, revision, None, err.to_string());
                return;
            }
        };
        // Recheck launch permission at dispatch (R935-HTML-05).
        if self.link_trust == editxr_core::WorkspaceTrust::Restricted {
            self.record_preview(
                document_key,
                revision,
                None,
                "Preview blocked: restricted trust".into(),
            );
            return;
        }
        let target = match self
            .html_preview
            .store
            .publish(revision.get(), html.as_bytes())
        {
            Ok(target) => target,
            Err(err) => {
                self.record_preview(document_key, revision, None, err.to_string());
                return;
            }
        };
        #[cfg(test)]
        if let Some(hook) = &self.html_preview.before_dispatch {
            hook(target.path());
        }
        let program = self.html_preview.opener_program();
        let started = self
            .html_preview
            .store
            .verify(&target)
            .map_err(|err: PreviewStoreError| err.to_string())
            .and_then(|()| {
                Pending::start_preview(&target, self.link_trust, program).map_err(str::to_string)
            });
        match started {
            Ok(pending) => {
                let path = target.path().to_path_buf();
                self.html_preview.launch = Some(PendingLaunch {
                    pending,
                    target,
                    document_key,
                    revision,
                });
                self.record_preview(
                    document_key,
                    revision,
                    Some(path),
                    format!("Preview: opening {snapshot}..."),
                );
            }
            Err(message) => {
                // Remove only this job's unpublished owned artifact.
                let _ = self.html_preview.store.discard(&target);
                self.record_preview(document_key, revision, None, message);
            }
        }
    }

    fn poll_preview_launch(&mut self) {
        let Some(launch) = self.html_preview.launch.as_ref() else {
            return;
        };
        let Some(result) = launch.pending.poll() else {
            return;
        };
        let Some(launch) = self.html_preview.launch.take() else {
            return;
        };
        let snapshot = label(launch.document_key, launch.revision);
        match result {
            Ok(()) => {
                // Launch status only: a clean opener exit does not prove the handler rendered.
                let path = launch.target.path().to_path_buf();
                self.record_preview(
                    launch.document_key,
                    launch.revision,
                    Some(path),
                    format!("Preview launch handed off for {snapshot} (rendering not verified)"),
                );
            }
            Err(message) => {
                let _ = self.html_preview.store.discard(&launch.target);
                self.record_preview(
                    launch.document_key,
                    launch.revision,
                    None,
                    message.to_string(),
                );
            }
        }
    }
}
