//! Opt-in Generate orchestration (#471, ADR-039). Effects return to the
//! UI between preparation, generation, publication and the semantic edit.
use super::image_consent::{ConsentOutcome, ImageConsentDialog};
use super::{truncate_with_ellipsis, EditorApp, SourceTarget};
use editxr_document::{
    Affinity, Anchor, AnchorId, AnchorRef, EditOp, LogicalPosition, MutationOrigin, Transaction,
    TransactionId, TransactionMetadata,
};

use editxr_imagegen::provider::{GeneratedImage, MAX_PROMPT_CHARS};
use editxr_imagegen::worker::{
    EditorImageResult, EditorImageTicket, EditorImageWorker, PreparedImageRequest, StubCredential,
    EDITOR_STUB_HOST,
};
use editxr_imagegen::InsertionTicket;
use editxr_imagegen::{
    CancelFlag, ConsentNotice, ConsentTerms, LiveDocumentState, PermitBinding, PermitOptions,
};
use std::path::{Path, PathBuf};

const PROMPT_LIMIT_NOTICE: &str = "Generate Image prompt is at maximum length (4000 characters)";

#[derive(Clone)]
struct Capture {
    target: SourceTarget,
    binding: PermitBinding,
    directory: PathBuf,
    attempts_remaining: u32,
    source_note: Option<String>,
}

enum Stage {
    Prepare,
    Generate,
    Publish {
        insertion: Option<InsertionTicket>,
        cancelled: bool,
    },
}

struct Flight {
    ticket: EditorImageTicket,
    cancel: CancelFlag,
    capture: Capture,
    stage: Stage,
}

enum Phase {
    Idle,
    Prompt(String),
    Consent {
        dialog: ImageConsentDialog,
        capture: Capture,
    },
    Flight(Flight),
    Fallback {
        dialog: ImageConsentDialog,
        capture: Capture,
        authorized: PreparedImageRequest,
        cancel: CancelFlag,
    },
    Disposition {
        image: GeneratedImage,
        capture: Capture,
        armed: bool,
    },
}

pub(super) struct ImageGeneration {
    phase: Phase,
    /// Optional byte offset of the prompt caret while in `Phase::Prompt`; `None` means end.
    prompt_caret: Option<usize>,
    worker: EditorImageWorker,
    presented: bool,
}

impl Default for ImageGeneration {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            prompt_caret: None,
            worker: configured_worker(
                crate::config_loader::take_last_open_image_provider(),
                std::env::var_os(FIXTURE_ENV).as_deref(),
            ),
            presented: false,
        }
    }
}

/// Names one local PNG/JPEG/WebP file for the offline fixture provider (F-059).
/// Only the default stub selection honors it; a Gemini selection never does.
const FIXTURE_ENV: &str = "EDITXR_IMAGE_FIXTURE";

/// What the status line says when no provider is configured and no fixture is set.
const GENERATION_DISABLED_NOTICE: &str = "live generation is disabled";
/// What the status line says when the live provider has no key in the keychain or
/// in `EDITXR_IMAGE_API_KEY`. It names both places and never a key value.
const NO_KEY_NOTICE: &str =
    "No key in OS keychain or EDITXR_IMAGE_API_KEY; run: editxr image-key set";
/// The start of the status label the command palette leaves behind.
const PALETTE_NOTICE_PREFIX: &str = "Command Palette";

/// The startup worker: the configured provider, except that the default stub
/// becomes the offline fixture when `fixture` names a readable, valid image.
/// An unreadable or invalid file keeps the disabled stub (fail closed).
fn configured_worker(
    selection: editxr_imagegen::ProviderSelection,
    fixture: Option<&std::ffi::OsStr>,
) -> EditorImageWorker {
    use std::io::Read;
    let worker = EditorImageWorker::configured(selection);
    if selection != editxr_imagegen::ProviderSelection::Stub {
        return worker;
    }
    let Some(path) = fixture else {
        return worker;
    };
    let cap = editxr_imagegen::provider::MAX_IMAGE_BYTES as u64 + 1;
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path).and_then(|file| file.take(cap).read_to_end(&mut bytes));
    match read {
        Ok(_) => EditorImageWorker::offline_fixture(bytes).unwrap_or(worker),
        Err(_) => worker,
    }
}

/// Clamps `caret` to a valid extended grapheme cluster boundary within `prompt`.
fn prompt_caret_boundary(prompt: &str, caret: Option<usize>) -> usize {
    let Some(pos) = caret else {
        return prompt.len();
    };
    if pos >= prompt.len() {
        return prompt.len();
    }
    let mut boundary = 0usize;
    while boundary < pos {
        let next = editxr_core::markdown_projection::next_cluster_boundary(prompt, boundary);
        if next <= boundary || next > pos {
            break;
        }
        boundary = next;
    }
    boundary
}

/// Test seam: a worker that is not the disabled default stub, with the stub's own
/// terms, so a test that only needs the prompt or consent to open still can.
/// (GEA1-01: the default stub refuses at the command, before any prompt.)
#[cfg(test)]
pub(super) fn enable_generation_for_test(app: &mut EditorApp) {
    app.image_generation
        .set_worker_for_test(EditorImageWorker::recording_stub(
            std::sync::Arc::new(editxr_imagegen::seam::StubProvider::default()),
            std::sync::Arc::new(|| Ok(editxr_imagegen::worker::StubCredential::Ready)),
        ));
}

impl ImageGeneration {
    #[cfg(test)]
    pub(super) fn set_worker_for_test(&mut self, worker: EditorImageWorker) {
        self.worker = worker;
    }
    pub(super) fn modal(&self) -> bool {
        matches!(
            self.phase,
            Phase::Prompt(_)
                | Phase::Consent { .. }
                | Phase::Fallback { .. }
                | Phase::Disposition { .. }
        )
    }
    pub(super) fn pending(&self) -> bool {
        matches!(self.phase, Phase::Flight(_))
    }
    pub(super) fn invalidate_presentation(&mut self) {
        self.presented = false;
    }
    pub(super) fn suspend_unpresented(&mut self) {
        if !self.presented {
            match &mut self.phase {
                Phase::Consent { dialog, .. } | Phase::Fallback { dialog, .. } => {
                    dialog.pause_input();
                }
                Phase::Disposition { armed, .. } => *armed = false,
                _ => {}
            }
        }
    }
    pub(super) fn arm(&mut self) {
        if !self.presented {
            return;
        }
        match &mut self.phase {
            Phase::Consent { dialog, .. } | Phase::Fallback { dialog, .. } => dialog.accept_input(),
            Phase::Disposition { armed, .. } => *armed = true,
            _ => {}
        }
    }
    pub(super) fn lines(&self, width: usize) -> Option<Vec<String>> {
        let lines = match &self.phase {
            Phase::Prompt(prompt) => vec![
                format!("Generate image ({})", self.worker.terms().1),
                editxr_imagegen::display_safe(prompt),
                "Enter: preview   Esc: cancel   Limit: 4000 characters".into(),
            ],
            Phase::Consent { dialog, capture }
            | Phase::Fallback {
                dialog, capture, ..
            } if capture.binding.provider_host != EDITOR_STUB_HOST => live_consent_lines(
                capture,
                dialog,
                matches!(self.phase, Phase::Fallback { .. }),
                width,
            )
            .unwrap_or_else(|| vec!["Enlarge terminal to review image terms; Esc cancels".into()]),
            Phase::Consent { dialog, .. } | Phase::Fallback { dialog, .. } => dialog.lines(width),
            Phase::Disposition { capture, .. } => vec![
                "Target changed; no asset was written".into(),
                format!(
                    "Save asset only to {}?",
                    editxr_imagegen::display_safe(&capture.directory.to_string_lossy())
                ),
                "s: confirm directory and save only   Esc: discard".into(),
            ],
            _ => return None,
        };
        Some(
            lines
                .into_iter()
                .map(|line| {
                    editxr_core::markdown_projection::prefix_within_columns(
                        &truncate_with_ellipsis(&line, width),
                        width,
                    )
                    .to_owned()
                })
                .collect(),
        )
    }
}

