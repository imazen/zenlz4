use alloc::vec::Vec;
use core::fmt;
#[cfg(feature = "std")]
use std::io::{self, Write};

#[cfg(feature = "std")]
use crate::progress::OwnedProgress;
use crate::{
    block::{
        WINDOW_SIZE,
        compress::compress_internal_with_progress,
        hashtable::{HashTable, HashTable4K},
    },
    progress::{Progress, StopErr},
    sink::SliceSink,
    xxhash32::XxHash32,
};

use super::Error;
use super::{
    BlockSize,
    header::{BLOCK_INFO_SIZE, BlockInfo, BlockMode, FrameInfo, MAX_FRAME_INFO_SIZE},
};

#[inline(always)]
fn map_stop_frame(err: StopErr) -> Error {
    #[cfg(feature = "enough")]
    {
        Error::Stopped(err)
    }
    #[cfg(not(feature = "enough"))]
    {
        match err {}
    }
}

/// A sans-I/O, `no_std + alloc` streaming LZ4 frame encoder.
///
/// Feed uncompressed bytes with [`write`](Self::write) (or
/// `write_with_stop` / `write_with_pulse`), drain framed LZ4 output from
/// [`pending`](Self::pending) via [`consume`](Self::consume), and finalize
/// with [`finish`](Self::finish).
///
/// Internal buffers and the 16 KiB compression hash table are allocated
/// lazily and fallibly on first use, so constructing `StreamEncoder` never
/// allocates or fails. Works cleanly in `no_std + alloc`, WebAssembly, and
/// async runtimes such as Tokio (`AsyncWrite` wrappers).
pub struct StreamEncoder {
    src: Vec<u8>,
    src_start: usize,
    src_end: usize,
    ext_dict_offset: usize,
    ext_dict_len: usize,
    src_stream_offset: usize,
    compression_table: Option<HashTable4K>,
    content_hasher: XxHash32,
    content_len: u64,
    out: Vec<u8>,
    out_start: usize,
    out_end: usize,
    is_frame_open: bool,
    data_to_frame_written: bool,
    frame_info: FrameInfo,
}

impl Default for StreamEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamEncoder {
    /// Creates a new `StreamEncoder` with default [`FrameInfo`] settings
    /// (content checksum enabled, independent blocks, automatic block sizing).
    pub fn new() -> Self {
        Self::with_info(FrameInfo::default())
    }

    /// Creates a new `StreamEncoder` with the given [`FrameInfo`].
    ///
    /// Internal buffers and the 16 KiB compression hash table are allocated
    /// lazily and fallibly on the first write or finish.
    pub fn with_info(frame_info: FrameInfo) -> Self {
        Self {
            src: Vec::new(),
            src_start: 0,
            src_end: 0,
            ext_dict_offset: 0,
            ext_dict_len: 0,
            src_stream_offset: 0,
            compression_table: None,
            content_hasher: XxHash32::new(0),
            content_len: 0,
            out: Vec::new(),
            out_start: 0,
            out_end: 0,
            is_frame_open: false,
            data_to_frame_written: false,
            frame_info,
        }
    }

    /// Returns the [`FrameInfo`] configured for this encoder.
    pub fn frame_info(&self) -> &FrameInfo {
        &self.frame_info
    }

    /// Returns framed LZ4 output bytes ready to be written to the caller's sink.
    ///
    /// After writing some or all of this slice, call [`consume`](Self::consume)
    /// with the number of bytes taken.
    #[inline]
    pub fn pending(&self) -> &[u8] {
        &self.out[self.out_start..self.out_end]
    }

    /// Marks `amt` bytes from [`pending`](Self::pending) as drained.
    ///
    /// # Panics
    /// Panics if `amt > self.pending().len()`.
    #[inline]
    pub fn consume(&mut self, amt: usize) {
        assert!(amt <= self.out_end - self.out_start);
        self.out_start += amt;
        if self.out_start == self.out_end {
            self.out_start = 0;
            self.out_end = 0;
        }
    }

    /// Copies up to `dst.len()` bytes from [`pending`](Self::pending) into `dst`,
    /// advancing the internal output cursor and returning the number of bytes copied.
    #[inline]
    pub fn drain_into(&mut self, dst: &mut [u8]) -> usize {
        let avail = self.out_end - self.out_start;
        let n = avail.min(dst.len());
        if n > 0 {
            dst[..n].copy_from_slice(&self.out[self.out_start..self.out_start + n]);
            self.consume(n);
        }
        n
    }

