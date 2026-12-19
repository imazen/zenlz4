use alloc::vec::Vec;
use core::fmt;
#[cfg(feature = "std")]
use std::io::{self, ErrorKind, Read};

use super::Error;
use super::header::{
    BlockInfo, BlockMode, BlockSize, FrameInfo, LZ4F_LEGACY_MAGIC_NUMBER, MAGIC_NUMBER_SIZE,
    MAX_FRAME_INFO_SIZE, MIN_FRAME_INFO_SIZE,
};
use crate::block::WINDOW_SIZE;
#[cfg(feature = "std")]
use crate::progress::OwnedProgress;
use crate::progress::{Progress, StopErr};
use crate::xxhash32::XxHash32;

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

/// Result status returned by [`StreamDecoder::decode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeStatus {
    /// More compressed input bytes are needed before further progress can be made.
    NeedInput,
    /// Decoded bytes are ready in [`StreamDecoder::output`]; drain them with
    /// [`StreamDecoder::consume_output`] before calling `decode` again.
    HasOutput,
    /// A complete LZ4 frame ended cleanly (all output drained and checksum verified).
    ///
    /// Continue calling [`StreamDecoder::decode`] with remaining bytes to decode
    /// concatenated frames, or call [`StreamDecoder::finish`] at EOF.
    FrameEnd,
}

#[derive(Debug)]
enum DecodeState {
    FrameMagic {
        buf: [u8; MAX_FRAME_INFO_SIZE],
        have: usize,
    },
    FrameHeader {
        buf: [u8; MAX_FRAME_INFO_SIZE],
        have: usize,
        required: usize,
    },
    BlockHeader {
        buf: [u8; 4],
        have: usize,
    },
    UncompressedBlock {
        len: usize,
        have: usize,
    },
    UncompressedBlockChecksum {
        len: usize,
        buf: [u8; 4],
        have: usize,
    },
    CompressedBlock {
        len: usize,
        have: usize,
    },
    CompressedBlockChecksum {
        len: usize,
        buf: [u8; 4],
        have: usize,
    },
    ContentChecksum {
        buf: [u8; 4],
        have: usize,
    },
}

impl Default for DecodeState {
    fn default() -> Self {
        Self::FrameMagic {
            buf: [0; MAX_FRAME_INFO_SIZE],
            have: 0,
        }
    }
}