fn notice(capture: &Capture, fallback: bool) -> ConsentNotice {
    let terms = if fallback {
        capture.source_note.as_deref().unwrap_or(
            "Fake credential fallback. Proceed only after reviewing these terms; Esc cancels.",
        )
    } else {
        &capture.binding.cost_terms
    };
    let details = format!(
        "{} Options: 16:9, 1K. Alt: Generated image. Directory: {}. Attempts remaining: {}",
        terms,
        editxr_imagegen::display_safe(&capture.directory.to_string_lossy()),
        capture.attempts_remaining,
    );
    ConsentNotice {
        host: capture.binding.provider_host.clone(),
        model: capture.binding.model.clone(),
        prompt: capture.binding.prompt.clone(),
        token: ConsentTerms::new(
            &capture.binding.provider_host,
            &capture.binding.model,
            &details,
        )
        .token(),
        cost_note: details,
    }
}

/// Cuts `text` into rows of at most `width` columns, at a space where there is
/// one in the row (GEA1-04: a wall of text broken mid-word reads as noise) and
/// anywhere only for a word wider than the row. Lossless: the rows, joined,
/// are exactly `text`, so no term is dropped or altered. `None` when a single
/// character is wider than `width`, which the caller refuses as too narrow.
fn wrap_at_words(text: &str, width: usize) -> Option<Vec<String>> {
    let mut rows = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        let fits = editxr_core::markdown_projection::prefix_within_columns(remaining, width);
        if fits.is_empty() {
            return None;
        }
        let row = if fits.len() == remaining.len() {
            fits
        } else {
            // Keep the space on the row it ends, so joining the rows restores the text.
            fits.rfind(' ').map_or(fits, |at| &fits[..=at])
        };
        rows.push(row.to_owned());
        remaining = &remaining[row.len()..];
    }
    Some(rows)
}

/// Live consent must display every term, including lossless control escaping.
/// The caller refuses confirmation when these complete rows do not fit.
fn live_consent_lines(
    capture: &Capture,
    dialog: &ImageConsentDialog,
    fallback: bool,
    width: usize,
) -> Option<Vec<String>> {
    if width < 32 {
        return None;
    }
    let preview = notice(capture, fallback);
    let mut lines = Vec::new();
    for text in [
        "Review full terms; enlarge terminal if clipped".to_owned(),
        format!("Provider: Gemini direct / {}", preview.host),
        format!("Model: {}", preview.model),
        preview.cost_note,
        format!("Prompt: {}", editxr_imagegen::display_safe(&preview.prompt)),
    ] {
        lines.extend(wrap_at_words(&text, width)?);
    }
    // Reuse the existing focus state and input contract, showing its controls.
    let controls = dialog.lines(width);
    lines.extend(
        controls
            .into_iter()
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .into_iter()
            .rev(),
    );
    Some(lines)
}

impl EditorApp {
    /// Mirrors the higher-priority branches in `render_overlays`.
    fn image_generation_at_front(&self) -> bool {
        matches!(self.exit_phase, super::ExitPhase::Editing)
            && self.editor_state.recovery_modal.is_none()
            && self.recovery_diagnostic.is_none()
            && self.editor_state.conflict_modal.is_none()
            && self.save_as_destination.is_none()
            && self.find_query.is_none()
            && self.doctor_report.is_none()
            && self.proposal_review.is_none()
            && self.audit_report.is_none()
    }

    /// Called only after a normal frame is admitted and painted (or unchanged).
    /// Emergency notices and zero geometry do not establish presentation.
    pub(super) fn mark_image_generation_presented(&mut self) {
        let complete_live_preview = match &self.image_generation.phase {
            Phase::Consent { dialog, capture }
            | Phase::Fallback {
                dialog, capture, ..
            } if capture.binding.provider_host != EDITOR_STUB_HOST => live_consent_lines(
                capture,
                dialog,
                matches!(self.image_generation.phase, Phase::Fallback { .. }),
                usize::from(self.viewport.0.saturating_sub(4)),
            )
            .is_some_and(|lines| lines.len() <= usize::from(self.viewport.1.saturating_sub(2))),
            _ => true,
        };
        self.image_generation.presented = self.image_generation.modal()
            && self.image_generation_at_front()
            && complete_live_preview;
        if !self.image_generation.presented {
            self.image_generation.suspend_unpresented();
        }
    }

    pub(super) fn start_image_generation(&mut self) {
        if !matches!(self.image_generation.phase, Phase::Idle)
            || self.image_generation.worker.occupied()
        {
            self.notification = Some("Image operation busy; resolve or cancel it first".into());
        } else if self.readonly {
            self.notification = Some("Cannot edit: document is read-only".into());
        } else if self.image_generation.worker.live_disabled() {
            // GEA1-01: say so now, before a prompt is typed and a consent walked.
            self.notification = Some(GENERATION_DISABLED_NOTICE.into());
        } else if self.image_generation.worker.live_key_absent() {
            // GEA1-02: a prompt and a consent for a request that cannot be sent.
            self.notification = Some(NO_KEY_NOTICE.into());
        } else {
            // GEA1-04: the palette's label would otherwise stay on the status
            // line under the prompt and the consent it opened.
            if self
                .notification
                .as_deref()
                .is_some_and(|text| text.starts_with(PALETTE_NOTICE_PREFIX))
            {
                self.notification = None;
            }
            self.image_generation.phase = Phase::Prompt(String::new());
            self.image_generation.prompt_caret = None;
        }
    }

    fn generation_capture(&self, prompt: &str) -> Option<Capture> {
        if self.readonly || self.editor_state.path_detached {
            return None;
        }
        let target = self.source_target()?;
        let path = self.editor_state.path_key.as_ref()?.canonical_path.clone();
        let request = editxr_imagegen::provider::ImageRequest::new(prompt).ok()?;
        let (host, model, terms) = self.image_generation.worker.terms();
        let directory = if host == EDITOR_STUB_HOST {
            path.parent()?.to_path_buf()
        } else {
            path.parent()?.join("assets")
        };
        let binding = PermitBinding {
            provider_host: host.into(),
            model: model.into(),
            prompt: request.prompt().into(),
            options: PermitOptions {
                aspect: "16:9".into(),
                size: "1K".into(),
            },
            cost_terms: terms.into(),
            document_id: target.document_key.open_generation,
            revision: self.editor_state.document.revision().get(),
            anchor: u64::try_from(self.current_byte_offset()).ok()?,
            operation_id: 0,
        };
        Some(Capture {
            target,
            binding,
            directory,
            attempts_remaining: self.image_generation.worker.attempts_remaining(),
            source_note: None,
        })
    }

    fn generation_live(&self, capture: &Capture) -> Option<LiveDocumentState> {
        let target = self.source_target()?;
        if self.readonly
            || !matches!(self.exit_phase, super::ExitPhase::Editing)
            || self.editor_state.path_detached
            || self.editor_state.conflict_modal.is_some()
            || target != capture.target
            || self.editor_state.document.revision().get() != capture.binding.revision
            || usize::try_from(capture.binding.anchor).ok()?
                > self.editor_state.document.rope().len_bytes()
        {
            return None;
        }
        Some(LiveDocumentState::new(
            target.document_key.open_generation,
            self.editor_state.document.revision().get(),
            capture.binding.anchor,
        ))
    }

