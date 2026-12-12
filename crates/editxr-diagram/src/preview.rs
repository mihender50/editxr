//! Diagram Preview Engine and Terminal Renderer (F-012).
//!
//! Enforces:
//! - F-012-UBI-01: Canonical source, revision, capability, and single-writer invariants preserved.
//! - F-012-UBI-02: User-visible diagram preview consistent with current buffer revision.
//! - F-012-EVT-01: Bounded render scheduled on unfocused diagram change.
//! - F-012-EVT-02: Immediate replacement with raw source when focus enters diagram.
//! - F-012-STA-01: Valid prior cache or subtle placeholder shown while render in progress.
//! - F-012-UNW-01: Safe timeout and rejection handling without arbitrary shell execution.

use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Diagram language supported for preview.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DiagramLanguage {
    /// Mermaid diagram (`mermaid`).
    Mermaid,
    /// Other diagram language.
    Other(String),
}

impl DiagramLanguage {
    /// Parses language tag from markdown code fence.
    #[must_use]
    pub fn parse(tag: &str) -> Self {
        let clean = tag.trim().to_ascii_lowercase();
        if clean == "mermaid" {
            Self::Mermaid
        } else {
            Self::Other(clean)
        }
    }

    /// Whether this diagram language supports terminal preview.
    #[must_use]
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Mermaid)
    }
}

/// Errors during diagram preview rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagramError {
    /// Renderer timed out (F-012-UNW-01).
    Timeout(Duration),
    /// Diagram source or output dimensions exceed safe bounds.
    Oversized {
        /// Reason for oversized rejection.
        reason: String,
    },
    /// Syntax or parse rejection by renderer.
    Rejected(String),
    /// Diagram renderer capability disabled or unavailable.
    Unavailable,
}

/// Status of a diagram preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewState {
    /// Render in progress with optional prior cached version (F-012-STA-01).
    Pending {
        /// Prior valid cached preview text, if available.
        prior_cache: Option<String>,
    },
    /// Successfully rendered terminal preview.
    Rendered(String),
    /// Successfully rendered image preview (e.g. via Kitty image protocol).
    RenderedImage {
        /// Path to the rendered image file on disk.
        path: PathBuf,
        /// Fallback text when image rendering protocol is unsupported.
        fallback_text: String,
    },
    /// Source view displayed alongside an informative hint when no renderer is available.
    SourceWithHint {
        /// Informative hint explaining missing renderer or install instructions.
        hint: String,
    },
    /// Render failed or timed out with actionable placeholder.
    Error(DiagramError),
    /// Block is focused, showing raw source text (F-012-EVT-02).
    RawSource(String),
}

/// Configurable diagram renderer capabilities and limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramConfig {
    /// Whether diagram preview is enabled.
    pub enabled: bool,
    /// Maximum execution time allowed for rendering.
    pub timeout: Duration,
    /// Maximum diagram source bytes allowed.
    pub max_source_bytes: usize,
    /// Maximum rendered lines allowed.
    pub max_output_lines: usize,
    /// Whether to fall back to ASCII text preview when image rendering is unavailable.
    pub text_fallback: bool,
    /// Optional command string or path to an external mermaid renderer (e.g. `mmdc`).
    pub external_renderer: Option<String>,
}

impl Default for DiagramConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            timeout: Duration::from_millis(500),
            max_source_bytes: 65_536,
            max_output_lines: 200,
            text_fallback: true,
            external_renderer: None,
        }
    }
}

/// Diagram preview manager holding cache and executing safe renders.
#[derive(Debug, Default)]
pub struct DiagramManager {
    config: DiagramConfig,
    cache: HashMap<String, PreviewState>,
    temp_dir: Option<TempDir>,
    runtime_dirs: Vec<PathBuf>,
}

impl DiagramManager {
    /// Creates a new diagram manager with default config.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a diagram manager with custom configuration.
    #[must_use]
    pub fn with_config(config: DiagramConfig) -> Self {
        Self {
            config,
            cache: HashMap::new(),
            temp_dir: None,
            runtime_dirs: Vec::new(),
        }
    }

    /// The configuration this manager was built with.
    #[must_use]
    pub fn config(&self) -> &DiagramConfig {
        &self.config
    }

    /// Returns the temporary directory path if initialized.
    #[must_use]
    pub fn temp_dir(&self) -> Option<&Path> {
        self.temp_dir.as_ref().map(TempDir::path)
    }

