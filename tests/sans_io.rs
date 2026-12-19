#![forbid(unsafe_code)]
#![cfg(feature = "frame")]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use zenlz4::frame::{
    BlockMode, BlockSize, DecodeStatus, Error, FrameInfo, StreamDecoder, StreamEncoder,
    compress_with_info, decompress,
};

fn assert_send_sync<T: Send + Sync>() {}

fn make_mixed_payload(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut state: u32 = 0xCAFE_BABE;
    for i in 0..len {
        let block_idx = i / (64 * 1024);
        if block_idx % 2 == 0 {
            // Compressible block
            out.push(((i % 37) as u8).wrapping_add(b'0'));
        } else {
            // High-entropy (incompressible) block -> exercises UncompressedBlock path
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            out.push((state >> 24) as u8);
        }
    }
    out
}

fn stream_encode_chunked(
    input: &[u8],
    info: FrameInfo,
    in_chunk: usize,
    out_chunk: usize,
) -> Vec<u8> {
    let mut enc = StreamEncoder::with_info(info);
    let mut out = Vec::new();
    let mut scratch = vec![0u8; out_chunk.max(1)];

    for chunk in input.chunks(in_chunk.max(1)) {
        let mut pos = 0;
        while pos < chunk.len() {
            let n = enc.write(&chunk[pos..]).unwrap();
            pos += n;
            while !enc.pending().is_empty() {
                let drained = enc.drain_into(&mut scratch);
                out.extend_from_slice(&scratch[..drained]);
            }
        }
    }

    loop {
        let done = enc.finish().unwrap();
        while !enc.pending().is_empty() {
            let drained = enc.drain_into(&mut scratch);
            out.extend_from_slice(&scratch[..drained]);
        }
        if done {
            break;
        }
    }

    out
}

fn stream_decode_chunked(
    input: &[u8],
    in_chunk: usize,
    out_chunk: usize,
) -> Result<(Vec<u8>, usize), Error> {
    let mut dec = StreamDecoder::new();
    let mut out = Vec::new();
    let mut frames = 0usize;
    let mut scratch = vec![0u8; out_chunk.max(1)];

    for chunk in input.chunks(in_chunk.max(1)) {
        let mut pos = 0;
        while pos < chunk.len() {
            let (consumed, status) = dec.decode(&chunk[pos..])?;
            pos += consumed;
            match status {
                DecodeStatus::NeedInput => {}
                DecodeStatus::HasOutput => {
                    assert!(!dec.output().is_empty());
                    while !dec.output().is_empty() {
                        let n = dec.drain_output(&mut scratch);
                        out.extend_from_slice(&scratch[..n]);
                    }
                }
                DecodeStatus::FrameEnd => {
                    frames += 1;
                }
                _ => unreachable!(),
            }
        }
    }
    dec.finish()?;
    Ok((out, frames))
}

#[test]
fn types_are_send_and_sync_for_async_runtimes() {
    assert_send_sync::<StreamEncoder>();
    assert_send_sync::<StreamDecoder>();
    #[cfg(feature = "std")]
    {
        assert_send_sync::<zenlz4::frame::FrameEncoder<Vec<u8>>>();
        assert_send_sync::<zenlz4::frame::FrameDecoder<&[u8]>>();
    }
}

#[test]
fn sans_io_roundtrip_all_flag_combos_and_chunk_sizes() {
    let payload = make_mixed_payload(200_000);

    for block_mode in [BlockMode::Independent, BlockMode::Linked] {
        for block_checksums in [false, true] {
            for content_checksum in [false, true] {
                for with_size in [false, true] {
                    let info = FrameInfo::new()
                        .with_block_size(BlockSize::Max64KB)
                        .with_block_mode(block_mode)
                        .with_block_checksums(block_checksums)
                        .with_content_checksum(content_checksum)
                        .with_content_size(with_size.then_some(payload.len() as u64));

                    let reference = compress_with_info(&payload, info.clone()).unwrap();
                    let streamed = stream_encode_chunked(&payload, info, 4093, 997);
                    assert_eq!(streamed, reference);

                    // Decode with prime chunking (7 B in, 19 B out).
                    let (decoded, frames) = stream_decode_chunked(&streamed, 7, 19).unwrap();
                    assert_eq!(frames, 1);
                    assert_eq!(decoded, payload);
                }
            }
        }
    }
}

#[test]
fn sans_io_one_byte_at_a_time_and_concatenated_frames() {
    let p1 = make_mixed_payload(70_000);
    let p2 = b"second frame payload!".to_vec();
    let p3: Vec<u8> = Vec::new(); // empty frame

    let mut concat = Vec::new();
    concat.extend_from_slice(
        &compress_with_info(
            &p1,
            FrameInfo::new()
                .with_block_size(BlockSize::Max64KB)
                .with_block_checksums(true)
                .with_content_size(Some(p1.len() as u64)),
        )
        .unwrap(),
    );
    concat.extend_from_slice(&stream_encode_chunked(&p2, FrameInfo::new(), 1, 1));
    concat.extend_from_slice(&stream_encode_chunked(&p3, FrameInfo::new(), 1, 1));

    // Feed 1 byte at a time through StreamDecoder.
    let (decoded, frames) = stream_decode_chunked(&concat, 1, 64).unwrap();
    assert_eq!(frames, 3);
    let mut expected = p1;
    expected.extend_from_slice(&p2);
    assert_eq!(decoded, expected);
}

