//! Interleaved paired throughput benchmark: `zenlz4` vs `lz4_flex 0.14.2` (safe)
//! vs C `liblz4` (`lzzzz 2.0.0`).
//!
//! Run: `cargo bench --bench throughput`

use std::io::{Read as _, Write as _};
use zenbench::prelude::*;

fn load_source_corpus() -> Vec<u8> {
    let mut out = Vec::with_capacity(128 * 1024);
    for p in [
        "src/lib.rs",
        "src/xxhash32.rs",
        "src/fastcpy.rs",
        "src/sink.rs",
        "src/block/mod.rs",
        "src/block/hashtable.rs",
        "src/block/compress.rs",
        "src/block/decompress.rs",
        "src/frame/mod.rs",
        "src/frame/header.rs",
        "src/frame/compress.rs",
        "src/frame/decompress.rs",
    ] {
        let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("failed to read {p}: {e}"));
        out.extend_from_slice(&bytes);
    }
    out
}

fn make_json_corpus(target_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(target_len + 128);
    let mut i = 0u32;
    while out.len() < target_len {
        let rec = format!(
            "{{\"id\":{i},\"service\":\"zenlz4-proxy\",\"region\":\"us-west-{}\",\"status\":200,\"latency_us\":{},\"bytes\":{},\"ok\":true}}\n",
            i % 4,
            120 + (i.wrapping_mul(37) % 900),
            512 + (i.wrapping_mul(113) % 4096),
        );
        out.extend_from_slice(rec.as_bytes());
        i += 1;
    }
    out.truncate(target_len);
    out
}

fn throughput_benchmarks(suite: &mut Suite) {
    let source = load_source_corpus();
    let json_64k = make_json_corpus(64 * 1024);
    let json_1m = make_json_corpus(1024 * 1024);

    for (name, data) in [
        ("source", source),
        ("json_64k", json_64k),
        ("json_1m", json_1m),
    ] {
        let len = data.len();

        // Block compression (preallocated output buffer)
        suite.group(format!("block_compress_{name}"), |g| {
            g.throughput(Throughput::Bytes(len as u64));

            {
                let data = data.clone();
                g.bench("zenlz4", move |b| {
                    let mut table = zenlz4::block::CompressTable::large();
                    let mut out = vec![0u8; zenlz4::block::max_compressed_size(len)];
                    b.iter(|| {
                        let n =
                            zenlz4::block::compress_into_with_table(&data, &mut out, &mut table)
                                .unwrap();
                        black_box(n)
                    })
                });
            }
            {
                let data = data.clone();
                g.bench("lz4_flex_0.14_safe", move |b| {
                    let mut table = lz4_flex::block::CompressTable::large();
                    let mut out = vec![0u8; lz4_flex::block::get_maximum_output_size(len)];
                    b.iter(|| {
                        let n =
                            lz4_flex::block::compress_into_with_table(&data, &mut out, &mut table)
                                .unwrap();
                        black_box(n)
                    })
                });
            }
            {
                let data = data.clone();
                g.bench("liblz4_c", move |b| {
                    let mut out = vec![0u8; lzzzz::lz4::max_compressed_size(len)];
                    b.iter(|| {
                        let n =
                            lzzzz::lz4::compress(&data, &mut out, lzzzz::lz4::ACC_LEVEL_DEFAULT)
                                .unwrap();
                        black_box(n)
                    })
                });
            }
        });

        // Block decompression (all decode the exact same zenlz4-compressed block)
        let compressed_block = zenlz4::block::compress(&data);
        suite.group(format!("block_decompress_{name}"), |g| {
            g.throughput(Throughput::Bytes(len as u64));

            {
                let comp = compressed_block.clone();
                g.bench("zenlz4", move |b| {
                    let mut out = vec![0u8; len];
                    b.iter(|| {
                        let n = zenlz4::block::decompress_into(&comp, &mut out).unwrap();
                        black_box(n)
                    })
                });
            }
            {
                let comp = compressed_block.clone();
                g.bench("lz4_flex_0.14_safe", move |b| {
                    let mut out = vec![0u8; len];
                    b.iter(|| {
                        let n = lz4_flex::block::decompress_into(&comp, &mut out).unwrap();
                        black_box(n)
                    })
                });
            }
            {
                let comp = compressed_block.clone();
                g.bench("liblz4_c", move |b| {
                    let mut out = vec![0u8; len];
                    b.iter(|| {
                        let n = lzzzz::lz4::decompress(&comp, &mut out).unwrap();
                        black_box(n)
                    })
                });
            }
        });

        // Frame compression (with content checksum enabled on all three for apples-to-apples)
        suite.group(format!("frame_compress_{name}"), |g| {
            g.throughput(Throughput::Bytes(len as u64));

            {
                let data = data.clone();
                g.bench("zenlz4", move |b| {
                    b.iter(|| {
                        let out = zenlz4::compress_frame(&data).unwrap();
                        black_box(out.len())
                    })
                });
            }
            {
                let data = data.clone();
                g.bench("lz4_flex_0.14_safe", move |b| {
                    b.iter(|| {
                        let info = lz4_flex::frame::FrameInfo::new()
                            .content_checksum(true)
                            .content_size(Some(len as u64));
                        let mut enc =
                            lz4_flex::frame::FrameEncoder::with_frame_info(info, Vec::new());
                        enc.write_all(&data).unwrap();
                        let out = enc.finish().unwrap();
                        black_box(out.len())
                    })
                });
            }
            {
                let data = data.clone();
                g.bench("liblz4_c", move |b| {
                    let pref = lzzzz::lz4f::PreferencesBuilder::new()
                        .content_checksum(lzzzz::lz4f::ContentChecksum::Enabled)
                        .build();
                    b.iter(|| {
                        let mut out = Vec::new();
                        lzzzz::lz4f::compress_to_vec(&data, &mut out, &pref).unwrap();
                        black_box(out.len())
                    })
                });
            }
        });

        // Frame decompression (all decode the exact same zenlz4-compressed frame)
        let compressed_frame = zenlz4::compress_frame(&data).unwrap();
        suite.group(format!("frame_decompress_{name}"), |g| {
            g.throughput(Throughput::Bytes(len as u64));

            {
                let comp = compressed_frame.clone();
                g.bench("zenlz4", move |b| {
                    b.iter(|| {
                        let out = zenlz4::decompress_frame(&comp).unwrap();
                        black_box(out.len())
                    })
                });
            }
            {
                let comp = compressed_frame.clone();
                g.bench("lz4_flex_0.14_safe", move |b| {
                    b.iter(|| {
                        let mut dec = lz4_flex::frame::FrameDecoder::new(comp.as_slice());
                        let mut out = Vec::new();
                        dec.read_to_end(&mut out).unwrap();
                        black_box(out.len())
                    })
                });
            }
            {
                let comp = compressed_frame.clone();
                g.bench("liblz4_c", move |b| {
                    b.iter(|| {
                        let mut out = Vec::new();
                        lzzzz::lz4f::decompress_to_vec(&comp, &mut out).unwrap();
                        black_box(out.len())
                    })
                });
            }
        });
    }
}

zenbench::main!(throughput_benchmarks);
