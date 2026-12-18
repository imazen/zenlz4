//! Safe LZ4 block compression algorithm.

use crate::block::hashtable::{HashTable, HashTable4K, HashTable4KU16};
use crate::block::{
    CompressError, END_OFFSET, LZ4_MIN_LENGTH, MAX_DISTANCE, MAX_INPUT_SIZE, MFLIMIT, MINMATCH,
    WINDOW_SIZE,
};
use crate::progress::{CHECK_INTERVAL_BYTES, Progress, StopErr};
use crate::sink::SliceSink;

#[inline(always)]
fn map_stop_compress(err: StopErr) -> CompressError {
    #[cfg(feature = "enough")]
    {
        CompressError::Stopped(err)
    }
    #[cfg(not(feature = "enough"))]
    {
        match err {}
    }
}

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

/// Increase step size after `1 << INCREASE_STEPSIZE_BITSHIFT` non-matches.
const INCREASE_STEPSIZE_BITSHIFT: usize = 5;

/// Reads a native-endian 4-byte batch at byte index `n`.
#[inline]
pub(super) fn get_batch(input: &[u8], n: usize) -> u32 {
    u32::from_ne_bytes(input[n..n + 4].try_into().unwrap())
}

/// Reads a native-endian `usize` batch at byte index `n`.
#[inline]
#[cfg(target_pointer_width = "64")]
pub(super) fn get_batch_arch(input: &[u8], n: usize) -> usize {
    const USIZE_SIZE: usize = core::mem::size_of::<usize>();
    let arr: &[u8; USIZE_SIZE] = input[n..n + USIZE_SIZE].try_into().unwrap();
    usize::from_ne_bytes(*arr)
}

#[inline]
fn token_from_literal(lit_len: usize) -> u8 {
    if lit_len < 0xF {
        (lit_len as u8) << 4
    } else {
        0xF0
    }
}

#[inline]
fn token_from_literal_and_match_length(lit_len: usize, duplicate_length: usize) -> u8 {
    let mut token = if lit_len < 0xF {
        (lit_len as u8) << 4
    } else {
        0xF0
    };
    token |= if duplicate_length < 0xF {
        duplicate_length as u8
    } else {
        0xF
    };
    token
}

/// Counts matching bytes between `input[*cur..input.len() - END_OFFSET]` and
/// `source[candidate..]`, advancing `*cur` by the match length.
#[inline]
fn count_same_bytes(input: &[u8], cur: &mut usize, source: &[u8], candidate: usize) -> usize {
    const USIZE_SIZE: usize = core::mem::size_of::<usize>();
    let cur_slice = &input[*cur..input.len() - END_OFFSET];
    let cand_slice = &source[candidate..];

    let mut num = 0;
    for (block1, block2) in cur_slice
        .chunks_exact(USIZE_SIZE)
        .zip(cand_slice.chunks_exact(USIZE_SIZE))
    {
        let input_block = usize::from_ne_bytes(block1.try_into().unwrap());
        let match_block = usize::from_ne_bytes(block2.try_into().unwrap());

        if input_block == match_block {
            num += USIZE_SIZE;
        } else {
            let diff = input_block ^ match_block;
            num += (diff.to_le().trailing_zeros() / 8) as usize;
            *cur += num;
            return num;
        }
    }

    #[cold]
    fn count_same_bytes_tail(a: &[u8], b: &[u8], offset: usize) -> usize {
        let mut count = 0;
        let (a_tail, b_tail) = (&a[offset..], &b[offset..]);
        let len = a_tail.len().min(b_tail.len());
        while count < len && a_tail[count] == b_tail[count] {
            count += 1;
        }
        count
    }
    num += count_same_bytes_tail(cur_slice, cand_slice, num);

    *cur += num;
    num
}

/// Writes an LZ4 variable-length integer (sequence of `0xFF` bytes followed by
/// a final byte `< 0xFF`).
#[inline]
pub(super) fn write_integer(output: &mut SliceSink<'_>, mut n: usize) {
    while n >= 0xFF {
        n -= 0xFF;
        output.push(0xFF);
    }
    output.push(n as u8);
}

/// Emits the final literals-only sequence at the end of an LZ4 block.
#[cold]
fn handle_last_literals(output: &mut SliceSink<'_>, input: &[u8], start: usize) {
    let lit_len = input.len() - start;
    output.push(token_from_literal(lit_len));
    if lit_len >= 0xF {
        write_integer(output, lit_len - 0xF);
    }
    output.extend_from_slice(&input[start..]);
}

