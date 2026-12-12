//! Server lifecycle (spec §19A.9).
//!
//! §19A.9 specifies two ordered sequences and one prohibition. **The ordering is
//! the normative content** — it is what a later unit can violate and what
//! nothing else in the tree can check — so that is what this module enforces.
//!
//! **What this module does not do.** This PR has no tools to advertise,
//! application event-loop registration, status bar or mutation rejection.
//! The steps are positions in an enforced order, not implementations of those
//! operations. [`StartupStep::substance_exists`] is declared metadata for this
//! scaffold; it does not detect work elsewhere and must be updated when the
//! corresponding operation is wired.

use core::fmt;

/// The startup sequence, in the order §19A.9 fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StartupStep {
    /// 1. Load MCP configuration.
    LoadConfiguration,
    /// 2. Initialize capability policy.
    InitializeCapabilityPolicy,
    /// 3. Initialize transport.
    InitializeTransport,
    /// 4. Advertise tools/resources/prompts.
    AdvertiseCapabilities,
    /// 5. Register adapter with application event loop.
    RegisterWithEventLoop,
    /// 6. Surface MCP state in status bar.
    SurfaceStateInStatusBar,
}

impl StartupStep {
    /// Every step, in specified order.
    pub const ALL: [Self; 6] = [
        Self::LoadConfiguration,
        Self::InitializeCapabilityPolicy,
        Self::InitializeTransport,
        Self::AdvertiseCapabilities,
        Self::RegisterWithEventLoop,
        Self::SurfaceStateInStatusBar,
    ];

    /// Declared scaffold status for this step, not a scan of other crates.
    ///
    /// `false` records that this PR does not wire the owning surface.
    /// A later unit must update this metadata when it wires that surface.
    pub const fn substance_exists(self) -> bool {
        match self {
            Self::LoadConfiguration
            | Self::InitializeCapabilityPolicy
            | Self::InitializeTransport => true,
            Self::AdvertiseCapabilities
            | Self::RegisterWithEventLoop
            | Self::SurfaceStateInStatusBar => false,
        }
    }

    /// The step's ordinal in §19A.9's list, counting from 1.
    pub const fn position(self) -> u8 {
        match self {
            Self::LoadConfiguration => 1,
            Self::InitializeCapabilityPolicy => 2,
            Self::InitializeTransport => 3,
            Self::AdvertiseCapabilities => 4,
            Self::RegisterWithEventLoop => 5,
            Self::SurfaceStateInStatusBar => 6,
        }
    }
}

impl fmt::Display for StartupStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::LoadConfiguration => "load MCP configuration",
            Self::InitializeCapabilityPolicy => "initialize capability policy",
            Self::InitializeTransport => "initialize transport",
            Self::AdvertiseCapabilities => "advertise tools/resources/prompts",
            Self::RegisterWithEventLoop => "register adapter with application event loop",
            Self::SurfaceStateInStatusBar => "surface MCP state in status bar",
        };
        write!(f, "startup step {} ({name})", self.position())
    }
}

/// The shutdown sequence, in the order §19A.9 fixes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ShutdownStep {
    /// 1. Stop accepting requests.
    StopAcceptingRequests,
    /// 2. Cancel or drain bounded in-flight read operations.
    DrainInFlightReads,
    /// 3. Reject uncommitted mutations.
    RejectUncommittedMutations,
    /// 4. Stop transport.
    StopTransport,
    /// 5. Release local transport resources.
    ReleaseTransportResources,
}

impl ShutdownStep {
    /// Every step, in specified order.
    pub const ALL: [Self; 5] = [
        Self::StopAcceptingRequests,
        Self::DrainInFlightReads,
        Self::RejectUncommittedMutations,
        Self::StopTransport,
        Self::ReleaseTransportResources,
    ];

    /// The step's ordinal in §19A.9's list, counting from 1.
    pub const fn position(self) -> u8 {
        match self {
            Self::StopAcceptingRequests => 1,
            Self::DrainInFlightReads => 2,
            Self::RejectUncommittedMutations => 3,
            Self::StopTransport => 4,
            Self::ReleaseTransportResources => 5,
        }
    }
}

impl fmt::Display for ShutdownStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::StopAcceptingRequests => "stop accepting requests",
            Self::DrainInFlightReads => "cancel or drain bounded in-flight read operations",
            Self::RejectUncommittedMutations => "reject uncommitted mutations",
            Self::StopTransport => "stop transport",
            Self::ReleaseTransportResources => "release local transport resources",
        };
        write!(f, "shutdown step {} ({name})", self.position())
    }
}

