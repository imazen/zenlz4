//! Safe LZ4 block decompression algorithm.

use crate::block::{DecompressError, MINMATCH};
use crate::progress::{CHECK_INTERVAL_BYTES, Progress, StopErr};

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

#[inline(always)]
fn map_stop_decompress(err: StopErr) -> DecompressError {
    #[cfg(feature = "enough")]
    {
        DecompressError::Stopped(err)
    }
    #[cfg(not(feature = "enough"))]
    {
        match err {}
    }
}

/// Upper bound on valid uncompressed bytes for a compressed LZ4 block of
/// `compressed_len` bytes.
///
/// Every non-literal extension byte (`0xFF`) adds at most 255 match bytes, so
/// no valid LZ4 block can ever expand by more than `255 * compressed_len`.
/// Capping initial allocations to this bound prevents small untrusted inputs
/// with forged 4-byte size headers from triggering gigabyte allocations.
#[cfg(feature = "alloc")]
#[inline]
const fn max_possible_uncompressed_size(compressed_len: usize) -> usize {
    compressed_len.saturating_mul(255)
}

#[cfg(feature = "alloc")]
#[inline]
fn try_alloc_zeroed(len: usize) -> Result<Vec<u8>, DecompressError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| DecompressError::AllocationFailed)?;
    v.resize(len, 0);
    Ok(v)
}

/// Reads an LZ4 variable-length integer (sum of bytes until a byte `< 0xFF`).
#[inline]
pub(super) fn read_integer(input: &mut &[u8]) -> Result<usize, DecompressError> {
    let mut n: usize = 0;
    loop {
        let (&extra, rest) = input
            .split_first()
            .ok_or(DecompressError::ExpectedAnotherByte)?;
        *input = rest;
        n = n
            .checked_add(usize::from(extra))
            .ok_or(DecompressError::IntegerOverflow)?;
        if extra != 0xFF {
            break;
        }
    }
    Ok(n)
}

/// Reads a 2-byte little-endian match offset (`1..=65535`).
#[inline]
fn read_match_offset(input: &mut &[u8]) -> Result<usize, DecompressError> {
    let (&offset_bytes, rest) = input
        .split_first_chunk::<2>()
        .ok_or(DecompressError::ExpectedAnotherByte)?;
    *input = rest;
    let offset = u16::from_le_bytes(offset_bytes) as usize;
    if offset == 0 {
        Err(DecompressError::OffsetZero)
    } else {
        Ok(offset)
    }
}

#[cold]
#[inline(never)]
fn copy_overlapping(output: &mut [u8], pos: usize, start: usize, match_length: usize) {
    let dst = &mut output[start..pos + match_length];
    let offset = pos - start;
    for i in 0..match_length {
        dst[offset + i] = dst[i];
    }
}

/// Decompresses all bytes of `input` into `output`, starting at
/// `initial_output_pos`.
///
/// Returns the number of bytes written (decompressed) into `output`.
#[inline]
pub(crate) fn decompress_internal<const USE_DICT: bool>(
    input: &[u8],
    output: &mut [u8],
    initial_output_pos: usize,
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    decompress_internal_core::<USE_DICT, false>(
        input,
        output,
        initial_output_pos,
        ext_dict,
        &mut Progress::none(),
    )
}

#[cfg(any(feature = "enough", feature = "frame"))]
#[inline]
pub(crate) fn decompress_internal_with_progress<const USE_DICT: bool>(
    input: &[u8],
    output: &mut [u8],
    initial_output_pos: usize,
    ext_dict: &[u8],
    progress: &mut Progress<'_>,
) -> Result<usize, DecompressError> {
    if progress.is_active() {
        decompress_internal_core::<USE_DICT, true>(
            input,
            output,
            initial_output_pos,
            ext_dict,
            progress,
        )
    } else {
        decompress_internal_core::<USE_DICT, false>(
            input,
            output,
            initial_output_pos,
            ext_dict,
            progress,
        )
    }
}

