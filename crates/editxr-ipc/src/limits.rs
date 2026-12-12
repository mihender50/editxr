//! Bounded external input (INV-011, spec §19.3).
//!
//! Every limit here is a **default**, and §19.3 says they "SHALL be
//! configurable". They are fields rather than constants for that reason: a
//! `const` would have to be edited to change, which is not configuration.

/// Protocol limits (spec §19.3 l. 1088-1097).
///
/// Constructed with [`Limits::default`] for the specified defaults, then
/// narrowed or widened by the caller. Every field is public because this is a
/// configuration record, not an invariant holder — the invariants live where
/// the limits are *applied*.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Largest single request frame accepted, in bytes. Default 1 MiB.
    pub max_request_bytes: usize,
    /// Largest single response frame emitted, in bytes. Default 4 MiB.
    pub max_response_bytes: usize,
    /// Largest number of simultaneous client connections. Default 32.
    pub max_connections: usize,
    /// Largest number of queued mutations held for one client. Default 256.
    pub max_queued_mutations_per_client: usize,
    /// Capacity of the per-subscription ring buffer. Default 256.
    ///
    /// §19.3 says "bounded ring buffer" without a figure. 256 is this
    /// implementation's choice, not a specified value, and it is recorded as
    /// such rather than presented as the spec's number.
    pub max_subscription_backlog: usize,
    /// Deepest array/object nesting the JSON parser accepts. Default 64.
    ///
    /// §19.3 bounds the frame in bytes but a 1 MiB frame can still hold a
    /// million `[`, and the parser recurses once per level. 64 is this
    /// implementation's choice, not a specified value (editxr #255).
    ///
    /// The field is public and caller-settable, so a huge value would bring
    /// back the stack overflow the bound exists to prevent. The parser
    /// therefore never honours more than [`Limits::MAX_DEPTH_CEILING`]
    /// (1024); see [`Limits::effective_max_depth`]. Larger values are
    /// clamped, not rejected, and the clamped figure is the one reported in
    /// `JsonError::DepthExceeded`.
    pub max_depth: usize,
}

impl Limits {
    /// 1 MiB, the specified default maximum request size.
    pub const DEFAULT_MAX_REQUEST_BYTES: usize = 1024 * 1024;
    /// 4 MiB, the specified default maximum response size.
    pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
    /// 32, the specified default maximum concurrent connections.
    pub const DEFAULT_MAX_CONNECTIONS: usize = 32;
    /// 256, the specified default maximum queued mutations per client.
    pub const DEFAULT_MAX_QUEUED_MUTATIONS_PER_CLIENT: usize = 256;
    /// 256, this implementation's subscription backlog. Not a specified figure.
    pub const DEFAULT_MAX_SUBSCRIPTION_BACKLOG: usize = 256;
    /// 64, this implementation's JSON nesting bound. Not a specified figure.
    pub const DEFAULT_MAX_DEPTH: usize = 64;
    /// 1024, the hard ceiling on [`Limits::max_depth`]. Not a specified figure.
    ///
    /// Sixteen times the default and still a small fraction of a 2 MiB thread
    /// stack at the parser's per-level frame size.
    pub const MAX_DEPTH_CEILING: usize = 1024;

    /// The nesting bound the parser applies: `max_depth` clamped to
    /// [`Limits::MAX_DEPTH_CEILING`] (INV-011).
    #[must_use]
    pub fn effective_max_depth(&self) -> usize {
        self.max_depth.min(Self::MAX_DEPTH_CEILING)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_request_bytes: Self::DEFAULT_MAX_REQUEST_BYTES,
            max_response_bytes: Self::DEFAULT_MAX_RESPONSE_BYTES,
            max_connections: Self::DEFAULT_MAX_CONNECTIONS,
            max_queued_mutations_per_client: Self::DEFAULT_MAX_QUEUED_MUTATIONS_PER_CLIENT,
            max_subscription_backlog: Self::DEFAULT_MAX_SUBSCRIPTION_BACKLOG,
            max_depth: Self::DEFAULT_MAX_DEPTH,
        }
    }
}
