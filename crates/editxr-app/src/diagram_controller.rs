//! Single-fence diagram preview controller for terminal editor (F-012, ADR-007, ADR-013, DAC01–DAC05, F76-01, F76-02).
//!
//! Owns the lifecycle of at most one visible diagram block per viewport turn:
//! - Guarantees nonblocking execution (never blocks terminal input loop).
//! - Enforces immediate raw source reveal when focus enters the fence (F-012-EVT-02).
//! - Maintains projection generation invalidation on viewport resize or focus transition.
//! - Safeguards single-writer reducer invariants: never mutates document rope or revision.
//! - Maps mouse interactions to canonical semantic anchors within validated screen bounds (DAC03, DCR01).
//! - Retires stale hit mappings immediately upon generation invalidation (DCR02).
//! - Avoids unbounded body clones during raw/fallback paths (DCR03).
//! - Enforces complete geometry and area boundaries (DCR05).
//! - Fails closed upon generation counter exhaustion without wrapping (DCR06).
//! - Enforces strict admission and identity matching on rendered preview installs (DCR-R2-01, DCR-R2-02).
//! - Enforces authoritative document-size and supported-language eligibility upon install (F76-01).
//! - Enforces hard bounds on payload length, capacity, output lines, and tag metadata without mutating prior views on rejection (F76-02).

use editxr_diagram::preview::{DiagramConfig, DiagramError, PreviewState};
use editxr_document::BufferRevision;

/// Maximum document size permitting diagram preview rendering (spec §15.3, degradation threshold).
pub const MAX_DIAGRAM_DOCUMENT_BYTES: usize = 50 * 1024 * 1024; // 50 MiB

/// Minimum supported column width for diagram rendering (spec §15.3).
pub const MIN_DIAGRAM_COLUMNS: u16 = 4;

/// Maximum supported column width for diagram rendering (spec §15.3).
pub const MAX_DIAGRAM_COLUMNS: u16 = 512;

/// Maximum terminal cell area permitted by ADR-007 (rows * cols <= 65536).
pub const MAX_TERMINAL_CELL_AREA: u32 = 65_536;

/// Hard upper ceiling for retained rendered preview output bytes (F76-02).
pub const HARD_MAX_OUTPUT_BYTES: usize = 1024 * 1024; // 1 MiB

/// Hard upper ceiling for configured max source bytes (F76-02).
pub const HARD_MAX_SOURCE_BYTES: usize = 512 * 1024; // 512 KiB

/// Hard upper ceiling for configured rendered output lines (F76-02).
pub const HARD_MAX_OUTPUT_LINES: usize = 4096;

/// Hard upper ceiling for language tag metadata bytes (F76-02).
pub const HARD_MAX_TAG_BYTES: usize = 64;

/// Bounded diagram language discriminator without heap allocation (F76-01, F76-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoundedDiagramLanguage {
    /// Mermaid diagram (`mermaid`).
    Mermaid,
    /// Unsupported or oversized language identifier.
    Unsupported,
}

impl BoundedDiagramLanguage {
    /// Parses a language tag from markdown code fence metadata.
    ///
    /// Tags exceeding [`HARD_MAX_TAG_BYTES`] are rejected without heap allocation.
    #[must_use]
    pub fn parse(tag: &str) -> Self {
        if tag.len() > HARD_MAX_TAG_BYTES {
            return Self::Unsupported;
        }
        let trimmed = tag.trim();
        if trimmed.eq_ignore_ascii_case("mermaid") {
            Self::Mermaid
        } else {
            Self::Unsupported
        }
    }

    /// Whether this diagram language supports terminal preview rendering.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Mermaid)
    }
}

/// Error indicating projection generation counter exhaustion (DAC01, DCR06).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationError {
    /// Counter reached `u64::MAX` and cannot advance without reusing view identities.
    Exhausted,
}

/// Rejection reasons when attempting to install a rendered preview (DCR-R2-01, DCR-R2-02, F76-01, F76-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallRejection {
    /// Controller or diagram configuration is disabled.
    Disabled,
    /// Diagram fence is currently focused (must show raw source per F-012-EVT-02).
    Focused,
    /// Generation counter is exhausted; fail closed.
    GenerationExhausted,
    /// Stale projection generation (geometry resized, focus changed, or invalidation occurred).
    StaleGeneration,
    /// Target fence mismatch (different block ID or document revision).
    FenceMismatch,
    /// Column dimension mismatch with current viewport geometry.
    GeometryMismatch,
    /// Screen rectangle is inverted or exceeds current terminal dimensions.
    InvalidBounds,
    /// Rendered text length exceeds permitted limit (F76-02).
    PayloadLengthExceedsLimit,
    /// Rendered String capacity exceeds permitted limit (F76-02).
    PayloadCapacityExceedsLimit,
    /// Rendered line count exceeds configured maximum output lines (F76-02).
    OutputLinesExceedLimit,
    /// Resolved fence language is not supported for terminal preview (F76-01).
    UnsupportedLanguage,
    /// Resolved document size exceeds degradation threshold (F76-01).
    DocumentTooLarge,
    /// Resolution eligibility was not established or was invalidated (F76-01).
    ResolutionIneligible,
}

