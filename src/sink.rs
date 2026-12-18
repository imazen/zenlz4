#[cfg(feature = "frame")]
use alloc::collections::TryReserveError;
#[cfg(feature = "frame")]
use alloc::vec::Vec;

use crate::fastcpy::slice_copy;

/// Prepares `vec` to hold `offset + required_capacity` bytes and returns a
/// [`SliceSink`] writing into `&mut vec[offset..]` starting at `pos`.
#[inline]
#[cfg(feature = "frame")]
pub(crate) fn try_vec_sink_for_compression(
    vec: &mut Vec<u8>,
    offset: usize,
    pos: usize,
    required_capacity: usize,
) -> Result<SliceSink<'_>, TryReserveError> {
    let total = offset.saturating_add(required_capacity);
    if total > vec.len() {
        vec.try_reserve(total - vec.len())?;
        vec.resize(total, 0);
    }
    Ok(SliceSink::new(&mut vec[offset..], pos))
}

/// Safe write cursor over a caller-owned `&mut [u8]` output buffer.
pub(crate) struct SliceSink<'a> {
    output: &'a mut [u8],
    pos: usize,
}

impl<'a> SliceSink<'a> {
    /// Creates a `SliceSink` backed by `output`, starting at byte offset `pos`.
    ///
    /// # Panics
    /// Panics if `pos > output.len()`.
    #[inline]
    pub(crate) fn new(output: &'a mut [u8], pos: usize) -> Self {
        let _ = &mut output[..pos];
        Self { output, pos }
    }

    #[inline]
    pub(crate) fn push(&mut self, byte: u8) {
        self.output[self.pos] = byte;
        self.pos += 1;
    }

    #[inline]
    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.output.len()
    }

    #[inline]
    pub(crate) fn extend_from_slice(&mut self, data: &[u8]) {
        slice_copy(data, &mut self.output[self.pos..][..data.len()]);
        self.pos += data.len();
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use super::SliceSink;
    use alloc::vec;

    #[test]
    fn test_sink_slice() {
        let mut data = vec![0; 5];
        let sink = SliceSink::new(&mut data, 1);
        assert_eq!(sink.pos(), 1);
        assert_eq!(sink.capacity(), 5);
    }
}
