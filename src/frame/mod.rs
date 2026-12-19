//! LZ4 Frame Format (`no_std + alloc`, with optional `std::io` adapters).
//!
//! As defined in <https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md>.
//!
//! # Example: one-shot compression and decompression (`no_std + alloc`)
//!
//! ```
//! let input = b"Hello, LZ4 frame format! Hello, LZ4 frame format!";
//! let compressed = zenlz4::frame::compress(input).unwrap();
//! let decompressed = zenlz4::frame::decompress_with_limit(&compressed, 1024).unwrap();
//! assert_eq!(decompressed, input);
//! ```
//!
//! # Example: sans-I/O streaming decode (`no_std + alloc`, Tokio / WASM friendly)
//!
//! ```
//! use zenlz4::frame::{DecodeStatus, StreamDecoder};
//!
//! let input = b"Hello, sans-I/O LZ4 frame streaming! Hello, sans-I/O LZ4 frame streaming!";
//! let compressed = zenlz4::frame::compress(input).unwrap();
//!
//! let mut dec = StreamDecoder::new().with_max_output_size(1024);
//! let mut out = Vec::new();
//! for chunk in compressed.chunks(7) {
//!     let mut pos = 0;
//!     while pos < chunk.len() {
//!         let (consumed, status) = dec.decode(&chunk[pos..]).unwrap();
//!         pos += consumed;
//!         if status == DecodeStatus::HasOutput {
//!             out.extend_from_slice(dec.output());
//!             let n = dec.output().len();
//!             dec.consume_output(n);
//!         }
//!     }
//! }
//! dec.finish().unwrap();
//! assert_eq!(out, input);
//! ```
//!
//! # Example: `std::io` streaming compression (`std` feature)
//!
//! ```no_run
//! # #[cfg(feature = "std")] {
//! use std::io;
//! let stdin = io::stdin();
//! let stdout = io::stdout();
//! let mut rdr = stdin.lock();
//! let mut wtr = zenlz4::frame::FrameEncoder::new(stdout.lock());
//! io::copy(&mut rdr, &mut wtr).expect("I/O operation failed");
//! wtr.finish().unwrap();
//! # }
//! ```

use alloc::vec::Vec;
use core::fmt;
#[cfg(feature = "std")]
use std::io;

pub(crate) mod decoder;
pub(crate) mod encoder;
pub(crate) mod header;

#[cfg(feature = "std")]
pub use decoder::FrameDecoder;
pub use decoder::{DecodeStatus, StreamDecoder};
pub use encoder::StreamEncoder;
#[cfg(feature = "std")]
pub use encoder::{AutoFinishEncoder, FrameEncoder};
pub use header::{BlockMode, BlockSize, FrameInfo};

use crate::block::{CompressError, DecompressError};

/// Default maximum decompressed output size enforced by [`decompress`] (1 GiB).
///
/// Use [`decompress_with_limit`] or [`StreamDecoder::with_max_output_size`] to
/// configure a stricter limit on untrusted input.
pub const DEFAULT_MAX_FRAME_DECOMPRESS_SIZE: usize = 1024 * 1024 * 1024;