/// Extends a found match backwards as long as preceding bytes match.
#[inline]
fn backtrack_match(
    input: &[u8],
    cur: &mut usize,
    literal_start: usize,
    source: &[u8],
    candidate: &mut usize,
) {
    while *candidate > 0 && *cur > literal_start && input[*cur - 1] == source[*candidate - 1] {
        *cur -= 1;
        *candidate -= 1;
    }
}

/// Compresses `input[input_pos..]` into `output`.
///
/// Bytes in `input[..input_pos]` form the in-buffer prefix window, and
/// `ext_dict` logically precedes `input` when `USE_DICT` is true.
#[inline(never)]
pub(crate) fn compress_internal<T: HashTable, const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut SliceSink<'_>,
    dict: &mut T,
    ext_dict: &[u8],
    input_stream_offset: usize,
) -> Result<usize, CompressError> {
    compress_internal_core::<T, USE_DICT, false>(
        input,
        input_pos,
        output,
        dict,
        ext_dict,
        input_stream_offset,
        &mut Progress::none(),
    )
}

#[inline]
pub(crate) fn compress_internal_with_progress<T: HashTable, const USE_DICT: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut SliceSink<'_>,
    dict: &mut T,
    ext_dict: &[u8],
    input_stream_offset: usize,
    progress: &mut Progress<'_>,
) -> Result<usize, CompressError> {
    if progress.is_active() {
        compress_internal_core::<T, USE_DICT, true>(
            input,
            input_pos,
            output,
            dict,
            ext_dict,
            input_stream_offset,
            progress,
        )
    } else {
        compress_internal_core::<T, USE_DICT, false>(
            input,
            input_pos,
            output,
            dict,
            ext_dict,
            input_stream_offset,
            progress,
        )
    }
}

#[inline(never)]
fn compress_internal_core<T: HashTable, const USE_DICT: bool, const CHECK: bool>(
    input: &[u8],
    input_pos: usize,
    output: &mut SliceSink<'_>,
    dict: &mut T,
    ext_dict: &[u8],
    input_stream_offset: usize,
    progress: &mut Progress<'_>,
) -> Result<usize, CompressError> {
    if CHECK {
        progress.check_initial().map_err(map_stop_compress)?;
    }
    assert!(input_pos <= input.len());
    if USE_DICT {
        assert!(ext_dict.len() <= WINDOW_SIZE);
        assert!(ext_dict.len() <= input_stream_offset);
        assert!(
            input_stream_offset
                .checked_add(input.len())
                .and_then(|i| i.checked_add(ext_dict.len()))
                .is_some_and(|i| i <= isize::MAX as usize)
        );
    } else {
        assert!(ext_dict.is_empty());
    }

    let block_len = input.len() - input_pos;
    let max_out = checked_max_compressed_size(block_len).ok_or(CompressError::InputTooLarge)?;
    let avail = output.capacity() - output.pos();
    if avail < max_out {
        return Err(CompressError::OutputTooSmall {
            expected: max_out,
            actual: avail,
        });
    }

    let output_start_pos = output.pos();
    if block_len < LZ4_MIN_LENGTH {
        handle_last_literals(output, input, input_pos);
        if CHECK {
            progress
                .record_bytes(block_len)
                .map_err(map_stop_compress)?;
            progress.finish().map_err(map_stop_compress)?;
        }
        return Ok(output.pos() - output_start_pos);
    }

    let ext_dict_stream_offset = input_stream_offset - ext_dict.len();
    let end_pos_check = input.len() - MFLIMIT;
    let mut literal_start = input_pos;
    let mut cur = input_pos;
    let mut last_reported_cur = input_pos;
    let mut next_check_cur = if CHECK {
        input_pos.saturating_add(CHECK_INTERVAL_BYTES)
    } else {
        usize::MAX
    };

    if cur == 0 && input_stream_offset == 0 {
        let hash = T::get_hash_at(input, 0);
        dict.put_at(hash, 0);
        cur = 1;
    }

    loop {
        if CHECK && cur >= next_check_cur {
            progress
                .record_bytes(cur - last_reported_cur)
                .map_err(map_stop_compress)?;
            last_reported_cur = cur;
            next_check_cur = cur.saturating_add(CHECK_INTERVAL_BYTES);
        }
        let mut step_size;
        let mut candidate;
        let mut candidate_source;
        let mut offset;
        let mut non_match_count = 1 << INCREASE_STEPSIZE_BITSHIFT;
        let mut next_cur = cur;

        loop {
            step_size = non_match_count >> INCREASE_STEPSIZE_BITSHIFT;
            non_match_count += 1;

            cur = next_cur;
            next_cur += step_size;

            if cur > end_pos_check {
                handle_last_literals(output, input, literal_start);
                if CHECK {
                    progress
                        .record_bytes(input.len() - last_reported_cur)
                        .map_err(map_stop_compress)?;
                    progress.finish().map_err(map_stop_compress)?;
                }
                return Ok(output.pos() - output_start_pos);
            }

            if CHECK && cur >= next_check_cur {
                progress
                    .record_bytes(cur - last_reported_cur)
                    .map_err(map_stop_compress)?;
                last_reported_cur = cur;
                next_check_cur = cur.saturating_add(CHECK_INTERVAL_BYTES);
            }

            let hash = T::get_hash_at(input, cur);
            candidate = dict.get_at(hash);
            dict.put_at(hash, cur + input_stream_offset);

            debug_assert!(candidate <= input_stream_offset + cur);

            if input_stream_offset + cur - candidate > MAX_DISTANCE {
                continue;
            }

            if candidate >= input_stream_offset {
                offset = (input_stream_offset + cur - candidate) as u16;
                candidate -= input_stream_offset;
                candidate_source = input;
            } else if USE_DICT {
                debug_assert!(
                    candidate >= ext_dict_stream_offset,
                    "Lost history in ext dict mode"
                );
                offset = (input_stream_offset + cur - candidate) as u16;
                candidate -= ext_dict_stream_offset;
                candidate_source = ext_dict;
            } else {
                debug_assert!(input_pos == 0, "Lost history in prefix mode");
                continue;
            }

            let cand_bytes: u32 = get_batch(candidate_source, candidate);
            let curr_bytes: u32 = get_batch(input, cur);

            if cand_bytes == curr_bytes {
                break;
            }
        }

        backtrack_match(
            input,
            &mut cur,
            literal_start,
            candidate_source,
            &mut candidate,
        );

        let lit_len = cur - literal_start;

        cur += MINMATCH;
        candidate += MINMATCH;
        let duplicate_length = count_same_bytes(input, &mut cur, candidate_source, candidate);

        let hash = T::get_hash_at(input, cur - 2);
        dict.put_at(hash, cur - 2 + input_stream_offset);

        let token = token_from_literal_and_match_length(lit_len, duplicate_length);
        output.push(token);
        if lit_len >= 0xF {
            write_integer(output, lit_len - 0xF);
        }

        output.extend_from_slice(&input[literal_start..literal_start + lit_len]);
        output.extend_from_slice(&offset.to_le_bytes());

        if duplicate_length >= 0xF {
            write_integer(output, duplicate_length - 0xF);
        }
        literal_start = cur;
    }
}

