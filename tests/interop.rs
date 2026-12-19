//! Comprehensive LZ4 block and frame interoperability, conformance, and
//! adversarial hardening tests against C `liblz4` (`lzzzz`) and `lz4_flex`.
#![forbid(unsafe_code)]
#![cfg(feature = "frame")]

use std::io::{ErrorKind, Read, Write};

use proptest::prelude::*;
use zenlz4::block::{
    CompressError, CompressTable, DecompressError, compress, compress_into,
    compress_into_with_dict, compress_into_with_table, compress_prepend_size,
    compress_prepend_size_with_dict, compress_with_dict, decompress, decompress_into,
    decompress_into_with_dict, decompress_size_prepended, decompress_size_prepended_into,
    decompress_size_prepended_with_dict, decompress_size_prepended_with_limit,
    decompress_size_prepended_with_limit_and_dict, decompress_with_dict, max_compressed_size,
    try_compress, try_compress_prepend_size,
};
use zenlz4::frame::{
    BlockMode, BlockSize, Error as FrameError, FrameDecoder, FrameEncoder, FrameInfo,
};
use zenlz4::{
    compress_frame, compress_frame_with_info, decompress_frame, decompress_frame_with_limit,
};

fn make_text_corpus(len: usize) -> Vec<u8> {
    const SENTENCES: &[&[u8]] = &[
        b"The quick brown fox jumps over the lazy dog. ",
        b"LZ4 is a lossless data compression algorithm focused on speed. ",
        b"{\"id\":12345,\"status\":\"ok\",\"tags\":[\"image\",\"proxy\",\"fast\"]}\n",
        b"Repeated sequences: AAAAAAAAAAAAAAAABBBBBBBBBBBBBBBB0123456789\n",
    ];
    let mut out = Vec::with_capacity(len);
    let mut i = 0usize;
    while out.len() < len {
        let s = SENTENCES[i % SENTENCES.len()];
        let take = s.len().min(len - out.len());
        out.extend_from_slice(&s[..take]);
        i += 1;
    }
    out
}

fn make_prng_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push((x >> 32) as u8);
    }
    out
}

fn verify_full_interop(data: &[u8]) {
    // 1. Block raw roundtrip: zenlz4 <-> zenlz4
    let c_zen = compress(data);
    assert_eq!(decompress(&c_zen, data.len()).unwrap(), data);

    // 2. Block size-prepended: zenlz4 <-> lz4_flex
    let cp_zen = compress_prepend_size(data);
    assert_eq!(decompress_size_prepended(&cp_zen).unwrap(), data);
    assert_eq!(
        decompress_size_prepended_with_limit(&cp_zen, data.len()).unwrap(),
        data
    );
    assert_eq!(
        lz4_flex::block::decompress_size_prepended(&cp_zen).unwrap(),
        data
    );
    let cp_flex = lz4_flex::block::compress_prepend_size(data);
    assert_eq!(decompress_size_prepended(&cp_flex).unwrap(), data);

    // 3. Block raw: zenlz4 <-> C liblz4 (lzzzz)
    let mut c_out = vec![0u8; data.len()];
    let c_len = lzzzz::lz4::decompress(&c_zen, &mut c_out).unwrap();
    assert_eq!(&c_out[..c_len], data);

    if !data.is_empty() {
        let mut c_comp = Vec::new();
        lzzzz::lz4::compress_to_vec(data, &mut c_comp, lzzzz::lz4::ACC_LEVEL_DEFAULT).unwrap();
        assert_eq!(decompress(&c_comp, data.len()).unwrap(), data);

        // Also test C LZ4-HC output decoded by zenlz4!
        let mut hc_comp = Vec::new();
        lzzzz::lz4_hc::compress_to_vec(data, &mut hc_comp, lzzzz::lz4_hc::CLEVEL_DEFAULT).unwrap();
        assert_eq!(decompress(&hc_comp, data.len()).unwrap(), data);
    }

    // 4. Frame: zenlz4 <-> C liblz4 (lzzzz) <-> lz4_flex
    let f_zen = compress_frame(data).unwrap();
    assert_eq!(decompress_frame(&f_zen).unwrap(), data);

    let mut c_frame_out = Vec::new();
    lzzzz::lz4f::decompress_to_vec(&f_zen, &mut c_frame_out).unwrap();
    assert_eq!(c_frame_out, data);

    let mut flex_dec = lz4_flex::frame::FrameDecoder::new(f_zen.as_slice());
    let mut flex_out = Vec::new();
    flex_dec.read_to_end(&mut flex_out).unwrap();
    assert_eq!(flex_out, data);

    // C liblz4 frame -> zenlz4
    for independent in [true, false] {
        let pref = lzzzz::lz4f::PreferencesBuilder::new()
            .block_mode(if independent {
                lzzzz::lz4f::BlockMode::Independent
            } else {
                lzzzz::lz4f::BlockMode::Linked
            })
            .build();
        let mut c_frame = Vec::new();
        lzzzz::lz4f::compress_to_vec(data, &mut c_frame, &pref).unwrap();
        assert_eq!(decompress_frame(&c_frame).unwrap(), data);
    }
}