#[inline(never)]
fn decompress_internal_core<const USE_DICT: bool, const CHECK: bool>(
    mut input: &[u8],
    output: &mut [u8],
    initial_output_pos: usize,
    ext_dict: &[u8],
    progress: &mut Progress<'_>,
) -> Result<usize, DecompressError> {
    if CHECK {
        progress.check_initial().map_err(map_stop_decompress)?;
    }
    assert!(initial_output_pos <= output.len());
    let mut output_pos = initial_output_pos;
    let mut last_reported_pos = initial_output_pos;
    let mut next_check_pos = if CHECK {
        initial_output_pos.saturating_add(CHECK_INTERVAL_BYTES)
    } else {
        usize::MAX
    };
    const SAFE_INPUT_MARGIN: usize = 16 /* literal copy */ + 2 /* u16 match offset */;
    let mut safe_output_margin = 16 /* literal copy */ + 18 /* match copy */;
    if USE_DICT {
        safe_output_margin += 17;
    }

    loop {
        if CHECK && output_pos >= next_check_pos {
            progress
                .record_bytes(output_pos - last_reported_pos)
                .map_err(map_stop_decompress)?;
            last_reported_pos = output_pos;
            next_check_pos = output_pos.saturating_add(CHECK_INTERVAL_BYTES);
        }
        let Some((&token, rest)) = input.split_first() else {
            return Err(DecompressError::ExpectedAnotherByte);
        };
        input = rest;

        let literal_token = (token >> 4) as usize;
        let match_token = (token & 0xF) as usize;

        // Fast loop: single-byte token lengths with safe margins to end of input/output.
        if match_token < 15
            && literal_token < 15
            && input.len() >= SAFE_INPUT_MARGIN
            && output
                .len()
                .checked_sub(output_pos)
                .is_some_and(|rem| rem >= safe_output_margin)
        {
            let literal_length = literal_token;
            let mut match_length = MINMATCH + match_token;

            let in_chunk: &[u8; 16] = input[..16].try_into().unwrap();
            output[output_pos..][..16].copy_from_slice(in_chunk);
            output_pos += literal_length;

            input = &input[literal_length + 2..];

            let offset =
                u16::from_le_bytes([in_chunk[literal_length], in_chunk[literal_length + 1]])
                    as usize;
            if offset == 0 {
                return Err(DecompressError::OffsetZero);
            }

            if USE_DICT && offset > output_pos {
                let copied =
                    copy_from_dict(output, &mut output_pos, ext_dict, offset, match_length)?;
                if copied == match_length {
                    continue;
                }
                match_length -= copied;
            }

            let start = output_pos
                .checked_sub(offset)
                .ok_or(DecompressError::OffsetOutOfBounds)?;
            if offset >= match_length {
                output.copy_within(start..start + 18, output_pos);
            } else {
                copy_overlapping(output, output_pos, start, match_length);
            }
            output_pos += match_length;

            continue;
        }

        // Literal section.
        let mut literal_length = literal_token;
        if literal_length != 0 {
            if literal_length == 15 {
                literal_length = literal_length
                    .checked_add(read_integer(&mut input)?)
                    .ok_or(DecompressError::IntegerOverflow)?;
            }

            if literal_length > input.len() {
                return Err(DecompressError::LiteralOutOfBounds);
            }
            let Some(remaining) = output
                .len()
                .checked_sub(output_pos)
                .filter(|&rem| literal_length <= rem)
            else {
                return Err(DecompressError::OutputTooSmall {
                    expected: output_pos.saturating_add(literal_length),
                    actual: output.len(),
                });
            };
            if literal_length <= 16 && input.len() >= 16 && remaining >= 16 {
                let in_chunk: &[u8; 16] = input[..16].try_into().unwrap();
                output[output_pos..][..16].copy_from_slice(in_chunk);
                input = &input[literal_length..];
            } else {
                let (literals, rest) = input.split_at(literal_length);
                input = rest;
                crate::fastcpy::slice_copy(literals, &mut output[output_pos..][..literal_length]);
            }
            output_pos += literal_length;
        }

        // Valid LZ4 blocks always terminate right after the last literals sequence.
        if input.is_empty() {
            break;
        }

        let offset = read_match_offset(&mut input)?;
        let mut match_length = MINMATCH + match_token;
        if match_length == MINMATCH + 15 {
            match_length = match_length
                .checked_add(read_integer(&mut input)?)
                .ok_or(DecompressError::IntegerOverflow)?;
        }

        if !output
            .len()
            .checked_sub(output_pos)
            .is_some_and(|rem| match_length <= rem)
        {
            return Err(DecompressError::OutputTooSmall {
                expected: output_pos.saturating_add(match_length),
                actual: output.len(),
            });
        }
        if USE_DICT && offset > output_pos {
            let copied = copy_from_dict(output, &mut output_pos, ext_dict, offset, match_length)?;
            if copied == match_length {
                continue;
            }
            match_length -= copied;
        }

        duplicate_slice(output, output_pos, offset, match_length)?;
        output_pos += match_length;
    }

    if CHECK {
        progress
            .record_bytes(output_pos - last_reported_pos)
            .map_err(map_stop_decompress)?;
        progress.finish().map_err(map_stop_decompress)?;
    }

    Ok(output_pos - initial_output_pos)
}