/// Hit-test outcome for mouse clicks within a diagram preview region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagramHitAction {
    /// Clicked synthetic preview: reveal canonical raw fence at documented semantic anchor (DAC03).
    RevealCanonicalAnchor {
        /// Nearest semantic anchor line or byte coordinate.
        anchor_line: usize,
    },
    /// Clicked outside actionable diagram region or preview is stale/pending.
    Ignore,
}

/// Bounding rectangle of a rendered diagram preview on the screen (0-indexed terminal cells).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    /// First screen row occupied by the preview.
    pub start_row: u16,
    /// Last screen row occupied by the preview (inclusive).
    pub end_row: u16,
    /// First screen column occupied by the preview.
    pub start_col: u16,
    /// Last screen column occupied by the preview (inclusive).
    pub end_col: u16,
}

impl ScreenRect {
    /// Returns true if the given screen coordinate falls within this rectangle.
    #[must_use]
    pub fn contains(&self, row: u16, col: u16) -> bool {
        row >= self.start_row && row <= self.end_row && col >= self.start_col && col <= self.end_col
    }
}

/// Typed install payload for a completed diagram preview render (DCR-R2-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPreviewInstall {
    /// Token identifier for the block this render was computed for.
    pub block_id: u64,
    /// Document revision this render was computed against.
    pub revision: BufferRevision,
    /// View generation under which this render was requested.
    pub projection_generation: u64,
    /// Viewport content columns available when rendered.
    pub columns: u16,
    /// Rendered terminal text.
    pub rendered: String,
    /// Screen bounding rectangle occupied by the synthetic cells.
    pub screen_rect: ScreenRect,
    /// Structured preview state (e.g. `RenderedImage` or `SourceWithHint`).
    pub preview_state: Option<PreviewState>,
}

/// Metadata identifying a tracked diagram code fence in the viewport (F76-01, F76-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackedFence {
    /// Token identifier for the block (bounded u64 registry).
    pub block_id: u64,
    /// Starting line of the code fence (1-indexed).
    pub start_line: usize,
    /// Ending line of the code fence (1-indexed).
    pub end_line: usize,
    /// Bounded language discriminator without heap allocation.
    pub language: BoundedDiagramLanguage,
    /// Document revision at which this fence was captured.
    pub revision: BufferRevision,
}

impl TrackedFence {
    /// Constructs a new tracked fence, parsing the language tag into a bounded discriminator.
    #[must_use]
    pub fn new(
        block_id: u64,
        start_line: usize,
        end_line: usize,
        language_tag: &str,
        revision: BufferRevision,
    ) -> Self {
        Self {
            block_id,
            start_line,
            end_line,
            language: BoundedDiagramLanguage::parse(language_tag),
            revision,
        }
    }
}

/// Validated eligibility metadata captured at `resolve` time (F76-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedEligibility {
    block_id: u64,
    revision: BufferRevision,
    language: BoundedDiagramLanguage,
    doc_bytes_len: usize,
}

/// Diagram preview controller owned by `EditorApp`.
#[derive(Debug)]
pub struct DiagramController {
    config: DiagramConfig,
    enabled: bool,
    projection_generation: u64,
    is_exhausted: bool,
    current_columns: u16,
    current_rows: u16,
    tracked_fence: Option<TrackedFence>,
    is_focused: bool,
    latest_state: Option<PreviewState>,
    active_screen_rect: Option<ScreenRect>,
    resolved_generation: Option<u64>,
    resolved_eligibility: Option<ResolvedEligibility>,
}