#[test]
fn block_and_frame_interop_table() {
    let cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![0],
        b"a".to_vec(),
        b"abcd".to_vec(),
        b"aaaaaaaaaaaa".to_vec(),
        b"aaaaaaaaaaaaa".to_vec(),
        b"Hello people, what's up?".to_vec(),
        vec![0u8; 30_000],
        (0u8..=255).cycle().take(70_000).collect(),
        make_text_corpus(1_024),
        make_text_corpus(65_536),
        make_text_corpus(200_000),
        make_prng_bytes(100_000, 42),
    ];

    for case in &cases {
        verify_full_interop(case);
    }
}

#[test]
fn compress_bound_matches_c_liblz4() {
    for len in [
        0usize, 1, 12, 13, 254, 255, 256, 1024, 65_535, 65_536, 1_048_576,
    ] {
        let zen_bound = max_compressed_size(len);
        let c_bound = lzzzz::lz4::max_compressed_size(len);
        assert_eq!(zen_bound, c_bound, "mismatch at len={len}");

        // Ensure incompressible data fits in exact C compressBound buffer
        if len <= 65_536 {
            let input = make_prng_bytes(len, len as u64 + 7);
            let mut buf = vec![0u8; c_bound];
            let written = compress_into(&input, &mut buf).unwrap();
            assert!(written <= c_bound);
            let mut decoded = vec![0u8; len];
            let dlen = decompress_into(&buf[..written], &mut decoded).unwrap();
            assert_eq!(&decoded[..dlen], &input);
        }
    }
}

#[test]
fn frame_all_flag_combinations_interop_with_liblz4() {
    let data = make_text_corpus(300_000);
    for &block_size in &[
        BlockSize::Auto,
        BlockSize::Max64KB,
        BlockSize::Max256KB,
        BlockSize::Max1MB,
        BlockSize::Max4MB,
    ] {
        for &block_mode in &[BlockMode::Independent, BlockMode::Linked] {
            for &block_checksums in &[false, true] {
                for &content_checksum in &[false, true] {
                    for &with_size in &[false, true] {
                        let info = FrameInfo::new()
                            .with_block_size(block_size)
                            .with_block_mode(block_mode)
                            .with_block_checksums(block_checksums)
                            .with_content_checksum(content_checksum)
                            .with_content_size(with_size.then_some(data.len() as u64));

                        let encoded = compress_frame_with_info(&data, info).unwrap();

                        // Decode with zenlz4
                        let decoded = decompress_frame(&encoded).unwrap();
                        assert_eq!(decoded, data);

                        // Decode with C liblz4
                        let mut c_out = Vec::new();
                        lzzzz::lz4f::decompress_to_vec(&encoded, &mut c_out).unwrap();
                        assert_eq!(c_out, data);
                    }
                }
            }
        }
    }
}

