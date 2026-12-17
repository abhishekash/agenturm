//! Bounded external-signal handoff for the interactive terminal loop.
//!
//! A process terminated by the default SIGINT/SIGTERM disposition cannot run
//! Rust destructors, so ratatui never restores raw mode or the alternate
//! screen and mouse capture is left enabled. The handlers here only record the
//! signal through `signal-hook`'s async-signal-safe atomic flag; the terminal
//! loop observes it, cancels workers, drops the terminal guards and returns the
//! signal so the process can exit after restoration.

#[cfg(unix)]
pub(super) struct TerminalSignals {
    pending: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    registrations: Vec<signal_hook::SigId>,
}

#[cfg(unix)]
impl TerminalSignals {
    pub(super) fn install() -> std::io::Result<Self> {
        let pending = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registrations = Vec::with_capacity(2);
        for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
            match signal_hook::flag::register_usize(
                signal,
                std::sync::Arc::clone(&pending),
                signal as usize,
            ) {
                Ok(registration) => registrations.push(registration),
                Err(error) => {
                    for registration in registrations {
                        signal_hook::low_level::unregister(registration);
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self {
            pending,
            registrations,
        })
    }

    pub(super) fn take(&self) -> Option<i32> {
        let signal = self.pending.swap(0, std::sync::atomic::Ordering::SeqCst);
        (signal != 0).then_some(signal as i32)
    }
}

#[cfg(unix)]
impl Drop for TerminalSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            signal_hook::low_level::unregister(registration);
        }
    }
}

#[cfg(not(unix))]
pub(super) struct TerminalSignals;

#[cfg(not(unix))]
impl TerminalSignals {
    pub(super) fn install() -> std::io::Result<Self> {
        Ok(Self)
    }

    pub(super) fn take(&self) -> Option<i32> {
        None
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn recorded_signal_is_taken_once() {
        let signals = TerminalSignals::install().expect("install terminal signals");
        assert_eq!(signals.take(), None);
        signals
            .pending
            .store(signal_hook::consts::SIGTERM as usize, Ordering::SeqCst);
        assert_eq!(signals.take(), Some(signal_hook::consts::SIGTERM));
        assert_eq!(signals.take(), None);
    }
}
