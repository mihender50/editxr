//! Ownership of process-global terminal modes (INV-012).

use std::io::{self, stdout};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};

pub(super) trait TerminalDriver {
    fn enable_raw_mode(&mut self) -> io::Result<()>;
    fn enter_alternate_screen(&mut self) -> io::Result<()>;
    fn enable_mouse_capture(&mut self) -> io::Result<()>;
    fn enable_bracketed_paste(&mut self) -> io::Result<()>;
    fn supports_keyboard_enhancement(&mut self) -> io::Result<bool>;
    fn enable_keyboard_enhancement(&mut self) -> io::Result<()>;
    fn hide_cursor(&mut self) -> io::Result<()>;
    fn show_cursor(&mut self) -> io::Result<()>;
    fn disable_bracketed_paste(&mut self) -> io::Result<()>;
    fn disable_keyboard_enhancement(&mut self) -> io::Result<()>;
    fn disable_mouse_capture(&mut self) -> io::Result<()>;
    fn leave_alternate_screen(&mut self) -> io::Result<()>;
    fn disable_raw_mode(&mut self) -> io::Result<()>;
}

#[derive(Debug, Default)]
struct CrosstermDriver;

impl TerminalDriver for CrosstermDriver {
    fn enable_raw_mode(&mut self) -> io::Result<()> {
        enable_raw_mode()
    }

    fn enter_alternate_screen(&mut self) -> io::Result<()> {
        execute!(stdout(), EnterAlternateScreen).map(|()| ())
    }

    fn enable_mouse_capture(&mut self) -> io::Result<()> {
        execute!(stdout(), EnableMouseCapture).map(|()| ())
    }

    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(stdout(), EnableBracketedPaste).map(|()| ())
    }

    fn supports_keyboard_enhancement(&mut self) -> io::Result<bool> {
        // A terminal query can wait two seconds for a reply and delay the first
        // paint. Kitty documents TERM=xterm-kitty and KITTY_WINDOW_ID; unknown
        // terminals stay on the legacy bindings unless explicitly overridden.
        let override_value = std::env::var("EDITXR_KITTY_KEYBOARD").ok();
        let term = std::env::var("TERM").ok();
        let kitty_window_id = std::env::var("KITTY_WINDOW_ID").ok();
        Ok(kitty_keyboard_enabled(
            override_value.as_deref(),
            term.as_deref(),
            kitty_window_id.as_deref(),
        ))
    }

    fn enable_keyboard_enhancement(&mut self) -> io::Result<()> {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .map(|()| ())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        execute!(stdout(), Hide).map(|()| ())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        execute!(stdout(), Show).map(|()| ())
    }

    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        execute!(stdout(), DisableBracketedPaste).map(|()| ())
    }

    fn disable_keyboard_enhancement(&mut self) -> io::Result<()> {
        execute!(stdout(), PopKeyboardEnhancementFlags).map(|()| ())
    }

    fn disable_mouse_capture(&mut self) -> io::Result<()> {
        execute!(stdout(), DisableMouseCapture).map(|()| ())
    }

    fn leave_alternate_screen(&mut self) -> io::Result<()> {
        execute!(stdout(), LeaveAlternateScreen).map(|()| ())
    }

    fn disable_raw_mode(&mut self) -> io::Result<()> {
        disable_raw_mode()
    }
}