#[inline]
fn copy_from_dict(
    output: &mut [u8],
    output_pos: &mut usize,
    ext_dict: &[u8],
    offset: usize,
    match_length: usize,
) -> Result<usize, DecompressError> {
    debug_assert!(offset > *output_pos);
    let (dict_offset, did_overflow) = ext_dict.len().overflowing_sub(offset - *output_pos);
    if did_overflow {
        return Err(DecompressError::OffsetOutOfBounds);
    }
    let dict_match_length = match_length.min(ext_dict.len() - dict_offset);
    let ext_match = &ext_dict[dict_offset..dict_offset + dict_match_length];
    crate::fastcpy::slice_copy(
        ext_match,
        &mut output[*output_pos..*output_pos + dict_match_length],
    );
    *output_pos += dict_match_length;
    Ok(dict_match_length)
}

#[cold]
#[inline(never)]
fn duplicate_overlapping(
    output: &mut [u8],
    output_pos: usize,
    start: usize,
    offset: usize,
    match_length: usize,
) {
    if offset == 1 {
        let val = output[start];
        output[output_pos..output_pos + match_length].fill(val);
    } else if offset >= 16 {
        let mut dest = output_pos;
        let end = output_pos + match_length;
        let mut copy_size = offset;
        while dest < end {
            let step = copy_size.min(end - dest);
            let (source_part, dest_part) = output.split_at_mut(dest);
            dest_part[..step].copy_from_slice(&source_part[start..][..step]);
            dest += step;
            copy_size += step;
        }
    } else {
        copy_overlapping(output, output_pos, start, match_length);
    }
}

#[inline(always)]
fn duplicate_slice(
    output: &mut [u8],
    output_pos: usize,
    offset: usize,
    match_length: usize,
) -> Result<(), DecompressError> {
    let start = output_pos
        .checked_sub(offset)
        .ok_or(DecompressError::OffsetOutOfBounds)?;
    if match_length > offset {
        duplicate_overlapping(output, output_pos, start, offset, match_length);
        return Ok(());
    }
    if let Some(remaining) = output.len().checked_sub(output_pos) {
        if match_length <= 32 && remaining >= 32 {
            output[start..].copy_within(..32, offset);
            return Ok(());
        }
        if match_length <= 64 && remaining >= 64 {
            output[start..].copy_within(..64, offset);
            return Ok(());
        }
        let (source_part, dest_part) = output.split_at_mut(output_pos);
        dest_part[..match_length].copy_from_slice(&source_part[start..][..match_length]);
    }
    Ok(())
}

/// Decompresses all bytes of `input` into `output`.
///
/// `output` must be at least as large as the uncompressed data. Returns the
/// number of decompressed bytes written into `output`.
#[inline]
pub fn decompress_into(input: &[u8], output: &mut [u8]) -> Result<usize, DecompressError> {
    decompress_internal::<false>(input, output, 0, b"")
}

/// Decompresses all bytes of `input` into `output` using an external dictionary.
///
/// Returns the number of decompressed bytes written into `output`.
#[inline]
pub fn decompress_into_with_dict(
    input: &[u8],
    output: &mut [u8],
    ext_dict: &[u8],
) -> Result<usize, DecompressError> {
    decompress_internal::<true>(input, output, 0, ext_dict)
}