    /// Feeds uncompressed bytes into the encoder, returning the number of input
    /// bytes consumed.
    ///
    /// Returns `Ok(0)` when `input` is non-empty and [`pending`](Self::pending)
    /// holds a completed block or trailer that must be drained first
    /// (backpressure to keep internal memory strictly bounded).
    #[inline]
    pub fn write(&mut self, input: &[u8]) -> Result<usize, Error> {
        self.write_with_progress(input, &mut Progress::none())
    }

    /// Feeds uncompressed bytes into the encoder with cooperative cancellation
    /// via `enough::Stop` (checked every 64 KiB inside each block).
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    #[inline]
    pub fn write_with_stop(
        &mut self,
        input: &[u8],
        stop: &dyn enough::Stop,
    ) -> Result<usize, Error> {
        self.write_with_progress(input, &mut Progress::stop(stop))
    }

    /// Feeds uncompressed bytes into the encoder with cooperative cancellation
    /// and uncompressed-byte progress reporting via `how_far::Pulse`.
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    #[inline]
    pub fn write_with_pulse(
        &mut self,
        input: &[u8],
        pulse: &dyn how_far::Pulse,
    ) -> Result<usize, Error> {
        self.write_with_progress(input, &mut Progress::pulse(pulse))
    }

    /// Flushes any buffered uncompressed bytes as an LZ4 block into
    /// [`pending`](Self::pending).
    ///
    /// Returns `Ok(true)` once both the internal input buffer and
    /// [`pending`](Self::pending) are empty, or `Ok(false)` while
    /// [`pending`](Self::pending) still contains bytes to drain.
    #[inline]
    pub fn flush(&mut self) -> Result<bool, Error> {
        self.flush_with_progress(&mut Progress::none())
    }

    /// Flushes buffered bytes with cooperative cancellation via `enough::Stop`.
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    #[inline]
    pub fn flush_with_stop(&mut self, stop: &dyn enough::Stop) -> Result<bool, Error> {
        self.flush_with_progress(&mut Progress::stop(stop))
    }

    /// Flushes buffered bytes with cooperative cancellation and progress via
    /// `how_far::Pulse`.
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    #[inline]
    pub fn flush_with_pulse(&mut self, pulse: &dyn how_far::Pulse) -> Result<bool, Error> {
        self.flush_with_progress(&mut Progress::pulse(pulse))
    }

    /// Finishes the current LZ4 frame (flushing any buffered input, emitting an
    /// empty frame if nothing was written yet, and appending the `EndMark` and
    /// optional xxHash32 content checksum).
    ///
    /// Returns `Ok(true)` once the frame is finalized and
    /// [`pending`](Self::pending) is completely drained, or `Ok(false)` while
    /// [`pending`](Self::pending) still has bytes to drain.
    #[inline]
    pub fn finish(&mut self) -> Result<bool, Error> {
        self.finish_with_progress(&mut Progress::none())
    }

    /// Finishes the current LZ4 frame with cooperative cancellation via `enough::Stop`.
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    #[inline]
    pub fn finish_with_stop(&mut self, stop: &dyn enough::Stop) -> Result<bool, Error> {
        self.finish_with_progress(&mut Progress::stop(stop))
    }

    /// Finishes the current LZ4 frame with cooperative cancellation and progress
    /// via `how_far::Pulse`.
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    #[inline]
    pub fn finish_with_pulse(&mut self, pulse: &dyn how_far::Pulse) -> Result<bool, Error> {
        self.finish_with_progress(&mut Progress::pulse(pulse))
    }

    fn init(&mut self) -> Result<(), Error> {
        if self.compression_table.is_none() {
            let table = HashTable4K::try_new().map_err(|_| Error::AllocationFailed)?;
            self.compression_table = Some(table);
        }
        let max_block_size = self.frame_info.block_size().get_size();
        let src_size = if self.frame_info.block_mode() == BlockMode::Linked {
            max_block_size * 2 + WINDOW_SIZE
        } else {
            max_block_size
        };
        // Space for frame header + 4B block header + max compressed block + 4B block checksum
        // + 4B EndMark + 4B content checksum.
        let out_size = MAX_FRAME_INFO_SIZE
            + BLOCK_INFO_SIZE
            + crate::block::compress::max_compressed_size(max_block_size)
            + 12;

        if self.src.capacity() < src_size {
            self.src
                .try_reserve_exact(src_size - self.src.len())
                .map_err(|_| Error::AllocationFailed)?;
        }
        if self.out.len() < out_size {
            self.out
                .try_reserve_exact(out_size - self.out.len())
                .map_err(|_| Error::AllocationFailed)?;
            self.out.resize(out_size, 0);
        }
        Ok(())
    }

