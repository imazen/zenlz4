//! LZ4 Frame Format
//!
//! As defined in <https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md>.
//!
//! # Example: one-shot compression and decompression
//!
//! ```
//! let input = b"Hello, LZ4 frame format! Hello, LZ4 frame format!";
//! let compressed = zenlz4::frame::compress(input).unwrap();
//! let decompressed = zenlz4::frame::decompress_with_limit(&compressed, 1024).unwrap();
//! assert_eq!(decompressed, input);
//! ```
//!
//! # Example: streaming compression
//!
//! ```no_run
//! use std::io;
//! let stdin = io::stdin();
//! let stdout = io::stdout();
//! let mut rdr = stdin.lock();
//! let mut wtr = zenlz4::frame::FrameEncoder::new(stdout.lock());
//! io::copy(&mut rdr, &mut wtr).expect("I/O operation failed");
//! wtr.finish().unwrap();
//! ```

use std::{
    fmt,
    io::{self, BufRead as _, Write as _},
};

pub(crate) mod decoder;
pub(crate) mod encoder;
pub(crate) mod header;

pub use decoder::FrameDecoder;
pub use encoder::{AutoFinishEncoder, FrameEncoder};
pub use header::{BlockMode, BlockSize, FrameInfo};

/// Default maximum decompressed output size enforced by [`decompress`]
/// (1 GiB) to guard against decompression bombs on untrusted input.
///
/// Use [`decompress_with_limit`] to specify a custom limit.
pub const DEFAULT_MAX_FRAME_DECOMPRESS_SIZE: usize = 1024 * 1024 * 1024;

/// Errors that can occur during LZ4 frame compression or decompression.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Block compression error.
    CompressionError(crate::block::CompressError),
    /// Block decompression error.
    DecompressionError(crate::block::DecompressError),
    /// Underlying I/O error.
    IoError(io::Error),
    /// Unsupported block size code in frame descriptor.
    UnsupportedBlockSize(u8),
    /// Unsupported frame format version bits.
    UnsupportedVersion(u8),
    /// Input does not begin with a valid LZ4 frame magic number.
    WrongMagicNumber,
    /// Reserved bits in FLG or BD descriptor bytes were non-zero.
    ReservedBitsSet,
    /// Block size header is malformed.
    InvalidBlockInfo,
    /// Block payload size exceeds the frame's maximum block size.
    BlockTooBig,
    /// Frame header xxHash32 checksum mismatch.
    HeaderChecksumError,
    /// Block xxHash32 checksum mismatch.
    BlockChecksumError,
    /// Content xxHash32 checksum mismatch.
    ContentChecksumError,
    /// Encountered a skippable frame with the given payload length in bytes.
    ///
    /// Callers may skip this many bytes from the underlying reader via
    /// [`FrameDecoder::get_mut`] and continue reading subsequent frames.
    SkippableFrame(u32),
    /// Frame references an external dictionary ID, which is not supported.
    DictionaryNotSupported,
    /// Actual decompressed length does not match the frame header's content size.
    ContentLengthError {
        /// Content length declared in the frame header.
        expected: u64,
        /// Actual number of decompressed bytes.
        actual: u64,
    },
    /// Decompressed output would exceed the configured output size limit.
    OutputTooLarge {
        /// Configured maximum allowed decompressed bytes.
        max: u64,
    },
    /// Frame's declared block size exceeds the decoder's configured limit.
    BlockSizeExceeded {
        /// Frame's declared maximum block size in bytes.
        block_size: usize,
        /// Configured maximum allowed block size in bytes.
        max_block_size: usize,
    },
    /// Failed to allocate an internal frame buffer.
    AllocationFailed,
    /// Operation was cancelled via cooperative cancellation (`enough` / `how-far`).
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    Stopped(enough::StopReason),
}

#[cfg(feature = "enough")]
impl From<enough::StopReason> for Error {
    #[inline]
    fn from(reason: enough::StopReason) -> Self {
        Self::Stopped(reason)
    }
}

#[cfg(feature = "enough")]
impl enough::AsStopReason for Error {
    #[inline]
    fn as_stop_reason(&self) -> Option<enough::StopReason> {
        match self {
            Self::Stopped(reason) => Some(*reason),
            Self::CompressionError(e) => e.as_stop_reason(),
            Self::DecompressionError(e) => e.as_stop_reason(),
            _ => None,
        }
    }
}

impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::IoError(e) => e,
            Error::AllocationFailed => io::Error::new(io::ErrorKind::OutOfMemory, e),
            Error::CompressionError(_)
            | Error::DecompressionError(_)
            | Error::SkippableFrame(_)
            | Error::DictionaryNotSupported
            | Error::OutputTooLarge { .. }
            | Error::BlockSizeExceeded { .. } => io::Error::other(e),
            #[cfg(feature = "enough")]
            Error::Stopped(_) => io::Error::other(e),
            Error::WrongMagicNumber
            | Error::UnsupportedBlockSize(..)
            | Error::UnsupportedVersion(..)
            | Error::ReservedBitsSet
            | Error::InvalidBlockInfo
            | Error::BlockTooBig
            | Error::HeaderChecksumError
            | Error::ContentChecksumError
            | Error::BlockChecksumError
            | Error::ContentLengthError { .. } => io::Error::new(io::ErrorKind::InvalidData, e),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.get_ref()
            .and_then(|inner| inner.downcast_ref::<Error>())
            .is_some()
        {
            *e.into_inner().unwrap().downcast::<Error>().unwrap()
        } else {
            Error::IoError(e)
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CompressionError(e) => write!(f, "LZ4 block compression error: {e}"),
            Self::DecompressionError(e) => write!(f, "LZ4 block decompression error: {e}"),
            Self::IoError(e) => write!(f, "LZ4 frame I/O error: {e}"),
            Self::UnsupportedBlockSize(code) => {
                write!(f, "unsupported LZ4 frame block size code: {code}")
            }
            Self::UnsupportedVersion(ver) => write!(f, "unsupported LZ4 frame version: {ver:#x}"),
            Self::WrongMagicNumber => f.write_str("wrong magic number for LZ4 frame format"),
            Self::ReservedBitsSet => f.write_str("reserved bits set in LZ4 frame descriptor"),
            Self::InvalidBlockInfo => f.write_str("malformed LZ4 frame block header"),
            Self::BlockTooBig => f.write_str("LZ4 block exceeds declared frame maximum block size"),
            Self::HeaderChecksumError => f.write_str("LZ4 frame header checksum mismatch"),
            Self::BlockChecksumError => f.write_str("LZ4 frame block checksum mismatch"),
            Self::ContentChecksumError => f.write_str("LZ4 frame content checksum mismatch"),
            Self::SkippableFrame(len) => {
                write!(f, "encountered LZ4 skippable frame ({len} bytes)")
            }
            Self::DictionaryNotSupported => {
                f.write_str("LZ4 frame external dictionaries are not supported")
            }
            Self::ContentLengthError { expected, actual } => write!(
                f,
                "LZ4 frame content length mismatch: expected {expected}, got {actual}"
            ),
            Self::OutputTooLarge { max } => {
                write!(
                    f,
                    "LZ4 frame output exceeds configured limit of {max} bytes"
                )
            }
            Self::BlockSizeExceeded {
                block_size,
                max_block_size,
            } => write!(
                f,
                "LZ4 frame block size {block_size} exceeds configured limit of {max_block_size}"
            ),
            Self::AllocationFailed => f.write_str("failed to allocate LZ4 frame buffer"),
            #[cfg(feature = "enough")]
            Self::Stopped(reason) => write!(f, "LZ4 frame operation stopped: {reason}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CompressionError(e) => Some(e),
            Self::DecompressionError(e) => Some(e),
            Self::IoError(e) => Some(e),
            _ => None,
        }
    }
}

/// Compresses `input` into a single standard LZ4 frame with content size and
/// xxHash32 content checksum enabled.
pub fn compress(input: &[u8]) -> Result<Vec<u8>, Error> {
    let info = FrameInfo::new().with_content_size(Some(input.len() as u64));
    compress_with_info(input, info)
}

/// Compresses `input` into an LZ4 frame using the given [`FrameInfo`].
pub fn compress_with_info(input: &[u8], frame_info: FrameInfo) -> Result<Vec<u8>, Error> {
    let mut encoder = FrameEncoder::with_info(Vec::new(), frame_info);
    encoder.write_all(input).map_err(Error::from)?;
    encoder.finish()
}