#[test]
fn sans_io_exact_next_input_len_never_overreads_trailing_bytes() {
    let payload = b"framed payload followed by non-lz4 trailer";
    let mut stream = compress_with_info(
        payload,
        FrameInfo::new()
            .with_block_checksums(true)
            .with_content_checksum(true)
            .with_content_size(Some(payload.len() as u64)),
    )
    .unwrap();
    let frame_len = stream.len();
    stream.extend_from_slice(b"TRAILING_MAGIC");

    let mut dec = StreamDecoder::new();
    let mut pos = 0usize;
    let mut out = Vec::new();
    loop {
        let need = dec.next_input_len();
        assert!(need > 0);
        assert!(
            pos + need <= frame_len,
            "next_input_len over-read past frame boundary: pos={pos}, need={need}, frame_len={frame_len}"
        );
        let (consumed, status) = dec.decode(&stream[pos..pos + need]).unwrap();
        assert_eq!(consumed, need);
        pos += consumed;
        match status {
            DecodeStatus::NeedInput => {}
            DecodeStatus::HasOutput => {
                out.extend_from_slice(dec.output());
                let n = dec.output().len();
                dec.consume_output(n);
            }
            DecodeStatus::FrameEnd => break,
            _ => unreachable!(),
        }
    }
    assert_eq!(pos, frame_len);
    assert_eq!(&stream[pos..], b"TRAILING_MAGIC");
    assert_eq!(out, payload);
}

#[test]
fn sans_io_every_truncated_prefix_returns_unexpected_eof() {
    let payload = make_mixed_payload(140_000);
    let encoded = compress_with_info(
        &payload,
        FrameInfo::new()
            .with_block_size(BlockSize::Max64KB)
            .with_block_checksums(true)
            .with_content_checksum(true)
            .with_content_size(Some(payload.len() as u64)),
    )
    .unwrap();

    // Sample all boundary regions thoroughly: header, first block start/end, middle, trailer.
    let mut cut_points: Vec<usize> = (1..40).collect();
    cut_points.extend(encoded.len().saturating_sub(40)..encoded.len());
    cut_points.push(encoded.len() / 2);

    for cut in cut_points {
        let err = stream_decode_chunked(&encoded[..cut], 13, 64).unwrap_err();
        assert!(
            matches!(err, Error::UnexpectedEof),
            "prefix len {cut}/{} returned {err:?} instead of UnexpectedEof",
            encoded.len()
        );
    }

    // Full input succeeds cleanly.
    let (decoded, frames) = stream_decode_chunked(&encoded, 13, 64).unwrap();
    assert_eq!(frames, 1);
    assert_eq!(decoded, payload);
}

#[test]
fn sans_io_limits_and_uncompressed_block_checksum_rejection() {
    // 1. Decompression bomb limit enforced on 1-byte chunks without content_size.
    let zeros = vec![0u8; 512 * 1024];
    let bomb = compress_with_info(
        &zeros,
        FrameInfo::new()
            .with_block_size(BlockSize::Max64KB)
            .with_content_size(None),
    )
    .unwrap();
    let mut dec = StreamDecoder::new().with_max_output_size(100_000);
    let mut hit_limit = false;
    for b in bomb.chunks(1) {
        match dec.decode(b) {
            Ok((_, DecodeStatus::HasOutput)) => {
                let n = dec.output().len();
                dec.consume_output(n);
            }
            Ok(_) => {}
            Err(Error::OutputTooLarge { max: 100_000 }) => {
                hit_limit = true;
                break;
            }
            Err(e) => panic!("unexpected error: {e:?}"),
        }
    }
    assert!(hit_limit);

    // 2. Corrupted block checksum on an uncompressed (incompressible) block fails
    //    before exposing corrupted output bytes.
    let mut random = Vec::with_capacity(1024);
    let mut s = 0x9E37_79B9u32;
    for _ in 0..1024 {
        s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        random.push((s >> 24) as u8);
    }
    let mut encoded = compress_with_info(
        &random,
        FrameInfo::new()
            .with_block_checksums(true)
            .with_content_checksum(false),
    )
    .unwrap();
    // Flip a byte in the block checksum (4 bytes before 4-byte EndMark).
    let n = encoded.len();
    encoded[n - 5] ^= 0x55;
    let err = stream_decode_chunked(&encoded, 11, 64).unwrap_err();
    assert!(matches!(err, Error::BlockChecksumError));

    // 3. Flush mid-stream splits into separate valid LZ4 blocks.
    let mut enc = StreamEncoder::new();
    let mut framed = Vec::new();
    enc.write(b"first part ").unwrap();
    while !enc.flush().unwrap() {
        framed.extend_from_slice(enc.pending());
        let len = enc.pending().len();
        enc.consume(len);
    }
    framed.extend_from_slice(enc.pending());
    let len = enc.pending().len();
    enc.consume(len);

    enc.write(b"second part").unwrap();
    while !enc.finish().unwrap() {
        framed.extend_from_slice(enc.pending());
        let len = enc.pending().len();
        enc.consume(len);
    }
    assert_eq!(decompress(&framed).unwrap(), b"first part second part");
}

#[cfg(feature = "enough")]
#[test]
fn sans_io_stop_cancellation() {
    use enough::{Stop, StopReason};

    struct AlwaysStop;
    impl Stop for AlwaysStop {
        fn check(&self) -> Result<(), StopReason> {
            Err(StopReason::Cancelled)
        }
    }

    let payload = make_mixed_payload(200_000);
    let mut enc = StreamEncoder::new();
    assert!(matches!(
        enc.write_with_stop(&payload, &AlwaysStop),
        Err(Error::Stopped(StopReason::Cancelled))
    ));

    let framed = compress_with_info(&payload, FrameInfo::new()).unwrap();
    let mut dec = StreamDecoder::new();
    assert!(matches!(
        dec.decode_with_stop(&framed, &AlwaysStop),
        Err(Error::Stopped(StopReason::Cancelled))
    ));
}
