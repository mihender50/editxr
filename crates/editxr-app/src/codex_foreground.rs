//! Scoped job-control protection for the Codex terminal hand-back (411b).
use std::io;
use std::os::fd::AsFd;

use nix::sys::signal::{SigSet, SigmaskHow, Signal};

pub(crate) fn restore(terminal: impl AsFd) -> io::Result<()> {
    with_sigttou_blocked(|| {
        rustix::termios::tcsetpgrp(terminal, rustix::process::getpgrp()).map_err(io::Error::from)
    })
}

fn with_sigttou_blocked<T>(operation: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGTTOU);
    // This is nix's safe pthread_sigmask variant. Only the calling thread
    // changes; the exact previous mask is retained, including an existing
    // SIGTTOU block and any unrelated signals.
    let prior = blocked.thread_swap_mask(SigmaskHow::SIG_BLOCK)?;
    let mut mask = SignalMask { prior: Some(prior) };
    let result = operation();
    // Report restoration failure even if tcsetpgrp also failed. The caller
    // must not continue as though the signal state was restored.
    mask.restore()?;
    result
}

struct SignalMask {
    prior: Option<SigSet>,
}

impl SignalMask {
    fn restore(&mut self) -> io::Result<()> {
        if let Some(prior) = self.prior.as_ref() {
            prior.thread_set_mask()?;
            self.prior = None;
        }
        Ok(())
    }
}

impl Drop for SignalMask {
    fn drop(&mut self) {
        // Also restore during unwinding; on the ordinary path failures are
        // returned explicitly above. A failed explicit restore is retried here.
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RestoreMask(SigSet);
    impl Drop for RestoreMask {
        fn drop(&mut self) {
            self.0
                .thread_set_mask()
                .expect("restore fixture thread mask");
        }
    }

    fn prior_mask(blocked: bool) -> (SigSet, RestoreMask) {
        let original = SigSet::thread_get_mask().expect("query thread mask");
        let mut prior = original;
        prior.add(Signal::SIGUSR1);
        if blocked {
            prior.add(Signal::SIGTTOU);
        } else {
            prior.remove(Signal::SIGTTOU);
        }
        prior.thread_set_mask().expect("set fixture thread mask");
        (prior, RestoreMask(original))
    }

    fn assert_mask(expected: SigSet) {
        let actual = SigSet::thread_get_mask().expect("query mask");
        assert_eq!(
            actual.iter().collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
    }

    // traceability: untraced - 411B-02 CLI signal scope is outside F-019 App Server EARS (EX-411b).
    #[test]
    fn foreground_restore_blocks_only_sigttou_and_restores_mask() {
        let (prior, _cleanup) = prior_mask(false);
        let mut during = prior;
        during.add(Signal::SIGTTOU);
        let result = with_sigttou_blocked(|| {
            assert_mask(during);
            Ok(19)
        });
        assert_eq!(result.unwrap(), 19);
        assert_mask(prior);
    }

    // traceability: untraced - 411B-02 CLI signal scope is outside F-019 App Server EARS (EX-411b).
    #[test]
    fn foreground_restore_preserves_already_blocked_sigttou() {
        let (prior, _cleanup) = prior_mask(true);
        with_sigttou_blocked(|| {
            assert_mask(prior);
            Ok(())
        })
        .unwrap();
        assert_mask(prior);
    }

    // traceability: untraced - 411B-02 CLI error cleanup is outside F-019 App Server EARS (EX-411b).
    #[test]
    fn foreground_restore_restores_mask_when_terminal_call_fails() {
        let (prior, _cleanup) = prior_mask(false);
        let mut during = prior;
        during.add(Signal::SIGTTOU);
        let result: io::Result<()> = with_sigttou_blocked(|| {
            assert_mask(during);
            Err(io::Error::other("fixture terminal failure"))
        });
        assert_eq!(result.unwrap_err().to_string(), "fixture terminal failure");
        assert_mask(prior);
        let not_a_tty = std::fs::File::open("/dev/null").unwrap();
        assert!(restore(not_a_tty).is_err());
        assert_mask(prior);
    }

    // traceability: untraced - 411B-02 CLI unwind cleanup is outside F-019 App Server EARS (EX-411b).
    #[test]
    fn foreground_restore_restores_mask_during_unwind() {
        let (prior, _cleanup) = prior_mask(false);
        let result = std::panic::catch_unwind(|| {
            let _: io::Result<()> = with_sigttou_blocked(|| panic!("fixture unwind"));
        });
        assert!(result.is_err());
        assert_mask(prior);
    }
}