/// Decompresses one or more concatenated LZ4 frames from `input` into a
/// `Vec<u8>`, enforcing [`DEFAULT_MAX_FRAME_DECOMPRESS_SIZE`] (1 GiB).
///
/// For stricter per-request memory limits on untrusted input, use
/// [`decompress_with_limit`].
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, Error> {
    decompress_with_limit(input, DEFAULT_MAX_FRAME_DECOMPRESS_SIZE)
}

/// Decompresses one or more concatenated LZ4 frames from `input` into a
/// `Vec<u8>`, rejecting any output exceeding `max_output_size` bytes.
pub fn decompress_with_limit(input: &[u8], max_output_size: usize) -> Result<Vec<u8>, Error> {
    let mut decoder = FrameDecoder::new(input).with_max_output_size(max_output_size as u64);
    let mut out = Vec::new();
    loop {
        loop {
            let chunk = decoder.fill_buf().map_err(Error::from)?;
            if chunk.is_empty() {
                break;
            }
            let len = chunk.len();
            out.try_reserve(len).map_err(|_| Error::AllocationFailed)?;
            out.extend_from_slice(chunk);
            decoder.consume(len);
        }
        if decoder.get_ref().is_empty() {
            break;
        }
    }
    Ok(out)
}

/// Compresses `input` into an LZ4 frame with cooperative cancellation via
/// `enough::Stop` (checked every 64 KiB inside each block).
#[cfg(feature = "enough")]
#[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
pub fn compress_with_stop(
    input: &[u8],
    frame_info: FrameInfo,
    stop: &dyn enough::Stop,
) -> Result<Vec<u8>, Error> {
    let mut check = crate::progress::StopCheck::new(stop);
    FrameEncoder::with_info(Vec::new(), frame_info).compress_all_with_progress(input, &mut check)
}

/// Compresses `input` into an LZ4 frame with cooperative cancellation and
/// uncompressed-byte progress reporting via `how_far::Pulse` (checked and
/// reported every 64 KiB inside each block).
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
pub fn compress_with_pulse(
    input: &[u8],
    frame_info: FrameInfo,
    pulse: &dyn how_far::Pulse,
) -> Result<Vec<u8>, Error> {
    let mut check = crate::progress::PulseCheck::new(pulse);
    FrameEncoder::with_info(Vec::new(), frame_info).compress_all_with_progress(input, &mut check)
}

/// Decompresses one or more concatenated LZ4 frames from `input` into a
/// `Vec<u8>`, enforcing `max_output_size` and cooperative cancellation via
/// `enough::Stop` (checked every 64 KiB inside each block).
#[cfg(feature = "enough")]
#[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
pub fn decompress_with_limit_and_stop(
    input: &[u8],
    max_output_size: usize,
    stop: &dyn enough::Stop,
) -> Result<Vec<u8>, Error> {
    let mut check = crate::progress::StopCheck::new(stop);
    decompress_with_limit_and_progress(input, max_output_size, &mut check)
}

/// Decompresses one or more concatenated LZ4 frames from `input` into a
/// `Vec<u8>`, enforcing `max_output_size`, cooperative cancellation, and
/// uncompressed-byte progress reporting via `how_far::Pulse` (checked and
/// reported every 64 KiB inside each block).
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
pub fn decompress_with_limit_and_pulse(
    input: &[u8],
    max_output_size: usize,
    pulse: &dyn how_far::Pulse,
) -> Result<Vec<u8>, Error> {
    let mut check = crate::progress::PulseCheck::new(pulse);
    decompress_with_limit_and_progress(input, max_output_size, &mut check)
}

#[cfg(feature = "enough")]
fn decompress_with_limit_and_progress<P: crate::progress::ProgressCheck>(
    input: &[u8],
    max_output_size: usize,
    progress: &mut P,
) -> Result<Vec<u8>, Error> {
    progress.check_initial().map_err(Error::Stopped)?;
    let mut decoder = FrameDecoder::new(input).with_max_output_size(max_output_size as u64);
    let mut out = Vec::new();
    loop {
        loop {
            let chunk = decoder
                .fill_buf_with_progress(progress)
                .map_err(Error::from)?;
            if chunk.is_empty() {
                break;
            }
            let len = chunk.len();
            out.try_reserve(len).map_err(|_| Error::AllocationFailed)?;
            out.extend_from_slice(chunk);
            decoder.consume(len);
        }
        if decoder.get_ref().is_empty() {
            break;
        }
    }
    progress.finish().map_err(Error::Stopped)?;
    Ok(out)
}
