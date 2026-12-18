#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use alloc::collections::TryReserveError;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

#[cfg(feature = "alloc")]
#[inline]
fn try_zeroed_box<T: Copy + Default, const N: usize>() -> Result<Box<[T; N]>, TryReserveError> {
    let mut v = Vec::new();
    v.try_reserve_exact(N)?;
    v.resize(N, T::default());
    // Exact length N is guaranteed by `resize(N, _)`.
    let boxed: Box<[T; N]> = v.into_boxed_slice().try_into().ok().unwrap();
    Ok(boxed)
}

/// Hashes 4 bytes and shifts into a 16-bit table index range (`0..=65535`).
#[inline]
fn hash(sequence: u32) -> u32 {
    sequence.wrapping_mul(2654435761_u32) >> 16
}

/// Hashes the first 5 bytes of a native-endian 64-bit load into a 16-bit index.
#[cfg(target_pointer_width = "64")]
#[inline]
fn hash5(sequence: usize) -> u32 {
    if cfg!(target_endian = "little") {
        let primebytes = 889_523_592_379_usize;
        (((sequence << 24).wrapping_mul(primebytes)) >> 48) as u32
    } else {
        let primebytes = 11_400_714_785_074_694_791_usize;
        (((sequence >> 24).wrapping_mul(primebytes)) >> 48) as u32
    }
}

pub(crate) trait HashTable {
    fn get_at(&self, hash: usize) -> usize;
    fn put_at(&mut self, hash: usize, val: usize);
    fn clear(&mut self);

    #[inline]
    #[cfg(target_pointer_width = "64")]
    fn get_hash_at(input: &[u8], pos: usize) -> usize {
        hash5(super::compress::get_batch_arch(input, pos)) as usize
    }

    #[inline]
    #[cfg(target_pointer_width = "32")]
    fn get_hash_at(input: &[u8], pos: usize) -> usize {
        hash(super::compress::get_batch(input, pos)) as usize
    }
}

const HASHTABLE_SIZE_4K: usize = 4 * 1024;
const HASHTABLE_BIT_SHIFT_4K: usize = 4;

/// A 4K-entry hash table using 16-bit position values (8 KiB).
#[derive(Debug)]
#[repr(align(64))]
pub(crate) struct HashTable4KU16 {
    #[cfg(feature = "alloc")]
    dict: Box<[u16; HASHTABLE_SIZE_4K]>,
    #[cfg(not(feature = "alloc"))]
    dict: [u16; HASHTABLE_SIZE_4K],
}

impl HashTable4KU16 {
    #[cfg(feature = "alloc")]
    #[inline]
    pub(crate) fn try_new() -> Result<Self, TryReserveError> {
        Ok(Self {
            dict: try_zeroed_box()?,
        })
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub(crate) fn new() -> Self {
        let dict = alloc::vec![0u16; HASHTABLE_SIZE_4K]
            .into_boxed_slice()
            .try_into()
            .ok()
            .unwrap();
        Self { dict }
    }

    #[cfg(not(feature = "alloc"))]
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            dict: [0; HASHTABLE_SIZE_4K],
        }
    }
}

impl HashTable for HashTable4KU16 {
    #[inline]
    fn get_at(&self, hash: usize) -> usize {
        self.dict[hash >> HASHTABLE_BIT_SHIFT_4K] as usize
    }

    #[inline]
    fn put_at(&mut self, hash: usize, val: usize) {
        self.dict[hash >> HASHTABLE_BIT_SHIFT_4K] = val as u16;
    }

    #[inline]
    fn clear(&mut self) {
        self.dict.fill(0);
    }

    #[inline]
    fn get_hash_at(input: &[u8], pos: usize) -> usize {
        hash(super::compress::get_batch(input, pos)) as usize
    }
}

/// A 4K-entry hash table using 32-bit position values (16 KiB).
#[derive(Debug)]
pub(crate) struct HashTable4K {
    #[cfg(feature = "alloc")]
    dict: Box<[u32; HASHTABLE_SIZE_4K]>,
    #[cfg(not(feature = "alloc"))]
    dict: [u32; HASHTABLE_SIZE_4K],
}

impl HashTable4K {
    #[cfg(feature = "alloc")]
    #[inline]
    pub(crate) fn try_new() -> Result<Self, TryReserveError> {
        Ok(Self {
            dict: try_zeroed_box()?,
        })
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub(crate) fn new() -> Self {
        let dict = alloc::vec![0u32; HASHTABLE_SIZE_4K]
            .into_boxed_slice()
            .try_into()
            .ok()
            .unwrap();
        Self { dict }
    }

    #[cfg(not(feature = "alloc"))]
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            dict: [0; HASHTABLE_SIZE_4K],
        }
    }

    /// Shifts all entries down by `offset`, clamping at zero.
    #[cold]
    #[cfg(feature = "frame")]
    pub(crate) fn reposition(&mut self, offset: u32) {
        for entry in self.dict.iter_mut() {
            *entry = entry.saturating_sub(offset);
        }
    }
}

impl HashTable for HashTable4K {
    #[inline]
    fn get_at(&self, hash: usize) -> usize {
        self.dict[hash >> HASHTABLE_BIT_SHIFT_4K] as usize
    }

    #[inline]
    fn put_at(&mut self, hash: usize, val: usize) {
        self.dict[hash >> HASHTABLE_BIT_SHIFT_4K] = val as u32;
    }

    #[inline]
    fn clear(&mut self) {
        self.dict.fill(0);
    }
}