/// Decompresses size-prepended LZ4 block data into `output` (no heap allocation).
///
/// The first 4 bytes of `input` must be the uncompressed size encoded as a
/// little-endian `u32`. Rejects inputs whose declared size exceeds
/// `output.len()` with [`DecompressError::OutputTooSmall`] before decoding.
#[inline]
pub fn decompress_size_prepended_into(
    input: &[u8],
    output: &mut [u8],
) -> Result<usize, DecompressError> {
    let (declared_size, block) = super::split_uncompressed_size(input)?;
    if declared_size > output.len() {
        return Err(DecompressError::OutputTooSmall {
            expected: declared_size,
            actual: output.len(),
        });
    }
    decompress_internal::<false>(block, &mut output[..declared_size], 0, b"")
}

/// Decompresses all bytes of `input` into `output` with cooperative
/// cancellation via `enough::Stop` (checked every 64 KiB of output).
#[cfg(feature = "enough")]
#[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
#[inline]
pub fn decompress_into_with_stop(
    input: &[u8],
    output: &mut [u8],
    stop: &dyn enough::Stop,
) -> Result<usize, DecompressError> {
    decompress_internal_with_progress::<false>(input, output, 0, b"", &mut Progress::stop(stop))
}

/// Decompresses all bytes of `input` into `output` with cooperative
/// cancellation and uncompressed-byte progress reporting via `how_far::Pulse`.
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
#[inline]
pub fn decompress_into_with_pulse(
    input: &[u8],
    output: &mut [u8],
    pulse: &dyn how_far::Pulse,
) -> Result<usize, DecompressError> {
    decompress_internal_with_progress::<false>(input, output, 0, b"", &mut Progress::pulse(pulse))
}

#[cfg(all(feature = "alloc", feature = "enough"))]
fn decompress_size_prepended_with_limit_and_progress(
    input: &[u8],
    max_output_size: usize,
    progress: &mut Progress<'_>,
) -> Result<Vec<u8>, DecompressError> {
    progress.check_initial().map_err(map_stop_decompress)?;
    let (uncompressed_size, block) = super::split_uncompressed_size(input)?;
    if uncompressed_size > max_output_size {
        return Err(DecompressError::OutputTooLarge {
            expected: uncompressed_size,
            max: max_output_size,
        });
    }
    let alloc_len = uncompressed_size.min(max_possible_uncompressed_size(block.len()));
    let mut decompressed = try_alloc_zeroed(alloc_len)?;
    let decomp_len =
        decompress_internal_with_progress::<false>(block, &mut decompressed, 0, b"", progress)?;
    decompressed.truncate(decomp_len);
    Ok(decompressed)
}

/// Decompresses size-prepended LZ4 block data into a new `Vec<u8>`, enforcing
/// `max_output_size` and cooperative cancellation via `enough::Stop`.
#[cfg(all(feature = "alloc", feature = "enough"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "alloc", feature = "enough"))))]
#[inline]
pub fn decompress_size_prepended_with_limit_and_stop(
    input: &[u8],
    max_output_size: usize,
    stop: &dyn enough::Stop,
) -> Result<Vec<u8>, DecompressError> {
    decompress_size_prepended_with_limit_and_progress(
        input,
        max_output_size,
        &mut Progress::stop(stop),
    )
}

/// Decompresses size-prepended LZ4 block data into a new `Vec<u8>`, enforcing
/// `max_output_size`, cooperative cancellation, and uncompressed-byte progress
/// via `how_far::Pulse`.
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
#[inline]
pub fn decompress_size_prepended_with_limit_and_pulse(
    input: &[u8],
    max_output_size: usize,
    pulse: &dyn how_far::Pulse,
) -> Result<Vec<u8>, DecompressError> {
    decompress_size_prepended_with_limit_and_progress(
        input,
        max_output_size,
        &mut Progress::pulse(pulse),
    )
}

/// Decompresses all bytes of `input` into a new `Vec<u8>`.
///
/// The first 4 bytes of `input` must be the uncompressed size encoded as a
/// little-endian `u32` (as produced by [`super::compress_prepend_size`]).
///
/// For untrusted input, prefer [`decompress_size_prepended_with_limit`] to
/// enforce an explicit upper bound on output memory.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended(input: &[u8]) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::split_uncompressed_size(input)?;
    decompress(input, uncompressed_size)
}