#[test]
fn liblz4_frame_all_options_decoded_by_zenlz4() {
    let data = make_text_corpus(300_000);
    let block_sizes = [
        lzzzz::lz4f::BlockSize::Max64KB,
        lzzzz::lz4f::BlockSize::Max256KB,
        lzzzz::lz4f::BlockSize::Max1MB,
        lzzzz::lz4f::BlockSize::Max4MB,
    ];
    for &bs in &block_sizes {
        for &bm in &[
            lzzzz::lz4f::BlockMode::Independent,
            lzzzz::lz4f::BlockMode::Linked,
        ] {
            for &bchk in &[false, true] {
                for &cchk in &[false, true] {
                    for &level in &[0, 9] {
                        let pref = lzzzz::lz4f::PreferencesBuilder::new()
                            .block_size(bs)
                            .block_mode(bm)
                            .block_checksum(if bchk {
                                lzzzz::lz4f::BlockChecksum::Enabled
                            } else {
                                lzzzz::lz4f::BlockChecksum::Disabled
                            })
                            .content_checksum(if cchk {
                                lzzzz::lz4f::ContentChecksum::Enabled
                            } else {
                                lzzzz::lz4f::ContentChecksum::Disabled
                            })
                            .compression_level(level)
                            .build();
                        let mut encoded = Vec::new();
                        lzzzz::lz4f::compress_to_vec(&data, &mut encoded, &pref).unwrap();
                        let decoded = decompress_frame(&encoded).unwrap();
                        assert_eq!(decoded, data);
                    }
                }
            }
        }
    }
}

#[test]
fn legacy_frame_decoding_interop() {
    // Construct a valid LZ4 legacy frame: magic 0x184C2102 followed by
    // 4-byte LE compressed block size + raw LZ4 block compressed by C liblz4.
    let part1 = make_text_corpus(120_000);
    let part2 = make_prng_bytes(40_000, 99);
    let mut legacy = Vec::new();
    legacy.extend_from_slice(&0x184C_2102u32.to_le_bytes());

    for chunk in [&part1[..], &part2[..]] {
        let mut comp = Vec::new();
        lzzzz::lz4::compress_to_vec(chunk, &mut comp, lzzzz::lz4::ACC_LEVEL_DEFAULT).unwrap();
        legacy.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        legacy.extend_from_slice(&comp);
    }

    let decoded = decompress_frame(&legacy).unwrap();
    let mut expected = part1;
    expected.extend_from_slice(&part2);
    assert_eq!(decoded, expected);

    // Block size limit Max4MB must reject legacy 8MB frame before allocating.
    let mut dec = FrameDecoder::new(legacy.as_slice()).with_max_block_size(BlockSize::Max4MB);
    let mut out = Vec::new();
    let err = FrameError::from(dec.read_to_end(&mut out).unwrap_err());
    assert!(matches!(
        err,
        FrameError::BlockSizeExceeded {
            block_size: 8_388_608,
            max_block_size: 4_194_304,
        }
    ));
}

#[test]
fn concatenated_frames_mixed_block_sizes() {
    let p1 = make_text_corpus(150_000);
    let p2 = make_text_corpus(90_000);
    let p3 = b"short tail frame".to_vec();

    let mut stream = Vec::new();
    // Frame 1: Max256KB Independent
    stream.extend_from_slice(
        &compress_frame_with_info(
            &p1,
            FrameInfo::new()
                .with_block_size(BlockSize::Max256KB)
                .with_block_mode(BlockMode::Independent),
        )
        .unwrap(),
    );
    // Frame 2: empty frame
    stream.extend_from_slice(&compress_frame(b"").unwrap());
    // Frame 3: Max64KB Linked (smaller block size than Frame 1!)
    stream.extend_from_slice(
        &compress_frame_with_info(
            &p2,
            FrameInfo::new()
                .with_block_size(BlockSize::Max64KB)
                .with_block_mode(BlockMode::Linked)
                .with_block_checksums(true),
        )
        .unwrap(),
    );
    // Frame 4: Max64KB Independent
    stream.extend_from_slice(&compress_frame(&p3).unwrap());

    // One-shot decodes all concatenated frames
    let mut expected = Vec::new();
    expected.extend_from_slice(&p1);
    expected.extend_from_slice(&p2);
    expected.extend_from_slice(&p3);
    assert_eq!(decompress_frame(&stream).unwrap(), expected);

    // C liblz4 agrees across all concatenated frames!
    let mut c_out = Vec::new();
    let mut c_rdr = lzzzz::lz4f::ReadDecompressor::new(stream.as_slice()).unwrap();
    c_rdr.read_to_end(&mut c_out).unwrap();
    assert_eq!(c_out, expected);

    // Streaming FrameDecoder reads frame by frame without tripping debug asserts
    let mut dec = FrameDecoder::new(stream.as_slice());
    let mut got = Vec::new();
    for want in [&p1[..], b"", &p2[..], &p3[..]] {
        got.clear();
        dec.read_to_end(&mut got).unwrap();
        assert_eq!(got, want);
    }
    got.clear();
    assert_eq!(dec.read_to_end(&mut got).unwrap(), 0);
}

