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
        "src/frame/encoder.rs",
        "src/frame/decoder.rs",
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

fn make_screen_rgba(width: usize, height: usize) -> Vec<u8> {
    // Realistic 1280x720 RGBA desktop/UI screen capture (~3.5 MiB):
    // - Title bar with subtle gradient + window buttons
    // - Solid dark sidebar + divider
    // - Anti-aliased monospace text/code rows with syntax colors
    // - Embedded 320x180 high-entropy photographic thumbnail
    let mut buf = vec![0u8; width * height * 4];
    let mut rng = 0x517C_C1B7_2722_0A95u64;
    let mut next_u8 = || -> u8 {
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (rng >> 56) as u8
    };

    for y in 0..height {
        for x in 0..width {
            let idx = (y * width + x) * 4;
            let px: [u8; 4] = if y < 40 {
                // Title bar subtle gradient + 3 circular-ish buttons
                let g = 34u8.saturating_add((x * 16 / width) as u8);
                if (12..28).contains(&y) && (16..28).contains(&x) {
                    [235, 87, 87, 255]
                } else if (12..28).contains(&y) && (36..48).contains(&x) {
                    [242, 201, 76, 255]
                } else if (12..28).contains(&y) && (56..68).contains(&x) {
                    [39, 174, 96, 255]
                } else {
                    [g, g + 2, g + 6, 255]
                }
            } else if x < 240 {
                // Sidebar with subtle item highlight bands
                if x == 239 {
                    [52, 56, 66, 255]
                } else if (y / 32) % 6 == 1 && (12..228).contains(&x) {
                    [44, 52, 68, 255]
                } else if (11..=21).contains(&(y % 32))
                    && (28..160).contains(&x)
                    && ((x / 7 + y / 3) % 3 != 0)
                {
                    // Simulated sidebar text glyphs with AA fringe
                    let edge = ((x % 7) == 0 || (y % 32) == 11) as u8;
                    let v = 195 - edge * 70;
                    [v, v + 5, v + 12, 255]
                } else {
                    [26, 29, 36, 255]
                }
            } else if (80..260).contains(&y) && (920..1240).contains(&x) {
                // Embedded 320x180 photographic image preview (smooth color + realistic sensor grain)
                let lx = (x - 920) as u32;
                let ly = (y - 80) as u32;
                let n = next_u8() & 15;
                let r = ((lx * 200 / 320) as u8).saturating_add(30).wrapping_add(n);
                let g = ((ly * 180 / 180) as u8)
                    .saturating_add(40)
                    .wrapping_add(next_u8() & 15);
                let b = (((lx ^ ly) & 127) as u8)
                    .saturating_add(60)
                    .wrapping_add(next_u8() & 15);
                [r, g, b, 255]
            } else {
                // Editor canvas with anti-aliased syntax-highlighted code lines
                let row = (y - 40) / 18;
                let gy = (y - 40) % 18;
                let col = (x - 240) / 8;
                let gx = (x - 240) % 8;
                let line_len = 20 + ((row.wrapping_mul(37) ^ (row << 3)) % 68);
                let indent = (row % 5) * 2;
                if (3..=14).contains(&gy) && col >= indent && col < indent + line_len {
                    // Deterministic pseudo-glyph bitmap
                    let h = row
                        .wrapping_mul(2654435761)
                        .wrapping_add(col.wrapping_mul(2246822519));
                    let on = ((h >> ((gy + gx) & 31)) & 3) != 0 && gx < 6 && (col % 9 != 0);
                    if on {
                        let alpha = if gx == 0 || gx == 5 || gy == 3 || gy == 14 {
                            140u16
                        } else {
                            255u16
                        };
                        let fg: [u16; 3] = match (row + col / 10) % 4 {
                            0 => [212, 218, 228], // identifier
                            1 => [110, 212, 178], // keyword/teal
                            2 => [238, 178, 108], // string/amber
                            _ => [146, 176, 245], // type/blue
                        };
                        let bg = [18u16, 20, 25];
                        [
                            ((fg[0] * alpha + bg[0] * (255 - alpha)) / 255) as u8,
                            ((fg[1] * alpha + bg[1] * (255 - alpha)) / 255) as u8,
                            ((fg[2] * alpha + bg[2] * (255 - alpha)) / 255) as u8,
                            255,
                        ]
                    } else {
                        [18, 20, 25, 255]
                    }
                } else {
                    [18, 20, 25, 255]
                }
            };
            buf[idx..idx + 4].copy_from_slice(&px);
        }
    }
    buf
}

fn throughput_benchmarks(suite: &mut Suite) {
    let source = load_source_corpus();
    let json_64k = make_json_corpus(64 * 1024);
    let json_1m = make_json_corpus(1024 * 1024);
    let screen_720p = make_screen_rgba(1280, 720);

    for (name, data) in [
        ("source", source),
        ("json_64k", json_64k),
        ("json_1m", json_1m),
        ("screen_720p", screen_720p),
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
                        .content_size(len)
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