    /// True if `pending()` holds a completed block/trailer or partially-drained
    /// bytes that must be drained before appending another block.
    #[inline]
    fn needs_drain_for_block(&self) -> bool {
        self.out_start < self.out_end && (self.out_start > 0 || self.out_end > MAX_FRAME_INFO_SIZE)
    }

    fn begin_frame(&mut self, buf_len: usize, progress: &mut Progress<'_>) -> Result<(), Error> {
        if progress.is_active() {
            progress.check_initial().map_err(map_stop_frame)?;
        }
        if self.frame_info.block_size() == BlockSize::Auto {
            self.frame_info
                .set_block_size(BlockSize::from_buf_length(buf_len));
        }
        self.init()?;
        let size = self
            .frame_info
            .write(&mut self.out[..MAX_FRAME_INFO_SIZE])?;
        self.out_start = 0;
        self.out_end = size;
        self.is_frame_open = true;

        if self.content_len != 0 {
            self.content_len = 0;
            self.src_stream_offset = 0;
            self.src.clear();
            self.src_start = 0;
            self.src_end = 0;
            self.ext_dict_len = 0;
            self.content_hasher = XxHash32::new(0);
            if let Some(table) = self.compression_table.as_mut() {
                table.clear();
            }
        }
        Ok(())
    }

    fn emit_block(&mut self, progress: &mut Progress<'_>) -> Result<(), Error> {
        debug_assert!(self.is_frame_open);
        debug_assert!(!self.needs_drain_for_block());
        let max_block_size = self.frame_info.block_size().get_size();
        debug_assert!(self.src_end - self.src_start <= max_block_size);

        let table = self
            .compression_table
            .as_mut()
            .expect("compression_table initialized in begin_frame");

        if self.src_stream_offset + max_block_size + WINDOW_SIZE >= u32::MAX as usize / 2 {
            table.reposition((self.src_stream_offset - self.ext_dict_len) as u32);
            self.src_stream_offset = self.ext_dict_len;
        }

        let input = &self.src[..self.src_end];
        let src = &input[self.src_start..];
        let base = self.out_end;
        let payload_start = base + BLOCK_INFO_SIZE;
        let dst_required = crate::block::compress::max_compressed_size(src.len());
        let needed = payload_start + dst_required + 12;
        if self.out.len() < needed {
            self.out
                .try_reserve(needed - self.out.len())
                .map_err(|_| Error::AllocationFailed)?;
            self.out.resize(needed, 0);
        }

        let mut sink = SliceSink::new(
            &mut self.out[payload_start..payload_start + dst_required],
            0,
        );
        let compress_result = if self.ext_dict_len != 0 {
            debug_assert_eq!(self.frame_info.block_mode(), BlockMode::Linked);
            compress_internal_with_progress::<_, true>(
                input,
                self.src_start,
                &mut sink,
                table,
                &self.src[self.ext_dict_offset..self.ext_dict_offset + self.ext_dict_len],
                self.src_stream_offset,
                progress,
            )
        } else {
            compress_internal_with_progress::<_, false>(
                input,
                self.src_start,
                &mut sink,
                table,
                b"",
                self.src_stream_offset,
                progress,
            )
        };

        let comp_len = match compress_result {
            Ok(n) => n,
            #[cfg(feature = "enough")]
            Err(crate::block::CompressError::Stopped(r)) => return Err(Error::Stopped(r)),
            Err(e) => return Err(Error::CompressionError(e)),
        };

        let (block_info, payload_len) = if comp_len < src.len() {
            (BlockInfo::Compressed(comp_len as u32), comp_len)
        } else {
            self.out[payload_start..payload_start + src.len()].copy_from_slice(src);
            (BlockInfo::Uncompressed(src.len() as u32), src.len())
        };

        block_info.write(&mut self.out[base..payload_start])?;
        let mut cursor = payload_start + payload_len;
        if self.frame_info.block_checksums() {
            let block_checksum = XxHash32::oneshot(0, &self.out[payload_start..cursor]);
            self.out[cursor..cursor + 4].copy_from_slice(&block_checksum.to_le_bytes());
            cursor += 4;
        }
        self.out_end = cursor;

        if self.frame_info.content_checksum() {
            self.content_hasher.update(src);
        }

        self.content_len += src.len() as u64;
        self.src_start += src.len();
        debug_assert_eq!(self.src_start, self.src_end);
        if self.frame_info.block_mode() == BlockMode::Linked {
            debug_assert!(self.src.capacity() >= max_block_size * 2 + WINDOW_SIZE);
            if self.src_start >= max_block_size + WINDOW_SIZE {
                self.ext_dict_offset = self.src_end - WINDOW_SIZE;
                self.ext_dict_len = WINDOW_SIZE;
                self.src_stream_offset += self.src_end;
                self.src_start = 0;
                self.src_end = 0;
            } else if self.src_start + self.ext_dict_len > WINDOW_SIZE {
                let delta = self
                    .ext_dict_len
                    .min(self.src_start + self.ext_dict_len - WINDOW_SIZE);
                self.ext_dict_offset += delta;
                self.ext_dict_len -= delta;
                debug_assert!(self.src_start + self.ext_dict_len >= WINDOW_SIZE);
            }
            debug_assert!(
                self.ext_dict_len == 0 || self.src_start + max_block_size <= self.ext_dict_offset
            );
        } else {
            debug_assert_eq!(self.ext_dict_len, 0);
            debug_assert!(self.src.capacity() >= max_block_size);
            self.src_start = 0;
            self.src_end = 0;
            self.src_stream_offset += src.len();
        }
        debug_assert!(self.src_start <= self.src_end);
        debug_assert!(self.src_start + max_block_size <= self.src.capacity());
        Ok(())
    }

