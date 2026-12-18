use std::{
    fmt,
    io::{self, BufRead, ErrorKind},
    mem::size_of,
};

use super::Error;
use super::header::{
    BlockInfo, BlockMode, BlockSize, FrameInfo, LZ4F_LEGACY_MAGIC_NUMBER, MAGIC_NUMBER_SIZE,
    MAX_FRAME_INFO_SIZE, MIN_FRAME_INFO_SIZE,
};
use crate::block::WINDOW_SIZE;
#[cfg(feature = "how-far")]
use crate::progress::PulseCheck;
#[cfg(feature = "enough")]
use crate::progress::StopCheck;
use crate::progress::{NoCheck, ProgressCheck, StopErr};
use crate::xxhash32::XxHash32;

#[inline(always)]
fn map_stop_frame_io(err: StopErr) -> io::Error {
    #[cfg(feature = "enough")]
    {
        io::Error::from(Error::Stopped(err))
    }
    #[cfg(not(feature = "enough"))]
    {
        match err {}
    }
}

/// A streaming `std::io::Read` and `std::io::BufRead` decompressor for the LZ4
/// frame format (including legacy frames).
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
pub struct FrameDecoder<R: io::Read> {
    r: R,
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
    #[cfg(feature = "enough")]
    stop: Option<Box<dyn enough::Stop + Send + Sync>>,
    #[cfg(feature = "how-far")]
    pulse: Option<Box<dyn how_far::Pulse + Send + Sync>>,
}

impl<R: io::Read> FrameDecoder<R> {
    #[inline]
    fn check_stop(&self) -> io::Result<()> {
        #[cfg(feature = "enough")]
        if let Some(stop) = self.stop.as_deref() {
            stop.check()
                .map_err(|r| io::Error::from(Error::Stopped(r)))?;
        }
        #[cfg(feature = "how-far")]
        if let Some(pulse) = self.pulse.as_deref() {
            pulse
                .check()
                .map_err(|r| io::Error::from(Error::Stopped(r)))?;
        }
        Ok(())
    }

    /// Creates a new `FrameDecoder` wrapping `rdr`.
    pub fn new(rdr: R) -> FrameDecoder<R> {
        FrameDecoder {
            r: rdr,
            src: Vec::new(),
            dst: Vec::new(),
            dst_limit: 0,
            ext_dict_offset: 0,
            ext_dict_len: 0,
            dst_start: 0,
            dst_end: 0,
            current_frame_info: None,
            content_hasher: XxHash32::new(0),
            content_len: 0,
            total_decoded: 0,
            max_output_size: None,
            max_block_size: None,
            #[cfg(feature = "enough")]
            stop: None,
            #[cfg(feature = "how-far")]
            pulse: None,
        }
    }

    /// Attaches cooperative cancellation (`enough::Stop`), checked every 64 KiB
    /// inside each decoded block.
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    pub fn with_stop(mut self, stop: impl enough::Stop + 'static) -> Self {
        self.stop = Some(Box::new(stop));
        self
    }