#[test]
fn multibyte_utf8_straddling_block_boundary() {
    // Put 4-byte UTF-8 emoji '🦀' across the 64 KiB block boundary (bytes 65534..65538).
    let mut text = String::new();
    text.push_str(&"a".repeat(65_534));
    text.push('🦀');
    text.push_str(&"b".repeat(1000));
    assert_eq!(text.len(), 65_534 + 4 + 1000);

    let compressed = compress_frame_with_info(
        text.as_bytes(),
        FrameInfo::new().with_block_size(BlockSize::Max64KB),
    )
    .unwrap();

    let mut dec = FrameDecoder::new(compressed.as_slice());
    let mut out = String::new();
    dec.read_to_string(&mut out).unwrap();
    assert_eq!(out, text);
}

#[test]
fn truncated_standard_frame_is_rejected_not_silent_eof() {
    let data = make_text_corpus(150_000);
    let encoded = compress_frame(&data).unwrap();

    // Truncated right after 4-byte magic
    assert!(matches!(
        decompress_frame(&encoded[..4]),
        Err(FrameError::UnexpectedEof)
    ));
    let mut out = Vec::new();
    let io_err = FrameDecoder::new(&encoded[..4])
        .read_to_end(&mut out)
        .unwrap_err();
    assert_eq!(io_err.kind(), ErrorKind::UnexpectedEof);

    // Truncated right before EndMark + content checksum (last 8 bytes stripped)
    assert!(matches!(
        decompress_frame(&encoded[..encoded.len() - 8]),
        Err(FrameError::UnexpectedEof)
    ));

    // Truncated inside content checksum (last 2 bytes stripped)
    assert!(matches!(
        decompress_frame(&encoded[..encoded.len() - 2]),
        Err(FrameError::UnexpectedEof)
    ));
}

#[test]
fn frame_checksum_and_header_validation() {
    let data = make_text_corpus(80_000);

    // Block checksum corruption
    let mut encoded = compress_frame_with_info(
        &data,
        FrameInfo::new()
            .with_block_checksums(true)
            .with_content_checksum(false),
    )
    .unwrap();
    let n = encoded.len();
    encoded[n - 5] ^= 0xFF;
    assert!(matches!(
        decompress_frame(&encoded),
        Err(FrameError::BlockChecksumError)
    ));

    // Content checksum corruption
    let mut encoded = compress_frame(&data).unwrap();
    let n = encoded.len();
    encoded[n - 1] ^= 0xFF;
    assert!(matches!(
        decompress_frame(&encoded),
        Err(FrameError::ContentChecksumError)
    ));

    // Header checksum corruption
    let mut encoded = compress_frame(&data).unwrap();
    encoded[14] ^= 0x01; // HC byte (4 magic + 2 flg/bd + 8 content_size = offset 14)
    assert!(matches!(
        decompress_frame(&encoded),
        Err(FrameError::HeaderChecksumError)
    ));

    // Content size mismatch (keep block_size identical so only content_size differs)
    let mut encoded = compress_frame_with_info(
        &data,
        FrameInfo::new()
            .with_block_size(BlockSize::Max256KB)
            .with_content_size(Some(data.len() as u64)),
    )
    .unwrap();
    let fake_header = compress_frame_with_info(
        b"123",
        FrameInfo::new()
            .with_block_size(BlockSize::Max256KB)
            .with_content_size(Some(3)),
    )
    .unwrap();
    encoded[..15].copy_from_slice(&fake_header[..15]);
    assert!(matches!(
        decompress_frame(&encoded),
        Err(FrameError::ContentLengthError {
            expected: 3,
            actual: 80_000
        })
    ));

    // Wrong magic
    assert!(matches!(
        decompress_frame(b"\x00\x00\x00\x00\x00\x00\x00"),
        Err(FrameError::WrongMagicNumber)
    ));

    // Skippable frame
    let mut skippable = Vec::new();
    skippable.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
    skippable.extend_from_slice(&4u32.to_le_bytes());
    skippable.extend_from_slice(b"SKIP");
    skippable.extend_from_slice(&compress_frame(b"after skip").unwrap());
    let mut dec = FrameDecoder::new(skippable.as_slice());
    let mut buf = Vec::new();
    let err = FrameError::from(dec.read_to_end(&mut buf).unwrap_err());
    assert!(matches!(err, FrameError::SkippableFrame(4)));
    // Skip payload and read subsequent frame
    let mut skip_buf = [0u8; 4];
    dec.get_mut().read_exact(&mut skip_buf).unwrap();
    assert_eq!(&skip_buf, b"SKIP");
    dec.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"after skip");
}

