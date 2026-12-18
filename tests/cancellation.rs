#![forbid(unsafe_code)]

#[cfg(feature = "enough")]
mod enough_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use enough::{Stop, StopReason, Unstoppable};
    use zenlz4::block::{
        CompressError, DecompressError, compress_into_with_stop, decompress_into_with_stop,
        decompress_size_prepended_with_limit_and_stop, max_compressed_size, try_compress_with_stop,
    };

    /// Stops after `limit` calls to `check()` (0 = already stopped).
    #[derive(Clone)]
    struct AfterChecks {
        calls: Arc<AtomicUsize>,
        limit: usize,
    }

    impl AfterChecks {
        fn new(limit: usize) -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                limit,
            }
        }

        fn count(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl Stop for AfterChecks {
        fn check(&self) -> Result<(), StopReason> {
            let n = self.calls.fetch_add(1, Ordering::Relaxed);
            if n >= self.limit {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }

    fn make_payload(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state: u32 = 0x1234_5678;
        for i in 0..len {
            if i % 64 < 40 {
                out.push((i % 29) as u8 + b'a');
            } else {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                out.push((state >> 24) as u8);
            }
        }
        out
    }

    #[test]
    fn block_stop_immediate_and_midstream() {
        let payload = make_payload(2 * 1024 * 1024);

        // Unstoppable succeeds and round-trips identically to plain compress.
        let compressed = try_compress_with_stop(&payload, &Unstoppable).unwrap();
        let mut out = vec![0u8; payload.len()];
        let dec_len = decompress_into_with_stop(&compressed, &mut out, &Unstoppable).unwrap();
        assert_eq!(dec_len, payload.len());
        assert_eq!(out, payload);

        // Pre-cancelled stops immediately on first check.
        let pre_cancel = AfterChecks::new(0);
        assert!(matches!(
            try_compress_with_stop(&payload, &pre_cancel),
            Err(CompressError::Stopped(StopReason::Cancelled))
        ));
        assert_eq!(pre_cancel.count(), 1);

        let mut dst = vec![0u8; max_compressed_size(payload.len())];
        let pre_cancel_into = AfterChecks::new(0);
        assert!(matches!(
            compress_into_with_stop(&payload, &mut dst, &pre_cancel_into),
            Err(CompressError::Stopped(StopReason::Cancelled))
        ));
        assert_eq!(pre_cancel_into.count(), 1);

        // Mid-stream cancellation fires during a 2 MiB block (> 256 KiB checkpoints).
        let mid_cancel = AfterChecks::new(3);
        assert!(matches!(
            try_compress_with_stop(&payload, &mid_cancel),
            Err(CompressError::Stopped(StopReason::Cancelled))
        ));
        assert!(mid_cancel.count() >= 4);

        let mid_dec_cancel = AfterChecks::new(3);
        assert!(matches!(
            decompress_into_with_stop(&compressed, &mut out, &mid_dec_cancel),
            Err(DecompressError::Stopped(StopReason::Cancelled))
        ));
        assert!(mid_dec_cancel.count() >= 4);

        // Size-prepended helper honors both limit and stop.
        let prepended = zenlz4::block::compress_prepend_size(&payload);
        let mid_prep_cancel = AfterChecks::new(2);
        assert!(matches!(
            decompress_size_prepended_with_limit_and_stop(
                &prepended,
                payload.len(),
                &mid_prep_cancel
            ),
            Err(DecompressError::Stopped(StopReason::Cancelled))
        ));
        let ok =
            decompress_size_prepended_with_limit_and_stop(&prepended, payload.len(), &Unstoppable)
                .unwrap();
        assert_eq!(ok, payload);
    }

    #[cfg(feature = "frame")]
    #[test]
    fn frame_stop_oneshot_and_streaming_no_retry_loop() {
        use std::io::{Read as _, Write as _};
        use zenlz4::frame::{
            BlockSize, Error as FrameError, FrameDecoder, FrameEncoder, FrameInfo,
            compress_with_stop, decompress_with_limit_and_stop,
        };

        let payload = make_payload(2 * 1024 * 1024);
        let info = FrameInfo::new()
            .with_block_size(BlockSize::Max256KB)
            .with_content_size(Some(payload.len() as u64));

        // One-shot round-trip with Unstoppable.
        let framed = compress_with_stop(&payload, info.clone(), &Unstoppable).unwrap();
        let decoded = decompress_with_limit_and_stop(&framed, payload.len(), &Unstoppable).unwrap();
        assert_eq!(decoded, payload);

        // One-shot mid-stream cancel.
        let mid_enc = AfterChecks::new(3);
        assert!(matches!(
            compress_with_stop(&payload, info.clone(), &mid_enc),
            Err(FrameError::Stopped(StopReason::Cancelled))
        ));
        let mid_dec = AfterChecks::new(3);
        assert!(matches!(
            decompress_with_limit_and_stop(&framed, payload.len(), &mid_dec),
            Err(FrameError::Stopped(StopReason::Cancelled))
        ));

        // Streaming FrameEncoder::with_stop and FrameDecoder::with_stop.
        // Crucially, io::copy and read_to_end MUST NOT spin-retry on Stopped.
        let enc_stop = AfterChecks::new(2);
        let mut enc = FrameEncoder::with_info(Vec::new(), info).with_stop(enc_stop.clone());
        let io_err = enc.write_all(&payload).unwrap_err();
        assert_ne!(io_err.kind(), std::io::ErrorKind::Interrupted);
        assert!(matches!(
            FrameError::from(io_err),
            FrameError::Stopped(StopReason::Cancelled)
        ));

        let dec_stop = AfterChecks::new(2);
        let mut dec = FrameDecoder::new(framed.as_slice()).with_stop(dec_stop.clone());
        let mut out = Vec::new();
        let io_err = dec.read_to_end(&mut out).unwrap_err();
        assert_ne!(io_err.kind(), std::io::ErrorKind::Interrupted);
        assert!(matches!(
            FrameError::from(io_err),
            FrameError::Stopped(StopReason::Cancelled)
        ));
        assert!(
            dec_stop.count() <= 4,
            "read_to_end must not retry on Stopped (got {} checks)",
            dec_stop.count()
        );
    }

    #[cfg(feature = "frame")]
    #[test]
    fn frame_encoder_lazy_init_and_empty_frame() {
        use zenlz4::frame::{FrameEncoder, decompress};

        // Constructing and dropping without writing should not fail or touch writer.
        let enc = FrameEncoder::new(Vec::new());
        assert!(enc.into_inner().is_empty());

        // Finishing an empty encoder writes a valid empty LZ4 frame.
        let empty_frame = FrameEncoder::new(Vec::new()).finish().unwrap();
        assert!(decompress(&empty_frame).unwrap().is_empty());

        // Pre-cancelled empty encoder fails cleanly in finish().
        let cancelled = FrameEncoder::new(Vec::new())
            .with_stop(AfterChecks::new(0))
            .finish();
        assert!(matches!(
            cancelled,
            Err(zenlz4::frame::Error::Stopped(StopReason::Cancelled))
        ));
    }
}

#[cfg(feature = "how-far")]
mod how_far_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use how_far::{Stop, StopReason, Total, Unstoppable, prelude::*};
    use how_far_along::{Phase, PulseTree};
    use how_far_really::{
        diagnostics::{DiagnosticPulse, Options},
        profile::{Profiler, StdClock},
    };
    use zenlz4::block::{
        CompressError, DecompressError, compress_into_with_pulse, decompress_into_with_pulse,
        decompress_size_prepended_with_limit_and_pulse, max_compressed_size,
        try_compress_with_pulse,
    };

    #[derive(Clone, Default)]
    struct FlagStop(Arc<AtomicBool>);

    impl FlagStop {
        fn cancel(&self) {
            self.0.store(true, Ordering::Release);
        }
    }

    impl Stop for FlagStop {
        fn check(&self) -> Result<(), StopReason> {
            if self.0.load(Ordering::Acquire) {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }

    fn make_payload(len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state: u32 = 0xDEAD_BEEF;
        for i in 0..len {
            if i % 48 < 32 {
                out.push(((i / 4) % 26) as u8 + b'A');
            } else {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                out.push((state >> 24) as u8);
            }
        }
        out
    }

    fn diag_options() -> Options {
        #[cfg(debug_assertions)]
        {
            // Unoptimized debug builds on shared CI runners are 20-50x slower;
            // strict 10 ms / 50 ms wall-clock budgets are enforced in release builds.
            let mut opts = Options::default();
            opts.stop_gap_target = Duration::from_millis(200);
            opts.report_gap_target = Duration::from_millis(500);
            opts.uneven_pace_ratio = 20.0;
            opts
        }
        #[cfg(not(debug_assertions))]
        {
            Options::default()
        }
    }

    #[test]
    fn block_pulse_diagnostics_clean_and_exact() {
        let payload = make_payload(4 * 1024 * 1024);
        let opts = diag_options();

        // Block compress with DiagnosticPulse.
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-block-compress", Total::Exact(payload.len() as u64)),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let res = try_compress_with_pulse(&payload, &pulse);
        let compressed = res.finish_phase(pulse).unwrap();
        profiler.operation_returned();
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on block compress: {findings:#?}"
        );

        // Block compress_into with DiagnosticPulse.
        let mut dst = vec![0u8; max_compressed_size(payload.len())];
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new(
                    "lz4-block-compress-into",
                    Total::Exact(payload.len() as u64),
                ),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let written = compress_into_with_pulse(&payload, &mut dst, &pulse)
            .finish_phase(pulse)
            .unwrap();
        profiler.operation_returned();
        assert_eq!(&dst[..written], compressed.as_slice());
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on block compress_into: {findings:#?}"
        );

        // Block decompress_into with DiagnosticPulse.
        let mut out = vec![0u8; payload.len()];
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-block-decompress", Total::Exact(payload.len() as u64)),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let dec_len = decompress_into_with_pulse(&compressed, &mut out, &pulse)
            .finish_phase(pulse)
            .unwrap();
        profiler.operation_returned();
        assert_eq!(dec_len, payload.len());
        assert_eq!(out, payload);
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on block decompress: {findings:#?}"
        );

        // Size-prepended decompress with DiagnosticPulse.
        let prepended = zenlz4::block::compress_prepend_size(&payload);
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new(
                    "lz4-block-decompress-prepended",
                    Total::Exact(payload.len() as u64),
                ),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let decoded =
            decompress_size_prepended_with_limit_and_pulse(&prepended, payload.len(), &pulse)
                .finish_phase(pulse)
                .unwrap();
        profiler.operation_returned();
        assert_eq!(decoded, payload);
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on block decompress_size_prepended: {findings:#?}"
        );
    }

    #[cfg(feature = "frame")]
    #[test]
    fn frame_pulse_diagnostics_clean_and_exact() {
        use std::io::{Read as _, Write as _};
        use zenlz4::frame::{
            BlockSize, FrameDecoder, FrameEncoder, FrameInfo, compress_with_pulse,
            decompress_with_limit_and_pulse,
        };

        let payload = make_payload(4 * 1024 * 1024);
        let opts = diag_options();
        let info = FrameInfo::new()
            .with_block_size(BlockSize::Max4MB)
            .with_content_size(Some(payload.len() as u64));

        // One-shot frame compress with DiagnosticPulse (single 4 MiB block).
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-frame-compress", Total::Exact(payload.len() as u64)),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let framed = compress_with_pulse(&payload, info.clone(), &pulse)
            .finish_phase(pulse)
            .unwrap();
        profiler.operation_returned();
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on frame compress: {findings:#?}"
        );

        // One-shot frame decompress with DiagnosticPulse (single 4 MiB block).
        let profiler = Profiler::new(StdClock::new(), 256);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-frame-decompress", Total::Exact(payload.len() as u64)),
                Unstoppable,
            ),
            &profiler,
        );
        let observer = pulse.observer();
        let decoded = decompress_with_limit_and_pulse(&framed, payload.len(), &pulse)
            .finish_phase(pulse)
            .unwrap();
        profiler.operation_returned();
        assert_eq!(decoded, payload);
        let trace = profiler.snapshot().with_progress(observer.snapshot());
        let findings = trace.diagnose(&opts);
        assert!(
            findings.is_empty(),
            "unexpected diagnostic findings on frame decompress: {findings:#?}"
        );

        // Streaming FrameEncoder::with_pulse & FrameDecoder::with_pulse.
        let enc_tree = PulseTree::new(
            Phase::new("lz4-stream-encode", Total::Exact(payload.len() as u64)),
            Unstoppable,
        );
        let enc_obs = enc_tree.observer();
        let mut enc = FrameEncoder::with_info(Vec::new(), info).with_pulse(enc_tree);
        enc.write_all(&payload).unwrap();
        let streamed = enc.finish().unwrap();
        assert_eq!(enc_obs.snapshot().completed, payload.len() as u64);

        let dec_tree = PulseTree::new(
            Phase::new("lz4-stream-decode", Total::Exact(payload.len() as u64)),
            Unstoppable,
        );
        let dec_obs = dec_tree.observer();
        let mut dec = FrameDecoder::new(streamed.as_slice()).with_pulse(dec_tree);
        let mut out = Vec::new();
        dec.read_to_end(&mut out).unwrap();
        assert_eq!(out, payload);
        assert_eq!(dec_obs.snapshot().completed, payload.len() as u64);
    }

    #[test]
    fn pulse_cancel_latency_under_20ms() {
        let payload = make_payload(8 * 1024 * 1024);
        let stop = FlagStop::default();
        stop.cancel();

        let profiler = Profiler::new(StdClock::new(), 64);
        let pulse = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-cancel-block", Total::Exact(payload.len() as u64)),
                stop,
            ),
            &profiler,
        );
        profiler.cancellation_requested();
        let start = std::time::Instant::now();
        let res = try_compress_with_pulse(&payload, &pulse);
        let elapsed = start.elapsed();
        assert!(matches!(
            res,
            Err(CompressError::Stopped(StopReason::Cancelled))
        ));
        let _ = res.finish_phase(pulse);
        profiler.operation_returned();
        assert!(
            elapsed < Duration::from_millis(20),
            "cancellation took {elapsed:?}, expected < 20 ms"
        );

        // Also check decode cancellation latency on a compressed 8 MiB payload.
        let compressed = zenlz4::block::compress(&payload);
        let mut out = vec![0u8; payload.len()];
        let stop2 = FlagStop::default();
        stop2.cancel();
        let pulse2 = DiagnosticPulse::new(
            PulseTree::new(
                Phase::new("lz4-cancel-decode", Total::Exact(payload.len() as u64)),
                stop2,
            ),
            &profiler,
        );
        let start2 = std::time::Instant::now();
        let res2 = decompress_into_with_pulse(&compressed, &mut out, &pulse2);
        let elapsed2 = start2.elapsed();
        assert!(matches!(
            res2,
            Err(DecompressError::Stopped(StopReason::Cancelled))
        ));
        let _ = res2.finish_phase(pulse2);
        assert!(
            elapsed2 < Duration::from_millis(20),
            "decode cancellation took {elapsed2:?}, expected < 20 ms"
        );
    }
}