    fn append_end_frame(&mut self) -> Result<(), Error> {
        debug_assert!(self.is_frame_open);
        self.is_frame_open = false;
        if let Some(expected) = self.frame_info.content_size() {
            if expected != self.content_len {
                return Err(Error::ContentLengthError {
                    expected,
                    actual: self.content_len,
                });
            }
        }
        let cursor = self.out_end;
        let extra = BLOCK_INFO_SIZE
            + if self.frame_info.content_checksum() {
                4
            } else {
                0
            };
        if self.out.len() < cursor + extra {
            self.out
                .try_reserve(cursor + extra - self.out.len())
                .map_err(|_| Error::AllocationFailed)?;
            self.out.resize(cursor + extra, 0);
        }
        BlockInfo::EndMark.write(&mut self.out[cursor..cursor + BLOCK_INFO_SIZE])?;
        let mut next = cursor + BLOCK_INFO_SIZE;
        if self.frame_info.content_checksum() {
            let content_checksum = self.content_hasher.finish();
            self.out[next..next + 4].copy_from_slice(&content_checksum.to_le_bytes());
            next += 4;
        }
        self.out_end = next;
        Ok(())
    }

    pub(crate) fn write_with_progress(
        &mut self,
        input: &[u8],
        progress: &mut Progress<'_>,
    ) -> Result<usize, Error> {
        if input.is_empty() {
            return Ok(0);
        }
        if self.needs_drain_for_block() {
            return Ok(0);
        }
        if !self.is_frame_open {
            self.begin_frame(input.len(), progress)?;
        }
        let max_block_size = self.frame_info.block_size().get_size();
        let src_filled = self.src_end - self.src_start;
        let max_fill_len = max_block_size - src_filled;
        let fill_len = max_fill_len.min(input.len());
        vec_copy_overwriting(&mut self.src, self.src_end, &input[..fill_len]);
        self.src_end += fill_len;

        if self.src_end - self.src_start == max_block_size {
            self.emit_block(progress)?;
        }
        Ok(fill_len)
    }

    pub(crate) fn flush_with_progress(
        &mut self,
        progress: &mut Progress<'_>,
    ) -> Result<bool, Error> {
        if self.src_start != self.src_end {
            if self.needs_drain_for_block() {
                return Ok(false);
            }
            self.emit_block(progress)?;
        }
        Ok(self.out_start == self.out_end)
    }