#[test]
fn decompression_bomb_limits_enforced() {
    // 2 MiB of zeros compresses to ~9 KiB (~230x expansion)
    let zeros = vec![0u8; 2 * 1024 * 1024];

    // Frame WITHOUT content_size header (must still catch bomb mid-decode)
    let bomb_no_size = compress_frame_with_info(
        &zeros,
        FrameInfo::new()
            .with_block_size(BlockSize::Max1MB)
            .with_content_size(None),
    )
    .unwrap();
    assert!(bomb_no_size.len() < 16_384);
    assert!(matches!(
        decompress_frame_with_limit(&bomb_no_size, 50_000),
        Err(FrameError::OutputTooLarge { max: 50_000 })
    ));

    // Frame WITH content_size header (rejected before allocating blocks)
    let bomb_with_size = compress_frame(&zeros).unwrap();
    assert!(matches!(
        decompress_frame_with_limit(&bomb_with_size, 50_000),
        Err(FrameError::OutputTooLarge { max: 50_000 })
    ));

    // Exact boundary succeeds
    assert_eq!(
        decompress_frame_with_limit(&bomb_no_size, zeros.len())
            .unwrap()
            .len(),
        zeros.len()
    );
    assert!(matches!(
        decompress_frame_with_limit(&bomb_no_size, zeros.len() - 1),
        Err(FrameError::OutputTooLarge { .. })
    ));

    // Block size-prepended bomb limit
    let block_bomb = compress_prepend_size(&zeros);
    assert!(matches!(
        decompress_size_prepended_with_limit(&block_bomb, 50_000),
        Err(DecompressError::OutputTooLarge {
            expected: 2_097_152,
            max: 50_000
        })
    ));
    assert!(matches!(
        decompress_size_prepended_with_limit_and_dict(&block_bomb, 50_000, b"dict"),
        Err(DecompressError::OutputTooLarge {
            expected: 2_097_152,
            max: 50_000
        })
    ));
}