    /// Evaluates what to display for a diagram block based on focus and render state.
    pub fn resolve_display(
        &mut self,
        source: &str,
        language: &DiagramLanguage,
        is_focused: bool,
    ) -> PreviewState {
        // F-012-EVT-02: When focus enters diagram, replace with raw source immediately
        if is_focused {
            return PreviewState::RawSource(source.to_string());
        }

        // Check if renderer capability is enabled
        if !self.config.enabled || !language.is_supported() {
            return PreviewState::Error(DiagramError::Unavailable);
        }

        // F-012-UNW-01: Check oversized bounds
        if source.len() > self.config.max_source_bytes {
            return PreviewState::Error(DiagramError::Oversized {
                reason: format!(
                    "Source length {} exceeds maximum limit {}",
                    source.len(),
                    self.config.max_source_bytes
                ),
            });
        }

        // Check cache
        if let Some(cached) = self.cache.get(source) {
            return cached.clone();
        }

        // If external renderer is configured, attempt rendering image with zero network
        if let Some(renderer_cmd) = self.config.external_renderer.clone() {
            let Some(sandbox) = crate::sandbox::Sandbox::detect() else {
                let hint = "Mermaid external renderer disabled: no working sandbox (sandbox-exec or bubblewrap) available for network isolation".to_string();
                let state = PreviewState::SourceWithHint { hint };
                self.cache.insert(source.to_string(), state.clone());
                return state;
            };

            let temp_dir = match self.ensure_temp_dir() {
                Ok(dir) => dir,
                Err(err) => return PreviewState::Error(err),
            };
            let hash = {
                use std::hash::{DefaultHasher, Hasher};
                let mut hasher = DefaultHasher::new();
                hasher.write(source.as_bytes());
                hasher.finish()
            };
            // Each render gets its own fresh 0700 subdirectory; only that is
            // ever bound into the sandbox, so a hostile later render cannot
            // touch the output of an earlier, already validated one.
            let Ok(render_dir) = fresh_render_dir(&temp_dir, hash) else {
                return PreviewState::Error(DiagramError::Unavailable);
            };
            // Removes this render's own directory on every exit path
            // (including panics) unless the render succeeds.
            let mut render_guard = RenderDirGuard::new(render_dir.clone());
            let output_png = render_dir.join(format!("mermaid-{hash:016x}.png"));

            let render_result = invoke_sandboxed_mermaid_renderer(
                &sandbox,
                &renderer_cmd,
                source,
                &output_png,
                self.config.timeout,
                &self.runtime_dirs,
            );

            match render_result {
                Ok(()) => {
                    render_guard.keep();
                    let fallback_text = if self.config.text_fallback {
                        render_mermaid_ascii(source, &self.config).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let state = PreviewState::RenderedImage {
                        path: output_png,
                        fallback_text,
                    };
                    self.cache.insert(source.to_string(), state.clone());
                    return state;
                }
                Err(DiagramError::Timeout(d)) => {
                    return PreviewState::Error(DiagramError::Timeout(d));
                }
                Err(DiagramError::Oversized { reason }) => {
                    return PreviewState::Error(DiagramError::Oversized { reason });
                }
                Err(DiagramError::Rejected(msg)) => {
                    return PreviewState::Error(DiagramError::Rejected(msg));
                }
                Err(DiagramError::Unavailable) => {
                    // Renderer command unavailable: proceed to fallback check below
                }
            }
        }

        // Diagram kinds the built-in renderer does not draw stay source-with-hint.
        if let Some(hint) = other_kind_hint(source).filter(|_| self.config.text_fallback) {
            let state = PreviewState::SourceWithHint { hint };
            self.cache.insert(source.to_string(), state.clone());
            return state;
        }

        // If text fallback is enabled, produce pure safe ASCII preview
        if self.config.text_fallback {
            match render_mermaid_ascii(source, &self.config) {
                Ok(rendered) => {
                    let state = PreviewState::Rendered(rendered);
                    self.cache.insert(source.to_string(), state.clone());
                    state
                }
                Err(err) => PreviewState::Error(err),
            }
        } else {
            // Source view plus informative hint when no renderer is available
            let hint = "Mermaid renderer unavailable (install @mermaid-js/mermaid-cli)".to_string();
            let state = PreviewState::SourceWithHint { hint };
            self.cache.insert(source.to_string(), state.clone());
            state
        }
    }

    /// Simulates a background render lifecycle returning pending state while in flight.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn start_pending_render(&self, old_source: Option<&str>) -> PreviewState {
        let prior_cache = old_source.and_then(|s| match self.cache.get(s) {
            Some(PreviewState::Rendered(text)) => Some(text.clone()),
            Some(PreviewState::RenderedImage { fallback_text, .. }) => Some(fallback_text.clone()),
            _ => None,
        });
        PreviewState::Pending { prior_cache }
    }