    fn flush_generation_input(&mut self) {
        self.flush_input_before_read = true;
        self.consent_flush_passes = 0;
        self.consent_flush_overflowed = false;
    }

    /// Returns false during work so normal editing remains responsive; Esc
    /// invalidates pre-publication work but retains a publication receipt.
    pub(super) fn try_image_generation_key(&mut self, key: &str) -> bool {
        if !self.image_generation_at_front() {
            return false;
        }
        if self.image_generation.pending() && self.modal_owns_input() {
            return false;
        }
        let phase = std::mem::replace(&mut self.image_generation.phase, Phase::Idle);
        match phase {
            Phase::Idle => false,
            Phase::Prompt(prompt) => {
                self.generation_prompt_key(prompt, key);
                true
            }
            Phase::Consent { dialog, capture } => {
                self.generation_consent_key(dialog, capture, key);
                true
            }
            Phase::Fallback {
                dialog,
                capture,
                authorized,
                cancel,
            } => {
                self.generation_fallback_key(dialog, capture, authorized, cancel, key);
                true
            }
            Phase::Disposition {
                image,
                capture,
                armed,
            } => {
                if matches!(key, "esc" | "ctrl+g" | "ctrl+c" | "ctrl+[") {
                    return true;
                }
                if key == "s" && armed {
                    self.publish_image(capture, image, None, CancelFlag::default());
                } else {
                    self.image_generation.phase = Phase::Disposition {
                        image,
                        capture,
                        armed,
                    };
                }
                true
            }
            Phase::Flight(mut flight) => {
                if matches!(key, "esc" | "ctrl+[") {
                    flight.cancel.cancel();
                    if let Stage::Publish { cancelled, .. } = &mut flight.stage {
                        *cancelled = true;
                        self.notification =
                            Some("Asset publication may have begun; waiting for its path".into());
                        self.image_generation.phase = Phase::Flight(flight);
                    } else {
                        flight.ticket.cancel();
                        self.notification = Some(
                            "Image cancelled; a blocked helper keeps its slot until it returns"
                                .into(),
                        );
                    }
                    return true;
                }
                self.image_generation.phase = Phase::Flight(flight);
                false
            }
        }
    }