#[inline]
fn compress_into_sink_with_progress<const USE_DICT: bool>(
    input: &[u8],
    output: &mut SliceSink<'_>,
    mut dict_data: &[u8],
    progress: &mut Progress<'_>,
) -> Result<usize, CompressError> {
    if USE_DICT && dict_data.len() < MINMATCH {
        return compress_into_sink_with_progress::<false>(input, output, b"", progress);
    }

    if dict_data.len() > WINDOW_SIZE {
        dict_data = &dict_data[dict_data.len() - WINDOW_SIZE..];
    }

    if dict_data.len().saturating_add(input.len()) < u16::MAX as usize {
        #[cfg(feature = "alloc")]
        let mut dict = HashTable4KU16::try_new().map_err(|_| CompressError::AllocationFailed)?;
        #[cfg(not(feature = "alloc"))]
        let mut dict = HashTable4KU16::new();
        init_dict(&mut dict, dict_data);
        compress_internal_with_progress::<_, USE_DICT>(
            input,
            0,
            output,
            &mut dict,
            dict_data,
            dict_data.len(),
            progress,
        )
    } else {
        #[cfg(feature = "alloc")]
        let mut dict = HashTable4K::try_new().map_err(|_| CompressError::AllocationFailed)?;
        #[cfg(not(feature = "alloc"))]
        let mut dict = HashTable4K::new();
        init_dict(&mut dict, dict_data);
        compress_internal_with_progress::<_, USE_DICT>(
            input,
            0,
            output,
            &mut dict,
            dict_data,
            dict_data.len(),
            progress,
        )
    }
}

#[cfg(feature = "alloc")]
#[inline]
fn compress_into_sink_infallible<const USE_DICT: bool>(
    input: &[u8],
    output: &mut SliceSink<'_>,
    mut dict_data: &[u8],
) -> usize {
    if USE_DICT && dict_data.len() > WINDOW_SIZE {
        dict_data = &dict_data[dict_data.len() - WINDOW_SIZE..];
    }
    let result = if dict_data.len().saturating_add(input.len()) < u16::MAX as usize {
        let mut dict = HashTable4KU16::new();
        init_dict(&mut dict, dict_data);
        compress_internal::<_, USE_DICT>(input, 0, output, &mut dict, dict_data, dict_data.len())
    } else {
        let mut dict = HashTable4K::new();
        init_dict(&mut dict, dict_data);
        compress_internal::<_, USE_DICT>(input, 0, output, &mut dict, dict_data, dict_data.len())
    };
    // Output buffer was sized to `checked_max_compressed_size(input.len())`
    // and `Progress::none()` never stops.
    result.expect("output buffer sized to checked_max_compressed_size")
}