    /// Invalidate cache for source.
    #[cfg(test)]
    pub(crate) fn invalidate(&mut self, source: &str) {
        if let Some(PreviewState::RenderedImage { path, .. }) = self.cache.remove(source) {
            let _ = std::fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                // Per-render directory; non-recursive so it only goes if empty.
                let _ = std::fs::remove_dir(parent);
            }
        }
    }

    fn ensure_temp_dir(&mut self) -> Result<PathBuf, DiagramError> {
        if let Some(dir) = &self.temp_dir {
            if dir.path().exists() {
                return Ok(dir.path().to_path_buf());
            }
        }
        let dir = TempDir::new().map_err(|_| DiagramError::Unavailable)?;
        let path = dir.path().to_path_buf();
        self.temp_dir = Some(dir);
        Ok(path)
    }
}

/// RAII cleanup for one render's private directory. Removes only that
/// directory (std `remove_dir_all` does not follow symlinks) unless kept.
struct RenderDirGuard {
    path: PathBuf,
    keep: bool,
}

impl RenderDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for RenderDirGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Creates a fresh, unique, owner-only (0700) per-render subdirectory.
fn fresh_render_dir(parent: &Path, hash: u64) -> Result<PathBuf, std::io::Error> {
    let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = parent.join(format!("r{id:08x}-{hash:016x}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(&path)?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(&path)?;
    }
    Ok(path)
}

/// Total bytes under `dir` without following symlinks (bounded depth).
fn dir_size_nofollow(dir: &Path, depth: u8) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if meta.file_type().is_dir() {
            if depth > 0 {
                total = total.saturating_add(dir_size_nofollow(&entry.path(), depth - 1));
            }
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Upper bound for everything a renderer may leave in its per-render directory.
const MAX_RENDER_DIR_BYTES: u64 = 8 * 1024 * 1024;

/// Private temporary directory with mode 0700 (owner-only) and unpredictable name.
#[derive(Debug)]
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a new private temporary directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created or filesystem permissions cannot be set.
    pub fn new() -> Result<Self, std::io::Error> {
        let mut random_bytes = [0u8; 16];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = std::io::Read::read_exact(&mut f, &mut random_bytes);
        } else {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            random_bytes[..8].copy_from_slice(&nanos.to_le_bytes()[..8]);
            random_bytes[8..].copy_from_slice(&id.to_le_bytes()[..8]);
        }
        let mut hex = String::with_capacity(32);
        for b in random_bytes {
            let _ = write!(hex, "{b:02x}");
        }
        let path = std::env::temp_dir().join(format!("editxr-mermaid-{hex}"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.mode(0o700);
            builder.create(&path)?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir(&path)?;
        }

        Ok(Self { path })
    }

    /// Path to the temporary directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Kills the entire process group for a child process.
fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    {
        let pid = child.id();
        let _ = std::process::Command::new("/bin/kill")
            .arg("-9")
            .arg(format!("-{pid}"))
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "macos")]
const SYSTEM_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[cfg(target_os = "macos")]
pub(crate) fn system_sandbox_exec() -> Option<&'static Path> {
    let path = Path::new(SYSTEM_SANDBOX_EXEC);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// Invokes external Mermaid renderer under sandboxed restrictions:
/// - Zero network (macOS sandbox-exec deny network or Linux bwrap --unshare-all, proxy blockers, opt-in config)
/// - Bounded output size (1 MiB ceiling enforced while reading/writing)
/// - Timeout enforcement with process group termination
fn invoke_sandboxed_mermaid_renderer(
    sandbox: &crate::sandbox::Sandbox,
    renderer_cmd: &str,
    source: &str,
    output_png: &Path,
    timeout: Duration,
    runtime_dirs: &[PathBuf],
) -> Result<(), DiagramError> {
    let args: Vec<&str> = renderer_cmd.split_whitespace().collect();
    if args.is_empty() {
        return Err(DiagramError::Unavailable);
    }

    let program = Path::new(args[0]);
    if !program.is_absolute() {
        return Err(DiagramError::Rejected(
            "renderer binary path must be absolute".to_string(),
        ));
    }
    if !program.is_file() {
        return Err(DiagramError::Unavailable);
    }

    // The tempdir is shared read-write with the renderer: a previous run may
    // have left symlinks at our paths. Remove them and create exclusively so
    // the host never writes or reads through a renderer-planted link.
    let temp_input = output_png.with_extension("mmd");
    let _ = std::fs::remove_file(&temp_input);
    let _ = std::fs::remove_file(output_png);
    {
        use std::io::Write as _;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_input)
            .and_then(|mut f| f.write_all(source.as_bytes()));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp_input);
            return Err(DiagramError::Unavailable);
        }
    }

    let input_str = temp_input.to_string_lossy().into_owned();
    let output_str = output_png.to_string_lossy().into_owned();
    let mut renderer_args: Vec<&str> = args[1..].to_vec();
    renderer_args.extend(["-i", input_str.as_str(), "-o", output_str.as_str()]);
    let Some(tempdir) = output_png.parent() else {
        let _ = std::fs::remove_file(&temp_input);
        return Err(DiagramError::Unavailable);
    };
    let mut command = match sandbox.command(program, &renderer_args, tempdir, runtime_dirs) {
        Ok(command) => command,
        Err(reason) => {
            let _ = std::fs::remove_file(&temp_input);
            return Err(DiagramError::Rejected(reason));
        }
    };

    command.stdin(std::process::Stdio::null());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::null());

    let Ok(child) = command.spawn() else {
        let _ = std::fs::remove_file(&temp_input);
        return Err(DiagramError::Unavailable);
    };

    let wait_res = wait_for_child_bounded(child, output_png, timeout);
    let _ = std::fs::remove_file(&temp_input);
    // Size scan runs on every exit path, whatever the exit status was.
    if let Some(dir) = output_png.parent() {
        let used = dir_size_nofollow(dir, 4);
        if used > MAX_RENDER_DIR_BYTES {
            return Err(DiagramError::Oversized {
                reason: format!("renderer scratch output {used} bytes exceeds 8 MiB limit"),
            });
        }
    }
    wait_res?;
    validate_output_png(output_png)
}