#[test]
fn extreme_whitespace_log_never_hits_expansion_bound() {
    use zenlz4::frame::{DecodeStatus, StreamDecoder};

    // 4 MiB pure spaces (asymptotic worst-case LZ4 expansion: ~253x)
    let pure_spaces = vec![b' '; 4 * 1024 * 1024];

    // 4 MiB realistic whitespace-dominated log (98% spaces + short log entries)
    let mut ws_log = Vec::with_capacity(4 * 1024 * 1024);
    let line_prefix = b"2026-12-18T00:00:00Z INFO ";
    let pad = vec![b' '; 4000];
    while ws_log.len() < 4 * 1024 * 1024 {
        let take_p = line_prefix.len().min(4 * 1024 * 1024 - ws_log.len());
        ws_log.extend_from_slice(&line_prefix[..take_p]);
        let take_pad = pad.len().min(4 * 1024 * 1024 - ws_log.len());
        ws_log.extend_from_slice(&pad[..take_pad]);
        if ws_log.len() < 4 * 1024 * 1024 {
            ws_log.push(b'\n');
        }
    }

    for payload in [&pure_spaces, &ws_log] {
        // 1. zenlz4 block size-prepended + raw block
        let cp = compress_prepend_size(payload);
        let raw = &cp[4..];
        assert!(
            raw.len() * 255 >= payload.len(),
            "LZ4 wire invariant violated: {} * 255 < {}",
            raw.len(),
            payload.len()
        );
        assert_eq!(decompress_size_prepended(&cp).unwrap(), *payload);
        assert_eq!(decompress(raw, payload.len()).unwrap(), *payload);

        // 2. C liblz4 & LZ4-HC tightest possible encoding -> zenlz4 block decode
        let mut hc_comp = Vec::new();
        lzzzz::lz4_hc::compress_to_vec(payload, &mut hc_comp, lzzzz::lz4_hc::CLEVEL_MAX).unwrap();
        assert!(
            hc_comp.len() * 255 >= payload.len(),
            "LZ4-HC invariant violated: {} * 255 < {}",
            hc_comp.len(),
            payload.len()
        );
        assert_eq!(decompress(&hc_comp, payload.len()).unwrap(), *payload);

        // 3. One-shot frame (1 GiB default cap)
        let framed = compress_frame(payload).unwrap();
        assert_eq!(decompress_frame(&framed).unwrap(), *payload);

        // 4. Sans-I/O StreamDecoder (unbounded by default, tiny 13-byte chunks)
        let mut dec = StreamDecoder::new();
        let mut streamed = Vec::with_capacity(payload.len());
        for chunk in framed.chunks(13) {
            let mut pos = 0;
            while pos < chunk.len() {
                let (consumed, status) = dec.decode(&chunk[pos..]).unwrap();
                pos += consumed;
                if status == DecodeStatus::HasOutput {
                    streamed.extend_from_slice(dec.output());
                    let n = dec.output().len();
                    dec.consume_output(n);
                }
            }
        }
        dec.finish().unwrap();
        assert_eq!(streamed, *payload);
    }
}

#[test]
fn compress_table_reuse_and_upgrade() {
    let mut table = CompressTable::small();
    let small_in = make_text_corpus(2048);
    let large_in = make_text_corpus(100_000);

    let mut out = vec![0u8; max_compressed_size(large_in.len())];

    let n1 = compress_into_with_table(&small_in, &mut out, &mut table).unwrap();
    assert_eq!(decompress(&out[..n1], small_in.len()).unwrap(), small_in);

    // Inherent CompressTable methods (try_compress / try_compress_prepend_size)
    let c_vec = table.try_compress(&small_in).unwrap();
    assert_eq!(decompress(&c_vec, small_in.len()).unwrap(), small_in);
    let cp_vec = table.try_compress_prepend_size(&small_in).unwrap();
    let mut dec_buf = vec![0u8; small_in.len()];
    let dlen = decompress_size_prepended_into(&cp_vec, &mut dec_buf).unwrap();
    assert_eq!(&dec_buf[..dlen], &small_in);

    // Upgrades transparently from Small to Large
    let n2 = table.compress_into(&large_in, &mut out).unwrap();
    assert_eq!(decompress(&out[..n2], large_in.len()).unwrap(), large_in);

    // Reuse upgraded table for another input
    let n3 = compress_into_with_table(&small_in, &mut out, &mut table).unwrap();
    assert_eq!(decompress(&out[..n3], small_in.len()).unwrap(), small_in);

    // Too-small output returns OutputTooSmall with expected & actual sizes
    let mut tiny = [0u8; 4];
    assert_eq!(
        compress_into(&small_in, &mut tiny),
        Err(CompressError::OutputTooSmall {
            expected: max_compressed_size(small_in.len()),
            actual: 4,
        })
    );
    assert_eq!(try_compress(&small_in).unwrap(), compress(&small_in));
    assert_eq!(
        try_compress_prepend_size(&small_in).unwrap(),
        compress_prepend_size(&small_in)
    );
}