#[inline]
fn compress_into_sink_with_dict<const USE_DICT: bool>(
    input: &[u8],
    output: &mut SliceSink<'_>,
    dict_data: &[u8],
) -> Result<usize, CompressError> {
    compress_into_sink_with_progress::<USE_DICT>(input, output, dict_data, &mut Progress::none())
}

#[inline]
fn init_dict<T: HashTable>(dict: &mut T, dict_data: &[u8]) {
    let mut i = 0usize;
    while i + core::mem::size_of::<usize>() <= dict_data.len() {
        let hash = T::get_hash_at(dict_data, i);
        dict.put_at(hash, i);
        i += 3;
    }
}

/// Returns the worst-case compressed size for an LZ4 block of `input_len`
/// bytes, or `None` if `input_len > MAX_INPUT_SIZE` or the bound overflows
/// `usize`.
///
/// Matches the LZ4 reference `LZ4_COMPRESSBOUND(isize) = isize + (isize / 255) + 16`.
#[inline]
pub const fn checked_max_compressed_size(input_len: usize) -> Option<usize> {
    if input_len > MAX_INPUT_SIZE {
        return None;
    }
    match input_len.checked_add(input_len / 255) {
        Some(n) => n.checked_add(16),
        None => None,
    }
}

/// Returns the worst-case compressed size of an LZ4 block for an input of
/// `input_len` bytes (`input_len + input_len / 255 + 16`, saturating on
/// overflow).
///
/// Matches the reference C `LZ4_compressBound` formula so caller buffers sized
/// for `liblz4` are always accepted by [`compress_into`]. Use
/// [`checked_max_compressed_size`] to detect inputs larger than
/// [`MAX_INPUT_SIZE`].
#[inline]
pub const fn max_compressed_size(input_len: usize) -> usize {
    input_len.saturating_add(input_len / 255).saturating_add(16)
}

/// Compresses all bytes of `input` into `output`.
///
/// `output` must have length at least [`max_compressed_size`]`(input.len())`.
/// Returns the number of compressed bytes written into `output`.
#[inline]
pub fn compress_into(input: &[u8], output: &mut [u8]) -> Result<usize, CompressError> {
    compress_into_sink_with_dict::<false>(input, &mut SliceSink::new(output, 0), b"")
}

/// Compresses all bytes of `input` into `output` using an external dictionary.
///
/// `output` must have length at least [`max_compressed_size`]`(input.len())`.
/// Returns the number of compressed bytes written into `output`.
#[inline]
pub fn compress_into_with_dict(
    input: &[u8],
    output: &mut [u8],
    dict_data: &[u8],
) -> Result<usize, CompressError> {
    compress_into_sink_with_dict::<true>(input, &mut SliceSink::new(output, 0), dict_data)
}

#[cfg(feature = "alloc")]
#[inline]
fn try_compress_into_vec_with_dict<const USE_DICT: bool>(
    input: &[u8],
    prepend_size: bool,
    dict_data: &[u8],
) -> Result<Vec<u8>, CompressError> {
    if USE_DICT && dict_data.len() < MINMATCH {
        return try_compress_into_vec_without_dict(input, prepend_size);
    }
    let prepend_len = if prepend_size {
        if u32::try_from(input.len()).is_err() {
            return Err(CompressError::InputTooLarge);
        }
        4
    } else {
        0
    };
    let max_block = checked_max_compressed_size(input.len()).ok_or(CompressError::InputTooLarge)?;
    let max_compressed_size = max_block
        .checked_add(prepend_len)
        .ok_or(CompressError::InputTooLarge)?;

    let mut compressed = Vec::new();
    compressed
        .try_reserve_exact(max_compressed_size)
        .map_err(|_| CompressError::AllocationFailed)?;
    compressed.resize(max_compressed_size, 0);

    let out = if prepend_size {
        compressed[..4].copy_from_slice(&(input.len() as u32).to_le_bytes());
        &mut compressed[4..]
    } else {
        &mut compressed[..]
    };

    let compressed_len =
        compress_into_sink_with_dict::<USE_DICT>(input, &mut SliceSink::new(out, 0), dict_data)?;

    compressed.truncate(prepend_len + compressed_len);
    compressed.shrink_to_fit();
    Ok(compressed)
}