/// Test-only alias; callers live under `#[cfg(unix)]` (symlink fixtures).
#[cfg(all(test, unix))]
pub(crate) fn validate_output_png_for_tests(path: &Path) -> Result<(), DiagramError> {
    validate_output_png(path)
}

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
const MAX_OUTPUT_BYTES_CAP: u64 = 1024 * 1024;

/// Re-validates a rendered image at the moment it is handed to the display
/// or image protocol: a regular file (never a symlink), at most 1 MiB, with PNG magic.
///
/// # Errors
///
/// Returns `Rejected`/`Oversized` when the path is not a regular, size-capped PNG file.
///
/// The renderer can write to the directory holding the image, so a previously
/// validated path must not be trusted later. The tempdir is
/// writable by the renderer, so the path may be a symlink to a host file: only
/// a regular file (not followed), within the size cap, with PNG magic passes.
pub fn validate_rendered_image(path: &Path) -> Result<(), DiagramError> {
    validate_output_png(path)
}

fn validate_output_png(path: &Path) -> Result<(), DiagramError> {
    use std::io::Read as _;
    let Ok(link_meta) = std::fs::symlink_metadata(path) else {
        return Err(DiagramError::Rejected(
            "output image was not generated".to_string(),
        ));
    };
    if !link_meta.file_type().is_file() {
        let _ = std::fs::remove_file(path);
        return Err(DiagramError::Rejected(
            "output image is not a regular file".to_string(),
        ));
    }
    if link_meta.len() > MAX_OUTPUT_BYTES_CAP {
        let _ = std::fs::remove_file(path);
        return Err(DiagramError::Oversized {
            reason: format!(
                "rendered image {} bytes exceeds 1 MiB limit",
                link_meta.len()
            ),
        });
    }
    let reject = |msg: &str| {
        let _ = std::fs::remove_file(path);
        Err(DiagramError::Rejected(msg.to_string()))
    };
    let Ok(mut file) = std::fs::File::open(path) else {
        return reject("output image unreadable");
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Guards a swap between the lstat above and the open.
        match file.metadata() {
            Ok(m) if m.dev() == link_meta.dev() && m.ino() == link_meta.ino() => {}
            _ => return reject("output image changed during validation"),
        }
    }
    let mut magic = [0u8; 8];
    if file.read_exact(&mut magic).is_err() || magic != PNG_MAGIC {
        return reject("output image is not a PNG");
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn wait_for_child_bounded(
    mut child: Child,
    output_png: &Path,
    timeout: Duration,
) -> Result<(), DiagramError> {
    const MAX_OUTPUT_BYTES: usize = 1024 * 1024; // 1 MiB
    let start = std::time::Instant::now();
    let poll_interval = Duration::from_millis(10);

    let (tx, rx) = std::sync::mpsc::channel();
    let stdout_handle = child.stdout.take();
    let reader_thread = std::thread::spawn(move || {
        if let Some(mut stdout) = stdout_handle {
            let mut total = 0usize;
            let mut buf = [0u8; 8192];
            loop {
                match std::io::Read::read(&mut stdout, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        total += n;
                        let exceed = total > MAX_OUTPUT_BYTES;
                        let _ = tx.send(Ok(buf[..n].to_vec()));
                        if exceed {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        break;
                    }
                }
            }
        }
    });

    let mut total_stdout_bytes = 0usize;
    let mut stdout_data = Vec::new();

    loop {
        // Drain stdout channel chunks
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Ok(chunk) => {
                    total_stdout_bytes += chunk.len();
                    if total_stdout_bytes > MAX_OUTPUT_BYTES {
                        kill_process_group(&mut child);
                        let _ = reader_thread.join();
                        let _ = std::fs::remove_file(output_png);
                        return Err(DiagramError::Oversized {
                            reason: format!(
                                "rendered output {total_stdout_bytes} bytes exceeds 1 MiB limit"
                            ),
                        });
                    }
                    stdout_data.extend_from_slice(&chunk);
                }
                Err(e) => {
                    kill_process_group(&mut child);
                    let _ = reader_thread.join();
                    let _ = std::fs::remove_file(output_png);
                    return Err(DiagramError::Rejected(format!("stdout read error: {e}")));
                }
            }
        }

        // Active check: file size on disk while child is writing
        if let Ok(meta) = std::fs::metadata(output_png) {
            #[allow(clippy::cast_possible_truncation)]
            if meta.len() > MAX_OUTPUT_BYTES as u64 {
                kill_process_group(&mut child);
                let _ = reader_thread.join();
                let _ = std::fs::remove_file(output_png);
                return Err(DiagramError::Oversized {
                    reason: format!("rendered image {} bytes exceeds 1 MiB limit", meta.len()),
                });
            }
        }

        // Check child exit status
        match child.try_wait() {
            Ok(Some(status)) => {
                let _ = reader_thread.join();
                // Drain any final chunks from channel
                while let Ok(msg) = rx.try_recv() {
                    if let Ok(chunk) = msg {
                        total_stdout_bytes += chunk.len();
                        if total_stdout_bytes > MAX_OUTPUT_BYTES {
                            let _ = std::fs::remove_file(output_png);
                            return Err(DiagramError::Oversized {
                                reason: format!(
                                    "rendered output {total_stdout_bytes} bytes exceeds 1 MiB limit"
                                ),
                            });
                        }
                        stdout_data.extend_from_slice(&chunk);
                    }
                }

                if !status.success() {
                    return Err(DiagramError::Rejected(
                        "renderer exited with non-zero status".to_string(),
                    ));
                }

                // If output was piped to stdout rather than directly to file
                if !stdout_data.is_empty()
                    && (!output_png.exists()
                        || std::fs::metadata(output_png).map_or(true, |m| m.len() == 0))
                {
                    use std::io::Write as _;
                    // Never write through a renderer-planted symlink.
                    let _ = std::fs::remove_file(output_png);
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(output_png)
                        .and_then(|mut f| f.write_all(&stdout_data));
                }

                // Final disk check
                if let Ok(meta) = std::fs::metadata(output_png) {
                    #[allow(clippy::cast_possible_truncation)]
                    if meta.len() > MAX_OUTPUT_BYTES as u64 {
                        let _ = std::fs::remove_file(output_png);
                        return Err(DiagramError::Oversized {
                            reason: format!(
                                "rendered image {} bytes exceeds 1 MiB limit",
                                meta.len()
                            ),
                        });
                    }
                }

                return Ok(());
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    kill_process_group(&mut child);
                    let _ = reader_thread.join();
                    let _ = std::fs::remove_file(output_png);
                    return Err(DiagramError::Timeout(timeout));
                }
                std::thread::sleep(poll_interval);
            }
            Err(e) => {
                kill_process_group(&mut child);
                let _ = reader_thread.join();
                let _ = std::fs::remove_file(output_png);
                return Err(DiagramError::Rejected(format!("process error: {e}")));
            }
        }
    }
}

