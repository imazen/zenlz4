//! LZ4 Block Format
//!
//! As defined in <https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md>.
//!
//! Works in `no_std` environments. Without the `alloc` feature only the `_into`
//! variants and [`CompressTable`] are available (heapless operation).
//!
//! # Example: bounded block roundtrip
//!
//! ```
//! # #[cfg(feature = "alloc")] {
//! use zenlz4::block::{compress_prepend_size, decompress_size_prepended_with_limit};
//! let input: &[u8] = b"Hello people, what's up?";
//! let compressed = compress_prepend_size(input);
//! let uncompressed = decompress_size_prepended_with_limit(&compressed, 1024).unwrap();
//! assert_eq!(input, uncompressed);
//! # }
//! ```

pub(crate) mod compress;
pub(crate) mod decompress;
pub(crate) mod hashtable;

#[cfg(feature = "enough")]
pub use compress::compress_into_with_stop;
#[cfg(all(feature = "alloc", feature = "enough"))]
pub use compress::try_compress_with_stop;
pub use compress::{
    CompressTable, checked_max_compressed_size, compress_into, compress_into_with_dict,
    compress_into_with_table, max_compressed_size,
};
#[cfg(feature = "alloc")]
pub use compress::{
    compress, compress_prepend_size, compress_prepend_size_with_dict, compress_with_dict,
    try_compress, try_compress_prepend_size, try_compress_prepend_size_with_dict,
    try_compress_with_dict,
};
#[cfg(feature = "how-far")]
pub use compress::{compress_into_with_pulse, try_compress_with_pulse};

#[cfg(feature = "enough")]
pub use decompress::decompress_into_with_stop;
#[cfg(all(feature = "alloc", feature = "enough"))]
pub use decompress::decompress_size_prepended_with_limit_and_stop;
#[cfg(feature = "alloc")]
pub use decompress::{
    decompress, decompress_size_prepended, decompress_size_prepended_with_dict,
    decompress_size_prepended_with_limit, decompress_size_prepended_with_limit_and_dict,
    decompress_with_dict,
};
pub use decompress::{decompress_into, decompress_into_with_dict, decompress_size_prepended_into};
#[cfg(feature = "how-far")]
pub use decompress::{decompress_into_with_pulse, decompress_size_prepended_with_limit_and_pulse};

use core::{error::Error, fmt};

pub(crate) const WINDOW_SIZE: usize = 64 * 1024;

/// Maximum input length accepted by the LZ4 block compressor (`0x7E00_0000`,
/// matching `LZ4_MAX_INPUT_SIZE` in the reference C library).
pub const MAX_INPUT_SIZE: usize = 0x7E00_0000;

/// The last match must start at least 12 bytes before the end of block.
/// See <https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md#end-of-block-restrictions>.
const MFLIMIT: usize = 12;

/// The last 5 bytes of input are always literals.
const LAST_LITERALS: usize = 5;

/// Stop matching 6 bytes before the end (1 more than required by the spec) so
/// fixed-width batch reads remain in-bounds.
const END_OFFSET: usize = LAST_LITERALS + 1;

/// Minimum length of an independent compressible block (`MFLIMIT + 1`).
const LZ4_MIN_LENGTH: usize = MFLIMIT + 1;

const MAXD_LOG: usize = 16;
const MAX_DISTANCE: usize = (1 << MAXD_LOG) - 1;

/// The minimum length of a match.
const MINMATCH: usize = 4;

/// Errors that can occur during LZ4 block decompression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecompressError {
    /// The provided output buffer is too small for the decompressed data.
    OutputTooSmall {
        /// Minimum expected output size.
        expected: usize,
        /// Actual size of the output buffer.
        actual: usize,
    },
    /// The declared or decompressed size exceeds the caller-configured limit.
    OutputTooLarge {
        /// Declared or required output size.
        expected: usize,
        /// Caller-specified maximum allowed output size.
        max: usize,
    },
    /// Literal run extends past the end of the compressed input.
    LiteralOutOfBounds,
    /// Unexpected end of compressed input while reading token, length, or offset.
    ExpectedAnotherByte,
    /// Encountered an invalid match offset of `0`.
    OffsetZero,
    /// Match offset references data before the start of the output and dictionary.
    OffsetOutOfBounds,
    /// Length extension bytes overflowed `usize`.
    IntegerOverflow,
    /// Failed to allocate the output buffer.
    AllocationFailed,
    /// Operation was cancelled via cooperative cancellation (`enough` / `how-far`).
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    Stopped(enough::StopReason),
}