/// Errors that can occur during LZ4 frame compression or decompression.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Block compression error.
    CompressionError(CompressError),
    /// Block decompression error.
    DecompressionError(DecompressError),
    /// Underlying `std::io::Error` (only with the `std` feature).
    #[cfg(feature = "std")]
    #[cfg_attr(docsrs, doc(cfg(feature = "std")))]
    IoError(io::Error),
    /// Input ended unexpectedly before the frame terminated cleanly.
    UnexpectedEof,
    /// An unsupported block size code was encountered in a frame header.
    UnsupportedBlockSize(u8),
    /// An unsupported LZ4 frame format version was encountered.
    UnsupportedVersion(u8),
    /// The stream did not start with a valid LZ4 frame magic number.
    WrongMagicNumber,
    /// Reserved bits were set in the LZ4 frame header.
    ReservedBitsSet,
    /// Block header metadata was invalid.
    InvalidBlockInfo,
    /// A block exceeded the frame's declared maximum block size.
    BlockTooBig,
    /// The frame header xxHash32 checksum did not match.
    HeaderChecksumError,
    /// A block's xxHash32 checksum did not match.
    BlockChecksumError,
    /// The frame's trailing xxHash32 content checksum did not match.
    ContentChecksumError,
    /// A skippable LZ4 frame was encountered, carrying its user-data length in bytes.
    SkippableFrame(u32),
    /// The frame requested an external dictionary ID, which is not supported.
    DictionaryNotSupported,
    /// Decoded or encoded content length did not match the frame header's declared size.
    ContentLengthError {
        /// Declared content size from the frame header.
        expected: u64,
        /// Actual number of uncompressed bytes processed.
        actual: u64,
    },
    /// Decompressed output exceeded the configured maximum output size.
    OutputTooLarge {
        /// Configured upper bound in bytes.
        max: u64,
    },
    /// Frame header declared a block size larger than the configured maximum.
    BlockSizeExceeded {
        /// Block size declared in the frame header.
        block_size: usize,
        /// Configured upper bound in bytes.
        max_block_size: usize,
    },
    /// Heap allocation failed while preparing frame buffers.
    AllocationFailed,
    /// Operation was cooperatively stopped via `enough::Stop` or `how_far::Pulse`.
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    Stopped(enough::StopReason),
}

impl From<CompressError> for Error {
    fn from(e: CompressError) -> Self {
        Error::CompressionError(e)
    }
}

impl From<DecompressError> for Error {
    fn from(e: DecompressError) -> Self {
        Error::DecompressionError(e)
    }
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

#[cfg(feature = "std")]
impl From<Error> for io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::IoError(e) => e,
            Error::UnexpectedEof => io::Error::new(io::ErrorKind::UnexpectedEof, e),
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

#[cfg(feature = "std")]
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
            #[cfg(feature = "std")]
            Self::IoError(e) => write!(f, "LZ4 frame I/O error: {e}"),
            Self::UnexpectedEof => f.write_str("unexpected end of LZ4 frame input"),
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

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::CompressionError(e) => Some(e),
            Self::DecompressionError(e) => Some(e),
            #[cfg(feature = "std")]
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
    StreamEncoder::with_info(frame_info)
        .compress_all_with_progress(input, &mut crate::progress::Progress::none())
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
    decompress_with_limit_and_progress(
        input,
        max_output_size,
        &mut crate::progress::Progress::none(),
    )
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
    StreamEncoder::with_info(frame_info)
        .compress_all_with_progress(input, &mut crate::progress::Progress::stop(stop))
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
    StreamEncoder::with_info(frame_info)
        .compress_all_with_progress(input, &mut crate::progress::Progress::pulse(pulse))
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
    decompress_with_limit_and_progress(
        input,
        max_output_size,
        &mut crate::progress::Progress::stop(stop),
    )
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
    decompress_with_limit_and_progress(
        input,
        max_output_size,
        &mut crate::progress::Progress::pulse(pulse),
    )
}

fn decompress_with_limit_and_progress(
    input: &[u8],
    max_output_size: usize,
    progress: &mut crate::progress::Progress<'_>,
) -> Result<Vec<u8>, Error> {
    if progress.is_active() {
        #[cfg(feature = "enough")]
        progress.check_initial().map_err(Error::Stopped)?;
    }
    let mut decoder = StreamDecoder::new().with_max_output_size(max_output_size as u64);
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < input.len() {
        let (consumed, status) = decoder.decode_with_progress(&input[pos..], progress)?;
        pos += consumed;
        if status == DecodeStatus::HasOutput {
            let chunk = decoder.output();
            let len = chunk.len();
            out.try_reserve(len).map_err(|_| Error::AllocationFailed)?;
            out.extend_from_slice(chunk);
            decoder.consume_output(len);
        }
    }
    decoder.finish()?;
    if progress.is_active() {
        #[cfg(feature = "enough")]
        progress.finish().map_err(Error::Stopped)?;
    }
    Ok(out)
}