/// Parses node id and optional label from a mermaid node token:
/// `A[Label]` -> `("A", Some("Label"))`, `B(Label)` -> `("B", Some("Label"))`,
/// `C{Label}` -> `("C", Some("Label"))`, `D` -> `("D", None)`.
fn parse_node_token(token: &str) -> (String, Option<String>) {
    let token = token.trim();
    let pairs = [('[', ']'), ('(', ')'), ('{', '}')];
    for (open, close) in pairs {
        if let Some(open_idx) = token.find(open) {
            if let Some(close_idx) = token[open_idx + 1..].rfind(close) {
                let id = token[..open_idx].trim().to_string();
                let inner = token[open_idx + 1..open_idx + 1 + close_idx].trim();
                let inner = inner.trim_matches(|c| c == '[' || c == ']' || c == '(' || c == ')');
                if !inner.is_empty() {
                    let final_id = if id.is_empty() { inner.to_string() } else { id };
                    return (final_id, Some(inner.to_string()));
                }
            }
        }
    }
    (token.to_string(), None)
}

fn other_kind_hint(source: &str) -> Option<String> {
    crate::flowchart::other_diagram_kind(source).map(|kind| {
        format!(
            "Mermaid {kind} diagrams are not drawn by the built-in preview (flowcharts only); install @mermaid-js/mermaid-cli"
        )
    })
}