impl Default for DiagramController {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagramController {
    /// Creates a new diagram controller with default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: DiagramConfig::default(),
            // Kept disabled by default until DAC01-DAC03 prerequisites land from canonical lanes
            enabled: false,
            projection_generation: 0,
            is_exhausted: false,
            current_columns: 80,
            current_rows: 24,
            tracked_fence: None,
            is_focused: false,
            latest_state: None,
            active_screen_rect: None,
            resolved_generation: None,
            resolved_eligibility: None,
        }
    }

    /// Creates a diagram controller with custom diagram configuration, bounded by hard component limits (F76-02).
    #[must_use]
    pub fn with_config(mut config: DiagramConfig) -> Self {
        config.max_source_bytes = config.max_source_bytes.min(HARD_MAX_SOURCE_BYTES);
        config.max_output_lines = config.max_output_lines.min(HARD_MAX_OUTPUT_LINES);
        Self {
            config,
            enabled: false,
            projection_generation: 0,
            is_exhausted: false,
            current_columns: 80,
            current_rows: 24,
            tracked_fence: None,
            is_focused: false,
            latest_state: None,
            active_screen_rect: None,
            resolved_generation: None,
            resolved_eligibility: None,
        }
    }

    /// Reference to the active diagram configuration.
    #[must_use]
    pub fn config(&self) -> &DiagramConfig {
        &self.config
    }

    /// Whether diagram previewing is currently enabled in application configuration.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled && self.config.enabled
    }

    /// Enables or disables diagram preview rendering (DAC04).
    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled != enabled {
            self.enabled = enabled;
            let _ = self.invalidate_projection();
            if !enabled {
                self.tracked_fence = None;
                self.latest_state = None;
                self.active_screen_rect = None;
                self.resolved_generation = None;
                self.resolved_eligibility = None;
            }
        }
    }

    /// Current monotonic projection generation.
    #[must_use]
    pub fn projection_generation(&self) -> u64 {
        self.projection_generation
    }

    /// Invalidates the current projection generation, forcing layout refresh and retiring hit mappings (DCR02, DCR06, F76-01).
    ///
    /// # Errors
    /// Returns [`GenerationError::Exhausted`] if the counter reaches `u64::MAX` without wrapping.
    pub fn invalidate_projection(&mut self) -> Result<u64, GenerationError> {
        // Invalidate active hit testing and state immediately (DCR02, F76-01)
        self.active_screen_rect = None;
        self.resolved_generation = None;
        self.latest_state = None;
        self.resolved_eligibility = None;

        if self.is_exhausted {
            return Err(GenerationError::Exhausted);
        }

        if let Some(next) = self.projection_generation.checked_add(1) {
            self.projection_generation = next;
            Ok(next)
        } else {
            self.is_exhausted = true;
            Err(GenerationError::Exhausted)
        }
    }

    /// Updates terminal viewport dimensions and validates against bounds (DCR05).
    pub fn update_geometry(&mut self, columns: u16, rows: u16) {
        if self.current_columns != columns || self.current_rows != rows {
            self.current_columns = columns;
            self.current_rows = rows;
            let _ = self.invalidate_projection();
        }
    }

    /// Updates focus status of the currently tracked diagram block.
    ///
    /// When focus enters the diagram fence, canonical raw source is immediately revealed (F-012-EVT-02).
    pub fn set_focus(&mut self, is_focused: bool) {
        if self.is_focused != is_focused {
            self.is_focused = is_focused;
            let _ = self.invalidate_projection();
            if is_focused {
                // Forget captured block and immediately fall back to raw source presentation
                self.latest_state = None;
            }
        }
    }

    /// Whether the diagram block is currently focused by the caret.
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.is_focused
    }

    /// Validates whether a code fence is eligible for preview rendering (DAC04, DCR05, F76-01).
    #[must_use]
    pub fn is_eligible(&self, doc_bytes_len: usize, language_tag: &str) -> bool {
        if !self.is_enabled() || self.is_exhausted {
            return false;
        }
        if doc_bytes_len > MAX_DIAGRAM_DOCUMENT_BYTES {
            return false;
        }
        let lang = BoundedDiagramLanguage::parse(language_tag);
        if !lang.is_supported() {
            return false;
        }
        if self.current_columns < MIN_DIAGRAM_COLUMNS || self.current_columns > MAX_DIAGRAM_COLUMNS
        {
            return false;
        }
        if self.current_rows < 1 {
            return false;
        }
        let area = u32::from(self.current_columns) * u32::from(self.current_rows);
        if area > MAX_TERMINAL_CELL_AREA {
            return false;
        }
        true
    }

    /// Resolves display presentation for a code fence block (DCR03, DCR04, F76-01).
    ///
    /// Nonblocking: returns compact `RawSource` marker immediately without duplicating body strings.
    /// Captures validated eligibility metadata for authoritative enforcement at install time.
    pub fn resolve(
        &mut self,
        fence: TrackedFence,
        _raw_body: &str,
        doc_bytes_len: usize,
    ) -> PreviewState {
        self.tracked_fence = Some(fence);
        self.active_screen_rect = None;
        self.resolved_generation = None;
        self.resolved_eligibility = Some(ResolvedEligibility {
            block_id: fence.block_id,
            revision: fence.revision,
            language: fence.language,
            doc_bytes_len,
        });
        // DCR03 & DCR04: Inert zero-allocation marker; never clones full body strings or invokes synchronous render
        let state = PreviewState::RawSource(String::new());
        self.latest_state = Some(state.clone());
        state
    }

    /// Installs a completed rendered preview fragment with strict admission and identity checks (DCR-R2-01, DCR-R2-02, F76-01, F76-02).
    ///
    /// # Errors
    /// Returns [`InstallRejection`] if policy, focus, exhaustion, geometry, bounds, payload,
    /// generation, fence identity, or resolution eligibility preconditions are not met.
    /// On rejection, any prior installed preview view remains untouched.
    pub fn install_rendered_preview(
        &mut self,
        install: RenderedPreviewInstall,
    ) -> Result<(), InstallRejection> {
        // 1. Policy & state gating (DCR-R2-02)
        if !self.enabled || !self.config.enabled {
            return Err(InstallRejection::Disabled);
        }
        if self.is_exhausted {
            return Err(InstallRejection::GenerationExhausted);
        }
        if self.is_focused {
            return Err(InstallRejection::Focused);
        }

        // 2. Geometry admissibility (DCR-R2-02)
        if self.current_columns < MIN_DIAGRAM_COLUMNS
            || self.current_columns > MAX_DIAGRAM_COLUMNS
            || self.current_rows < 1
            || (u32::from(self.current_columns) * u32::from(self.current_rows))
                > MAX_TERMINAL_CELL_AREA
        {
            return Err(InstallRejection::GeometryMismatch);
        }
        if install.columns != self.current_columns {
            return Err(InstallRejection::GeometryMismatch);
        }

        // 3. Screen bounds validation (DCR-R2-02)
        if install.screen_rect.start_row > install.screen_rect.end_row
            || install.screen_rect.start_col > install.screen_rect.end_col
            || install.screen_rect.end_row >= self.current_rows
            || install.screen_rect.end_col >= self.current_columns
        {
            return Err(InstallRejection::InvalidBounds);
        }

        // 4. Payload length, capacity, and line validation (DCR-R2-02, F76-02)
        let effective_max_bytes = self.config.max_source_bytes.min(HARD_MAX_OUTPUT_BYTES);
        let effective_max_lines = self.config.max_output_lines.min(HARD_MAX_OUTPUT_LINES);
        Self::validate_install_payload(&install, effective_max_bytes, effective_max_lines)?;

        // 5. Generation freshness (DCR-R2-01)
        if install.projection_generation != self.projection_generation {
            return Err(InstallRejection::StaleGeneration);
        }

        // 6. Fence and revision match (DCR-R2-01)
        let Some(tracked) = &self.tracked_fence else {
            return Err(InstallRejection::FenceMismatch);
        };
        if tracked.block_id != install.block_id || tracked.revision != install.revision {
            return Err(InstallRejection::FenceMismatch);
        }

        // 7. Authoritative resolution eligibility enforcement (F76-01)
        let Some(eligibility) = &self.resolved_eligibility else {
            return Err(InstallRejection::ResolutionIneligible);
        };
        if eligibility.block_id != install.block_id || eligibility.revision != install.revision {
            return Err(InstallRejection::FenceMismatch);
        }
        if !eligibility.language.is_supported() {
            return Err(InstallRejection::UnsupportedLanguage);
        }
        if eligibility.doc_bytes_len > MAX_DIAGRAM_DOCUMENT_BYTES {
            return Err(InstallRejection::DocumentTooLarge);
        }

        // All checks passed: install atomically without mutating prior view on any rejection
        let state = install
            .preview_state
            .unwrap_or(PreviewState::Rendered(install.rendered));
        self.latest_state = Some(state);
        self.active_screen_rect = Some(install.screen_rect);
        self.resolved_generation = Some(self.projection_generation);
        Ok(())
    }

    fn validate_install_payload(
        install: &RenderedPreviewInstall,
        effective_max_bytes: usize,
        effective_max_lines: usize,
    ) -> Result<(), InstallRejection> {
        if let Some(state) = &install.preview_state {
            match state {
                PreviewState::RenderedImage {
                    fallback_text,
                    path,
                } => {
                    if fallback_text.len() > effective_max_bytes {
                        return Err(InstallRejection::PayloadLengthExceedsLimit);
                    }
                    if fallback_text.lines().count() > effective_max_lines {
                        return Err(InstallRejection::OutputLinesExceedLimit);
                    }
                    if let Ok(meta) = std::fs::metadata(path) {
                        if meta.len() > HARD_MAX_OUTPUT_BYTES as u64 {
                            return Err(InstallRejection::PayloadLengthExceedsLimit);
                        }
                    }
                }
                PreviewState::SourceWithHint { hint } => {
                    if hint.len() > effective_max_bytes {
                        return Err(InstallRejection::PayloadLengthExceedsLimit);
                    }
                }
                PreviewState::Rendered(rendered) => {
                    if rendered.len() > effective_max_bytes {
                        return Err(InstallRejection::PayloadLengthExceedsLimit);
                    }
                    if rendered.capacity() > effective_max_bytes {
                        return Err(InstallRejection::PayloadCapacityExceedsLimit);
                    }
                    if rendered.lines().count() > effective_max_lines {
                        return Err(InstallRejection::OutputLinesExceedLimit);
                    }
                }
                _ => {}
            }
        } else {
            if install.rendered.len() > effective_max_bytes {
                return Err(InstallRejection::PayloadLengthExceedsLimit);
            }
            if install.rendered.capacity() > effective_max_bytes {
                return Err(InstallRejection::PayloadCapacityExceedsLimit);
            }
            if install.rendered.lines().count() > effective_max_lines {
                return Err(InstallRejection::OutputLinesExceedLimit);
            }
        }
        Ok(())
    }

    /// Hit tests a screen coordinate against the active preview (DAC03, DCR01, DCR02).
    ///
    /// Clicks on synthetic previews resolve to canonical semantic anchors rather than
    /// computing erroneous byte positions from synthetic cells.
    /// Returns `Ignore` if:
    /// - Preview is not in an active `Rendered` state.
    /// - Current projection generation does not match the resolution generation (stale map).
    /// - Coordinates fall outside the active screen bounding rectangle.
    #[must_use]
    pub fn hit_test(&self, screen_row: u16, screen_col: u16) -> DiagramHitAction {
        // Must match active resolution generation (DCR02)
        if self.resolved_generation != Some(self.projection_generation) {
            return DiagramHitAction::Ignore;
        }

        let Some(fence) = &self.tracked_fence else {
            return DiagramHitAction::Ignore;
        };

        // Must fall within valid screen bounds (DCR01)
        let Some(rect) = &self.active_screen_rect else {
            return DiagramHitAction::Ignore;
        };
        if !rect.contains(screen_row, screen_col) {
            return DiagramHitAction::Ignore;
        }

        // If preview is in Rendered, RenderedImage, or SourceWithHint state, click reveals raw source at opening fence
        if matches!(
            self.latest_state,
            Some(
                PreviewState::Rendered(_)
                    | PreviewState::RenderedImage { .. }
                    | PreviewState::SourceWithHint { .. }
            )
        ) {
            return DiagramHitAction::RevealCanonicalAnchor {
                anchor_line: fence.start_line,
            };
        }

        DiagramHitAction::Ignore
    }

    /// Marks the tracked fence as awaiting an asynchronous render (F-012-STA-01).
    pub fn mark_render_pending(&mut self, prior_cache: Option<String>) {
        if !self.is_enabled() {
            return;
        }
        self.latest_state = Some(PreviewState::Pending { prior_cache });
    }

    /// Applies a worker render completion without mutating the document rope (F-012-UBI-01, F-012-UNW-01).
    pub fn apply_async_render_completion(
        &mut self,
        outcome: Result<String, DiagramError>,
        install: RenderedPreviewInstall,
    ) {
        if !self.is_enabled() || self.is_focused {
            return;
        }
        match outcome {
            Ok(rendered) => {
                let mut install = install;
                install.rendered = rendered;
                let _ = self.install_rendered_preview(install);
            }
            Err(err) => {
                self.latest_state = Some(PreviewState::Error(err));
            }
        }
    }

    /// Current preview presentation state, if any.
    #[must_use]
    pub fn latest_preview_state(&self) -> Option<&PreviewState> {
        self.latest_state.as_ref()
    }

    /// Called on document switch or close: clears transient diagram state (DCR04).
    pub fn on_document_closed(&mut self) {
        self.tracked_fence = None;
        self.is_focused = false;
        self.latest_state = None;
        self.active_screen_rect = None;
        self.resolved_generation = None;
        self.resolved_eligibility = None;
        let _ = self.invalidate_projection();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_fence(lang: &str) -> TrackedFence {
        TrackedFence::new(1, 5, 12, lang, BufferRevision::from_u64(1))
    }

    fn sample_install(block_id: u64, revision: u64, gen: u64, cols: u16) -> RenderedPreviewInstall {
        RenderedPreviewInstall {
            block_id,
            revision: BufferRevision::from_u64(revision),
            projection_generation: gen,
            columns: cols,
            rendered: "rendered visual".to_string(),
            screen_rect: ScreenRect {
                start_row: 5,
                end_row: 10,
                start_col: 0,
                end_col: 40,
            },
            preview_state: None,
        }
    }

    #[test]
    fn controller_defaults_to_disabled() {
        let controller = DiagramController::new();
        assert!(!controller.is_enabled());
        assert_eq!(controller.projection_generation(), 0);
    }

    #[test]
    fn set_enabled_increments_generation() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);
        assert!(controller.is_enabled());
        assert_eq!(controller.projection_generation(), 1);
    }

    #[test]
    fn focus_entry_reveals_raw_source() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let raw = "graph TD\nA-->B";

        // Unfocused resolve
        let state = controller.resolve(fence, raw, 100);
        assert_eq!(state, PreviewState::RawSource(String::new()));

        // User moves focus into diagram fence (F-012-EVT-02)
        controller.set_focus(true);
        assert!(controller.is_focused());
        assert!(controller.projection_generation() > 1);

        let state_focused = controller.resolve(fence, raw, 100);
        assert_eq!(state_focused, PreviewState::RawSource(String::new()));
    }

    #[test]
    fn large_document_degrades_to_raw_source() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let raw = "graph TD\nA-->B";

        assert!(!controller.is_eligible(MAX_DIAGRAM_DOCUMENT_BYTES + 1, "mermaid"));
        let state = controller.resolve(fence, raw, MAX_DIAGRAM_DOCUMENT_BYTES + 100);
        assert_eq!(state, PreviewState::RawSource(String::new()));
    }

    #[test]
    fn unsupported_language_degrades_to_raw_source() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("unsupported_lang");
        let raw = "some text";

        assert!(!controller.is_eligible(100, "unsupported_lang"));
        let state = controller.resolve(fence, raw, 100);
        assert_eq!(state, PreviewState::RawSource(String::new()));
    }

    #[test]
    fn geometry_update_increments_generation() {
        let mut controller = DiagramController::new();
        let initial_gen = controller.projection_generation();
        controller.update_geometry(120, 40);
        assert!(controller.projection_generation() > initial_gen);
    }

    #[test]
    fn hit_test_enforces_spatial_bounds() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);
        assert!(controller.install_rendered_preview(install).is_ok());

        // Click inside rect -> matches anchor
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );

        // Click above rect -> Ignore
        assert_eq!(controller.hit_test(4, 20), DiagramHitAction::Ignore);
        // Click below rect -> Ignore
        assert_eq!(controller.hit_test(11, 20), DiagramHitAction::Ignore);
        // Click to right of rect -> Ignore
        assert_eq!(controller.hit_test(7, 45), DiagramHitAction::Ignore);
    }

    #[test]
    fn invalidation_retires_active_hit_mapping() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);
        assert!(controller.install_rendered_preview(install).is_ok());

        // Active hit test succeeds
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );

        // Invalidate geometry/view
        controller.update_geometry(100, 30);

        // Formerly valid cell is now non-actionable (DCR02)
        assert_eq!(controller.hit_test(7, 20), DiagramHitAction::Ignore);
    }

    #[test]
    fn document_closed_resets_state() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);
        assert!(controller.tracked_fence.is_some());

        controller.on_document_closed();
        assert!(controller.tracked_fence.is_none());
        assert!(!controller.is_focused());
        assert_eq!(controller.hit_test(7, 20), DiagramHitAction::Ignore);
    }

    #[test]
    fn geometry_bounds_and_area_limits() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        // Standard 80x24 is eligible
        assert!(controller.is_eligible(100, "mermaid"));

        // Column lower bound (< 4)
        controller.update_geometry(3, 24);
        assert!(!controller.is_eligible(100, "mermaid"));

        // Column upper bound (> 512)
        controller.update_geometry(513, 24);
        assert!(!controller.is_eligible(100, "mermaid"));

        // Row zero
        controller.update_geometry(80, 0);
        assert!(!controller.is_eligible(100, "mermaid"));

        // Area exceeding 65536
        controller.update_geometry(500, 200); // 100,000 cells
        assert!(!controller.is_eligible(100, "mermaid"));
    }

    #[test]
    fn generation_exhaustion_fails_closed() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);
        controller.projection_generation = u64::MAX;

        // Invalidation detects overflow and returns typed error
        let err = controller.invalidate_projection();
        assert_eq!(err, Err(GenerationError::Exhausted));

        // Counter does NOT wrap to 0
        assert_eq!(controller.projection_generation(), u64::MAX);

        // Controller fails closed permanently
        assert!(!controller.is_eligible(100, "mermaid"));
    }

    #[test]
    fn install_rejects_stale_generation() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let old_gen = controller.projection_generation();
        // View geometry changes, advancing generation
        controller.update_geometry(100, 30);

        // Installing preview from old generation is rejected
        let install = sample_install(1, 1, old_gen, 100);
        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::StaleGeneration)
        );
        assert_eq!(controller.hit_test(7, 20), DiagramHitAction::Ignore);
    }

    #[test]
    fn install_rejects_fence_or_revision_mismatch() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence_a = sample_fence("mermaid"); // block_id 1, rev 1
        let _ = controller.resolve(fence_a, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();

        // Mismatched block_id 2
        let install_wrong_block = sample_install(2, 1, gen, 80);
        assert_eq!(
            controller.install_rendered_preview(install_wrong_block),
            Err(InstallRejection::FenceMismatch)
        );

        // Mismatched revision 2
        let install_wrong_rev = sample_install(1, 2, gen, 80);
        assert_eq!(
            controller.install_rendered_preview(install_wrong_rev),
            Err(InstallRejection::FenceMismatch)
        );
    }

    #[test]
    fn install_rejects_when_focused() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);

        // Transition to focused state
        controller.set_focus(true);

        // Otherwise-valid install rejected due to focus
        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::Focused)
        );
    }

    #[test]
    fn install_rejects_when_disabled_or_exhausted() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);
        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);

        // 1. Otherwise-valid install rejected when disabled
        controller.set_enabled(false);
        assert_eq!(
            controller.install_rendered_preview(install.clone()),
            Err(InstallRejection::Disabled)
        );

        // 2. Re-enable, re-resolve, then exhaust counter
        controller.set_enabled(true);
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);
        controller.projection_generation = u64::MAX;
        let _ = controller.invalidate_projection();

        let exhausted_gen = controller.projection_generation();
        let install_exhausted = sample_install(1, 1, exhausted_gen, 80);
        assert_eq!(
            controller.install_rendered_preview(install_exhausted),
            Err(InstallRejection::GenerationExhausted)
        );
    }

    #[test]
    fn install_rejects_invalid_bounds_or_oversized_payload() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);
        let gen = controller.projection_generation();

        // ScreenRect exceeds rows (start_row 30 > 24)
        let mut install_bad_row = sample_install(1, 1, gen, 80);
        install_bad_row.screen_rect.end_row = 30;
        assert_eq!(
            controller.install_rendered_preview(install_bad_row),
            Err(InstallRejection::InvalidBounds)
        );

        // ScreenRect exceeds cols (end_col 90 > 80)
        let mut install_bad_col = sample_install(1, 1, gen, 80);
        install_bad_col.screen_rect.end_col = 90;
        assert_eq!(
            controller.install_rendered_preview(install_bad_col),
            Err(InstallRejection::InvalidBounds)
        );

        // Oversized payload exceeding max_source_bytes
        let mut install_oversized = sample_install(1, 1, gen, 80);
        install_oversized.rendered = "x".repeat(controller.config().max_source_bytes + 1);
        assert_eq!(
            controller.install_rendered_preview(install_oversized),
            Err(InstallRejection::PayloadLengthExceedsLimit)
        );
    }

    // F76-01: install rejected when resolved language is unsupported (e.g. "python")
    #[test]
    fn install_rejects_unsupported_language() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence_python = sample_fence("python");
        let _ = controller.resolve(fence_python, "print('hello')", 100);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);

        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::UnsupportedLanguage)
        );
        assert_eq!(controller.hit_test(7, 20), DiagramHitAction::Ignore);
    }

    // F76-01: install rejected when resolved document size exceeds degradation limit (>50 MiB)
    #[test]
    fn install_rejects_document_too_large() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", MAX_DIAGRAM_DOCUMENT_BYTES + 1);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);

        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::DocumentTooLarge)
        );
        assert_eq!(controller.hit_test(7, 20), DiagramHitAction::Ignore);
    }

    // F76-01: install succeeds at exact document boundary (50 MiB) with supported language
    #[test]
    fn install_accepts_exact_document_boundary() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", MAX_DIAGRAM_DOCUMENT_BYTES);

        let gen = controller.projection_generation();
        let install = sample_install(1, 1, gen, 80);

        assert!(controller.install_rendered_preview(install).is_ok());
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );
    }

    // F76-02: install rejected when rendered String capacity exceeds limit despite short length
    #[test]
    fn install_rejects_payload_capacity_exceeds_limit() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let mut install = sample_install(1, 1, gen, 80);
        // String has small length (1 byte) but huge capacity (16 MiB)
        let mut huge_capacity_string = String::with_capacity(16 * 1024 * 1024);
        huge_capacity_string.push('x');
        install.rendered = huge_capacity_string;

        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::PayloadCapacityExceedsLimit)
        );
    }

    // F76-02: install rejected when rendered output lines exceed configured limit
    #[test]
    fn install_rejects_output_lines_exceed_limit() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let mut install = sample_install(1, 1, gen, 80);

        // Generate lines exceeding config.max_output_lines (default 200)
        install.rendered = "line\n".repeat(controller.config().max_output_lines + 1);

        assert_eq!(
            controller.install_rendered_preview(install),
            Err(InstallRejection::OutputLinesExceedLimit)
        );
    }

    // F76-02: rejected install preserves prior installed view, hit test mapping, and state
    #[test]
    fn install_rejection_preserves_prior_view() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);

        let gen = controller.projection_generation();
        let valid_install = sample_install(1, 1, gen, 80);

        // Install valid preview
        assert!(controller.install_rendered_preview(valid_install).is_ok());
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );

        // Capture exact prior state before rejection attempt (7E5-01 review strengthening)
        let prior_state = controller.latest_state.clone();
        let prior_rect = controller.active_screen_rect;
        let prior_gen = controller.resolved_generation;
        let prior_eligibility = controller.resolved_eligibility;
        let prior_fence = controller.tracked_fence;

        assert_eq!(
            prior_state,
            Some(PreviewState::Rendered("rendered visual".to_string()))
        );
        assert_eq!(
            prior_rect,
            Some(ScreenRect {
                start_row: 5,
                end_row: 10,
                start_col: 0,
                end_col: 40,
            })
        );
        assert_eq!(prior_gen, Some(gen));
        assert!(prior_eligibility.is_some());

        // Attempt second install with distinct invalid payload and rectangle
        let mut invalid_install = sample_install(1, 1, gen, 80);
        let mut huge_cap = String::with_capacity(16 * 1024 * 1024);
        huge_cap.push_str("distinct invalid mutated payload");
        invalid_install.rendered = huge_cap;
        invalid_install.screen_rect = ScreenRect {
            start_row: 1,
            end_row: 3,
            start_col: 10,
            end_col: 20,
        };

        assert_eq!(
            controller.install_rendered_preview(invalid_install),
            Err(InstallRejection::PayloadCapacityExceedsLimit)
        );

        // Exact equality check: prior view, rectangle, generation, eligibility, and fence remain untouched
        assert_eq!(controller.latest_state, prior_state);
        assert_eq!(controller.active_screen_rect, prior_rect);
        assert_eq!(controller.resolved_generation, prior_gen);
        assert_eq!(controller.resolved_eligibility, prior_eligibility);
        assert_eq!(controller.tracked_fence, prior_fence);

        // Prior hit map remains valid and actionable
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );
        // Rejected rectangle was never installed into hit map
        assert_eq!(controller.hit_test(2, 15), DiagramHitAction::Ignore);
    }

    // 7E5-01: install with current generation after invalidation is rejected before re-resolve
    #[test]
    fn current_generation_install_after_invalidation_requires_reresolve() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);

        let fence = sample_fence("mermaid");
        let _ = controller.resolve(fence, "graph TD\nA-->B", 100);
        let gen_before_invalidation = controller.projection_generation();

        // Invalidate projection (e.g. document edit, resize, or explicit invalidation)
        // Advances generation and retires resolved_eligibility
        assert!(controller.invalidate_projection().is_ok());
        let current_gen = controller.projection_generation();
        assert!(current_gen > gen_before_invalidation);
        assert!(controller.resolved_eligibility.is_none());

        // Attempt install matching the NEW generation before re-resolve.
        // Even though install.projection_generation matches current_gen,
        // it must be rejected with ResolutionIneligible because eligibility was cleared.
        let install_current_gen_unresolved = sample_install(1, 1, current_gen, 80);
        assert_eq!(
            controller.install_rendered_preview(install_current_gen_unresolved),
            Err(InstallRejection::ResolutionIneligible)
        );

        // Re-resolve the fence at current state, restoring eligibility for current_gen
        let fence_reresolve = sample_fence("mermaid");
        let _ = controller.resolve(fence_reresolve, "graph TD\nA-->B", 100);
        assert_eq!(controller.projection_generation(), current_gen);
        assert!(controller.resolved_eligibility.is_some());

        // Install with matching current generation now succeeds
        let valid_install = sample_install(1, 1, current_gen, 80);
        assert!(controller.install_rendered_preview(valid_install).is_ok());
        assert_eq!(
            controller.hit_test(7, 20),
            DiagramHitAction::RevealCanonicalAnchor { anchor_line: 5 }
        );
    }

    // F76-02: oversized language tag is treated as unsupported without heap allocation
    #[test]
    fn oversized_tag_treated_as_unsupported_without_allocation() {
        let huge_tag = "a".repeat(1024);
        let parsed = BoundedDiagramLanguage::parse(&huge_tag);
        assert_eq!(parsed, BoundedDiagramLanguage::Unsupported);
        assert!(!parsed.is_supported());
    }

    // 7E5-01: raw 64-byte padded tag within HARD_MAX_TAG_BYTES is accepted after trim
    #[test]
    fn tag_raw_64_padded_mermaid_accepted() {
        let tag = format!("{}mermaid", " ".repeat(57));
        assert_eq!(tag.len(), HARD_MAX_TAG_BYTES);
        let parsed = BoundedDiagramLanguage::parse(&tag);
        assert_eq!(parsed, BoundedDiagramLanguage::Mermaid);
        assert!(parsed.is_supported());
    }

    // 7E5-01: raw 65-byte padded tag exceeding HARD_MAX_TAG_BYTES is rejected before trim
    #[test]
    fn tag_raw_65_padded_mermaid_rejected() {
        let tag = format!("{}mermaid", " ".repeat(58));
        assert_eq!(tag.len(), 65);
        let parsed = BoundedDiagramLanguage::parse(&tag);
        assert_eq!(parsed, BoundedDiagramLanguage::Unsupported);
        assert!(!parsed.is_supported());
    }

    // 7E5-01: oversized whitespace-only tag exceeding HARD_MAX_TAG_BYTES is rejected without trim scan
    #[test]
    fn tag_oversized_whitespace_only_rejected() {
        let tag = " ".repeat(65);
        assert_eq!(tag.len(), 65);
        let parsed = BoundedDiagramLanguage::parse(&tag);
        assert_eq!(parsed, BoundedDiagramLanguage::Unsupported);
        assert!(!parsed.is_supported());
    }

    // 7E5-01: short whitespace-padded and case-insensitive Mermaid tag is accepted
    #[test]
    fn tag_short_padded_mermaid_accepted() {
        let tag = "  MerMaid \t";
        assert!(tag.len() <= HARD_MAX_TAG_BYTES);
        let parsed = BoundedDiagramLanguage::parse(tag);
        assert_eq!(parsed, BoundedDiagramLanguage::Mermaid);
        assert!(parsed.is_supported());
    }

    // F76-02: raised config limits are clamped to hard ceilings
    #[test]
    fn raised_config_source_bytes_clamped_to_hard_ceiling() {
        let raised_config = DiagramConfig {
            enabled: true,
            timeout: std::time::Duration::from_millis(500),
            max_source_bytes: 100 * 1024 * 1024, // 100 MiB (exceeds HARD_MAX_SOURCE_BYTES)
            max_output_lines: 50_000,            // 50,000 lines (exceeds HARD_MAX_OUTPUT_LINES)
            text_fallback: true,
            external_renderer: None,
        };

        let controller = DiagramController::with_config(raised_config);
        assert_eq!(controller.config().max_source_bytes, HARD_MAX_SOURCE_BYTES);
        assert_eq!(controller.config().max_output_lines, HARD_MAX_OUTPUT_LINES);
    }

    // traceability: untraced - issue #474 install rendered image preview in diagram controller
    #[test]
    fn test_install_rendered_image_preview() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);
        controller.update_geometry(80, 24);
        let fence = sample_fence("mermaid");
        controller.resolve(fence, "graph TD\nA-->B", 100);

        let mut install = sample_install(1, 1, 1, 80);
        let temp_png =
            crate::test_tmp::temp_dir().join(format!("test-img-{}.png", std::process::id()));
        std::fs::write(&temp_png, "fake-bytes").unwrap();
        install.preview_state = Some(PreviewState::RenderedImage {
            path: temp_png.clone(),
            fallback_text: "fallback".to_string(),
        });

        assert!(controller.install_rendered_preview(install).is_ok());
        match controller.latest_preview_state() {
            Some(PreviewState::RenderedImage { path, .. }) => {
                assert_eq!(path, &temp_png);
            }
            other => panic!("expected RenderedImage, got {other:?}"),
        }
        let _ = std::fs::remove_file(temp_png);
    }

    // traceability: untraced - issue #474 install source with hint preview in diagram controller
    #[test]
    fn test_install_source_with_hint_preview() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);
        controller.update_geometry(80, 24);
        let fence = sample_fence("mermaid");
        controller.resolve(fence, "graph TD\nA-->B", 100);

        let mut install = sample_install(1, 1, 1, 80);
        install.preview_state = Some(PreviewState::SourceWithHint {
            hint: "Renderer unavailable".to_string(),
        });

        assert!(controller.install_rendered_preview(install).is_ok());
        match controller.latest_preview_state() {
            Some(PreviewState::SourceWithHint { hint }) => {
                assert!(hint.contains("Renderer unavailable"));
            }
            other => panic!("expected SourceWithHint, got {other:?}"),
        }
    }

    // traceability: untraced - issue #474 hit test reveals canonical anchor on image or hint
    #[test]
    fn test_hit_test_reveals_anchor_on_image_or_hint() {
        let mut controller = DiagramController::new();
        controller.set_enabled(true);
        controller.update_geometry(80, 24);
        let fence = sample_fence("mermaid");
        controller.resolve(fence, "graph TD\nA-->B", 100);

        let mut install = sample_install(1, 1, 1, 80);
        install.preview_state = Some(PreviewState::SourceWithHint {
            hint: "Hint".to_string(),
        });
        controller.install_rendered_preview(install).unwrap();

        // Hit inside active screen rect (5..=10, 0..=40)
        let action = controller.hit_test(6, 10);
        assert_eq!(
            action,
            DiagramHitAction::RevealCanonicalAnchor {
                anchor_line: fence.start_line,
            }
        );
    }
}