#[cfg(feature = "alloc")]
#[cold]
#[inline(never)]
fn try_compress_into_vec_without_dict(
    input: &[u8],
    prepend_size: bool,
) -> Result<Vec<u8>, CompressError> {
    try_compress_into_vec_with_dict::<false>(input, prepend_size, b"")
}

/// Compresses all bytes of `input` into `output` with cooperative cancellation
/// via `enough::Stop` (checked every 64 KiB of input).
#[cfg(feature = "enough")]
#[cfg_attr(docsrs, doc(cfg(feature = "enough")))]
#[inline]
pub fn compress_into_with_stop(
    input: &[u8],
    output: &mut [u8],
    stop: &dyn enough::Stop,
) -> Result<usize, CompressError> {
    let mut progress = Progress::stop(stop);
    compress_into_sink_with_progress::<false>(
        input,
        &mut SliceSink::new(output, 0),
        b"",
        &mut progress,
    )
}

/// Compresses all bytes of `input` into `output` with cooperative cancellation
/// and uncompressed-byte progress reporting via `how_far::Pulse`.
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
#[inline]
pub fn compress_into_with_pulse(
    input: &[u8],
    output: &mut [u8],
    pulse: &dyn how_far::Pulse,
) -> Result<usize, CompressError> {
    let mut progress = Progress::pulse(pulse);
    compress_into_sink_with_progress::<false>(
        input,
        &mut SliceSink::new(output, 0),
        b"",
        &mut progress,
    )
}

#[cfg(all(feature = "alloc", feature = "enough"))]
fn try_compress_with_progress(
    input: &[u8],
    progress: &mut Progress<'_>,
) -> Result<Vec<u8>, CompressError> {
    progress.check_initial().map_err(map_stop_compress)?;
    let max_compressed =
        checked_max_compressed_size(input.len()).ok_or(CompressError::InputTooLarge)?;
    let mut compressed = Vec::new();
    compressed
        .try_reserve_exact(max_compressed)
        .map_err(|_| CompressError::AllocationFailed)?;
    compressed.resize(max_compressed, 0);
    let len = compress_into_sink_with_progress::<false>(
        input,
        &mut SliceSink::new(&mut compressed, 0),
        b"",
        progress,
    )?;
    compressed.truncate(len);
    compressed.shrink_to_fit();
    Ok(compressed)
}

/// Fallibly compresses `input` into a new `Vec<u8>` with cooperative
/// cancellation via `enough::Stop`.
#[cfg(all(feature = "alloc", feature = "enough"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "alloc", feature = "enough"))))]
#[inline]
pub fn try_compress_with_stop(
    input: &[u8],
    stop: &dyn enough::Stop,
) -> Result<Vec<u8>, CompressError> {
    try_compress_with_progress(input, &mut Progress::stop(stop))
}

/// Fallibly compresses `input` into a new `Vec<u8>` with cooperative
/// cancellation and uncompressed-byte progress reporting via `how_far::Pulse`.
#[cfg(feature = "how-far")]
#[cfg_attr(docsrs, doc(cfg(feature = "how-far")))]
#[inline]
pub fn try_compress_with_pulse(
    input: &[u8],
    pulse: &dyn how_far::Pulse,
) -> Result<Vec<u8>, CompressError> {
    try_compress_with_progress(input, &mut Progress::pulse(pulse))
}

/// Fallibly compresses `input` into a new `Vec<u8>`, returning an error if
/// `input` exceeds [`MAX_INPUT_SIZE`] or allocation fails.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn try_compress(input: &[u8]) -> Result<Vec<u8>, CompressError> {
    try_compress_into_vec_with_dict::<false>(input, false, b"")
}

/// Fallibly compresses `input` into a new `Vec<u8>`, prepending the
/// uncompressed length as a little-endian `u32`.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn try_compress_prepend_size(input: &[u8]) -> Result<Vec<u8>, CompressError> {
    try_compress_into_vec_with_dict::<false>(input, true, b"")
}

/// Fallibly compresses `input` with an external dictionary into a new `Vec<u8>`.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn try_compress_with_dict(input: &[u8], ext_dict: &[u8]) -> Result<Vec<u8>, CompressError> {
    try_compress_into_vec_with_dict::<true>(input, false, ext_dict)
}

/// Fallibly compresses `input` with an external dictionary into a new `Vec<u8>`,
/// prepending the uncompressed length as a little-endian `u32`.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn try_compress_prepend_size_with_dict(
    input: &[u8],
    ext_dict: &[u8],
) -> Result<Vec<u8>, CompressError> {
    try_compress_into_vec_with_dict::<true>(input, true, ext_dict)
}