    pub(crate) fn finish_with_progress(
        &mut self,
        progress: &mut Progress<'_>,
    ) -> Result<bool, Error> {
        if progress.is_active() {
            progress.check_initial().map_err(map_stop_frame)?;
        }
        if self.src_start != self.src_end {
            if self.needs_drain_for_block() {
                return Ok(false);
            }
            self.emit_block(progress)?;
        }
        if !self.is_frame_open && !self.data_to_frame_written {
            if self.out_start < self.out_end {
                return Ok(false);
            }
            self.begin_frame(0, progress)?;
        }
        if self.is_frame_open {
            if self.out_start > 0 {
                return Ok(false);
            }
            self.append_end_frame()?;
            self.data_to_frame_written = true;
        }
        if progress.is_active() {
            progress.finish().map_err(map_stop_frame)?;
        }
        Ok(self.out_start == self.out_end)
    }

    pub(crate) fn compress_all_with_progress(
        mut self,
        mut input: &[u8],
        progress: &mut Progress<'_>,
    ) -> Result<Vec<u8>, Error> {
        if progress.is_active() {
            progress.check_initial().map_err(map_stop_frame)?;
        }
        let mut out = Vec::new();
        while !input.is_empty() {
            let n = self.write_with_progress(input, progress)?;
            input = &input[n..];
            let p = self.pending();
            if !p.is_empty() {
                out.try_reserve(p.len())
                    .map_err(|_| Error::AllocationFailed)?;
                out.extend_from_slice(p);
                let len = p.len();
                self.consume(len);
            }
        }
        loop {
            let done = self.finish_with_progress(progress)?;
            let p = self.pending();
            if !p.is_empty() {
                out.try_reserve(p.len())
                    .map_err(|_| Error::AllocationFailed)?;
                out.extend_from_slice(p);
                let len = p.len();
                self.consume(len);
            }
            if done {
                break;
            }
        }
        Ok(out)
    }
}

impl fmt::Debug for StreamEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamEncoder")
            .field("frame_info", &self.frame_info)
            .field("is_frame_open", &self.is_frame_open)
            .field("content_len", &self.content_len)
            .field("buffered_input", &(self.src_end - self.src_start))
            .field("pending_output", &(self.out_end - self.out_start))
            .finish()
    }
}

/// A streaming `std::io::Write` compressor for the LZ4 frame format.
///
/// Built directly on top of the sans-I/O [`StreamEncoder`]. Writes are buffered
/// internally up to the frame's block size, so wrapping the inner writer in
/// `std::io::BufWriter` is unnecessary.
///
/// Finalize the stream with [`finish()`](Self::finish),
/// [`try_finish()`](Self::try_finish), or [`auto_finish()`](Self::auto_finish).
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
pub struct FrameEncoder<W: io::Write> {
    stream: StreamEncoder,
    w: W,
    progress: OwnedProgress,
}

#[cfg(feature = "std")]
fn drain_encoder_to_writer(stream: &mut StreamEncoder, w: &mut dyn Write) -> io::Result<()> {
    let p = stream.pending();
    if !p.is_empty() {
        let len = p.len();
        w.write_all(p)?;
        stream.consume(len);
    }
    Ok(())
}

#[cfg(feature = "std")]
impl<W: io::Write> FrameEncoder<W> {
    /// Returns a wrapper around `self` that finishes the frame on drop.
    ///
    /// Errors on drop are silently ignored; use [`finish()`](Self::finish) or
    /// [`try_finish()`](Self::try_finish) to handle errors explicitly.
    pub fn auto_finish(self) -> AutoFinishEncoder<W> {
        AutoFinishEncoder {
            encoder: Some(self),
        }
    }

    /// Creates a new `FrameEncoder` wrapping `wtr` with the given [`FrameInfo`].
    ///
    /// Internal buffers and the 16 KiB compression hash table are allocated
    /// lazily and fallibly on the first write.
    pub fn with_info(wtr: W, frame_info: FrameInfo) -> Self {
        Self {
            stream: StreamEncoder::with_info(frame_info),
            w: wtr,
            progress: OwnedProgress::none(),
        }
    }

    /// Attaches cooperative cancellation (`enough::Stop`), checked every 64 KiB
    /// inside each compressed block.
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    pub fn with_stop(mut self, stop: impl enough::Stop + 'static) -> Self {
        self.progress.set_stop(stop);
        self
    }

    /// Attaches cooperative cancellation and uncompressed-byte progress reporting
    /// (`how_far::Pulse`), checked and reported every 64 KiB inside each block.
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    pub fn with_pulse(mut self, pulse: impl how_far::Pulse + 'static) -> Self {
        self.progress.set_pulse(pulse);
        self
    }