/// A sans-I/O, `no_std + alloc` streaming LZ4 frame decoder (standard and
/// legacy frames, including concatenated frames).
///
/// Feed arbitrarily chunked compressed bytes (even 1 byte at a time) to
/// [`decode`](Self::decode), drain decoded output from [`output`](Self::output)
/// via [`consume_output`](Self::consume_output), and call [`finish`](Self::finish)
/// on EOF to verify standard frames were not truncated.
///
/// For untrusted input, configure [`with_max_output_size`](Self::with_max_output_size)
/// and [`with_max_block_size`](Self::with_max_block_size) before decoding.
/// Works cleanly in `no_std + alloc`, WebAssembly, and async runtimes such as
/// Tokio (`AsyncRead` wrappers).
pub struct StreamDecoder {
    state: DecodeState,
    current_frame_info: Option<FrameInfo>,
    content_hasher: XxHash32,
    content_len: u64,
    total_decoded: u64,
    max_output_size: Option<u64>,
    max_block_size: Option<usize>,
    src: Vec<u8>,
    dst: Vec<u8>,
    dst_limit: usize,
    ext_dict_offset: usize,
    ext_dict_len: usize,
    dst_start: usize,
    dst_end: usize,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamDecoder {
    /// Creates a new sans-I/O `StreamDecoder`.
    pub fn new() -> Self {
        Self {
            state: DecodeState::default(),
            current_frame_info: None,
            content_hasher: XxHash32::new(0),
            content_len: 0,
            total_decoded: 0,
            max_output_size: None,
            max_block_size: None,
            src: Vec::new(),
            dst: Vec::new(),
            dst_limit: 0,
            ext_dict_offset: 0,
            ext_dict_len: 0,
            dst_start: 0,
            dst_end: 0,
        }
    }

    /// Limits the total number of decompressed bytes produced by this decoder.
    ///
    /// Frames declaring a `content_size` above `max_bytes` are rejected before
    /// allocating block buffers, and streams without `content_size` are stopped
    /// as soon as cumulative output would exceed `max_bytes`.
    pub fn with_max_output_size(mut self, max_bytes: u64) -> Self {
        self.max_output_size = Some(max_bytes);
        self
    }

    /// Limits the maximum frame block size accepted by this decoder before
    /// allocating block buffers.
    ///
    /// Passing [`BlockSize::Auto`] clears the block-size limit. Setting
    /// `BlockSize::Max4MB` also rejects 8 MiB legacy frames.
    pub fn with_max_block_size(mut self, max_block_size: BlockSize) -> Self {
        self.max_block_size = max_block_size.max_bytes();
        self
    }

    /// Returns the [`FrameInfo`] of the frame currently being decoded, if any.
    pub fn frame_info(&self) -> Option<&FrameInfo> {
        self.current_frame_info.as_ref()
    }

    /// Returns decoded output bytes ready to be consumed.
    #[inline]
    pub fn output(&self) -> &[u8] {
        &self.dst[self.dst_start..self.dst_end]
    }

    /// Marks `amt` bytes from [`output`](Self::output) as consumed.
    ///
    /// # Panics
    /// Panics if `amt > self.output().len()`.
    #[inline]
    pub fn consume_output(&mut self, amt: usize) {
        assert!(amt <= self.dst_end - self.dst_start);
        self.dst_start += amt;
    }

    /// Copies up to `dst.len()` bytes from [`output`](Self::output) into `dst`,
    /// advancing the output cursor and returning the number of bytes copied.
    #[inline]
    pub fn drain_output(&mut self, dst: &mut [u8]) -> usize {
        let avail = self.dst_end - self.dst_start;
        let n = avail.min(dst.len());
        if n > 0 {
            dst[..n].copy_from_slice(&self.dst[self.dst_start..self.dst_start + n]);
            self.dst_start += n;
        }
        n
    }

    /// Returns the exact number of compressed input bytes needed to complete
    /// the current frame element (header, block, or checksum), or `0` when
    /// [`output`](Self::output) has undrained decoded bytes.
    ///
    /// Readers that must not over-read past the end of a frame can cap their
    /// read size to `next_input_len()`.
    pub fn next_input_len(&self) -> usize {
        if self.dst_start < self.dst_end {
            return 0;
        }
        match &self.state {
            DecodeState::FrameMagic { have, .. } => MAGIC_NUMBER_SIZE - *have,
            DecodeState::FrameHeader { have, required, .. } => *required - *have,
            DecodeState::BlockHeader { have, .. } => 4 - *have,
            DecodeState::UncompressedBlock { len, have } => *len - *have,
            DecodeState::UncompressedBlockChecksum { have, .. } => 4 - *have,
            DecodeState::CompressedBlock { len, have } => {
                let rem = *len - *have;
                let extra = if *have == 0
                    && self
                        .current_frame_info
                        .as_ref()
                        .is_some_and(FrameInfo::block_checksums)
                {
                    4
                } else {
                    0
                };
                rem + extra
            }
            DecodeState::CompressedBlockChecksum { have, .. } => 4 - *have,
            DecodeState::ContentChecksum { have, .. } => 4 - *have,
        }
    }

    /// Advances the decoder using compressed bytes from `input`.
    ///
    /// Returns `(bytes_consumed, status)`. Always drain [`output`](Self::output)
    /// when `DecodeStatus::HasOutput` is returned before calling `decode` again.
    #[inline]
    pub fn decode(&mut self, input: &[u8]) -> Result<(usize, DecodeStatus), Error> {
        self.decode_with_progress(input, &mut Progress::none())
    }

    /// Advances the decoder with cooperative cancellation via `enough::Stop`
    /// (checked every 64 KiB inside each block).
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    #[inline]
    pub fn decode_with_stop(
        &mut self,
        input: &[u8],
        stop: &dyn enough::Stop,
    ) -> Result<(usize, DecodeStatus), Error> {
        self.decode_with_progress(input, &mut Progress::stop(stop))
    }

    /// Advances the decoder with cooperative cancellation and uncompressed-byte
    /// progress reporting via `how_far::Pulse` (checked and reported every 64 KiB).
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    #[inline]
    pub fn decode_with_pulse(
        &mut self,
        input: &[u8],
        pulse: &dyn how_far::Pulse,
    ) -> Result<(usize, DecodeStatus), Error> {
        self.decode_with_progress(input, &mut Progress::pulse(pulse))
    }

    /// Signals end-of-input (EOF) to the decoder.
    ///
    /// Returns `Ok(())` if the stream ended cleanly at a frame boundary (or at a
    /// block boundary of a legacy LZ4 frame), or [`Error::UnexpectedEof`] if a
    /// standard frame or block was truncated.
    pub fn finish(&mut self) -> Result<(), Error> {
        match &self.state {
            DecodeState::FrameMagic { have: 0, .. } => Ok(()),
            DecodeState::BlockHeader { have: 0, .. }
                if self
                    .current_frame_info
                    .as_ref()
                    .is_some_and(FrameInfo::is_legacy_frame) =>
            {
                self.current_frame_info = None;
                self.state = DecodeState::default();
                Ok(())
            }
            _ => Err(Error::UnexpectedEof),
        }
    }

    #[inline]
    fn check_block_checksum(data: &[u8], expected_checksum: u32) -> Result<(), Error> {
        let calc_checksum = XxHash32::oneshot(0, data);
        if calc_checksum != expected_checksum {
            return Err(Error::BlockChecksumError);
        }
        Ok(())
    }

    fn init_frame(&mut self, frame_info: FrameInfo) -> Result<(), Error> {
        if frame_info.dict_id().is_some() {
            return Err(Error::DictionaryNotSupported);
        }

        let max_block_size = frame_info.block_size().get_size();
        if let Some(limit) = self.max_block_size {
            if max_block_size > limit {
                return Err(Error::BlockSizeExceeded {
                    block_size: max_block_size,
                    max_block_size: limit,
                });
            }
        }
        if let (Some(max_out), Some(declared)) = (self.max_output_size, frame_info.content_size()) {
            if self.total_decoded.saturating_add(declared) > max_out {
                return Err(Error::OutputTooLarge { max: max_out });
            }
        }

        let dst_size = if frame_info.block_mode() == BlockMode::Linked {
            max_block_size * 2 + WINDOW_SIZE
        } else {
            max_block_size
        };

        self.src.clear();
        self.dst.clear();
        if self.dst.capacity() < dst_size {
            self.dst
                .try_reserve_exact(dst_size)
                .map_err(|_| Error::AllocationFailed)?;
        }
        self.dst_limit = dst_size;
        self.current_frame_info = Some(frame_info);
        self.content_hasher = XxHash32::new(0);
        self.content_len = 0;
        self.ext_dict_len = 0;
        self.dst_start = 0;
        self.dst_end = 0;
        Ok(())
    }

    fn prepare_dst_for_block(&mut self) {
        debug_assert_eq!(self.dst_start, self.dst_end);
        let frame_info = self.current_frame_info.as_ref().unwrap();
        let block_mode = frame_info.block_mode();
        let max_block_size = frame_info.block_size().get_size();

        if block_mode == BlockMode::Linked {
            debug_assert!(self.dst_limit == max_block_size * 2 + WINDOW_SIZE);
            if self.dst_start + max_block_size > self.dst_limit {
                debug_assert!(self.dst_start >= max_block_size + WINDOW_SIZE);
                self.ext_dict_offset = self.dst_start - WINDOW_SIZE;
                self.ext_dict_len = WINDOW_SIZE;
                self.dst_start = 0;
                self.dst_end = 0;
            } else if self.dst_start + self.ext_dict_len > WINDOW_SIZE {
                let delta = self
                    .ext_dict_len
                    .min(self.dst_start + self.ext_dict_len - WINDOW_SIZE);
                self.ext_dict_offset += delta;
                self.ext_dict_len -= delta;
                debug_assert!(self.dst_start + self.ext_dict_len >= WINDOW_SIZE);
            }
        } else {
            debug_assert_eq!(self.ext_dict_len, 0);
            debug_assert_eq!(self.dst_limit, max_block_size);
            self.dst_start = 0;
            self.dst_end = 0;
        }
    }

    fn decompress_block_bytes(
        &mut self,
        compressed: &[u8],
        progress: &mut Progress<'_>,
    ) -> Result<usize, Error> {
        let frame_info = self.current_frame_info.as_ref().unwrap();
        let block_mode = frame_info.block_mode();
        let max_block_size = frame_info.block_size().get_size();

        let allowed_block_out = match self.max_output_size {
            Some(max_out) => {
                let rem = max_out.saturating_sub(self.total_decoded);
                (rem.min(max_block_size as u64)) as usize
            }
            None => max_block_size,
        };

        let with_dict_mode = block_mode == BlockMode::Linked && self.ext_dict_len != 0;
        let decomp_res = if with_dict_mode {
            debug_assert!(self.dst_start + max_block_size <= self.ext_dict_offset);
            let (head, tail) = self.dst.split_at_mut(self.ext_dict_offset);
            let ext_dict = &tail[..self.ext_dict_len];
            let end = (self.dst_start + allowed_block_out).min(head.len());
            crate::block::decompress::decompress_internal_with_progress::<true>(
                compressed,
                &mut head[..end],
                self.dst_start,
                ext_dict,
                progress,
            )
        } else {
            let needed = self.dst_start + allowed_block_out;
            if self.dst.len() < needed {
                self.dst.resize(needed, 0);
            }
            crate::block::decompress::decompress_internal_with_progress::<false>(
                compressed,
                &mut self.dst[..needed],
                self.dst_start,
                b"",
                progress,
            )
        };

        match decomp_res {
            Ok(n) => Ok(n),
            #[cfg(feature = "enough")]
            Err(crate::block::DecompressError::Stopped(r)) => Err(Error::Stopped(r)),
            Err(crate::block::DecompressError::OutputTooSmall { .. })
                if self.max_output_size.is_some() && allowed_block_out < max_block_size =>
            {
                Err(Error::OutputTooLarge {
                    max: self.max_output_size.unwrap(),
                })
            }
            Err(e) => Err(Error::DecompressionError(e)),
        }
    }

    fn commit_decoded_block(&mut self, decoded_len: usize) -> Result<bool, Error> {
        let content_checksum = self.current_frame_info.as_ref().unwrap().content_checksum();
        self.dst_end += decoded_len;
        self.content_len += decoded_len as u64;
        self.total_decoded += decoded_len as u64;

        if let Some(max_out) = self.max_output_size {
            if self.total_decoded > max_out {
                return Err(Error::OutputTooLarge { max: max_out });
            }
        }
        if content_checksum {
            self.content_hasher
                .update(&self.dst[self.dst_start..self.dst_end]);
        }
        self.state = DecodeState::BlockHeader {
            buf: [0; 4],
            have: 0,
        };
        Ok(self.dst_start < self.dst_end)
    }

    pub(crate) fn decode_with_progress(
        &mut self,
        input: &[u8],
        progress: &mut Progress<'_>,
    ) -> Result<(usize, DecodeStatus), Error> {
        if self.dst_start < self.dst_end {
            return Ok((0, DecodeStatus::HasOutput));
        }
        if progress.is_active() {
            progress.check_initial().map_err(map_stop_frame)?;
        }

        let mut pos = 0usize;
        loop {
            match &mut self.state {
                DecodeState::FrameMagic { buf, have } => {
                    let take = (MAGIC_NUMBER_SIZE - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < MAGIC_NUMBER_SIZE {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let magic = u32::from_le_bytes(buf[..4].try_into().unwrap());
                    if magic == LZ4F_LEGACY_MAGIC_NUMBER {
                        let frame_info = FrameInfo::read(&buf[..MAGIC_NUMBER_SIZE])?;
                        self.init_frame(frame_info)?;
                        self.state = DecodeState::BlockHeader {
                            buf: [0; 4],
                            have: 0,
                        };
                    } else {
                        let b = *buf;
                        self.state = DecodeState::FrameHeader {
                            buf: b,
                            have: MAGIC_NUMBER_SIZE,
                            required: MIN_FRAME_INFO_SIZE,
                        };
                    }
                }
                DecodeState::FrameHeader {
                    buf,
                    have,
                    required,
                } => {
                    let take = (*required - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < *required {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    if *required == MIN_FRAME_INFO_SIZE {
                        let full = FrameInfo::read_size(&buf[..MIN_FRAME_INFO_SIZE])?;
                        if full > *required {
                            *required = full;
                            continue;
                        }
                    }
                    let header_bytes = *buf;
                    let req = *required;
                    // Reset before parsing so recoverable errors like
                    // `SkippableFrame(len)` leave the decoder ready for the next frame.
                    self.state = DecodeState::default();
                    let frame_info = FrameInfo::read(&header_bytes[..req])?;
                    self.init_frame(frame_info)?;
                    self.state = DecodeState::BlockHeader {
                        buf: [0; 4],
                        have: 0,
                    };
                }
                DecodeState::BlockHeader { buf, have } => {
                    let take = (4 - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < 4 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let block_info = BlockInfo::read(&buf[..4])?;
                    let frame_info = self.current_frame_info.as_ref().unwrap();
                    let is_legacy = frame_info.is_legacy_frame();
                    let max_block_size = frame_info.block_size().get_size();
                    let expected_content_size = frame_info.content_size();
                    let content_checksum = frame_info.content_checksum();

                    match block_info {
                        BlockInfo::EndMark => {
                            if let Some(expected) = expected_content_size {
                                if self.content_len != expected {
                                    return Err(Error::ContentLengthError {
                                        expected,
                                        actual: self.content_len,
                                    });
                                }
                            }
                            if content_checksum {
                                self.state = DecodeState::ContentChecksum {
                                    buf: [0; 4],
                                    have: 0,
                                };
                            } else {
                                self.current_frame_info = None;
                                self.state = DecodeState::default();
                                return Ok((pos, DecodeStatus::FrameEnd));
                            }
                        }
                        BlockInfo::Uncompressed(len) => {
                            let len = len as usize;
                            if len > max_block_size {
                                return Err(Error::BlockTooBig);
                            }
                            if let Some(max_out) = self.max_output_size {
                                if self.total_decoded.saturating_add(len as u64) > max_out {
                                    return Err(Error::OutputTooLarge { max: max_out });
                                }
                            }
                            self.prepare_dst_for_block();
                            let end = self.dst_start + len;
                            if end > self.dst.len() {
                                self.dst.resize(end, 0);
                            }
                            self.state = DecodeState::UncompressedBlock { len, have: 0 };
                        }
                        BlockInfo::Compressed(len) => {
                            let len = len as usize;
                            let max_comp_len = if is_legacy {
                                crate::block::max_compressed_size(max_block_size)
                            } else {
                                max_block_size
                            };
                            if len > max_comp_len {
                                return Err(Error::BlockTooBig);
                            }
                            self.prepare_dst_for_block();
                            self.state = DecodeState::CompressedBlock { len, have: 0 };
                        }
                    }
                }
                DecodeState::UncompressedBlock { len, have } => {
                    let block_len = *len;
                    let take = (block_len - *have).min(input.len() - pos);
                    if take > 0 {
                        let dst_off = self.dst_start + *have;
                        self.dst[dst_off..dst_off + take].copy_from_slice(&input[pos..pos + take]);
                        *have += take;
                        pos += take;
                    }
                    if *have < block_len {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let block_checksums =
                        self.current_frame_info.as_ref().unwrap().block_checksums();
                    if block_checksums {
                        self.state = DecodeState::UncompressedBlockChecksum {
                            len: block_len,
                            buf: [0; 4],
                            have: 0,
                        };
                    } else {
                        if progress.is_active() {
                            progress.record_bytes(block_len).map_err(map_stop_frame)?;
                            progress.finish().map_err(map_stop_frame)?;
                        }
                        if self.commit_decoded_block(block_len)? {
                            return Ok((pos, DecodeStatus::HasOutput));
                        }
                    }
                }
                DecodeState::UncompressedBlockChecksum { len, buf, have } => {
                    let block_len = *len;
                    let take = (4 - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < 4 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let expected = u32::from_le_bytes(*buf);
                    Self::check_block_checksum(
                        &self.dst[self.dst_start..self.dst_start + block_len],
                        expected,
                    )?;
                    if progress.is_active() {
                        progress.record_bytes(block_len).map_err(map_stop_frame)?;
                        progress.finish().map_err(map_stop_frame)?;
                    }
                    if self.commit_decoded_block(block_len)? {
                        return Ok((pos, DecodeStatus::HasOutput));
                    }
                }
                DecodeState::CompressedBlock { len, have } => {
                    let block_len = *len;
                    let block_checksums =
                        self.current_frame_info.as_ref().unwrap().block_checksums();
                    let checksum_len = if block_checksums { 4 } else { 0 };

                    // Zero-copy fast path: entire compressed block (and optional
                    // checksum) is already contiguous in `input`.
                    if *have == 0 && input.len() - pos >= block_len + checksum_len {
                        let block_slice = &input[pos..pos + block_len];
                        if block_checksums {
                            let expected = u32::from_le_bytes(
                                input[pos + block_len..pos + block_len + 4]
                                    .try_into()
                                    .unwrap(),
                            );
                            Self::check_block_checksum(block_slice, expected)?;
                        }
                        pos += block_len + checksum_len;
                        let decoded_len = self.decompress_block_bytes(block_slice, progress)?;
                        if self.commit_decoded_block(decoded_len)? {
                            return Ok((pos, DecodeStatus::HasOutput));
                        }
                        continue;
                    }

                    // Chunked path: stage into `self.src` until full block arrives.
                    let take = (block_len - *have).min(input.len() - pos);
                    if take == 0 && *have < block_len {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    if self.src.len() < block_len {
                        self.src
                            .try_reserve(block_len - self.src.len())
                            .map_err(|_| Error::AllocationFailed)?;
                        self.src.resize(block_len, 0);
                    }
                    if take > 0 {
                        self.src[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                        *have += take;
                        pos += take;
                    }
                    if *have < block_len {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    if block_checksums {
                        self.state = DecodeState::CompressedBlockChecksum {
                            len: block_len,
                            buf: [0; 4],
                            have: 0,
                        };
                    } else {
                        let decoded_len = self.decompress_staged_src(block_len, progress)?;
                        if self.commit_decoded_block(decoded_len)? {
                            return Ok((pos, DecodeStatus::HasOutput));
                        }
                    }
                }
                DecodeState::CompressedBlockChecksum { len, buf, have } => {
                    let block_len = *len;
                    let take = (4 - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < 4 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let expected = u32::from_le_bytes(*buf);
                    Self::check_block_checksum(&self.src[..block_len], expected)?;
                    let decoded_len = self.decompress_staged_src(block_len, progress)?;
                    if self.commit_decoded_block(decoded_len)? {
                        return Ok((pos, DecodeStatus::HasOutput));
                    }
                }
                DecodeState::ContentChecksum { buf, have } => {
                    let take = (4 - *have).min(input.len() - pos);
                    if take == 0 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    buf[*have..*have + take].copy_from_slice(&input[pos..pos + take]);
                    *have += take;
                    pos += take;
                    if *have < 4 {
                        return Ok((pos, DecodeStatus::NeedInput));
                    }
                    let expected = u32::from_le_bytes(*buf);
                    let calc = self.content_hasher.finish();
                    if calc != expected {
                        return Err(Error::ContentChecksumError);
                    }
                    self.current_frame_info = None;
                    self.state = DecodeState::default();
                    return Ok((pos, DecodeStatus::FrameEnd));
                }
            }
        }
    }

    fn decompress_staged_src(
        &mut self,
        block_len: usize,
        progress: &mut Progress<'_>,
    ) -> Result<usize, Error> {
        let frame_info = self.current_frame_info.as_ref().unwrap();
        let block_mode = frame_info.block_mode();
        let max_block_size = frame_info.block_size().get_size();

        let allowed_block_out = match self.max_output_size {
            Some(max_out) => {
                let rem = max_out.saturating_sub(self.total_decoded);
                (rem.min(max_block_size as u64)) as usize
            }
            None => max_block_size,
        };

        let with_dict_mode = block_mode == BlockMode::Linked && self.ext_dict_len != 0;
        let decomp_res = if with_dict_mode {
            debug_assert!(self.dst_start + max_block_size <= self.ext_dict_offset);
            let (head, tail) = self.dst.split_at_mut(self.ext_dict_offset);
            let ext_dict = &tail[..self.ext_dict_len];
            let end = (self.dst_start + allowed_block_out).min(head.len());
            crate::block::decompress::decompress_internal_with_progress::<true>(
                &self.src[..block_len],
                &mut head[..end],
                self.dst_start,
                ext_dict,
                progress,
            )
        } else {
            let needed = self.dst_start + allowed_block_out;
            if self.dst.len() < needed {
                self.dst.resize(needed, 0);
            }
            crate::block::decompress::decompress_internal_with_progress::<false>(
                &self.src[..block_len],
                &mut self.dst[..needed],
                self.dst_start,
                b"",
                progress,
            )
        };

        match decomp_res {
            Ok(n) => Ok(n),
            #[cfg(feature = "enough")]
            Err(crate::block::DecompressError::Stopped(r)) => Err(Error::Stopped(r)),
            Err(crate::block::DecompressError::OutputTooSmall { .. })
                if self.max_output_size.is_some() && allowed_block_out < max_block_size =>
            {
                Err(Error::OutputTooLarge {
                    max: self.max_output_size.unwrap(),
                })
            }
            Err(e) => Err(Error::DecompressionError(e)),
        }
    }
}

impl fmt::Debug for StreamDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamDecoder")
            .field("current_frame_info", &self.current_frame_info)
            .field("content_len", &self.content_len)
            .field("total_decoded", &self.total_decoded)
            .field("max_output_size", &self.max_output_size)
            .field("max_block_size", &self.max_block_size)
            .field("buffered_output", &(self.dst_end - self.dst_start))
            .finish()
    }
}

/// A streaming `std::io::Read` and `std::io::BufRead` decompressor for the LZ4
/// frame format (including legacy frames).
///
/// Built directly on top of the sans-I/O [`StreamDecoder`]. Never reads past
/// the end of the current frame so [`into_inner`](Self::into_inner) leaves the
/// underlying reader positioned at the exact frame boundary.
///
/// By default a streaming `FrameDecoder` places no upper bound on total
/// output length so arbitrarily large files can be streamed. For untrusted
/// inputs, configure limits with
/// [`with_max_output_size`](Self::with_max_output_size) and
/// [`with_max_block_size`](Self::with_max_block_size), or use the bounded
/// one-shot [`decompress_with_limit`](super::decompress_with_limit).
///
/// On concatenated streams, `read` returns `Ok(0)` at the end of each frame;
/// calling `read` again automatically begins decoding the next frame.
#[cfg(feature = "std")]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
pub struct FrameDecoder<R: io::Read> {
    stream: StreamDecoder,
    r: R,
    read_buf: Vec<u8>,
    progress: OwnedProgress,
}

#[cfg(feature = "std")]
fn fill_stream_from_reader<'a>(
    stream: &'a mut StreamDecoder,
    r: &mut dyn Read,
    read_buf: &mut Vec<u8>,
    progress: &mut Progress<'_>,
) -> io::Result<&'a [u8]> {
    while stream.output().is_empty() {
        let need = stream.next_input_len();
        debug_assert!(need > 0);
        let mut stack_buf = [0u8; 64];
        let slice = if need <= stack_buf.len() {
            &mut stack_buf[..need]
        } else {
            if read_buf.len() < need {
                read_buf
                    .try_reserve(need - read_buf.len())
                    .map_err(|_| io::Error::from(Error::AllocationFailed))?;
                read_buf.resize(need, 0);
            }
            &mut read_buf[..need]
        };

        let n = loop {
            match r.read(slice) {
                Ok(n) => break n,
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        };

        if n == 0 {
            stream.finish().map_err(io::Error::from)?;
            return Ok(&[]);
        }

        let (consumed, status) = stream
            .decode_with_progress(&slice[..n], progress)
            .map_err(io::Error::from)?;
        debug_assert_eq!(consumed, n);
        match status {
            DecodeStatus::NeedInput => continue,
            DecodeStatus::HasOutput => break,
            DecodeStatus::FrameEnd => return Ok(&[]),
        }
    }
    Ok(stream.output())
}

#[cfg(feature = "std")]
fn read_from_stream(
    stream: &mut StreamDecoder,
    r: &mut dyn Read,
    read_buf: &mut Vec<u8>,
    buf: &mut [u8],
    progress: &mut Progress<'_>,
) -> io::Result<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    let avail = fill_stream_from_reader(stream, r, read_buf, progress)?;
    if avail.is_empty() {
        return Ok(0);
    }
    Ok(stream.drain_output(buf))
}

#[cfg(feature = "std")]
fn read_to_end_from_stream(
    stream: &mut StreamDecoder,
    r: &mut dyn Read,
    read_buf: &mut Vec<u8>,
    out: &mut Vec<u8>,
    progress: &mut Progress<'_>,
) -> io::Result<usize> {
    let mut written = 0;
    loop {
        match fill_stream_from_reader(stream, r, read_buf, progress) {
            Ok([]) => return Ok(written),
            Ok(b) => {
                let len = b.len();
                out.try_reserve(len)
                    .map_err(|_| io::Error::from(Error::AllocationFailed))?;
                out.extend_from_slice(b);
                stream.consume_output(len);
                written += len;
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(feature = "std")]
impl<R: io::Read> FrameDecoder<R> {
    /// Creates a new `FrameDecoder` wrapping `rdr`.
    pub fn new(rdr: R) -> FrameDecoder<R> {
        FrameDecoder {
            stream: StreamDecoder::new(),
            r: rdr,
            read_buf: Vec::new(),
            progress: OwnedProgress::none(),
        }
    }

    /// Attaches cooperative cancellation (`enough::Stop`), checked every 64 KiB
    /// inside each decoded block.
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

    /// Limits the total number of decompressed bytes produced by this decoder.
    ///
    /// Frames declaring a `content_size` above `max_bytes` are rejected before
    /// allocating block buffers, and streams without `content_size` are stopped
    /// as soon as cumulative output would exceed `max_bytes`.
    pub fn with_max_output_size(mut self, max_bytes: u64) -> Self {
        self.stream = self.stream.with_max_output_size(max_bytes);
        self
    }

    /// Limits the maximum frame block size accepted by this decoder before
    /// allocating block buffers.
    ///
    /// Passing [`BlockSize::Auto`] clears the block-size limit. Setting
    /// `BlockSize::Max4MB` also rejects 8 MiB legacy frames.
    pub fn with_max_block_size(mut self, max_block_size: BlockSize) -> Self {
        self.stream = self.stream.with_max_block_size(max_block_size);
        self
    }

    /// Returns the [`FrameInfo`] of the frame currently being decoded, if any.
    pub fn frame_info(&self) -> Option<&FrameInfo> {
        self.stream.frame_info()
    }

    /// Gets a shared reference to the underlying reader.
    pub fn get_ref(&self) -> &R {
        &self.r
    }

    /// Gets a mutable reference to the underlying reader.
    pub fn get_mut(&mut self) -> &mut R {
        &mut self.r
    }

    /// Consumes the decoder and returns the underlying reader.
    pub fn into_inner(self) -> R {
        self.r
    }
}

#[cfg(feature = "std")]
impl<R: io::Read> io::Read for FrameDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.progress
            .check()
            .map_err(|e| io::Error::from(map_stop_frame(e)))?;
        let mut progress = self.progress.as_progress();
        read_from_stream(
            &mut self.stream,
            &mut self.r,
            &mut self.read_buf,
            buf,
            &mut progress,
        )
    }

    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        self.progress
            .check()
            .map_err(|e| io::Error::from(map_stop_frame(e)))?;
        let mut progress = self.progress.as_progress();
        read_to_end_from_stream(
            &mut self.stream,
            &mut self.r,
            &mut self.read_buf,
            buf,
            &mut progress,
        )
    }
}

#[cfg(feature = "std")]
impl<R: io::Read> io::BufRead for FrameDecoder<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.progress
            .check()
            .map_err(|e| io::Error::from(map_stop_frame(e)))?;
        let mut progress = self.progress.as_progress();
        fill_stream_from_reader(
            &mut self.stream,
            &mut self.r,
            &mut self.read_buf,
            &mut progress,
        )
    }

    fn consume(&mut self, amt: usize) {
        self.stream.consume_output(amt);
    }
}

#[cfg(feature = "std")]
impl<R: fmt::Debug + io::Read> fmt::Debug for FrameDecoder<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameDecoder")
            .field("r", &self.r)
            .field("stream", &self.stream)
            .finish()
    }
}