#[cfg(feature = "alloc")]
#[inline]
fn compress_into_vec_with_dict<const USE_DICT: bool>(
    input: &[u8],
    prepend_size: bool,
    dict_data: &[u8],
) -> Vec<u8> {
    if USE_DICT && dict_data.len() < MINMATCH {
        return compress_into_vec_without_dict(input, prepend_size);
    }
    let prepend_len = if prepend_size {
        assert!(
            u32::try_from(input.len()).is_ok(),
            "zenlz4 input length exceeds u32::MAX"
        );
        4
    } else {
        0
    };
    let max_block =
        checked_max_compressed_size(input.len()).expect("zenlz4 input exceeds MAX_INPUT_SIZE");
    let max_compressed_size = max_block
        .checked_add(prepend_len)
        .expect("zenlz4 compressed buffer size overflow");

    // `vec![0u8; n]` goes directly through `alloc_zeroed` (calloc) without
    // eagerly touching unwritten tail pages, unlike `try_reserve_exact` + `resize`.
    let mut compressed = alloc::vec![0u8; max_compressed_size];

    let out = if prepend_size {
        compressed[..4].copy_from_slice(&(input.len() as u32).to_le_bytes());
        &mut compressed[4..]
    } else {
        &mut compressed[..]
    };

    let compressed_len =
        compress_into_sink_infallible::<USE_DICT>(input, &mut SliceSink::new(out, 0), dict_data);

    compressed.truncate(prepend_len + compressed_len);
    compressed.shrink_to_fit();
    compressed
}

#[cfg(feature = "alloc")]
#[cold]
#[inline(never)]
fn compress_into_vec_without_dict(input: &[u8], prepend_size: bool) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, prepend_size, b"")
}

/// Compresses all bytes of `input`, prepending the uncompressed size as a
/// little-endian `u32`.
///
/// Allocates directly via `vec![0u8; ...]` (`alloc_zeroed`) for maximum speed.
///
/// # Panics
/// Panics if `input.len() > MAX_INPUT_SIZE` or allocation fails. Use
/// [`try_compress_prepend_size`] for fallible compression.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_prepend_size(input: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, true, b"")
}

/// Compresses all bytes of `input` into a raw LZ4 block.
///
/// Allocates directly via `vec![0u8; ...]` (`alloc_zeroed`) for maximum speed.
///
/// # Panics
/// Panics if `input.len() > MAX_INPUT_SIZE` or allocation fails. Use
/// [`try_compress`] for fallible compression.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress(input: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<false>(input, false, b"")
}

/// Compresses all bytes of `input` with an external dictionary.
///
/// Allocates directly via `vec![0u8; ...]` (`alloc_zeroed`) for maximum speed.
///
/// # Panics
/// Panics if `input.len() > MAX_INPUT_SIZE` or allocation fails. Use
/// [`try_compress_with_dict`] for fallible compression.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_with_dict(input: &[u8], ext_dict: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<true>(input, false, ext_dict)
}

/// Compresses all bytes of `input` with an external dictionary, prepending the
/// uncompressed size as a little-endian `u32`.
///
/// Allocates directly via `vec![0u8; ...]` (`alloc_zeroed`) for maximum speed.
///
/// # Panics
/// Panics if `input.len() > MAX_INPUT_SIZE` or allocation fails. Use
/// [`try_compress_prepend_size_with_dict`] for fallible compression.
#[cfg(feature = "alloc")]
#[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
#[inline]
pub fn compress_prepend_size_with_dict(input: &[u8], ext_dict: &[u8]) -> Vec<u8> {
    compress_into_vec_with_dict::<true>(input, true, ext_dict)
}

#[derive(Debug)]
#[cfg_attr(not(feature = "alloc"), allow(clippy::large_enum_variant))]
enum CompressTableInner {
    Small(HashTable4KU16),
    Large(HashTable4K),
}

/// A reusable compression hash table that avoids re-allocating on every call.
///
/// Table state is automatically cleared before every compression call, so
/// reusing a table across unrelated or untrusted inputs never leaks prior data.
///
/// Construct with [`CompressTable::small`] (8 KiB, 16-bit entries for inputs
/// `< 64 KiB`, also used by `Default`), [`CompressTable::large`] (16 KiB,
/// 32-bit entries for any input up to [`MAX_INPUT_SIZE`]), or their fallible
/// `try_*` counterparts.
///
/// # Example
/// ```
/// use zenlz4::block::{CompressTable, max_compressed_size};
///
/// let mut table = CompressTable::default();
/// let input = b"hello world, hello world, hello!";
/// let mut output = [0u8; 64];
/// assert!(max_compressed_size(input.len()) <= output.len());
/// let compressed_len = table.compress_into(input, &mut output).unwrap();
/// assert!(compressed_len > 0);
/// ```
#[derive(Debug)]
pub struct CompressTable {
    inner: CompressTableInner,
}

