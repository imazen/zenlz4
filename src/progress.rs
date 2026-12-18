//! Internal zero-cost cancellation & progress hook.
//!
//! When neither `enough` nor `how-far` is used at a call site, [`NoCheck`]
//! sets `ACTIVE = false`, so LLVM completely dead-code-eliminates all
//! checkpoint branches from the hot compression and decompression loops.

#[cfg(feature = "enough")]
pub(crate) type StopErr = enough::StopReason;

#[cfg(not(feature = "enough"))]
#[derive(Debug, Clone, Copy)]
pub(crate) enum StopErr {}

/// Checkpoint cadence in bytes (~0.05 ms in release, ~2–3 ms in debug; well under 20 ms).
pub(crate) const CHECK_INTERVAL_BYTES: usize = 64 * 1024;

pub(crate) trait ProgressCheck {
    const ACTIVE: bool;

    #[inline(always)]
    fn check_initial(&mut self) -> Result<(), StopErr> {
        Ok(())
    }

    #[inline(always)]
    fn record_bytes(&mut self, _delta: usize) -> Result<(), StopErr> {
        Ok(())
    }

    #[inline(always)]
    fn finish(&mut self) -> Result<(), StopErr> {
        Ok(())
    }
}

/// Zero-cost no-op progress checker used by non-cancellable hot paths.
pub(crate) struct NoCheck;

impl ProgressCheck for NoCheck {
    const ACTIVE: bool = false;
}

/// Cooperative cancellation checker backed by `&dyn enough::Stop`.
#[cfg(feature = "enough")]
pub(crate) struct StopCheck<'a> {
    stop: &'a dyn enough::Stop,
    pending: usize,
}

#[cfg(feature = "enough")]
impl<'a> StopCheck<'a> {
    #[inline]
    pub(crate) fn new(stop: &'a dyn enough::Stop) -> Self {
        Self { stop, pending: 0 }
    }
}

#[cfg(feature = "enough")]
impl ProgressCheck for StopCheck<'_> {
    const ACTIVE: bool = true;

    #[inline]
    fn check_initial(&mut self) -> Result<(), StopErr> {
        self.stop.check()
    }

    #[inline]
    fn record_bytes(&mut self, delta: usize) -> Result<(), StopErr> {
        self.pending = self.pending.saturating_add(delta);
        if self.pending >= CHECK_INTERVAL_BYTES {
            self.pending = 0;
            self.stop.check()?;
        }
        Ok(())
    }

    #[inline]
    fn finish(&mut self) -> Result<(), StopErr> {
        if self.pending > 0 {
            self.pending = 0;
            self.stop.check()?;
        }
        Ok(())
    }
}

/// Cooperative cancellation and byte progress checker backed by `&dyn how_far::Pulse`.
#[cfg(feature = "how-far")]
pub(crate) struct PulseCheck<'a> {
    pulse: &'a dyn how_far::Pulse,
    pending: u64,
}

#[cfg(feature = "how-far")]
impl<'a> PulseCheck<'a> {
    #[inline]
    pub(crate) fn new(pulse: &'a dyn how_far::Pulse) -> Self {
        Self { pulse, pending: 0 }
    }
}

#[cfg(feature = "how-far")]
impl ProgressCheck for PulseCheck<'_> {
    const ACTIVE: bool = true;

    #[inline]
    fn check_initial(&mut self) -> Result<(), StopErr> {
        self.pulse.check()
    }

    #[inline]
    fn record_bytes(&mut self, delta: usize) -> Result<(), StopErr> {
        self.pending = self.pending.saturating_add(delta as u64);
        if self.pending >= CHECK_INTERVAL_BYTES as u64 {
            let n = self.pending;
            self.pending = 0;
            self.pulse.advance(n);
            self.pulse.check()?;
        }
        Ok(())
    }

    #[inline]
    fn finish(&mut self) -> Result<(), StopErr> {
        if self.pending > 0 {
            let n = self.pending;
            self.pending = 0;
            self.pulse.advance(n);
            self.pulse.check()?;
        }
        Ok(())
    }
}