/// Why a lifecycle transition was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LifecycleError {
    /// A startup step was attempted out of §19A.9's order.
    StartupOutOfOrder {
        /// The step that was attempted.
        attempted: StartupStep,
        /// The step §19A.9 requires next.
        expected: StartupStep,
    },
    /// A shutdown step was attempted out of §19A.9's order.
    ShutdownOutOfOrder {
        /// The step that was attempted.
        attempted: ShutdownStep,
        /// The step §19A.9 requires next.
        expected: ShutdownStep,
    },
    /// Shutdown was begun before startup completed.
    ShutdownBeforeStartupComplete {
        /// The startup step that had been reached.
        reached: u8,
    },
    /// A startup step was attempted after shutdown began.
    StartupAfterShutdown,
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartupOutOfOrder {
                attempted,
                expected,
            } => write!(
                f,
                "{attempted} was attempted, but §19A.9 requires {expected} next. \
                 No step ran and the sequence is unchanged"
            ),
            Self::ShutdownOutOfOrder {
                attempted,
                expected,
            } => write!(
                f,
                "{attempted} was attempted, but §19A.9 requires {expected} next. \
                 No step ran and the sequence is unchanged"
            ),
            Self::ShutdownBeforeStartupComplete { reached } => write!(
                f,
                "shutdown was begun with only {reached} of 6 startup steps reached. \
                 No shutdown step ran"
            ),
            Self::StartupAfterShutdown => f.write_str(
                "a startup step was attempted after shutdown began; \
                 no step ran. A new server is a new lifecycle",
            ),
        }
    }
}

impl std::error::Error for LifecycleError {}

/// The only policy available for an optional MCP integration failure.
///
/// The v3 normative annex's Failure priority overrides §19A.9's earlier
/// fatal-configuration exception: no optional integration failure is fatal
/// to the editor core. Actual editor degradation remains a later wiring task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FailurePolicy {
    /// Keep the editor core running; MCP may degrade or stop separately.
    #[default]
    Survivable,
}

impl FailurePolicy {
    /// Whether this optional integration failure terminates the editor core.
    pub const fn terminates_editor(self) -> bool {
        false
    }
}

/// Tracks position in §19A.9's two sequences and refuses to leave it.
#[derive(Debug, Clone, Default)]
pub struct Lifecycle {
    startup_reached: Option<StartupStep>,
    shutdown_reached: Option<ShutdownStep>,
}

impl Lifecycle {
    /// A lifecycle that has not begun, with the default failure policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// The fixed optional-integration failure policy.
    pub const fn failure_policy(&self) -> FailurePolicy {
        FailurePolicy::Survivable
    }

    /// The last startup step reached, if any.
    pub const fn startup_reached(&self) -> Option<StartupStep> {
        self.startup_reached
    }

    /// The last shutdown step reached, if any.
    pub const fn shutdown_reached(&self) -> Option<ShutdownStep> {
        self.shutdown_reached
    }

    /// Whether all six startup steps have been reached.
    pub fn startup_complete(&self) -> bool {
        self.startup_reached == Some(StartupStep::SurfaceStateInStatusBar)
    }

    /// Whether all five shutdown steps have been reached.
    pub fn shutdown_complete(&self) -> bool {
        self.shutdown_reached == Some(ShutdownStep::ReleaseTransportResources)
    }

    /// The startup step §19A.9 requires next, or `None` once startup is done.
    pub fn next_startup(&self) -> Option<StartupStep> {
        match self.startup_reached {
            None => Some(StartupStep::LoadConfiguration),
            Some(last) => StartupStep::ALL.get(usize::from(last.position())).copied(),
        }
    }

    /// The shutdown step §19A.9 requires next, or `None` once shutdown is done.
    pub fn next_shutdown(&self) -> Option<ShutdownStep> {
        match self.shutdown_reached {
            None => Some(ShutdownStep::StopAcceptingRequests),
            Some(last) => ShutdownStep::ALL.get(usize::from(last.position())).copied(),
        }
    }

    /// Records that a startup step has been performed.
    ///
    /// # Errors
    ///
    /// [`LifecycleError::StartupOutOfOrder`] if `step` is not the next one, and
    /// [`LifecycleError::StartupAfterShutdown`] once shutdown has begun. In both
    /// cases nothing is recorded.
    pub fn advance_startup(&mut self, step: StartupStep) -> Result<(), LifecycleError> {
        if self.shutdown_reached.is_some() {
            return Err(LifecycleError::StartupAfterShutdown);
        }
        match self.next_startup() {
            Some(expected) if expected == step => {
                self.startup_reached = Some(step);
                Ok(())
            }
            Some(expected) => Err(LifecycleError::StartupOutOfOrder {
                attempted: step,
                expected,
            }),
            None => Err(LifecycleError::StartupOutOfOrder {
                attempted: step,
                expected: StartupStep::SurfaceStateInStatusBar,
            }),
        }
    }

    /// Records that a shutdown step has been performed.
    ///
    /// # Errors
    ///
    /// [`LifecycleError::ShutdownBeforeStartupComplete`] if startup has not
    /// finished, and [`LifecycleError::ShutdownOutOfOrder`] if `step` is not the
    /// next one. In both cases nothing is recorded.
    pub fn advance_shutdown(&mut self, step: ShutdownStep) -> Result<(), LifecycleError> {
        if !self.startup_complete() {
            let reached = self.startup_reached.map_or(0, StartupStep::position);
            return Err(LifecycleError::ShutdownBeforeStartupComplete { reached });
        }
        match self.next_shutdown() {
            Some(expected) if expected == step => {
                self.shutdown_reached = Some(step);
                Ok(())
            }
            Some(expected) => Err(LifecycleError::ShutdownOutOfOrder {
                attempted: step,
                expected,
            }),
            None => Err(LifecycleError::ShutdownOutOfOrder {
                attempted: step,
                expected: ShutdownStep::ReleaseTransportResources,
            }),
        }
    }
}