impl Default for CompressTable {
    fn default() -> Self {
        Self::small()
    }
}

impl CompressTable {
    /// Creates a small table (16-bit entries, 8 KiB). Suitable for inputs
    /// shorter than 65,535 bytes; transparently upgrades to a large table if a
    /// larger input is passed to [`compress_into_with_table`].
    #[cfg(feature = "alloc")]
    pub fn small() -> Self {
        Self {
            inner: CompressTableInner::Small(HashTable4KU16::new()),
        }
    }

    /// Creates a small table (16-bit entries, 8 KiB) without heap allocation.
    #[cfg(not(feature = "alloc"))]
    pub const fn small() -> Self {
        Self {
            inner: CompressTableInner::Small(HashTable4KU16::new()),
        }
    }

    /// Creates a large table (32-bit entries, 16 KiB) suitable for any input
    /// up to [`MAX_INPUT_SIZE`].
    #[cfg(feature = "alloc")]
    pub fn large() -> Self {
        Self {
            inner: CompressTableInner::Large(HashTable4K::new()),
        }
    }

    /// Creates a large table (32-bit entries, 16 KiB) without heap allocation.
    #[cfg(not(feature = "alloc"))]
    pub const fn large() -> Self {
        Self {
            inner: CompressTableInner::Large(HashTable4K::new()),
        }
    }

    /// Fallibly creates a small table on the heap.
    #[cfg(feature = "alloc")]
    #[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
    pub fn try_small() -> Result<Self, CompressError> {
        Ok(Self {
            inner: CompressTableInner::Small(
                HashTable4KU16::try_new().map_err(|_| CompressError::AllocationFailed)?,
            ),
        })
    }

    /// Fallibly creates a large table on the heap.
    #[cfg(feature = "alloc")]
    #[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
    pub fn try_large() -> Result<Self, CompressError> {
        Ok(Self {
            inner: CompressTableInner::Large(
                HashTable4K::try_new().map_err(|_| CompressError::AllocationFailed)?,
            ),
        })
    }