/// Errors that can occur during LZ4 block compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompressError {
    /// The provided output buffer is too small.
    OutputTooSmall {
        /// Minimum required output buffer size (`max_compressed_size(input.len())`).
        expected: usize,
        /// Actual size of the provided output buffer.
        actual: usize,
    },
    /// The input exceeds [`MAX_INPUT_SIZE`].
    InputTooLarge,
    /// Failed to allocate an internal or output buffer.
    AllocationFailed,
    /// Operation was cancelled via cooperative cancellation (`enough` / `how-far`).
    #[cfg(feature = "enough")]
    #[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
    Stopped(enough::StopReason),
}

#[cfg(feature = "enough")]
impl From<enough::StopReason> for DecompressError {
    #[inline]
    fn from(reason: enough::StopReason) -> Self {
        Self::Stopped(reason)
    }
}

#[cfg(feature = "enough")]
impl enough::AsStopReason for DecompressError {
    #[inline]
    fn as_stop_reason(&self) -> Option<enough::StopReason> {
        match self {
            Self::Stopped(reason) => Some(*reason),
            _ => None,
        }
    }
}

#[cfg(feature = "enough")]
impl From<enough::StopReason> for CompressError {
    #[inline]
    fn from(reason: enough::StopReason) -> Self {
        Self::Stopped(reason)
    }
}

#[cfg(feature = "enough")]
impl enough::AsStopReason for CompressError {
    #[inline]
    fn as_stop_reason(&self) -> Option<enough::StopReason> {
        match self {
            Self::Stopped(reason) => Some(*reason),
            _ => None,
        }
    }
}

impl fmt::Display for DecompressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputTooSmall { expected, actual } => write!(
                f,
                "provided output is too small for the decompressed data, actual {actual}, expected {expected}"
            ),
            Self::OutputTooLarge { expected, max } => write!(
                f,
                "decompressed output size {expected} exceeds configured limit of {max} bytes"
            ),
            Self::LiteralOutOfBounds => f.write_str("literal is out of bounds of the input"),
            Self::ExpectedAnotherByte => f.write_str("expected another byte, found none"),
            Self::OffsetZero => f.write_str("0 is not a valid match offset"),
            Self::OffsetOutOfBounds => {
                f.write_str("the offset to copy is not contained in the decompressed buffer")
            }
            Self::IntegerOverflow => f.write_str("length extension integer overflow"),
            Self::AllocationFailed => f.write_str("failed to allocate decompression buffer"),
            #[cfg(feature = "enough")]
            Self::Stopped(reason) => write!(f, "LZ4 decompression stopped: {reason}"),
        }
    }
}

impl fmt::Display for CompressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputTooSmall { expected, actual } => write!(
                f,
                "output buffer is too small for compressed data, actual {actual}, expected at least {expected} (use max_compressed_size)"
            ),
            Self::InputTooLarge => write!(
                f,
                "input exceeds maximum LZ4 block size of {MAX_INPUT_SIZE} bytes"
            ),
            Self::AllocationFailed => f.write_str("failed to allocate compression buffer"),
            #[cfg(feature = "enough")]
            Self::Stopped(reason) => write!(f, "LZ4 compression stopped: {reason}"),
        }
    }
}

impl Error for DecompressError {}

impl Error for CompressError {}

/// Splits the 4-byte little-endian uncompressed size prefix used by
/// `compress_prepend_size` and `decompress_size_prepended`, returning
/// `(uncompressed_size, remaining_block_bytes)`.
#[inline]
pub fn split_uncompressed_size(input: &[u8]) -> Result<(usize, &[u8]), DecompressError> {
    let (&size_bytes, rest) = input
        .split_first_chunk::<4>()
        .ok_or(DecompressError::ExpectedAnotherByte)?;
    let size = u32::from_le_bytes(size_bytes);
    let uncompressed_size = usize::try_from(size).map_err(|_| DecompressError::IntegerOverflow)?;
    Ok((uncompressed_size, rest))
}

#[cfg(all(test, feature = "alloc", target_pointer_width = "64"))]
#[test]
fn large_integer_roundtrip() {
    use alloc::vec;

    let u32_max = usize::try_from(u32::MAX).unwrap();
    let value = u32_max + u32_max / 2;

    let mut buf = vec![0u8; value / 255 + 1];
    let mut sink = crate::sink::SliceSink::new(&mut buf, 0);
    self::compress::write_integer(&mut sink, value);

    let mut slice = buf.as_slice();
    let value_decompressed = self::decompress::read_integer(&mut slice).unwrap();

    assert_eq!(value, value_decompressed);
}