#[test]
fn dict_interop_with_lz4_flex() {
    let dict = make_text_corpus(80_000); // > 64 KiB, tests last-64K slicing
    let input = make_text_corpus(12_000);

    let c_zen = compress_with_dict(&input, &dict);
    assert_eq!(
        decompress_with_dict(&c_zen, input.len(), &dict).unwrap(),
        input
    );
    assert_eq!(
        lz4_flex::block::decompress_with_dict(&c_zen, input.len(), &dict).unwrap(),
        input
    );

    let c_flex = lz4_flex::block::compress_with_dict(&input, &dict);
    assert_eq!(
        decompress_with_dict(&c_flex, input.len(), &dict).unwrap(),
        input
    );

    let cp_zen = compress_prepend_size_with_dict(&input, &dict);
    assert_eq!(
        decompress_size_prepended_with_dict(&cp_zen, &dict).unwrap(),
        input
    );

    let mut out = vec![0u8; max_compressed_size(input.len())];
    let n = compress_into_with_dict(&input, &mut out, &dict).unwrap();
    let mut dec = vec![0u8; input.len()];
    let dlen = decompress_into_with_dict(&out[..n], &mut dec, &dict).unwrap();
    assert_eq!(&dec[..dlen], &input);
}

#[test]
fn frame_encoder_edge_cases() {
    // Calling try_finish twice on an empty encoder must not write duplicate EndMarks.
    let mut enc = FrameEncoder::new(Vec::new());
    enc.write_all(b"").unwrap();
    enc.try_finish().unwrap();
    let after_first = enc.get_ref().len();
    enc.try_finish().unwrap();
    assert_eq!(enc.get_ref().len(), after_first);
    let compressed = enc.finish().unwrap();
    assert_eq!(decompress_frame(&compressed).unwrap(), b"");

    // AutoFinishEncoder finishes cleanly on drop.
    let mut out = Vec::new();
    {
        let mut auto = FrameEncoder::new(&mut out).auto_finish();
        auto.write_all(b"auto finish test payload").unwrap();
    }
    assert_eq!(decompress_frame(&out).unwrap(), b"auto finish test payload");

    // FrameDecoder::read with zero-length buffer is a no-op.
    let mut dec = FrameDecoder::new(out.as_slice());
    assert_eq!(dec.read(&mut []).unwrap(), 0);
    let mut rest = Vec::new();
    dec.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"auto finish test payload");
}

#[test]
fn corrupt_fuzz_regression_inputs_never_panic() {
    let corrupt_cases: &[&[u8]] = &[
        &[122, 1, 0, 1, 0, 10, 1, 0],
        &[
            44, 251, 49, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0, 0,
        ],
        &[
            7, 0, 0, 0, 0, 0, 0, 11, 0, 0, 7, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 1, 0, 0,
        ],
        &[0, 61, 0, 0, 0, 7, 0],
        &[8, 0, 0, 0, 4, 0, 0, 0],
        &[
            39, 0, 0, 0, 0, 0, 0, 237, 0, 0, 0, 0, 0, 0, 16, 0, 0, 4, 0, 0, 0, 39, 32, 0, 2, 0,
            162, 5, 36, 0, 0, 0, 0, 7, 0,
        ],
        &[
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 0, 0, 10,
        ],
    ];
    for &data in corrupt_cases {
        let _ = decompress_size_prepended(data);
        let _ = decompress_size_prepended_with_dict(data, data);
        let _ = decompress_frame(data);
    }
}

proptest! {
    #[test]
    fn proptest_block_and_frame_interop(data in proptest::collection::vec(any::<u8>(), 0..4096)) {
        verify_full_interop(&data);
    }

    #[test]
    fn proptest_corrupt_inputs_never_panic(data in proptest::collection::vec(any::<u8>(), 0..1024)) {
        let _ = decompress(&data, 4096);
        let _ = decompress_size_prepended_with_limit(&data, 4096);
        let _ = decompress_frame_with_limit(&data, 4096);
    }
}