    /// Compresses `input` into `output`, reusing this hash table (cleared before use).
    ///
    /// Equivalent to [`compress_into_with_table`]`(input, output, self)`.
    #[inline]
    pub fn compress_into(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<usize, CompressError> {
        compress_into_with_table(input, output, self)
    }

    /// Fallibly compresses `input` into a new `Vec<u8>`, reusing this hash table.
    #[cfg(feature = "alloc")]
    #[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
    #[inline]
    pub fn try_compress(&mut self, input: &[u8]) -> Result<Vec<u8>, CompressError> {
        self.try_compress_vec_inner(input, false)
    }

    /// Fallibly compresses `input` into a new `Vec<u8>` with a 4-byte
    /// little-endian uncompressed size prefix, reusing this hash table.
    #[cfg(feature = "alloc")]
    #[cfg_attr(docsrs, doc(cfg(feature = "alloc")))]
    #[inline]
    pub fn try_compress_prepend_size(&mut self, input: &[u8]) -> Result<Vec<u8>, CompressError> {
        self.try_compress_vec_inner(input, true)
    }

    #[cfg(feature = "alloc")]
    fn try_compress_vec_inner(
        &mut self,
        input: &[u8],
        prepend_size: bool,
    ) -> Result<Vec<u8>, CompressError> {
        let prepend_len = if prepend_size {
            if u32::try_from(input.len()).is_err() {
                return Err(CompressError::InputTooLarge);
            }
            4
        } else {
            0
        };
        let max_block =
            checked_max_compressed_size(input.len()).ok_or(CompressError::InputTooLarge)?;
        let max_compressed = max_block
            .checked_add(prepend_len)
            .ok_or(CompressError::InputTooLarge)?;

        let mut compressed = Vec::new();
        compressed
            .try_reserve_exact(max_compressed)
            .map_err(|_| CompressError::AllocationFailed)?;
        compressed.resize(max_compressed, 0);

        let out = if prepend_size {
            compressed[..4].copy_from_slice(&(input.len() as u32).to_le_bytes());
            &mut compressed[4..]
        } else {
            &mut compressed[..]
        };

        let compressed_len = compress_into_with_table(input, out, self)?;
        compressed.truncate(prepend_len + compressed_len);
        compressed.shrink_to_fit();
        Ok(compressed)
    }
}

/// Compresses all bytes of `input` into `output`, reusing `table` to avoid
/// re-allocating the internal hash table.
///
/// If `table` was created with [`CompressTable::small`] and
/// `input.len() >= u16::MAX as usize`, the table is transparently upgraded to
/// a large table.
#[inline]
pub fn compress_into_with_table(
    input: &[u8],
    output: &mut [u8],
    table: &mut CompressTable,
) -> Result<usize, CompressError> {
    if input.len() >= u16::MAX as usize && matches!(table.inner, CompressTableInner::Small(_)) {
        #[cfg(feature = "alloc")]
        {
            table.inner = CompressTableInner::Large(
                HashTable4K::try_new().map_err(|_| CompressError::AllocationFailed)?,
            );
        }
        #[cfg(not(feature = "alloc"))]
        {
            table.inner = CompressTableInner::Large(HashTable4K::new());
        }
    }

    match &mut table.inner {
        CompressTableInner::Small(dict) => {
            dict.clear();
            compress_internal::<_, false>(input, 0, &mut SliceSink::new(output, 0), dict, b"", 0)
        }
        CompressTableInner::Large(dict) => {
            dict.clear();
            compress_internal::<_, false>(input, 0, &mut SliceSink::new(output, 0), dict, b"", 0)
        }
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn test_count_same_bytes() {
        let first: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let second: &[u8] = &[
            1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 2, 3, 4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        ];
        assert_eq!(count_same_bytes(first, &mut 0, second, 0), 16);

        for diff_idx in 8..100 {
            let first: Vec<u8> = (0u8..255).cycle().take(100 + 12).collect();
            let mut second = first.clone();
            second[diff_idx] = 255;
            for start in 0..=diff_idx {
                let mut cur = start;
                let same_bytes = count_same_bytes(&first, &mut cur, &second, start);
                assert_eq!(same_bytes, diff_idx - start);
            }
        }
    }

    #[test]
    fn test_dict_roundtrip_and_crossing() {
        let input: &[u8] = &[
            10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18, 10, 12, 14, 16, 18,
        ];
        let dict = input;
        let compressed = compress_with_dict(input, dict);
        assert!(compressed.len() < compress(input).len());

        let mut uncompressed = vec![0u8; input.len()];
        let uncomp_size =
            crate::block::decompress_into_with_dict(&compressed, &mut uncompressed, dict).unwrap();
        uncompressed.truncate(uncomp_size);
        assert_eq!(input, uncompressed);

        // Match crossing ext_dict -> output boundary
        let mut cross_buf = vec![0u8; input.len() * 2];
        let dict_cutoff = dict.len() / 2;
        let output_start = dict.len() - dict_cutoff;
        cross_buf[..output_start].copy_from_slice(&dict[dict_cutoff..]);
        let uncomp_len = crate::block::decompress::decompress_internal::<true>(
            &compressed,
            &mut cross_buf,
            output_start,
            &dict[..dict_cutoff],
        )
        .unwrap();
        assert_eq!(input.len(), uncomp_len);
        assert_eq!(input, &cross_buf[output_start..output_start + uncomp_len]);
    }

    #[test]
    fn compress_into_with_short_dict_does_not_panic() {
        let input = [0u8; 13];
        for dict_len in 0..MINMATCH {
            let dict = vec![0u8; dict_len];
            let mut output = vec![0u8; max_compressed_size(input.len())];
            let compressed_len = compress_into_with_dict(&input, &mut output, &dict).unwrap();

            let mut uncompressed = vec![0u8; input.len()];
            let uncompressed_len = crate::block::decompress_into_with_dict(
                &output[..compressed_len],
                &mut uncompressed,
                &dict,
            )
            .unwrap();
            assert_eq!(&uncompressed[..uncompressed_len], &input);
        }
    }

    #[test]
    fn test_conformant_last_block() {
        let aaas: &[u8] = b"aaaaaaaaaaaaaaa";
        assert!(compress(&aaas[..12]).len() > 12);
        assert!(compress(&aaas[..13]).len() <= 13);
        assert!(compress(&aaas[..14]).len() <= 14);
        assert!(compress(&aaas[..15]).len() <= 15);
    }

    #[test]
    fn test_oversized_dict_uses_last_64k() {
        let dict = vec![b'a'; 1024 * 1024];
        let input = &b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaa"[..];
        let compressed = compress_prepend_size_with_dict(input, &dict);
        let decompressed =
            crate::block::decompress_size_prepended_with_dict(&compressed, &dict).unwrap();
        assert_eq!(decompressed, input);
    }

    #[test]
    fn test_checked_max_compressed_size() {
        assert_eq!(checked_max_compressed_size(0), Some(16));
        assert_eq!(checked_max_compressed_size(255), Some(255 + 1 + 16));
        assert_eq!(checked_max_compressed_size(MAX_INPUT_SIZE + 1), None);
        assert_eq!(checked_max_compressed_size(usize::MAX), None);
    }
}