/// Decompresses size-prepended LZ4 block data into a new `Vec<u8>`, rejecting
/// inputs whose declared uncompressed size exceeds `max_output_size` before
/// allocating.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended_with_limit(
    input: &[u8],
    max_output_size: usize,
) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::split_uncompressed_size(input)?;
    if uncompressed_size > max_output_size {
        return Err(DecompressError::OutputTooLarge {
            expected: uncompressed_size,
            max: max_output_size,
        });
    }
    decompress(input, uncompressed_size)
}

/// Decompresses all bytes of `input` into a new `Vec<u8>`.
///
/// `max_uncompressed_size` is the upper bound for the output buffer (it must be
/// at least as large as the uncompressed data; otherwise
/// [`DecompressError::OutputTooSmall`] is returned, and the returned `Vec` is
/// truncated to the exact decompressed length). Uses fallible allocation and
/// caps initial allocation to the maximum mathematically possible LZ4 expansion
/// of `input`.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress(input: &[u8], max_uncompressed_size: usize) -> Result<Vec<u8>, DecompressError> {
    let alloc_len = max_uncompressed_size.min(max_possible_uncompressed_size(input.len()));
    let mut decompressed = try_alloc_zeroed(alloc_len)?;
    let decomp_len = decompress_internal::<false>(input, &mut decompressed, 0, b"")?;
    decompressed.truncate(decomp_len);
    Ok(decompressed)
}

/// Decompresses size-prepended LZ4 block data with an external dictionary into
/// a new `Vec<u8>`.
///
/// For untrusted input, prefer
/// [`decompress_size_prepended_with_limit_and_dict`].
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended_with_dict(
    input: &[u8],
    ext_dict: &[u8],
) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::split_uncompressed_size(input)?;
    decompress_with_dict(input, uncompressed_size, ext_dict)
}

/// Decompresses size-prepended LZ4 block data with an external dictionary,
/// rejecting inputs whose declared uncompressed size exceeds `max_output_size`
/// before allocating.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_size_prepended_with_limit_and_dict(
    input: &[u8],
    max_output_size: usize,
    ext_dict: &[u8],
) -> Result<Vec<u8>, DecompressError> {
    let (uncompressed_size, input) = super::split_uncompressed_size(input)?;
    if uncompressed_size > max_output_size {
        return Err(DecompressError::OutputTooLarge {
            expected: uncompressed_size,
            max: max_output_size,
        });
    }
    decompress_with_dict(input, uncompressed_size, ext_dict)
}

/// Decompresses all bytes of `input` into a new `Vec<u8>` using an external
/// dictionary.
///
/// `max_uncompressed_size` must be at least as large as the uncompressed data;
/// otherwise [`DecompressError::OutputTooSmall`] is returned.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn decompress_with_dict(
    input: &[u8],
    max_uncompressed_size: usize,
    ext_dict: &[u8],
) -> Result<Vec<u8>, DecompressError> {
    let alloc_len = max_uncompressed_size.min(max_possible_uncompressed_size(input.len()));
    let mut decompressed = try_alloc_zeroed(alloc_len)?;
    let decomp_len = decompress_internal::<true>(input, &mut decompressed, 0, ext_dict)?;
    decompressed.truncate(decomp_len);
    Ok(decompressed)
}

#[cfg(all(test, feature = "alloc"))]
mod test {
    use super::*;
    use alloc::vec;

    #[test]
    fn all_literal() {
        assert_eq!(decompress(&[0x30, b'a', b'4', b'9'], 3).unwrap(), b"a49");
    }