    fn generation_consent_key(
        &mut self,
        mut dialog: ImageConsentDialog,
        capture: Capture,
        key: &str,
    ) {
        if key == "esc" {
            return;
        }
        match dialog.handle_key(key) {
            ConsentOutcome::Denied => {}
            ConsentOutcome::Pending => {
                self.image_generation.phase = Phase::Consent { dialog, capture }
            }
            ConsentOutcome::Granted(token) => {
                if token != notice(&capture, false).token {
                    return;
                }
                let Some(live) = self.generation_live(&capture) else {
                    self.notification = Some("Image consent expired; target changed".into());
                    return;
                };
                let cancel = CancelFlag::default();
                match self.image_generation.worker.confirmed(
                    capture.binding.clone(),
                    live,
                    cancel.clone(),
                ) {
                    Ok(ticket) => {
                        self.notification = Some("Preparing image request; Esc cancels".into());
                        self.image_generation.phase = Phase::Flight(Flight {
                            ticket,
                            cancel,
                            capture,
                            stage: Stage::Prepare,
                        });
                    }
                    Err(error) => self.notification = Some(error.to_string()),
                }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn generation_prompt_key(&mut self, mut prompt: String, key: &str) {
        let below_limit = prompt.chars().count() < MAX_PROMPT_CHARS;
        match key {
            "esc" | "ctrl+g" | "ctrl+c" | "ctrl+[" => {
                self.image_generation.prompt_caret = None;
                return;
            }
            "enter" => {
                if let Some(capture) = self.generation_capture(&prompt) {
                    let dialog = ImageConsentDialog::open(notice(&capture, false));
                    self.image_generation.phase = Phase::Consent { dialog, capture };
                    self.image_generation.prompt_caret = None;
                    self.flush_generation_input();
                } else {
                    self.notification = Some(
                        "Enter a prompt for a writable, named document (maximum 4000 characters)"
                            .into(),
                    );
                    self.image_generation.phase = Phase::Prompt(prompt);
                }
                return;
            }
            "ctrl+u" | "ctrl+a" => {
                prompt.clear();
                self.image_generation.prompt_caret = None;
            }
            "ctrl+k" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                if caret < prompt.len() {
                    prompt.truncate(caret);
                }
                self.image_generation.prompt_caret = None;
            }
            "left" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                let prev = editxr_core::markdown_projection::prev_cluster_boundary(&prompt, caret);
                self.image_generation.prompt_caret = (prev < prompt.len()).then_some(prev);
            }
            "right" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                let next = editxr_core::markdown_projection::next_cluster_boundary(&prompt, caret);
                self.image_generation.prompt_caret = (next < prompt.len()).then_some(next);
            }
            "home" | "ctrl+home" => {
                self.image_generation.prompt_caret = (!prompt.is_empty()).then_some(0);
            }
            "end" | "ctrl+end" => {
                self.image_generation.prompt_caret = None;
            }
            "ctrl+w" | "alt+backspace" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                let trimmed = prompt[..caret].trim_end_matches(char::is_whitespace);
                let keep = trimmed.rfind(char::is_whitespace).map_or(0, |i| {
                    i + trimmed[i..].chars().next().map_or(0, char::len_utf8)
                });
                prompt.drain(keep..caret);
                self.image_generation.prompt_caret = (keep < prompt.len()).then_some(keep);
            }
            "backspace" | "ctrl+h" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                if caret > 0 {
                    let prev =
                        editxr_core::markdown_projection::prev_cluster_boundary(&prompt, caret);
                    prompt.drain(prev..caret);
                    self.image_generation.prompt_caret = (prev < prompt.len()).then_some(prev);
                }
            }
            "delete" => {
                let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                if caret < prompt.len() {
                    let next =
                        editxr_core::markdown_projection::next_cluster_boundary(&prompt, caret);
                    prompt.drain(caret..next);
                }
                self.image_generation.prompt_caret = (caret < prompt.len()).then_some(caret);
            }
            "space" => {
                if below_limit {
                    let caret = prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                    prompt.insert(caret, ' ');
                    let next = caret + 1;
                    self.image_generation.prompt_caret = (next < prompt.len()).then_some(next);
                } else {
                    self.notification = Some(PROMPT_LIMIT_NOTICE.into());
                }
            }
            _ if key.chars().count() == 1 => {
                if let Some(c) = key.chars().next().filter(|c| !c.is_control()) {
                    if below_limit {
                        let caret =
                            prompt_caret_boundary(&prompt, self.image_generation.prompt_caret);
                        prompt.insert(caret, c);
                        let next = caret + c.len_utf8();
                        self.image_generation.prompt_caret = (next < prompt.len()).then_some(next);
                    } else {
                        self.notification = Some(PROMPT_LIMIT_NOTICE.into());
                    }
                }
            }
            _ => {}
        }
        if (below_limit || prompt.chars().count() < MAX_PROMPT_CHARS)
            && self.notification.as_deref() == Some(PROMPT_LIMIT_NOTICE)
        {
            self.notification = None;
        }
        self.image_generation.phase = Phase::Prompt(prompt);
    }

    fn generation_fallback_key(
        &mut self,
        mut dialog: ImageConsentDialog,
        capture: Capture,
        authorized: PreparedImageRequest,
        cancel: CancelFlag,
        key: &str,
    ) {
        if key == "esc" {
            cancel.cancel();
            return;
        }
        match dialog.handle_key(key) {
            ConsentOutcome::Pending => {
                self.image_generation.phase = Phase::Fallback {
                    dialog,
                    capture,
                    authorized,
                    cancel,
                }
            }
            ConsentOutcome::Denied => cancel.cancel(),
            ConsentOutcome::Granted(token) => {
                if token == notice(&capture, true).token && self.generation_live(&capture).is_some()
                {
                    self.dispatch_image(capture, authorized, cancel);
                } else {
                    cancel.cancel();
                    self.notification = Some("Image consent expired; target changed".into());
                }
            }
        }
    }

    fn dispatch_image(
        &mut self,
        capture: Capture,
        authorized: PreparedImageRequest,
        cancel: CancelFlag,
    ) {
        match self
            .image_generation
            .worker
            .generate(authorized, cancel.clone())
        {
            Ok(ticket) => {
                self.notification = Some("Generating image; Esc cancels".into());
                self.image_generation.phase = Phase::Flight(Flight {
                    ticket,
                    capture,
                    cancel,
                    stage: Stage::Generate,
                });
            }
            Err(error) => self.notification = Some(error.to_string()),
        }
    }

    fn publish_image(
        &mut self,
        capture: Capture,
        image: GeneratedImage,
        insertion: Option<InsertionTicket>,
        cancel: CancelFlag,
    ) {
        match self
            .image_generation
            .worker
            .publish(image, capture.directory.clone(), cancel.clone())
        {
            Ok(ticket) => {
                self.image_generation.phase = Phase::Flight(Flight {
                    ticket,
                    capture,
                    cancel,
                    stage: Stage::Publish {
                        insertion,
                        cancelled: false,
                    },
                });
            }
            Err(error) => self.notification = Some(error.to_string()),
        }
    }

    pub(super) fn poll_image_generation(&mut self) {
        let phase = std::mem::replace(&mut self.image_generation.phase, Phase::Idle);
        let Phase::Flight(mut flight) = phase else {
            self.image_generation.phase = phase;
            return;
        };
        let result = match flight.ticket.poll() {
            Ok(Some(result)) => result,
            Ok(None) => {
                self.image_generation.phase = Phase::Flight(flight);
                return;
            }
            Err(editxr_imagegen::LookupError::CredentialLookupStalled) => {
                self.notification = Some("Image operation stalled; Esc cancels. Dismiss any blocked OS dialog; its slot stays occupied".into());
                self.image_generation.phase = Phase::Flight(flight);
                return;
            }
            Err(_) => {
                self.notification = Some("Image operation stopped".into());
                return;
            }
        };
        let mut capture = flight.capture;
        match result {
            Err(error) => self.notification = Some(error.to_string()),
            Ok(EditorImageResult::Prepared(authorized, status)) => {
                if self.generation_live(&capture).is_none() {
                    self.notification =
                        Some("Image target changed before dispatch; nothing sent".into());
                    return;
                }
                if let StubCredential::Source(source) = status {
                    capture.source_note = Some(format!(
                        "{}. {}. Proceed sends one request; Esc cancels without sending.",
                        editxr_imagegen::KeyStatus::Configured(source),
                        capture.binding.cost_terms
                    ));
                }
                if status == StubCredential::Ready {
                    self.dispatch_image(capture, authorized, flight.cancel);
                } else {
                    let dialog = ImageConsentDialog::open(notice(&capture, true));
                    self.image_generation.phase = Phase::Fallback {
                        dialog,
                        capture,
                        authorized,
                        cancel: flight.cancel,
                    };
                    self.flush_generation_input();
                }
            }
            Ok(EditorImageResult::Generated(authorized, image)) => {
                if let Some(live) = self.generation_live(&capture) {
                    if let Ok(insertion) = authorized.into_insertion(&live) {
                        self.publish_image(capture, image, Some(insertion), flight.cancel);
                        return;
                    }
                }
                self.image_generation.phase = Phase::Disposition {
                    image,
                    capture,
                    armed: false,
                };
                self.flush_generation_input();
            }
            Ok(EditorImageResult::Saved(path)) => {
                let may_insert = matches!(
                    flight.stage,
                    Stage::Publish {
                        insertion: Some(_),
                        cancelled: false
                    }
                );
                if may_insert
                    && self.generation_live(&capture).is_some()
                    && self.insert_generated_reference(&capture, &path)
                {
                    self.notification =
                        Some("Generated image reference inserted; Undo keeps the asset".into());
                } else {
                    self.notification = Some(format!(
                        "Asset saved without insertion: {}",
                        editxr_imagegen::display_safe(&path.to_string_lossy())
                    ));
                }
            }
        }
    }

    fn insert_generated_reference(&mut self, capture: &Capture, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&capture.directory) else {
            return false;
        };
        let relative = if capture.binding.provider_host == EDITOR_STUB_HOST {
            relative.to_path_buf()
        } else {
            Path::new("assets").join(relative)
        };
        let Ok(reference) = editxr_imagegen::image_reference("Generated image", &relative) else {
            return false;
        };
        let Ok(offset) = usize::try_from(capture.binding.anchor) else {
            return false;
        };
        let rope = self.editor_state.document.rope();
        if offset > rope.len_bytes() || !rope.is_char_boundary(offset) {
            return false;
        }
        let previous_newline = offset == 0
            || matches!(
                rope.slice_to_string(offset - 1..offset).as_deref(),
                Ok("\n")
            );
        let next_newline = offset == rope.len_bytes()
            || matches!(
                rope.slice_to_string(offset..offset + 1).as_deref(),
                Ok("\n" | "\r")
            );
        let mut text = String::new();
        if !previous_newline {
            text.push('\n');
        }
        text.push_str(&reference);
        if !next_newline {
            text.push('\n');
        }
        let id = AnchorId("generated-image".into());
        let revision = self.editor_state.document.revision();
        let anchors = vec![Anchor {
            id: id.clone(),
            affinity: Affinity::Before,
            position: LogicalPosition::ByteOffset(offset),
        }];
        let tx = Transaction {
            id: TransactionId(format!("image-{}", revision.get())),
            origin: MutationOrigin::HumanCommand,
            base_revision: revision,
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id: id,
                    affinity: Affinity::After,
                },
                text,
            }],
            metadata: TransactionMetadata::default(),
        };
        let committed = self.commit_semantic_edit(tx, anchors);
        self.clamp_cursor();
        committed
    }
}

#[cfg(test)]
mod tests {
    use super::super::{HistoryIntent, ACTIVE_POLL};
    use super::*;

    fn fixture_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("editxr-fixture-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("image.bin");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn tiny_png() -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        v.extend_from_slice(&8u32.to_be_bytes());
        v.extend_from_slice(&8u32.to_be_bytes());
        v.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        v
    }