/// Default view width, in columns, the built-in flowchart renderer aims to fit.
pub(crate) const FLOWCHART_VIEW_COLUMNS: usize = 100;

/// A text preview plus, for drawn flowcharts, one role per cell for theme colouring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidView {
    /// Plain text, one `\n`-terminated line per row (what `NO_COLOR` shows).
    pub text: String,
    /// Role per canvas cell, row-major and parallel to `text`'s columns; `None` for the
    /// compact fallback, which is painted uncoloured.
    pub roles: Option<Vec<Vec<Option<crate::flowchart::CellRole>>>>,
}

/// Render a Mermaid flowchart for a view `max_width` columns wide and `max_rows` tall: a drawn layered flowchart
/// when it parses and fits, otherwise the compact chain followed by a hint line.
///
/// # Errors
///
/// `DiagramError` if the renderer is disabled, no nodes can be found, or the output is
/// oversized.
pub fn render_mermaid_view(
    source: &str,
    max_width: usize,
    max_rows: usize,
    config: &DiagramConfig,
) -> Result<MermaidView, DiagramError> {
    if !config.enabled {
        return Err(DiagramError::Unavailable);
    }
    let fitted = crate::flowchart::render_fit(source, max_width).and_then(|drawn| {
        let rows = drawn.canvas.height() + drawn.notes.len();
        if rows > max_rows {
            Err(crate::flowchart::FlowError::TooLarge(format!(
                "drawing taller than the view ({rows} rows, {max_rows} available)"
            )))
        } else {
            Ok(drawn)
        }
    });
    let view = match fitted {
        Ok(drawn) => MermaidView {
            text: drawn.to_plain_text(),
            roles: Some(drawn.canvas.role_rows()),
        },
        Err(flow_err) => {
            // Hint first: a tall compact chain may itself be clipped by the fence.
            let mut text = format!("ℹ compact chain: {}\n", flow_err.detail());
            text.push_str(&render_compact_chain(source, config)?);
            MermaidView { text, roles: None }
        }
    };
    let lines = view.text.lines().count();
    if lines > config.max_output_lines {
        return Err(DiagramError::Oversized {
            reason: format!(
                "Rendered line count {lines} exceeds limit {}",
                config.max_output_lines
            ),
        });
    }
    Ok(view)
}

