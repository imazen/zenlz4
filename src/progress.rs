//! Internal compile-time-adaptive cancellation & progress hook.
//!
//! - Without `enough` (default build): [`Progress`] is a zero-sized type whose
//!   [`Progress::is_active`] is constantly `false`, so LLVM dead-code-eliminates
//!   every checkpoint branch from the hot compression and decompression loops.
//! - With `enough` (and optionally `how-far`): [`Progress`] is a single concrete
//!   non-generic type wrapping `Option<&dyn enough::Stop>` (or `Stop` / `Pulse`),
//!   eliminating per-callback monomorphization bloat while outlining the 64 KiB
//!   check/report path as `#[cold]`.

/// Checkpoint cadence in bytes (~0.05 ms in release, ~2–3 ms in debug; well under 20 ms).
pub(crate) const CHECK_INTERVAL_BYTES: usize = 64 * 1024;

#[cfg(feature = "enough")]
pub(crate) type StopErr = enough::StopReason;

#[cfg(not(feature = "enough"))]
#[derive(Debug, Clone, Copy)]
pub(crate) enum StopErr {}

#[cfg(all(feature = "enough", not(feature = "how-far")))]
enum Sink<'a> {
    Stop(&'a dyn enough::Stop),
}

#[cfg(feature = "how-far")]
enum Sink<'a> {
    Stop(&'a dyn enough::Stop),
    Pulse(&'a dyn how_far::Pulse),
}

/// Non-generic cancellation & progress handle passed into block/frame loops.
pub(crate) struct Progress<'a> {
    #[cfg(feature = "enough")]
    sink: Option<Sink<'a>>,
    #[cfg(feature = "enough")]
    pending: usize,
    #[cfg(not(feature = "enough"))]
    _marker: core::marker::PhantomData<&'a ()>,
}

impl<'a> Progress<'a> {
    /// Inactive no-op progress handle (zero-sized when `enough` is disabled).
    #[inline(always)]
    pub(crate) const fn none() -> Self {
        Self {
            #[cfg(feature = "enough")]
            sink: None,
            #[cfg(feature = "enough")]
            pending: 0,
            #[cfg(not(feature = "enough"))]
            _marker: core::marker::PhantomData,
        }
    }

    #[cfg(feature = "enough")]
    #[inline(always)]
    pub(crate) fn stop(stop: &'a dyn enough::Stop) -> Self {
        Self {
            sink: Some(Sink::Stop(stop)),
            pending: 0,
        }
    }

    #[cfg(feature = "how-far")]
    #[inline(always)]
    pub(crate) fn pulse(pulse: &'a dyn how_far::Pulse) -> Self {
        Self {
            sink: Some(Sink::Pulse(pulse)),
            pending: 0,
        }
    }

    #[inline(always)]
    pub(crate) const fn is_active(&self) -> bool {
        #[cfg(feature = "enough")]
        {
            self.sink.is_some()
        }
        #[cfg(not(feature = "enough"))]
        {
            false
        }
    }

    #[inline(always)]
    pub(crate) fn check_initial(&mut self) -> Result<(), StopErr> {
        #[cfg(feature = "enough")]
        if let Some(sink) = &self.sink {
            return match *sink {
                Sink::Stop(s) => s.check(),
                #[cfg(feature = "how-far")]
                Sink::Pulse(p) => p.check(),
            };
        }
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn record_bytes(&mut self, delta: usize) -> Result<(), StopErr> {
        #[cfg(feature = "enough")]
        if self.sink.is_some() {
            self.pending = self.pending.saturating_add(delta);
            if self.pending >= CHECK_INTERVAL_BYTES {
                return self.flush_cold();
            }
        }
        #[cfg(not(feature = "enough"))]
        let _ = delta;
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn finish(&mut self) -> Result<(), StopErr> {
        #[cfg(feature = "enough")]
        if self.sink.is_some() && self.pending > 0 {
            return self.flush_cold();
        }
        Ok(())
    }

    #[cfg(feature = "enough")]
    #[cold]
    #[inline(never)]
    fn flush_cold(&mut self) -> Result<(), StopErr> {
        let _n = self.pending;
        self.pending = 0;
        if let Some(sink) = &self.sink {
            match *sink {
                Sink::Stop(s) => s.check()?,
                #[cfg(feature = "how-far")]
                Sink::Pulse(p) => {
                    p.advance(_n as u64);
                    p.check()?;
                }
            }
        }
        Ok(())
    }
}

/// Owned cancellation/progress slot stored inside streaming `FrameEncoder` and
/// `FrameDecoder` (zero-sized when `enough` is disabled).
#[cfg(all(feature = "frame", feature = "std"))]
#[derive(Default)]
pub(crate) struct OwnedProgress {
    #[cfg(feature = "enough")]
    stop: Option<alloc::boxed::Box<dyn enough::Stop + Send + Sync>>,
    #[cfg(feature = "how-far")]
    pulse: Option<alloc::boxed::Box<dyn how_far::Pulse + Send + Sync>>,
}

#[cfg(all(feature = "frame", feature = "std"))]
impl OwnedProgress {
    #[inline(always)]
    pub(crate) const fn none() -> Self {
        Self {
            #[cfg(feature = "enough")]
            stop: None,
            #[cfg(feature = "how-far")]
            pulse: None,
        }
    }

    #[cfg(feature = "enough")]
    #[inline]
    pub(crate) fn set_stop(&mut self, stop: impl enough::Stop + 'static) {
        self.stop = Some(alloc::boxed::Box::new(stop));
    }

    #[cfg(feature = "how-far")]
    #[inline]
    pub(crate) fn set_pulse(&mut self, pulse: impl how_far::Pulse + 'static) {
        self.pulse = Some(alloc::boxed::Box::new(pulse));
    }

    #[inline]
    pub(crate) fn check(&self) -> Result<(), StopErr> {
        #[cfg(feature = "enough")]
        if let Some(stop) = self.stop.as_deref() {
            stop.check()?;
        }
        #[cfg(feature = "how-far")]
        if let Some(pulse) = self.pulse.as_deref() {
            pulse.check()?;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn as_progress(&self) -> Progress<'_> {
        #[cfg(feature = "how-far")]
        if let Some(pulse) = self.pulse.as_deref() {
            return Progress::pulse(pulse);
        }
        #[cfg(feature = "enough")]
        if let Some(stop) = self.stop.as_deref() {
            return Progress::stop(stop);
        }
        Progress::none()
    }
}
