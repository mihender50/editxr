//! Bounded command queue (INV-011: bounded external input).

use std::collections::VecDeque;

use crate::AppCommand;

/// Error returned when a producer tries to enqueue into a full queue.
///
/// Producers decide their own backpressure policy; the core never grows
/// without bound. The rejected command is handed back so the producer can
/// retry, coalesce, or drop it deliberately.
#[derive(Debug)]
pub struct QueueFull {
    /// Configured capacity of the queue that rejected the command.
    pub capacity: usize,
    /// The command that was not enqueued.
    pub command: Box<AppCommand>,
}

/// FIFO queue with a hard capacity.
#[derive(Debug)]
pub struct CommandQueue {
    items: VecDeque<AppCommand>,
    capacity: usize,
}

impl CommandQueue {
    /// Default capacity (annex checkpoint 5 queue defaults may tune this
    /// per producer class; this is the aggregate ceiling).
    pub const DEFAULT_CAPACITY: usize = 4096;

    /// Create a queue holding at most `capacity` commands.
    ///
    /// # Panics
    /// Panics if `capacity` is zero.
    pub fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0, "command queue capacity must be non-zero");
        Self {
            items: VecDeque::with_capacity(capacity.min(1024)),
            capacity,
        }
    }

    /// Enqueue a command, rejecting it if the queue is full.
    ///
    /// # Errors
    /// Returns [`QueueFull`] when the queue is at capacity; the command is
    /// handed back to the caller inside the error untouched.
    pub fn push(&mut self, command: AppCommand) -> Result<(), QueueFull> {
        if self.items.len() >= self.capacity {
            return Err(QueueFull {
                capacity: self.capacity,
                command: Box::new(command),
            });
        }
        self.items.push_back(command);
        Ok(())
    }

    /// Dequeue the oldest command.
    pub fn pop(&mut self) -> Option<AppCommand> {
        self.items.pop_front()
    }

    /// Number of queued commands (observability: event queue depth).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the queue is empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Configured capacity.
    pub const fn capacity(&self) -> usize {
        self.capacity
    }
}

impl Default for CommandQueue {
    fn default() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::ShutdownReason;

    #[test]
    fn queue_is_fifo_and_bounded() {
        let mut q = CommandQueue::with_capacity(2);
        assert!(q
            .push(AppCommand::Shutdown(ShutdownReason::UserRequest))
            .is_ok());
        assert!(q.push(AppCommand::Shutdown(ShutdownReason::Signal)).is_ok());
        let Err(err) = q.push(AppCommand::Shutdown(ShutdownReason::Fatal("x".into()))) else {
            panic!("third push must be rejected");
        };
        assert_eq!(err.capacity, 2);
        assert!(matches!(
            *err.command,
            AppCommand::Shutdown(ShutdownReason::Fatal(_))
        ));
        assert_eq!(q.len(), 2);
        assert!(matches!(
            q.pop(),
            Some(AppCommand::Shutdown(ShutdownReason::UserRequest))
        ));
        assert!(matches!(
            q.pop(),
            Some(AppCommand::Shutdown(ShutdownReason::Signal))
        ));
        assert!(q.pop().is_none());
        assert!(q.is_empty());
    }
}