/// Pure, safe internal renderer for Mermaid flowcharts / graphs (zero shell execution),
/// as plain text at the default view width.
///
/// # Errors
///
/// Returns `DiagramError` if input is invalid, disabled, or oversized.
pub(crate) fn render_mermaid_ascii(
    source: &str,
    config: &DiagramConfig,
) -> Result<String, DiagramError> {
    render_mermaid_view(source, FLOWCHART_VIEW_COLUMNS, usize::MAX, config).map(|view| view.text)
}

/// Compact one-line chain preview kept as the fallback when a flowchart cannot be drawn
/// (unsupported syntax, or wider than the view). Pure, zero shell execution.
#[allow(clippy::too_many_lines)] // one linear pass: bound, scan, cap, format
fn render_compact_chain(source: &str, config: &DiagramConfig) -> Result<String, DiagramError> {
    use crate::flowchart::{MAX_NODES, MAX_SOURCE_BYTES};
    use std::collections::HashSet;

    // Bound everything before doing any work: bytes, lines, nodes, shown rows.
    let mut end = source.len().min(MAX_SOURCE_BYTES);
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let mut is_horizontal = false;
    let mut id_to_label: HashMap<String, String> = HashMap::new();
    let mut node_order: Vec<String> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut hidden = source.len() > end;

    // Returns true when the node was dropped because of the node cap.
    let mut register_node = |raw: &str| -> bool {
        let (id, label) = parse_node_token(raw);
        // Every string that can reach a cell is scrubbed and length-capped here.
        let id = crate::flowchart::clean_label(&id);
        if id.is_empty() {
            return false;
        }
        if known.contains(&id) {
            if let Some(l) = label {
                id_to_label.insert(id, crate::flowchart::clean_label(&l));
            }
            return false;
        }
        if node_order.len() >= MAX_NODES {
            return true;
        }
        if let Some(l) = label {
            id_to_label.insert(id.clone(), crate::flowchart::clean_label(&l));
        }
        known.insert(id.clone());
        node_order.push(id);
        false
    };

    for (n, raw_line) in source[..end].lines().enumerate() {
        if n >= crate::flowchart::MAX_LINES {
            hidden = true;
            break;
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        // Header like `graph TD` or `flowchart LR`
        if line.starts_with("graph") || line.starts_with("flowchart") {
            if line.contains("LR") {
                is_horizontal = true;
            }
            continue;
        }

        // Check for edge: A --> B or A[Label A] --> B[Label B]
        if line.contains("-->") {
            for part in line.split("-->") {
                if register_node(part) {
                    hidden = true;
                    break;
                }
            }
        } else if !line.contains(' ') {
            // Single node definition
            hidden |= register_node(line);
        }
    }

    if node_order.is_empty() {
        return Err(DiagramError::Rejected(
            "No valid diagram nodes found".to_string(),
        ));
    }

    // Vertical rows per node is 5; keep the whole output inside the line cap.
    let shown = if is_horizontal {
        node_order.len()
    } else {
        node_order
            .len()
            .min(config.max_output_lines.saturating_sub(8) / 5)
            .max(1)
    };
    hidden |= shown < node_order.len();
    let nodes: Vec<&str> = node_order[..shown]
        .iter()
        .map(|id| id_to_label.get(id).unwrap_or(id).as_str())
        .collect();

    // Format box drawing preview
    let mut output = String::new();
    output.push_str("┌───────────────────────────┐\n");
    output.push_str("│      Mermaid Preview      │\n");
    output.push_str("└───────────────────────────┘\n");

    if is_horizontal {
        let mut line = String::new();
        for (i, node) in nodes.iter().enumerate() {
            if i > 0 {
                line.push_str(" ──▶ ");
            }
            let _ = write!(line, "[{node}]");
        }
        line.push('\n');
        output.push_str(&line);
    } else {
        for (i, node) in nodes.iter().enumerate() {
            let _ = writeln!(output, "  ┌─ {node} ─┐");
            let _ = writeln!(output, "  │  node {i} │");
            output.push_str("  └───┬───┘\n");
            if i + 1 < nodes.len() {
                output.push_str("      │\n");
                output.push_str("      ▼\n");
            }
        }
    }
    if hidden {
        output.push_str("… more nodes not shown\n");
    }

    if output.lines().count() > config.max_output_lines {
        return Err(DiagramError::Oversized {
            reason: format!(
                "Rendered line count {} exceeds limit {}",
                output.lines().count(),
                config.max_output_lines
            ),
        });
    }

    Ok(output)
}