    #[test]
    fn incomplete_input() {
        assert_eq!(
            decompress(&[], 255),
            Err(DecompressError::ExpectedAnotherByte)
        );
        assert_eq!(
            decompress(&[0xF0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        );
        assert_eq!(
            decompress(&[0x0F, 0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        );
        assert_eq!(
            decompress(&[0x0F, 1, 0], 255),
            Err(DecompressError::ExpectedAnotherByte)
        );
    }

    #[test]
    fn offset_oob_and_output_too_small() {
        assert_eq!(
            decompress(&[0x40, b'a', 1, 0], 4),
            Err(DecompressError::LiteralOutOfBounds)
        );
        assert_eq!(
            decompress(&[0x20, b'a', b'a', 1, 0], 1),
            Err(DecompressError::OutputTooSmall {
                expected: 2,
                actual: 1
            })
        );
        assert_eq!(
            decompress(&[0x10, b'a', 1, 0], 4),
            Err(DecompressError::OutputTooSmall {
                expected: 5,
                actual: 4
            })
        );
        assert_eq!(
            decompress(
                &[
                    0x0E, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
                ],
                256
            ),
            Err(DecompressError::OffsetOutOfBounds)
        );
        assert_eq!(
            decompress_with_dict(
                &[0x0E, 255, 0, 0x70, 0, 0, 0, 0, 0, 0, 0],
                256,
                &[0_u8; 250]
            ),
            Err(DecompressError::OffsetOutOfBounds)
        );
        assert_eq!(
            decompress(&[0x0F, 1, 0, 1, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetOutOfBounds)
        );
        assert_eq!(
            decompress(&[0x40, 0, 0, 0, 0, 255, 0, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetOutOfBounds)
        );
    }

    #[test]
    fn forged_huge_size_header_does_not_oom() {
        // 4 GiB header with 5-byte payload must NOT attempt a 4 GiB allocation.
        let forged = [0xFF, 0xFF, 0xFF, 0xFF, 0x10, b'a', 1, 0];
        assert!(decompress_size_prepended(&forged).is_err());
        assert_eq!(
            decompress_size_prepended_with_limit(&forged, 1024),
            Err(DecompressError::OutputTooLarge {
                expected: u32::MAX as usize,
                max: 1024,
            })
        );
    }

    #[test]
    fn hot_loop_short_and_boundary_offsets() {
        let mut input = vec![0x64];
        input.extend_from_slice(b"abcdef");
        input.extend_from_slice(&6u16.to_le_bytes());
        input.push(0x02);
        input.extend_from_slice(&10u16.to_le_bytes());
        input.push(0x43);
        input.extend_from_slice(b"WXYZ");
        input.extend_from_slice(&18u16.to_le_bytes());
        input.push(0xF0);
        input.push(5);
        input.extend_from_slice(b"01234567890123456789");

        let mut expected = Vec::new();
        expected.extend_from_slice(b"abcdef");
        for _ in 0..8 {
            let b = expected[expected.len() - 6];
            expected.push(b);
        }
        for _ in 0..6 {
            let b = expected[expected.len() - 10];
            expected.push(b);
        }
        expected.extend_from_slice(b"WXYZ");
        for _ in 0..7 {
            let b = expected[expected.len() - 18];
            expected.push(b);
        }
        expected.extend_from_slice(b"01234567890123456789");

        assert_eq!(decompress(&input, expected.len()).unwrap(), expected);
    }

    #[test]
    fn overlapping_match_offset_16() {
        let mut input = vec![0xFF, 1];
        input.extend_from_slice(b"0123456789abcdef");
        input.extend_from_slice(&16u16.to_le_bytes());
        input.push(48 - 19);
        input.push(0xF0);
        input.push(1);
        input.extend_from_slice(b"ABCDEFGHIJKLMNOP");

        let mut expected = Vec::new();
        for _ in 0..4 {
            expected.extend_from_slice(b"0123456789abcdef");
        }
        expected.extend_from_slice(b"ABCDEFGHIJKLMNOP");

        assert_eq!(decompress(&input, expected.len()).unwrap(), expected);
    }

    #[test]
    fn truncated_after_match() {
        assert_eq!(
            decompress(&[0x10, b'a', 1, 0], 16),
            Err(DecompressError::ExpectedAnotherByte)
        );
    }

    #[test]
    fn offset_0() {
        assert_eq!(
            decompress(&[0x0E, 0, 0, 0x70, 0, 0, 0, 0, 0, 0, 0], 256),
            Err(DecompressError::OffsetZero)
        );
    }
}