fn kitty_keyboard_enabled(
    override_value: Option<&str>,
    term: Option<&str>,
    kitty_window_id: Option<&str>,
) -> bool {
    match override_value {
        Some("1") => true,
        Some("0") => false,
        _ => term == Some("xterm-kitty") || kitty_window_id.is_some_and(|id| !id.is_empty()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyboardEnhancementState {
    Disabled,
    Enabled,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
enum ActiveMode {
    Raw,
    AlternateScreen,
    MouseCapture,
    /// ADR-036: the terminal frames a paste as `ESC[200~ … ESC[201~`, which
    /// crossterm decodes into one `Event::Paste`.
    BracketedPaste,
    /// Distinguishes Ctrl+I from Tab on terminals implementing Kitty keyboard protocol.
    KeyboardEnhancement,
    CursorHidden,
}

pub(super) struct Session<D: TerminalDriver> {
    driver: D,
    active: Vec<ActiveMode>,
    keyboard_enhancement_enabled: bool,
    keyboard_enhancement_state: KeyboardEnhancementState,
}

impl<D: TerminalDriver> Session<D> {
    pub(super) fn enter(driver: D) -> io::Result<Self> {
        let mut session = Self {
            driver,
            active: Vec::with_capacity(6),
            keyboard_enhancement_enabled: false,
            keyboard_enhancement_state: KeyboardEnhancementState::Disabled,
        };

        session.engage()?;

        Ok(session)
    }

    /// Take ownership of every mode, recording each before it is changed.
    ///
    /// Each `push` happens *before* its driver call, so a failure part-way
    /// through still leaves every possibly-changed mode recorded for
    /// [`Session::restore`]. That ordering is the transactional guarantee, and
    /// it is why this is one function rather than two copies.
    fn engage(&mut self) -> io::Result<()> {
        self.keyboard_enhancement_enabled = false;
        self.keyboard_enhancement_state = KeyboardEnhancementState::Disabled;
        self.active.push(ActiveMode::Raw);
        self.driver.enable_raw_mode()?;

        self.active.push(ActiveMode::AlternateScreen);
        self.driver.enter_alternate_screen()?;

        self.active.push(ActiveMode::MouseCapture);
        self.driver.enable_mouse_capture()?;

        self.active.push(ActiveMode::BracketedPaste);
        self.driver.enable_bracketed_paste()?;

        if self.driver.supports_keyboard_enhancement().unwrap_or(false) {
            self.active.push(ActiveMode::KeyboardEnhancement);
            self.driver.enable_keyboard_enhancement()?;
            self.keyboard_enhancement_enabled = true;
            self.keyboard_enhancement_state = KeyboardEnhancementState::Enabled;
        }

        self.active.push(ActiveMode::CursorHidden);
        self.driver.hide_cursor()?;

        Ok(())
    }

    /// Give every mode back, for a stop the process is about to take.
    ///
    /// This is [`Session::restore`] under a name that says why: before the
    /// process stops, the tty must be the shell's again. It is separate so the
    /// caller's intent is legible at the call site and so the resume path has an
    /// obvious partner.
    pub(super) fn suspend(&mut self) -> io::Result<()> {
        self.restore()
    }

    /// Take the modes back after a resume.
    ///
    /// A no-op when the modes are already held. Engaging twice would push a
    /// second set of [`ActiveMode`] entries, and `restore` would then disable
    /// raw mode twice and leave the alternate screen twice — the bookkeeping,
    /// not the terminal, is what would be wrong.
    pub(super) fn resume(&mut self) -> io::Result<()> {
        if self.is_active() {
            return Ok(());
        }
        self.engage()
    }

    pub(super) fn restore(&mut self) -> io::Result<()> {
        let mut first_error = None;

        while let Some(mode) = self.active.pop() {
            let result = match mode {
                ActiveMode::CursorHidden => self.driver.show_cursor(),
                ActiveMode::KeyboardEnhancement => {
                    let result = self.driver.disable_keyboard_enhancement();
                    if result.is_ok() {
                        self.keyboard_enhancement_enabled = false;
                        self.keyboard_enhancement_state = KeyboardEnhancementState::Disabled;
                    } else {
                        self.keyboard_enhancement_state = KeyboardEnhancementState::Unknown;
                    }
                    result
                }
                ActiveMode::BracketedPaste => self.driver.disable_bracketed_paste(),
                ActiveMode::MouseCapture => self.driver.disable_mouse_capture(),
                ActiveMode::AlternateScreen => self.driver.leave_alternate_screen(),
                ActiveMode::Raw => self.driver.disable_raw_mode(),
            };
            remember_first(&mut first_error, result);
        }

        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub(super) fn is_active(&self) -> bool {
        !self.active.is_empty()
    }

    pub(super) fn keyboard_enhancement_enabled(&self) -> bool {
        self.keyboard_enhancement_enabled
            && self.keyboard_enhancement_state() != KeyboardEnhancementState::Disabled
    }

    pub(super) const fn keyboard_enhancement_state(&self) -> KeyboardEnhancementState {
        self.keyboard_enhancement_state
    }
}

impl<D: TerminalDriver> Drop for Session<D> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn remember_first(first_error: &mut Option<io::Error>, result: io::Result<()>) {
    if let Err(error) = result {
        if first_error.is_none() {
            *first_error = Some(error);
        }
    }
}

/// Guard for raw mode, alternate screen, mouse capture, bracketed paste, and cursor visibility.
///
/// Construct it only after ordinary startup work that may fail. Once entered,
/// call [`TerminalSession::restore`] before reporting an error to the user;
/// `Drop` remains the last-resort path for early returns and unwinding.
pub struct TerminalSession {
    inner: Session<CrosstermDriver>,
}

impl TerminalSession {
    /// Enter raw mode and the alternate-screen UI.
    ///
    /// Setup is transactional at the terminal boundary: if any later step
    /// fails, every mode that may already have changed is restored in reverse
    /// order before the original error is returned.
    ///
    /// # Errors
    ///
    /// Returns the first Crossterm setup error.
    pub fn enter() -> io::Result<Self> {
        Session::enter(CrosstermDriver).map(|inner| Self { inner })
    }

    /// Attempt every required restoration step.
    ///
    /// A failure in one step does not skip the remaining steps. The first error
    /// is returned after all active modes have been attempted.
    ///
    /// # Errors
    ///
    /// Returns the first restoration error, after attempting the full cleanup.
    pub fn restore(&mut self) -> io::Result<()> {
        self.inner.restore()
    }

    /// Whether this guard still owns at least one terminal mode.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.inner.is_active()
    }

    /// Whether the Kitty keyboard disambiguate mode (`\x1b[>1u`) is active on this session.
    #[must_use]
    pub fn keyboard_enhancement_enabled(&self) -> bool {
        self.inner.keyboard_enhancement_enabled()
    }

    /// Normalizes CSI-u encodings of `Ctrl+Shift+Esc` (`27;6u` and `27;6:1u`,
    /// with or without the leading `ESC [`) into `"ctrl+shift+esc"` (#253).
    #[must_use]
    pub fn normalize_csi_u_key(key: &str) -> &str {
        super::input::normalize_csi_u_key(key)
    }

    /// Hand the terminal back because the process is about to stop.
    ///
    /// Call this on `SIGTSTP` *before* letting the default disposition stop the
    /// process: a stopped process cannot restore anything, and a shell that
    /// takes back a tty still in raw mode with the alternate screen up leaves
    /// the user at an unusable prompt.
    ///
    /// # Errors
    ///
    /// Returns the first restoration error, after attempting the full cleanup.
    pub fn suspend(&mut self) -> io::Result<()> {
        self.inner.suspend()
    }

    /// Take the terminal back after the process was resumed.
    ///
    /// Call this on `SIGCONT`. The screen is **not** restored by this call —
    /// whatever wrote to the terminal while we were stopped is still on it, so
    /// the caller must also tell the renderer to forget what it painted
    /// (`CrosstermRenderer::invalidate`) or the next frame is a diff against a
    /// screen that no longer exists.
    ///
    /// Idempotent: a resume with the modes already held does nothing.
    ///
    /// # Errors
    ///
    /// Returns the first setup error, with every mode attempted so far recorded
    /// for a later restore.
    pub fn resume(&mut self) -> io::Result<()> {
        self.inner.resume()
    }
}