    #[test]
    fn fixture_env_selects_the_offline_fixture_only_for_a_valid_image_on_the_stub() {
        use editxr_imagegen::worker::{EDITOR_FIXTURE_MODEL, EDITOR_STUB_MODEL};
        let good = fixture_file("good", &tiny_png());
        let junk = fixture_file("junk", b"not an image");
        let model = |selection, fixture: Option<&std::path::Path>| {
            configured_worker(selection, fixture.map(std::path::Path::as_os_str))
                .terms()
                .1
        };
        let stub = editxr_imagegen::ProviderSelection::Stub;
        assert_eq!(model(stub, None), EDITOR_STUB_MODEL);
        assert_eq!(model(stub, Some(&good)), EDITOR_FIXTURE_MODEL);
        assert_eq!(model(stub, Some(&junk)), EDITOR_STUB_MODEL);
        assert_eq!(
            model(
                stub,
                Some(std::path::Path::new("/nonexistent/editxr-fixture.png"))
            ),
            EDITOR_STUB_MODEL
        );
        let live = editxr_imagegen::ProviderSelection::Gemini;
        assert_ne!(model(live, Some(&good)), EDITOR_FIXTURE_MODEL);
        for path in [good, junk] {
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }
    use editxr_imagegen::{ImageError, ImageProvider};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    struct Recording {
        calls: Arc<AtomicUsize>,
        entered: Option<mpsc::Sender<()>>,
        release: Mutex<Option<mpsc::Receiver<()>>>,
    }
    impl ImageProvider for Recording {
        fn generate(
            &self,
            _: &editxr_imagegen::ImageRequest,
            _: &CancelFlag,
        ) -> Result<GeneratedImage, ImageError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(entered) = &self.entered {
                entered.send(()).unwrap();
            }
            if let Some(release) = self.release.lock().unwrap().take() {
                release.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            bytes.extend_from_slice(&1_u32.to_be_bytes());
            bytes.extend_from_slice(&1_u32.to_be_bytes());
            let info = editxr_imagegen::image_check::inspect(&bytes).unwrap();
            Ok(GeneratedImage {
                bytes,
                info,
                model_version: None,
            })
        }
    }

    fn setup(
        fallback: bool,
    ) -> (
        EditorApp,
        crate::testutil::ScratchDir,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let (mut app, dir) = super::super::tests::create_test_app("original\n");
        let calls = Arc::new(AtomicUsize::new(0));
        let lookups = Arc::new(AtomicUsize::new(0));
        let count = lookups.clone();
        app.image_generation.worker = EditorImageWorker::recording_stub(
            Arc::new(Recording {
                calls: calls.clone(),
                entered: None,
                release: Mutex::new(None),
            }),
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(if fallback {
                    StubCredential::Fallback
                } else {
                    StubCredential::Ready
                })
            }),
        );
        (app, dir, calls, lookups)
    }
    pub(super) fn source(app: &EditorApp) -> String {
        String::from_utf8(app.editor_state.document.rope().to_bytes()).unwrap()
    }
    pub(super) fn open(app: &mut EditorApp) {
        app.open_command_palette();
        app.command_palette.set_query("Generate image");
        app.route_key("enter");
        assert!(
            matches!(app.image_generation.phase, Phase::Prompt(_)),
            "palette must open prompt"
        );
        for key in ["a", "space", "c", "a", "t", "enter"] {
            app.route_key(key);
        }
        assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    }
    pub(super) fn arm(app: &mut EditorApp) {
        let mut screen = super::super::Screen::default();
        super::super::paint_admitted_frame(app, &mut screen, (80, 24), true, &mut |_| Ok(()))
            .unwrap();
        app.image_generation.arm();
    }
    pub(super) fn confirm(app: &mut EditorApp) {
        arm(app);
        app.route_key("tab");
        app.route_key("enter");
    }
    pub(super) fn until(app: &mut EditorApp, done: impl Fn(&EditorApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done(app) {
            assert!(
                Instant::now() < deadline,
                "image state did not settle: {:?}",
                app.notification
            );
            app.poll_image_generation();
            std::thread::yield_now();
        }
    }
    fn block_provider(
        app: &mut EditorApp,
        calls: Arc<AtomicUsize>,
    ) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        app.image_generation.worker = EditorImageWorker::recording_stub(
            Arc::new(Recording {
                calls,
                entered: Some(entered),
                release: Mutex::new(Some(wait)),
            }),
            Arc::new(|| Ok(StubCredential::Ready)),
        );
        (ready, release)
    }

    // traceability: untraced - R805-471-01/02 palette and consent orchestration; protected manifest mapping is separate.
    #[test]
    fn generate_requires_fresh_consent_and_esc_never_calls_adapters() {
        let (mut app, _dir, calls, lookups) = setup(false);
        open(&mut app);
        app.route_key("tab");
        app.route_key("enter"); // buffered keys must not grant
        assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        app.handle_paste("document must not receive this");
        assert_eq!(source(&app), "original\n");
        app.route_key("esc");
        assert!(!app.image_generation.modal());
        assert_eq!(source(&app), "original\n");
        open(&mut app);
        arm(&mut app);
        app.route_key("enter"); // default Deny
        assert!(matches!(app.image_generation.phase, Phase::Idle));
        open(&mut app);
        app.insert_char('x');
        confirm(&mut app); // stale consent
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(source(&app), "xoriginal\n");
    }

    // traceability: untraced - R805-471-03 recording-stub completion through the editor and one semantic undo/redo.
    #[test]
    fn generate_confirmed_stub_inserts_one_safe_reference_with_undo_redo() {
        let (mut app, dir, calls, lookups) = setup(false);
        open(&mut app);
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let changed = source(&app);
        assert_eq!(changed.matches("![Generated image]").count(), 1);
        assert!(
            changed.starts_with("![Generated image](./image-"),
            "{changed:?} / {:?}",
            app.notification
        );
        assert!(changed.ends_with("original\n"));
        let assets: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|e| e == "png"))
            .collect();
        assert_eq!(assets.len(), 1);
        app.apply_history(HistoryIntent::Undo);
        assert_eq!(source(&app), "original\n");
        assert!(assets[0].path().exists(), "Undo retains published asset");
        app.apply_history(HistoryIntent::Redo);
        assert_eq!(source(&app), changed);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // traceability: untraced - R805-471-02/03 stale completion holds bounded bytes without publication, then explicitly saves only.
    #[test]
    fn generate_stale_completion_requires_explicit_asset_disposition() {
        let (mut app, dir, calls, _) = setup(false);
        let (entered, release) = block_provider(&mut app, calls.clone());
        open(&mut app);
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(
                &a.image_generation.phase,
                Phase::Flight(Flight {
                    stage: Stage::Generate,
                    ..
                })
            )
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        app.route_key("x");
        release.send(()).unwrap();
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Disposition { .. })
        });
        let entries = || {
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|e| e == "png"))
                .count()
        };
        assert_eq!(entries(), 0, "no stale automatic publication");
        app.start_image_generation();
        assert!(matches!(
            app.image_generation.phase,
            Phase::Disposition { .. }
        ));
        app.route_key("s");
        assert_eq!(entries(), 0, "buffered save is not authorization");
        arm(&mut app);
        app.route_key("s");
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(entries(), 1);
        assert_eq!(source(&app), "xoriginal\n");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(app
            .notification
            .as_ref()
            .unwrap()
            .starts_with("Asset saved without insertion:"));
    }

    // traceability: untraced - R805-471-02 blocked recording provider cancellation retains the occupied slot and drops late output.
    #[test]
    fn generate_cancel_remains_responsive_and_rejects_late_completion() {
        let (mut app, dir, calls, _) = setup(false);
        let (entered, release) = block_provider(&mut app, calls.clone());
        open(&mut app);
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(
                &a.image_generation.phase,
                Phase::Flight(Flight {
                    stage: Stage::Generate,
                    ..
                })
            )
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(app.poll_budget(), ACTIVE_POLL);
        app.route_key("esc");
        app.route_key("z");
        app.start_image_generation();
        assert!(matches!(app.image_generation.phase, Phase::Idle));
        assert_eq!(source(&app), "zoriginal\n");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.send(()).unwrap();
        until(&mut app, |a| !a.image_generation.worker.occupied());
        app.poll_image_generation();
        assert_eq!(source(&app), "zoriginal\n");
        assert_eq!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|e| e == "png"))
                .count(),
            0
        );
    }

    // traceability: untraced - R805-471-01 fallback disclosure needs its own explicit confirmation, and Esc never dispatches.
    #[test]
    fn generate_fallback_proceed_or_esc_is_separate_from_initial_consent() {
        let (mut app, _dir, calls, lookups) = setup(true);
        open(&mut app);
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Fallback { .. })
        });
        app.route_key("tab");
        app.route_key("enter");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        app.route_key("esc");
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        open(&mut app);
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Fallback { .. })
        });
        confirm(&mut app);
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(lookups.load(Ordering::SeqCst), 2);
    }

    // mutant: start_image_generation opens the prompt for the disabled default stub (GEA1-01 undone).
    // traceability: untraced - R805-471 default stays stub-safe; GEA1-01 disabled generation is reported at once and never publishes or edits.
    #[test]
    fn generate_default_stub_reports_disabled_at_once_without_publication() {
        let (mut app, _dir) = super::super::tests::create_test_app("original\n");
        let revision = app.editor_state.document.revision();
        app.open_command_palette();
        app.command_palette.set_query("Generate image");
        app.route_key("enter");
        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "neither the prompt nor the consent opens"
        );
        assert!(!app.image_generation.modal());
        assert_eq!(
            app.notification.as_deref(),
            Some("live generation is disabled")
        );
        assert_eq!(source(&app), "original\n");
        assert_eq!(app.editor_state.document.revision(), revision);
    }
    // traceability: untraced - R805-471-01 real event-loop flush, fresh default-Deny confirmation, and resized safe frames.
    #[test]
    fn generate_loop_flushes_buffered_keys_and_renders_safe_narrow_frames() {
        use super::super::{read_and_apply_loop_event, InputEvent, Screen};
        let (mut app, _dir, calls, lookups) = setup(false);
        open(&mut app);
        let mut screen = Screen::default();
        super::super::paint_admitted_frame(&mut app, &mut screen, (80, 24), true, &mut |_| Ok(()))
            .unwrap();
        let mut queued = std::collections::VecDeque::from([
            Some(InputEvent::Key("tab".into())),
            Some(InputEvent::Key("enter".into())),
            Some(InputEvent::Paste("buffered paste".into())),
            None,
            Some(InputEvent::Key("enter".into())),
        ]);
        read_and_apply_loop_event(&mut app, &mut screen, &mut |_| {
            Ok(queued.pop_front().flatten())
        })
        .unwrap();
        assert!(
            matches!(app.image_generation.phase, Phase::Idle),
            "only fresh Enter acts on default Deny"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(source(&app), "original\n");
        app.start_image_generation();
        app.image_generation.phase = Phase::Prompt("猫e\u{301}🙂\u{1b}\u{9b}\u{202e}".into());
        for width in [1, 2, 3, 24, 80, 3] {
            let lines = app.image_generation.lines(width).unwrap();
            for line in lines {
                assert!(editxr_core::markdown_projection::text_columns(&line) <= width);
                assert!(!line.contains(['\u{1b}', '\u{9b}', '\u{202e}']));
            }
            let _ = app.render_frame(u16::try_from(width).unwrap(), 24);
        }
    }

    // traceability: untraced - R805-471 bounded prompt input, named/writable destination and stale/permission target checks.
    #[test]
    fn generate_prompt_bounds_and_permission_guards_are_closed() {
        let (mut app, _dir, calls, lookups) = setup(false);
        for count in [3999, 4000] {
            assert!(app.generation_capture(&"猫".repeat(count)).is_some());
        }
        assert!(app.generation_capture(&"猫".repeat(4001)).is_none());
        assert!(app.generation_capture("   ").is_none());
        app.start_image_generation();
        app.image_generation.phase = Phase::Prompt("猫".repeat(4000));
        app.route_key("x");
        app.route_key("space");
        assert!(
            matches!(&app.image_generation.phase, Phase::Prompt(p) if p.chars().count() == 4000)
        );
        app.route_key("esc");
        app.readonly = true;
        app.start_image_generation();
        assert!(matches!(app.image_generation.phase, Phase::Idle));
        assert!(app.generation_capture("cat").is_none());
        app.readonly = false;
        let capture = app.generation_capture("cat").unwrap();
        let original_key = app.editor_state.document_key;
        app.editor_state
            .document_key
            .as_mut()
            .unwrap()
            .open_generation += 1;
        assert!(app.generation_live(&capture).is_none());
        app.editor_state.document_key = original_key;
        let mut end = capture.clone();
        end.binding.anchor = u64::try_from(app.editor_state.document.rope().len_bytes()).unwrap();
        assert!(app.generation_live(&end).is_some());
        end.binding.anchor += 1;
        assert!(app.generation_live(&end).is_none());
        app.editor_state.conflict_modal = Some(editxr_core::state::ConflictModal {
            local_revision: app.editor_state.document.revision(),
            disk_identity: editxr_core::state::DiskIdentity {
                len: 1,
                modified: None,
                unix_ids: None,
                content_sha256: None,
            },
            path_key: app.editor_state.path_key.clone().unwrap(),
        });
        assert!(app.generation_live(&capture).is_none());
        app.editor_state.conflict_modal = None;
        app.exit_phase = super::super::ExitPhase::DirtyExit(super::super::DirtyExit::Prompt);
        assert!(app.generation_live(&capture).is_none());
        app.exit_phase = super::super::ExitPhase::Editing;
        app.editor_state.path_key.as_mut().unwrap().path_generation += 1;
        assert!(app.generation_live(&capture).is_none());
        assert_eq!(source(&app), "original\n");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
    }

    fn fixture_insertion(app: &mut EditorApp, capture: &Capture) -> (InsertionTicket, CancelFlag) {
        let live = app.generation_live(capture).unwrap();
        let cancel = CancelFlag::default();
        let mut ticket = app
            .image_generation
            .worker
            .confirmed(capture.binding.clone(), live, cancel.clone())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let authorized = loop {
            assert!(Instant::now() < deadline, "preparation receipt missing");
            if let Some(Ok(EditorImageResult::Prepared(authorized, _))) = ticket.poll().unwrap() {
                break authorized;
            }
            std::thread::yield_now();
        };
        let mut ticket = app
            .image_generation
            .worker
            .generate(authorized, cancel.clone())
            .unwrap();
        loop {
            assert!(Instant::now() < deadline, "generation receipt missing");
            if let Some(Ok(EditorImageResult::Generated(authorized, _))) = ticket.poll().unwrap() {
                break (authorized.into_insertion(&live).unwrap(), cancel);
            }
            std::thread::yield_now();
        }
    }

    // traceability: untraced - R805-471-03 final publication receipt is revalidated; URI builder handles hostile local names.
    #[test]
    fn generate_postpublication_cancel_or_stale_reports_orphan_and_safe_reference() {
        for (condition, virtual_path) in [
            ("valid", false),
            ("stale", false),
            ("readonly", false),
            ("cancel", false),
            ("valid", true),
            ("stale", true),
        ] {
            let (mut app, _dir, _, _) = setup(false);
            let capture = app.generation_capture("cat").unwrap();
            let (insertion, cancel) = fixture_insertion(&mut app, &capture);
            // Control-character paths are protocol values only: Windows cannot create them.
            // The four real-file cases retain the original orphan/Undo asset assertions.
            let path = capture.directory.join(if virtual_path {
                "asset (猫)%\n.png"
            } else {
                "asset (猫)%.png"
            });
            if !virtual_path {
                std::fs::write(&path, b"fixture asset already published").unwrap();
            }
            let slot = editxr_imagegen::LookupSlot::with_defaults();
            let saved = path.clone();
            let ticket = slot
                .submit(move || Ok(EditorImageResult::Saved(saved)))
                .unwrap();
            app.image_generation.phase = Phase::Flight(Flight {
                ticket,
                cancel,
                capture,
                stage: Stage::Publish {
                    insertion: Some(insertion),
                    cancelled: false,
                },
            });
            match condition {
                "stale" => app.insert_char('x'),
                "readonly" => app.readonly = true,
                "cancel" => app.route_key("esc"),
                _ => {}
            }
            until(&mut app, |a| {
                matches!(a.image_generation.phase, Phase::Idle)
            });
            if condition == "valid" {
                if virtual_path {
                    assert!(source(&app).contains("asset%20%28%E7%8C%AB%29%25%0A.png"));
                } else {
                    assert!(source(&app).contains("asset%20%28%E7%8C%AB%29%25.png"));
                }
                app.apply_history(HistoryIntent::Undo);
                assert_eq!(source(&app), "original\n");
            } else {
                assert_eq!(
                    source(&app),
                    if condition == "stale" {
                        "xoriginal\n"
                    } else {
                        "original\n"
                    }
                );
                let diagnostic = app.notification.unwrap();
                assert!(diagnostic.starts_with("Asset saved without insertion:"));
                assert!(!diagnostic.contains('\n'));
            }
            if virtual_path {
                assert!(!path.exists(), "virtual receipts do not create files");
            } else {
                assert!(path.exists(), "never delete an orphan or an undone asset");
            }
        }
    }
    // traceability: untraced - R805-471-02 live target is rechecked after an interruptible fake preparation boundary.
    #[test]
    fn generate_target_change_during_preparation_never_dispatches() {
        let (mut app, _dir, calls, _) = setup(false);
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        app.image_generation.worker = EditorImageWorker::recording_stub(
            Arc::new(Recording {
                calls: calls.clone(),
                entered: None,
                release: Mutex::new(None),
            }),
            Arc::new(move || {
                entered.send(()).unwrap();
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
                Ok(StubCredential::Ready)
            }),
        );
        open(&mut app);
        confirm(&mut app);
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        app.route_key("x");
        release.send(()).unwrap();
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(source(&app), "xoriginal\n");
        assert_eq!(
            app.notification.as_deref(),
            Some("Image target changed before dispatch; nothing sent")
        );
    }
    // traceability: untraced - R805-471 watchdog UI cancellation preserves the existing noninterruptible occupied-slot rule.
    #[test]
    fn generate_stalled_slot_escape_retains_actual_occupancy() {
        let (mut app, _dir, _, _) = setup(false);
        let capture = app.generation_capture("cat").unwrap();
        let slot = editxr_imagegen::LookupSlot::new(
            Arc::new(editxr_imagegen::SystemClock),
            Duration::ZERO,
        );
        let (entered, ready) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let ticket = slot
            .submit(move || {
                entered.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Err(ImageError::Cancelled)
            })
            .unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        app.image_generation.phase = Phase::Flight(Flight {
            ticket,
            capture,
            cancel: CancelFlag::default(),
            stage: Stage::Prepare,
        });
        app.poll_image_generation();
        assert!(app
            .notification
            .as_deref()
            .unwrap()
            .starts_with("Image operation stalled;"));
        assert_eq!(app.poll_budget(), ACTIVE_POLL);
        app.route_key("esc");
        assert!(matches!(app.image_generation.phase, Phase::Idle));
        assert!(slot.occupied(), "Esc cannot terminate a blocked OS call");
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while slot.occupied() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(source(&app), "original\n");
    }
    // traceability: untraced - R805-471-01 suspended or refused frames cannot authorize an unseen consent dialog.
    #[test]
    fn generate_unpainted_consent_cannot_be_confirmed_at_zero_geometry() {
        let (mut app, _dir, calls, lookups) = setup(false);
        open(&mut app);
        let mut screen = super::super::Screen::default();
        let mut events = std::collections::VecDeque::from([
            None,
            Some(super::super::InputEvent::Key("tab".into())),
        ]);
        super::super::loop_step(
            &mut app,
            &mut screen,
            (80, 0),
            &mut |_| panic!("zero geometry never paints"),
            &mut |_| Ok(events.pop_front().flatten()),
        )
        .unwrap();
        let mut events =
            std::collections::VecDeque::from([Some(super::super::InputEvent::Key("enter".into()))]);
        super::super::loop_step(
            &mut app,
            &mut screen,
            (80, 0),
            &mut |_| panic!("zero geometry never paints"),
            &mut |_| Ok(events.pop_front().flatten()),
        )
        .unwrap();
        assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(source(&app), "original\n");
        app.find_query = Some(String::new());
        assert!(
            !app.try_image_generation_key("esc"),
            "higher modal owns its keys"
        );
        app.route_key("esc");
        assert!(app.find_query.is_none());
        assert!(matches!(app.image_generation.phase, Phase::Consent { .. }));
    }

    fn idle_modal_fixture(
        kind: &str,
    ) -> (
        EditorApp,
        crate::testutil::ScratchDir,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let (mut app, dir, calls, lookups) = setup(kind == "fallback");
        if kind == "disposition" {
            let (entered, release) = block_provider(&mut app, calls.clone());
            open(&mut app);
            confirm(&mut app);
            until(&mut app, |a| {
                matches!(
                    &a.image_generation.phase,
                    Phase::Flight(Flight {
                        stage: Stage::Generate,
                        ..
                    })
                )
            });
            entered.recv_timeout(Duration::from_secs(5)).unwrap();
            app.route_key("x");
            release.send(()).unwrap();
            until(&mut app, |a| {
                matches!(a.image_generation.phase, Phase::Disposition { .. })
            });
        } else {
            open(&mut app);
            if kind == "fallback" {
                confirm(&mut app);
                until(&mut app, |a| {
                    matches!(a.image_generation.phase, Phase::Fallback { .. })
                });
            }
        }
        (app, dir, calls, lookups)
    }

    fn admitted_modal_after_idle(app: &mut EditorApp) -> super::super::Screen {
        let mut screen = super::super::Screen::default();
        super::super::loop_step(app, &mut screen, (80, 24), &mut |_| Ok(()), &mut |_| {
            Ok(None)
        })
        .unwrap();
        let mut paints = 0;
        super::super::loop_step(
            app,
            &mut screen,
            (80, 24),
            &mut |_| {
                paints += 1;
                Ok(())
            },
            &mut |_| Ok(None),
        )
        .unwrap();
        assert_eq!(
            paints, 0,
            "must exercise the retained unchanged-frame branch"
        );
        screen
    }

    fn idle_modal_key(app: &mut EditorApp, screen: &mut super::super::Screen, key: &str) {
        super::super::loop_step(app, screen, (80, 24), &mut |_| Ok(()), &mut |_| {
            Ok(Some(super::super::InputEvent::Key(key.into())))
        })
        .unwrap();
    }

    // traceability: untraced - R805471IDLE-01 unprotected presentation regression; protected manifest mapping is outside this slice.
    #[test]
    fn generate_idle_retained_consent_accepts_fresh_confirmation() {
        let (mut app, _dir, calls, lookups) = idle_modal_fixture("consent");
        let mut screen = admitted_modal_after_idle(&mut app);
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        idle_modal_key(&mut app, &mut screen, "tab");
        idle_modal_key(&mut app, &mut screen, "enter");
        assert!(
            matches!(app.image_generation.phase, Phase::Flight(_)),
            "fresh confirmation must start preparation after an unchanged idle frame"
        );
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // traceability: untraced - R805471IDLE-01 fallback uses the same admitted-frame presentation contract.
    #[test]
    fn generate_idle_retained_fallback_accepts_fresh_confirmation() {
        let (mut app, _dir, calls, lookups) = idle_modal_fixture("fallback");
        let mut screen = admitted_modal_after_idle(&mut app);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        idle_modal_key(&mut app, &mut screen, "tab");
        idle_modal_key(&mut app, &mut screen, "enter");
        assert!(
            matches!(app.image_generation.phase, Phase::Flight(_)),
            "fresh fallback confirmation must dispatch after an unchanged idle frame"
        );
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // traceability: untraced - R805471IDLE-01 Save-only disposition stays interactive without inserting into a stale target.
    #[test]
    fn generate_idle_retained_disposition_accepts_fresh_save_only() {
        let (mut app, dir, calls, _) = idle_modal_fixture("disposition");
        let assets = || {
            std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "png"))
                .count()
        };
        let mut screen = admitted_modal_after_idle(&mut app);
        assert_eq!(assets(), 0, "idle frames cannot publish a stale result");
        idle_modal_key(&mut app, &mut screen, "s");
        assert!(
            matches!(app.image_generation.phase, Phase::Flight(_)),
            "fresh Save-only must publish after an unchanged idle frame"
        );
        until(&mut app, |a| {
            matches!(a.image_generation.phase, Phase::Idle)
        });
        assert_eq!(assets(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(source(&app), "xoriginal\n");
        assert!(app
            .notification
            .as_deref()
            .unwrap()
            .starts_with("Asset saved without insertion:"));
    }

    // traceability: untraced - R805471IDLE-02 suspended/refused frames cannot authorize any generation modal.
    #[test]
    fn generate_idle_unpresented_modals_remain_fail_closed() {
        for kind in ["consent", "fallback", "disposition"] {
            for size in [(80, 0), (u16::MAX, u16::MAX)] {
                let (mut app, dir, calls, lookups) = idle_modal_fixture(kind);
                let baseline = (calls.load(Ordering::SeqCst), lookups.load(Ordering::SeqCst));
                let before = source(&app);
                let mut screen = super::super::Screen::default();
                super::super::loop_step(
                    &mut app,
                    &mut screen,
                    (80, 24),
                    &mut |_| Ok(()),
                    &mut |_| Ok(None),
                )
                .unwrap();
                assert!(
                    match &app.image_generation.phase {
                        Phase::Consent { dialog, .. } | Phase::Fallback { dialog, .. } =>
                            dialog.is_live(),
                        Phase::Disposition { armed, .. } => *armed,
                        _ => false,
                    },
                    "start with an actually presented and armed {kind}"
                );
                for key in [None, Some("tab"), Some("enter"), Some("s")] {
                    super::super::loop_step(
                        &mut app,
                        &mut screen,
                        size,
                        &mut |_| Ok(()),
                        &mut |_| Ok(key.map(|k| super::super::InputEvent::Key(k.into()))),
                    )
                    .unwrap();
                }
                assert!(
                    app.image_generation.modal(),
                    "{kind} must remain pending at {size:?}"
                );
                assert_eq!(
                    (calls.load(Ordering::SeqCst), lookups.load(Ordering::SeqCst)),
                    baseline
                );
                assert_eq!(source(&app), before);
                assert!(!std::fs::read_dir(dir.path())
                    .unwrap()
                    .filter_map(Result::ok)
                    .any(|entry| entry.path().extension().is_some_and(|ext| ext == "png")));
            }
        }
    }
    // mutant: startup ignores the explicitly enabled image provider.
    // traceability: untraced - R471-LIVE-01/02/05 startup live disclosure and cancellation before credential work.
    #[test]
    fn r471_live_startup_discloses_gemini_before_cancel_without_preparation() {
        let dir = crate::testutil::ScratchDir::new("live-config");
        let config = dir.path().join(".config/editxr");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.toml"),
            "[image_generation]\nprovider = \"gemini\"\n",
        )
        .unwrap();
        let options = crate::OpenOptions {
            path: dir.path().join("doc.md"),
            readonly: false,
            line: None,
            workspace_root: Some(dir.path().to_path_buf()),
        };
        let env = crate::config_loader::ConfigEnv {
            os: "linux".into(),
            home: Some(dir.path().to_path_buf()),
            xdg_config_home: None,
            appdata: None,
        };
        let _ = crate::config_loader::load_open_configuration(
            &options,
            editxr_core::WorkspaceTrust::Restricted,
            &env,
        );
        let (mut app, _document_dir) = super::super::tests::create_test_app("original\n");
        // The configured live worker, without its keychain probe: a unit test never reads the real keychain.
        app.image_generation.worker =
            std::mem::take(&mut app.image_generation.worker).without_key_probe();
        let revision = app.editor_state.document.revision();
        open(&mut app);
        let Phase::Consent { capture, .. } = &app.image_generation.phase else {
            panic!("preview");
        };
        assert_eq!(
            capture.binding.provider_host,
            editxr_imagegen::provider::GEMINI_HOST
        );
        assert_eq!(
            capture.binding.model,
            editxr_imagegen::provider::GEMINI_MODEL
        );
        assert!(capture.binding.cost_terms.contains("charge"));
        app.route_key("esc");
        assert_eq!(source(&app), "original\n");
        assert_eq!(app.editor_state.document.revision(), revision);
        assert!(!app.image_generation.worker.occupied());
    }

    // mutant: wrap_at_words cuts at the width mid-word instead of at the last space.
    // traceability: untraced - #1247 GEA1-04 Gemini terms break at spaces, losslessly, within the width.
    #[test]
    fn gea1_wrap_at_words_breaks_at_spaces_losslessly_within_width() {
        let text = "Gemini direct. The provider may charge even if you cancel";
        let rows = wrap_at_words(text, 20).unwrap();
        assert_eq!(rows.concat(), text);
        assert!(rows.iter().all(|row| row.chars().count() <= 20), "{rows:?}");
        for row in &rows[..rows.len() - 1] {
            assert!(row.ends_with(' '), "row split mid-word: {rows:?}");
        }
        assert_eq!(wrap_at_words("short", 20).unwrap(), vec!["short"]);
    }

    // mutant: wrap_at_words drops the tail of a word longer than the width.
    // traceability: untraced - #1247 GEA1-04 a word wider than the row is cut hard, never lost; a glyph wider than the row refuses.
    #[test]
    fn gea1_wrap_at_words_hard_cuts_long_words_and_refuses_too_narrow() {
        let rows = wrap_at_words("abcdefghijklmnopqrstuvwxyz", 10).unwrap();
        assert_eq!(rows, ["abcdefghij", "klmnopqrst", "uvwxyz"]);
        assert!(wrap_at_words("日本", 1).is_none());
    }
}

#[cfg(test)]
#[path = "image_generation_tests.rs"]
mod live_tests;

#[cfg(test)]
#[path = "image_prompt_alt_backspace_tests.rs"]
mod image_prompt_alt_backspace_tests;

#[cfg(test)]
#[path = "image_prompt_clear_tests.rs"]
mod image_prompt_clear_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_k_tests.rs"]
mod image_prompt_ctrl_k_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_home_end_tests.rs"]
mod image_prompt_ctrl_home_end_tests;

#[cfg(test)]
#[path = "image_prompt_grapheme_backspace_tests.rs"]
mod image_prompt_grapheme_backspace_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_g_cancel_tests.rs"]
mod image_prompt_ctrl_g_cancel_tests;

#[cfg(test)]
#[path = "image_prompt_limit_tests.rs"]
mod image_prompt_limit_tests;

#[cfg(test)]
#[path = "image_prompt_delete_grapheme_tests.rs"]
mod image_prompt_delete_grapheme_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_c_cancel_tests.rs"]
mod image_prompt_ctrl_c_cancel_tests;

#[cfg(test)]
#[path = "image_disposition_ctrl_g_c_dismiss_tests.rs"]
mod image_disposition_ctrl_g_c_dismiss_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_h_backspace_tests.rs"]
mod image_prompt_ctrl_h_backspace_tests;

#[cfg(test)]
#[path = "image_prompt_ctrl_bracket_cancel_tests.rs"]
mod image_prompt_ctrl_bracket_cancel_tests;

#[cfg(test)]
#[path = "image_disposition_ctrl_bracket_dismiss_tests.rs"]
mod image_disposition_ctrl_bracket_dismiss_tests;

#[cfg(test)]
#[path = "image_flight_ctrl_bracket_cancel_tests.rs"]
mod image_flight_ctrl_bracket_cancel_tests;