    /// Attaches cooperative cancellation and uncompressed-byte progress reporting
    /// (`how_far::Pulse`), checked and reported every 64 KiB inside each block.
    #[cfg(feature = "how-far")]
    #[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
    pub fn with_pulse(mut self, pulse: impl how_far::Pulse + 'static) -> Self {
        self.pulse = Some(Box::new(pulse));
        self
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

    /// Reads the first byte(s) of a frame magic number, retrying on `Interrupted`.
    /// Returns `Ok(0)` on clean EOF at the very start of a frame.
    fn read_magic(&mut self, buf: &mut [u8; MAGIC_NUMBER_SIZE]) -> io::Result<usize> {
        loop {
            match self.r.read(&mut buf[..]) {
                Ok(0) => return Ok(0),
                Ok(MAGIC_NUMBER_SIZE) => return Ok(MAGIC_NUMBER_SIZE),
                Ok(n) => {
                    self.r.read_exact(&mut buf[n..])?;
                    return Ok(MAGIC_NUMBER_SIZE);
                }
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn read_frame_info(&mut self) -> Result<usize, io::Error> {
        self.check_stop()?;
        let mut buffer = [0u8; MAX_FRAME_INFO_SIZE];

        let mut magic_buf = [0u8; MAGIC_NUMBER_SIZE];
        if self.read_magic(&mut magic_buf)? == 0 {
            return Ok(0);
        }
        buffer[..MAGIC_NUMBER_SIZE].copy_from_slice(&magic_buf);

        if u32::from_le_bytes(magic_buf) != LZ4F_LEGACY_MAGIC_NUMBER {
            self.r
                .read_exact(&mut buffer[MAGIC_NUMBER_SIZE..MIN_FRAME_INFO_SIZE])?;
        }

        let required = FrameInfo::read_size(&buffer[..MIN_FRAME_INFO_SIZE])?;
        if required > MIN_FRAME_INFO_SIZE {
            self.r
                .read_exact(&mut buffer[MIN_FRAME_INFO_SIZE..required])?;
        }

        let frame_info = FrameInfo::read(&buffer[..required])?;
        if frame_info.dict_id().is_some() {
            return Err(Error::DictionaryNotSupported.into());
        }

        let max_block_size = frame_info.block_size().get_size();
        if let Some(limit) = self.max_block_size {
            if max_block_size > limit {
                return Err(Error::BlockSizeExceeded {
                    block_size: max_block_size,
                    max_block_size: limit,
                }
                .into());
            }
        }
        if let (Some(max_out), Some(declared)) = (self.max_output_size, frame_info.content_size()) {
            if self.total_decoded.saturating_add(declared) > max_out {
                return Err(Error::OutputTooLarge { max: max_out }.into());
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
                .map_err(|_| io::Error::from(Error::AllocationFailed))?;
        }
        self.dst_limit = dst_size;
        self.current_frame_info = Some(frame_info);
        self.content_hasher = XxHash32::new(0);
        self.content_len = 0;
        self.ext_dict_len = 0;
        self.dst_start = 0;
        self.dst_end = 0;
        Ok(required)
    }

    #[inline]
    fn read_checksum(r: &mut R) -> Result<u32, io::Error> {
        let mut checksum_buffer = [0u8; size_of::<u32>()];
        r.read_exact(&mut checksum_buffer[..])?;
        Ok(u32::from_le_bytes(checksum_buffer))
    }

    #[inline]
    fn check_block_checksum(data: &[u8], expected_checksum: u32) -> Result<(), io::Error> {
        let calc_checksum = XxHash32::oneshot(0, data);
        if calc_checksum != expected_checksum {
            return Err(Error::BlockChecksumError.into());
        }
        Ok(())
    }

    fn read_block(&mut self) -> io::Result<usize> {
        #[cfg(feature = "how-far")]
        if let Some(pulse) = self.pulse.take() {
            self.check_stop()?;
            let mut check = PulseCheck::new(pulse.as_ref());
            let res = self.read_block_with_progress(&mut check);
            self.pulse = Some(pulse);
            return res;
        }
        #[cfg(feature = "enough")]
        if let Some(stop) = self.stop.take() {
            let mut check = StopCheck::new(stop.as_ref());
            let res = self.read_block_with_progress(&mut check);
            self.stop = Some(stop);
            return res;
        }
        self.read_block_with_progress(&mut NoCheck)
    }

    fn read_block_with_progress<P: ProgressCheck>(
        &mut self,
        progress: &mut P,
    ) -> io::Result<usize> {
        if P::ACTIVE {
            progress.check_initial().map_err(map_stop_frame_io)?;
        }
        debug_assert_eq!(self.dst_start, self.dst_end);
        let frame_info = self.current_frame_info.as_ref().unwrap();
        let is_legacy = frame_info.is_legacy_frame();
        let block_mode = frame_info.block_mode();
        let block_checksums = frame_info.block_checksums();
        let content_checksum = frame_info.content_checksum();
        let expected_content_size = frame_info.content_size();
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

        let block_info = {
            let mut buffer = [0u8; 4];
            if let Err(err) = self.r.read_exact(&mut buffer) {
                // Legacy LZ4 frames have no EndMark and terminate cleanly at EOF.
                // Standard LZ4 frames must terminate with a 4-byte 0x00000000 EndMark.
                if is_legacy && err.kind() == ErrorKind::UnexpectedEof {
                    self.current_frame_info = None;
                    return Ok(0);
                }
                return Err(err);
            }
            BlockInfo::read(&buffer)?
        };

        let decoded_len = match block_info {
            BlockInfo::Uncompressed(len) => {
                let len = len as usize;
                if len > max_block_size {
                    return Err(Error::BlockTooBig.into());
                }
                if let Some(max_out) = self.max_output_size {
                    if self.total_decoded.saturating_add(len as u64) > max_out {
                        return Err(Error::OutputTooLarge { max: max_out }.into());
                    }
                }
                self.r.read_exact(vec_resize_and_get_mut(
                    &mut self.dst,
                    self.dst_start,
                    self.dst_start + len,
                ))?;
                if block_checksums {
                    let expected_checksum = Self::read_checksum(&mut self.r)?;
                    Self::check_block_checksum(
                        &self.dst[self.dst_start..self.dst_start + len],
                        expected_checksum,
                    )?;
                }
                if P::ACTIVE {
                    progress.record_bytes(len).map_err(map_stop_frame_io)?;
                    progress.finish().map_err(map_stop_frame_io)?;
                }
                len
            }
            BlockInfo::Compressed(len) => {
                let len = len as usize;
                let max_comp_len = if is_legacy {
                    crate::block::max_compressed_size(max_block_size)
                } else {
                    max_block_size
                };
                if len > max_comp_len {
                    return Err(Error::BlockTooBig.into());
                }
                if self.src.len() < len {
                    self.src
                        .try_reserve(len - self.src.len())
                        .map_err(|_| io::Error::from(Error::AllocationFailed))?;
                    self.src.resize(len, 0);
                }
                self.r.read_exact(&mut self.src[..len])?;
                if block_checksums {
                    let expected_checksum = Self::read_checksum(&mut self.r)?;
                    Self::check_block_checksum(&self.src[..len], expected_checksum)?;
                }

                // Cap block output slice to remaining allowed output when configured,
                // so a decompression bomb inside a single 4 MB block is stopped early.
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
                    crate::block::decompress::decompress_internal_with_progress::<true, _>(
                        &self.src[..len],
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
                    crate::block::decompress::decompress_internal_with_progress::<false, _>(
                        &self.src[..len],
                        &mut self.dst[..needed],
                        self.dst_start,
                        b"",
                        progress,
                    )
                };

                match decomp_res {
                    Ok(n) => n,
                    #[cfg(feature = "enough")]
                    Err(crate::block::DecompressError::Stopped(r)) => {
                        return Err(Error::Stopped(r).into());
                    }
                    Err(crate::block::DecompressError::OutputTooSmall { .. })
                        if self.max_output_size.is_some() && allowed_block_out < max_block_size =>
                    {
                        return Err(Error::OutputTooLarge {
                            max: self.max_output_size.unwrap(),
                        }
                        .into());
                    }
                    Err(e) => return Err(Error::DecompressionError(e).into()),
                }
            }
            BlockInfo::EndMark => {
                if let Some(expected) = expected_content_size {
                    if self.content_len != expected {
                        return Err(Error::ContentLengthError {
                            expected,
                            actual: self.content_len,
                        }
                        .into());
                    }
                }
                if content_checksum {
                    let expected_checksum = Self::read_checksum(&mut self.r)?;
                    let calc_checksum = self.content_hasher.finish();
                    if calc_checksum != expected_checksum {
                        return Err(Error::ContentChecksumError.into());
                    }
                }
                self.current_frame_info = None;
                return Ok(0);
            }
        };

        self.dst_end += decoded_len;
        self.content_len += decoded_len as u64;
        self.total_decoded += decoded_len as u64;

        if let Some(max_out) = self.max_output_size {
            if self.total_decoded > max_out {
                return Err(Error::OutputTooLarge { max: max_out }.into());
            }
        }

        if content_checksum {
            self.content_hasher
                .update(&self.dst[self.dst_start..self.dst_end]);
        }

        Ok(self.dst_end - self.dst_start)
    }

    #[cfg(feature = "enough")]
    pub(crate) fn fill_buf_with_progress<P: ProgressCheck>(
        &mut self,
        progress: &mut P,
    ) -> io::Result<&[u8]> {
        if self.dst_start == self.dst_end {
            if self.current_frame_info.is_none() && self.read_frame_info()? == 0 {
                return Ok(&[]);
            }
            self.read_block_with_progress(progress)?;
        }
        Ok(&self.dst[self.dst_start..self.dst_end])
    }

    fn read_more(&mut self) -> io::Result<usize> {
        if self.current_frame_info.is_none() && self.read_frame_info()? == 0 {
            return Ok(0);
        }
        self.read_block()
    }
}

impl<R: io::Read> io::Read for FrameDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.dst_start < self.dst_end {
                let read_len = std::cmp::min(self.dst_end - self.dst_start, buf.len());
                let dst_read_end = self.dst_start + read_len;
                buf[..read_len].copy_from_slice(&self.dst[self.dst_start..dst_read_end]);
                self.dst_start = dst_read_end;
                return Ok(read_len);
            }
            if self.read_more()? == 0 {
                return Ok(0);
            }
        }
    }

    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        let mut written = 0;
        loop {
            match self.fill_buf() {
                Ok([]) => return Ok(written),
                Ok(b) => {
                    let len = b.len();
                    buf.try_reserve(len)
                        .map_err(|_| io::Error::from(Error::AllocationFailed))?;
                    buf.extend_from_slice(b);
                    self.consume(len);
                    written += len;
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl<R: io::Read> io::BufRead for FrameDecoder<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.dst_start == self.dst_end {
            self.read_more()?;
        }
        Ok(&self.dst[self.dst_start..self.dst_end])
    }

    fn consume(&mut self, amt: usize) {
        assert!(amt <= self.dst_end - self.dst_start);
        self.dst_start += amt;
    }
}

impl<R: fmt::Debug + io::Read> fmt::Debug for FrameDecoder<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameDecoder")
            .field("r", &self.r)
            .field("content_hasher", &self.content_hasher)
            .field("content_len", &self.content_len)
            .field("total_decoded", &self.total_decoded)
            .field("max_output_size", &self.max_output_size)
            .field("max_block_size", &self.max_block_size)
            .field("src", &"[...]")
            .field("dst", &"[...]")
            .field("dst_start", &self.dst_start)
            .field("dst_end", &self.dst_end)
            .field("ext_dict_offset", &self.ext_dict_offset)
            .field("ext_dict_len", &self.ext_dict_len)
            .field("current_frame_info", &self.current_frame_info)
            .finish()
    }
}

#[inline]
fn vec_resize_and_get_mut(v: &mut Vec<u8>, start: usize, end: usize) -> &mut [u8] {
    if end > v.len() {
        v.resize(end, 0);
    }
    &mut v[start..end]
}
