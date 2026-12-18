//! Heapless `no_std` roundtrip test (no `alloc` feature, no `unsafe`).
//! Run with: `cargo test --no-default-features --test no_alloc`
#![forbid(unsafe_code)]
#![cfg(not(feature = "alloc"))]

use zenlz4::block::{
    CompressTable, compress_into, compress_into_with_dict, compress_into_with_table,
    decompress_into, decompress_into_with_dict, decompress_size_prepended_into,
    max_compressed_size, split_uncompressed_size,
};

#[test]
fn heapless_block_roundtrip() {
    let input = b"Hello people, what's up? Hello people, what's up? Hello!";
    let mut compressed = [0u8; 256];
    assert!(max_compressed_size(input.len()) <= compressed.len());

    // Stack-allocated hash table via compress_into
    let len = compress_into(input, &mut compressed).unwrap();
    let mut decompressed = [0u8; 256];
    let dlen = decompress_into(&compressed[..len], &mut decompressed).unwrap();
    assert_eq!(&decompressed[..dlen], input);

    // Reusable CompressTable::small() and CompressTable::large()
    let mut small = CompressTable::small();
    let len2 = compress_into_with_table(input, &mut compressed, &mut small).unwrap();
    assert_eq!(len, len2);
    let dlen2 = decompress_into(&compressed[..len2], &mut decompressed).unwrap();
    assert_eq!(&decompressed[..dlen2], input);

    let mut large = CompressTable::large();
    let len3 = compress_into_with_table(input, &mut compressed, &mut large).unwrap();
    let dlen3 = decompress_into(&compressed[..len3], &mut decompressed).unwrap();
    assert_eq!(&decompressed[..dlen3], input);

    // Dictionary roundtrip without alloc (separate buffer so `compressed` stays intact)
    let dict = b"Hello people, what's up? ";
    let mut dict_compressed = [0u8; 256];
    let dcomp_len = compress_into_with_dict(input, &mut dict_compressed, dict).unwrap();
    let ddec_len =
        decompress_into_with_dict(&dict_compressed[..dcomp_len], &mut decompressed, dict).unwrap();
    assert_eq!(&decompressed[..ddec_len], input);

    // Size-prefix parser and one-shot heapless size-prepended decode
    let mut prefixed = [0u8; 260];
    prefixed[..4].copy_from_slice(&(input.len() as u32).to_le_bytes());
    prefixed[4..4 + len].copy_from_slice(&compressed[..len]);
    let (size, rest) = split_uncompressed_size(&prefixed[..4 + len]).unwrap();
    assert_eq!(size, input.len());
    assert_eq!(rest, &compressed[..len]);

    let dlen4 = decompress_size_prepended_into(&prefixed[..4 + len], &mut decompressed).unwrap();
    assert_eq!(&decompressed[..dlen4], input);
}