    /// Creates a new `FrameEncoder` wrapping `wtr` with default [`FrameInfo`]
    /// settings (content checksum enabled, independent blocks, automatic block
    /// sizing).
    pub fn new(wtr: W) -> Self {
        Self::with_info(wtr, FrameInfo::default())
    }

    /// Returns the [`FrameInfo`] configured for this encoder.
    pub fn frame_info(&self) -> &FrameInfo {
        self.stream.frame_info()
    }

    /// Consumes this encoder, flushing buffered bytes and writing the frame terminator.
    pub fn finish(mut self) -> Result<W, Error> {
        self.try_finish()?;
        Ok(self.w)
    }

    /// Flushes buffered bytes and writes the frame terminator if a frame is open
    /// (or writes a valid empty frame if nothing has been written yet).
    pub fn try_finish(&mut self) -> Result<(), Error> {
        self.progress.check().map_err(map_stop_frame)?;
        let mut progress = self.progress.as_progress();
        loop {
            let done = self.stream.finish_with_progress(&mut progress)?;
            drain_encoder_to_writer(&mut self.stream, &mut self.w).map_err(Error::from)?;
            if done {
                return Ok(());
            }
        }
    }

    /// Returns the underlying writer without flushing or finishing the frame.
    pub fn into_inner(self) -> W {
        self.w
    }

    /// Gets a shared reference to the underlying writer.
    pub fn get_ref(&self) -> &W {
        &self.w
    }

    /// Gets a mutable reference to the underlying writer.
    pub fn get_mut(&mut self) -> &mut W {
        &mut self.w
    }
}

#[cfg(feature = "std")]
impl<W: io::Write> io::Write for FrameEncoder<W> {
    fn write(&mut self, mut buf: &[u8]) -> io::Result<usize> {
        self.progress
            .check()
            .map_err(|e| io::Error::from(map_stop_frame(e)))?;
        let total = buf.len();
        let mut progress = self.progress.as_progress();
        while !buf.is_empty() {
            drain_encoder_to_writer(&mut self.stream, &mut self.w)?;
            let n = self
                .stream
                .write_with_progress(buf, &mut progress)
                .map_err(io::Error::from)?;
            buf = &buf[n..];
            drain_encoder_to_writer(&mut self.stream, &mut self.w)?;
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.progress
            .check()
            .map_err(|e| io::Error::from(map_stop_frame(e)))?;
        let mut progress = self.progress.as_progress();
        loop {
            let done = self
                .stream
                .flush_with_progress(&mut progress)
                .map_err(io::Error::from)?;
            drain_encoder_to_writer(&mut self.stream, &mut self.w)?;
            if done {
                return Ok(());
            }
        }
    }
}

/// Wrapper around [`FrameEncoder`] that calls [`FrameEncoder::try_finish`] on drop.
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
pub struct AutoFinishEncoder<W: Write> {
    encoder: Option<FrameEncoder<W>>,
}

#[cfg(feature = "std")]
impl<W: fmt::Debug + Write> fmt::Debug for AutoFinishEncoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoFinishEncoder")
            .field("encoder", &self.encoder)
            .finish()
    }
}

#[cfg(feature = "std")]
impl<W: io::Write> Drop for AutoFinishEncoder<W> {
    fn drop(&mut self) {
        if let Some(mut encoder) = self.encoder.take() {
            let _ = encoder.try_finish();
        }
    }
}

#[cfg(feature = "std")]
impl<W: Write> Write for AutoFinishEncoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.encoder.as_mut().unwrap().write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.encoder.as_mut().unwrap().flush()
    }
}

#[cfg(feature = "std")]
impl<W: fmt::Debug + io::Write> fmt::Debug for FrameEncoder<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameEncoder")
            .field("w", &self.w)
            .field("stream", &self.stream)
            .finish()
    }
}

#[inline]
fn vec_copy_overwriting(target: &mut Vec<u8>, target_start: usize, src: &[u8]) {
    debug_assert!(target_start + src.len() <= target.capacity());
    let overwrite_len = (target.len() - target_start).min(src.len());
    target[target_start..target_start + overwrite_len].copy_from_slice(&src[..overwrite_len]);
    target.extend_from_slice(&src[overwrite_len..]);
}
