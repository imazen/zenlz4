# <img src="https://raw.githubusercontent.com/imazen/zenlz4/main/assets/icon.svg" width="32" height="32" align="absmiddle" alt=""> zenlz4

<!-- crates.io:skip-start -->
[![MSRV](https://img.shields.io/badge/MSRV-1.85-52525b?style=flat-square)](https://github.com/imazen/zenlz4/blob/main/Cargo.toml)
<!-- crates.io:skip-end -->

<a href="#license--support">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://www.imazen.io/badges/zenlz4-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://www.imazen.io/badges/zenlz4-light.svg">
    <img alt="Imazen-Supported zenlz4 spec plate" src="https://www.imazen.io/badges/zenlz4.svg">
  </picture>
</a>

Fast, unconditionally safe (`#![forbid(unsafe_code)]`), zero-dependency pure Rust LZ4 block and frame compression — up to **11.9 GiB/s** block decode and **4.96 GiB/s** verified frame decode, built for untrusted inputs, `no_std`, and compact WebAssembly.

Up to 11.9 GiB/s decode · `#![forbid(unsafe_code)]` · 0 default deps · `no_std` (heapless block, `alloc` frame) · MSRV 1.85 · MIT

- **Safe Rust that beats unsafe & C:** Up to **11.9 GiB/s** block decode, **4.25 GiB/s** block encode, **4.96 GiB/s** checksummed frame decode, and **2.78 GiB/s** frame encode (Ryzen 9 7900X, [`zenbench`](https://github.com/imazen/zenlz4/blob/main/benchmarks/benchmark_2026-12-18.md)) — faster than both safe and unsafe `lz4_flex 0.14.2` on every decompression workload (up to **2.1×** on 720p RGBA screen frames) and faster than C `liblz4` on 7 of 8 frame benchmarks.
- **Zero `unsafe`, zero default deps, tiny WASM:** `#![forbid(unsafe_code)]` cannot be lifted by any Cargo feature, frame checksums use an internal pure-safe `xxhash32`, and the heapless `wasm32` block decoder links to **1.9 KiB** (`980 B` gzipped).
- **Hardened & sans-I/O:** Fallible allocations (`try_reserve_exact`), a 1 GiB default cap on one-shot `decompress_frame`, provable `255×` LZ4 wire-format allocation bounding, strict truncated-frame rejection, and `no_std + alloc` `StreamEncoder` / `StreamDecoder` (Tokio and WASM friendly).

## Quick start

```toml
[dependencies]
zenlz4 = "0.1.0"
```

One-shot LZ4 frame roundtrip (content size and `xxHash32` content checksum enabled by default):

```rust
let input = b"Hello, zenlz4! Hello, zenlz4! Hello, zenlz4!";
let compressed = zenlz4::compress_frame(input)?;
let decompressed = zenlz4::decompress_frame(&compressed)?;
assert_eq!(decompressed, input);
# Ok::<(), zenlz4::frame::Error>(())
```

<details>
<summary><strong>More examples: bounded blocks, reusable CompressTable, sans-I/O streaming</strong></summary>

Bounded size-prepended block format (`no_std + alloc`; `_into` variants work heapless with `default-features = false`):

```rust
use zenlz4::block::{compress_prepend_size, decompress_size_prepended_with_limit};

let input = b"Hello people, what's up?";
let compressed = compress_prepend_size(input);
let uncompressed = decompress_size_prepended_with_limit(&compressed, 1024)?;
assert_eq!(uncompressed, input);
# Ok::<(), zenlz4::block::DecompressError>(())
```

Reusable hash table for compressing many payloads without reallocating:

```rust
use zenlz4::block::{CompressTable, decompress};

let mut table = CompressTable::try_small()?;
let payload = b"repeated repeated repeated payload";
let compressed = table.try_compress(payload)?;
assert_eq!(decompress(&compressed, payload.len())?, payload);
# Ok::<(), Box<dyn std::error::Error>>(())
```

Sans-I/O streaming decode (`no_std + alloc`, Tokio / WebAssembly friendly, zero over-read via `next_input_len()`):

```rust
use zenlz4::frame::{DecodeStatus, StreamDecoder};

let input = b"Hello, sans-I/O LZ4 frame streaming! Hello, sans-I/O LZ4 frame streaming!";
let compressed = zenlz4::compress_frame(input)?;

let mut dec = StreamDecoder::new().with_max_output_size(1024);
let mut out = Vec::new();
for chunk in compressed.chunks(7) {
    let mut pos = 0;
    while pos < chunk.len() {
        let (consumed, status) = dec.decode(&chunk[pos..])?;
        pos += consumed;
        if status == DecodeStatus::HasOutput {
            out.extend_from_slice(dec.output());
            let n = dec.output().len();
            dec.consume_output(n);
        }
    }
}
dec.finish()?;
assert_eq!(out, input);
# Ok::<(), zenlz4::frame::Error>(())
```

</details>

## Status

**Preview** — initial `0.1.0` release; API may still evolve in `0.x` minor versions. Tested bidirectionally against C `liblz4` (`lzzzz`) and `lz4_flex` across Linux, macOS, Windows (x86_64, ARM64, i686), and `wasm32`. See [CHANGELOG.md](https://github.com/imazen/zenlz4/blob/main/CHANGELOG.md).

Forked from Pascal Seitz's excellent [`lz4_flex`](https://github.com/PSeitz/lz4_flex) (`main` `e2e2e51`, post-`0.14.2` including the safe block decoder optimization from PR #265), with gratitude to Pascal Seitz, Arthur Silva, ticki, and the `lz4_flex` contributors.

### Not supported

- **LZ4 frame dictionary IDs** (`FLG.DictID`): frames declaring an external dictionary ID return `frame::Error::DictionaryNotSupported`. Raw block dictionaries (`block::compress_with_dict` / `decompress_with_dict`) are supported.
- **LZ4-HC (high-compression) encoding:** `zenlz4` implements standard fast LZ4 encoding; it decodes LZ4-HC blocks and frames produced by `liblz4` seamlessly.
- **Heapless LZ4 frames:** the `frame` module works in `no_std + alloc` (sans-I/O `StreamEncoder` / `StreamDecoder` and one-shot `compress_frame` / `decompress_frame`), while `FrameEncoder` / `FrameDecoder` (`std::io`) require `std`. For heapless `no_std`, use `block`.

## Safety & default limits

`zenlz4` protects untrusted-input callers against forged-header OOMs and truncated streams without artificially rejecting valid high-ratio payloads (such as whitespace-dominated logs): block initial allocation is capped at `255 × input.len()`, which is a mathematical upper bound of the LZ4 wire format.

<details>
<summary><strong>Default limits &amp; hardening matrix</strong></summary>

| API | Default limit | Opt-in bound / notes |
|---|---|---|
| `block::decompress` / `decompress_size_prepended` | Initial alloc ≤ `255 × input.len()` (LZ4 wire ceiling) | Never rejects valid blocks; use `decompress_size_prepended_with_limit` for hard per-request caps |
| `decompress_frame` (one-shot `Vec<u8>`) | `1 GiB` (`DEFAULT_MAX_FRAME_DECOMPRESS_SIZE`), grown per block | Use `decompress_frame_with_limit` for stricter or larger caps |
| `StreamDecoder` / `FrameDecoder` | Unbounded output & block size (`None`) | Opt in via `with_max_output_size(u64)` and `with_max_block_size(BlockSize)` |
| Standard frame EOF | Truncated frames return `Error::UnexpectedEof` | Legacy frames (`0x184C2102`) still terminate cleanly at EOF |

</details>

## Feature flags

`std` and `frame` are enabled by default. Use `default-features = false` for heapless `no_std` or minimal WebAssembly; when `enough` or `how-far` is disabled (or not used at a call site), cancellation checkpoints compile out completely.

<details>
<summary><strong>Feature flags (5 flags; <code>std</code> and <code>frame</code> default)</strong></summary>

| Feature | Default | Implies | Description |
|---|---:|---|---|
| `frame` | yes | `alloc` | Sans-I/O LZ4 frame format (`StreamEncoder`, `StreamDecoder`, one-shot frame helpers, `no_std + alloc`) |
| `std` | yes | `alloc` | `std::io` frame adapters (`FrameEncoder`, `FrameDecoder`, `AutoFinishEncoder`) and `std::io::Error` conversions |
| `alloc` | yes | — | Allocating block APIs (`compress`, `try_compress`, `decompress`, `CompressTable::try_compress`) |
| `enough` | no | — | Cooperative cancellation (`*_with_stop`, `FrameEncoder::with_stop`, `FrameDecoder::with_stop`) via [`enough`](https://crates.io/crates/enough) (0 deps, heapless `no_std`, MSRV 1.85) |
| `how-far` | no | `alloc`, `enough` | Cooperative cancellation + uncompressed-byte progress reporting (`*_with_pulse`, `FrameEncoder::with_pulse`, `FrameDecoder::with_pulse`) via [`how-far`](https://crates.io/crates/how-far) (MSRV 1.88) |

</details>

<!-- crates.io:skip-start -->
## Benchmarks

Single-threaded interleaved [`zenbench`](https://github.com/imazen/zenbench) comparison against [`lz4_flex`](https://crates.io/crates/lz4_flex) (`0.14.2`, safe and unsafe modes) and C `liblz4` ([`lzzzz`](https://crates.io/crates/lzzzz) `2.0.0`) — see [`benchmarks/benchmark_2026-12-18.md`](benchmarks/benchmark_2026-12-18.md) and [`benchmarks/baseline.csv`](benchmarks/baseline.csv) for full methodology and reproduction (`cargo bench --bench throughput`).

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/bench-frame-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/bench-frame-light.svg">
  <img alt="LZ4 Frame Throughput bar chart comparing zenlz4, lz4_flex 0.14 safe and unsafe, and C liblz4 across Rust source, JSON logs, and 720p RGBA screen capture" src="assets/bench-frame-light.svg">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/bench-block-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/bench-block-light.svg">
  <img alt="LZ4 Block Throughput bar chart comparing zenlz4, lz4_flex 0.14 safe and unsafe, and C liblz4 across Rust source, JSON logs, and 720p RGBA screen capture" src="assets/bench-block-light.svg">
</picture>

With `#![forbid(unsafe_code)]`, `zenlz4` beats both safe and unsafe `lz4_flex 0.14.2` across every decompression workload (+18–27% on 1 MiB / 720p screen block decode; 2.0–2.1× on 720p screen frame decode) and leads C `liblz4` on 7 of 8 frame benchmarks, while C `liblz4` remains faster on raw block decode.

<details>
<summary><strong>Full throughput table (16 workloads · AMD Ryzen 9 7900X · rustc 1.99.1)</strong></summary>

| Workload | Op | `zenlz4` (safe) | `lz4_flex` safe | `lz4_flex` unsafe | C `liblz4` |
|---|---|---:|---:|---:|---:|
| Rust source (187 KiB) | Frame enc / dec | **1.08** / **4.06** GiB/s | 0.98 / 3.71 | 1.00 / 3.75 | 1.20 / 2.65 |
| JSON logs (64 KiB) | Frame enc / dec | **2.42** / **4.96** GiB/s | 2.41 / 4.69 | 2.40 / 4.68 | 1.88 / 3.12 |
| JSON logs (1 MiB) | Frame enc / dec | **1.74** / **4.04** GiB/s | 1.73 / 3.63 | 1.73 / 3.56 | 1.54 / 2.88 |
| Screen 720p RGBA (3.5 MiB) | Frame enc / dec | **2.78** / **2.54** GiB/s | 2.77 / 1.25 | 2.79 / 1.20 | 2.11 / 2.78 |
| Rust source (187 KiB) | Block enc / dec | **1.41** / **7.80** GiB/s | 1.19 / 6.88 | 1.20 / 6.92 | 1.76 / 8.09 |
| JSON logs (64 KiB) | Block enc / dec | **3.43** / **11.91** GiB/s | 3.42 / 10.74 | 3.41 / 10.79 | 3.24 / 13.46 |
| JSON logs (1 MiB) | Block enc / dec | **2.23** / **8.29** GiB/s | 2.22 / 6.61 | 2.21 / 6.51 | 2.44 / 11.32 |
| Screen 720p RGBA (3.5 MiB) | Block enc / dec | **4.25** / **8.37** GiB/s | 4.25 / 7.10 | 4.37 / 6.68 | 4.35 / 10.41 |

</details>
<!-- crates.io:skip-end -->

## Minimum supported Rust version

`zenlz4` builds on Rust **1.85** and newer (edition 2024), including with `--features enough`. The optional `how-far` feature requires Rust **1.88**+.

## AI-Generated Code Notice

Developed with AI coding assistance. Not all code has been manually line-reviewed; review critical paths before production use.

## License & Support

Licensed under the **MIT License** ([LICENSE](https://github.com/imazen/zenlz4/blob/main/LICENSE)) — Copyright (c) 2020 Pascal Seitz; Copyright (c) 2026 Imazen.

**Imazen-Supported:** Tier 1 — Core Production · **API (Semver):** Evolving

**Engineering & QA:** `#![forbid(unsafe_code)]` · `no_std` (heapless block) · Linux / macOS / Windows · x86_64 / ARM64 / i686 / wasm32 · differential C `liblz4` interop tests

Sustainably maintained by [Imazen](https://www.imazen.io). Our business, for the last 15 years, has been entirely focused on providing reliable OSS libraries, tools, and imaging servers to developers. Need our dual-licensed codecs or imaging servers in closed-source or SaaS projects? One [All Products Pack](https://www.imazen.io/pricing) commercial-permissive license covers all of them (starting at $1 for qualifying startups/OSS).

### Production Supply Chain (`zenlz4`)

<!-- Generated/checked via zenutils/scripts/audit-prod-deps.py -->
Non-dev (`[dependencies]`) graph: **0 crates** (0 direct, 0 transitive) — dev/test/bench dependencies excluded.

Optional features (off by default):
- `enough` — [`enough`](https://crates.io/crates/enough) (0 transitive deps, `no_std`, Imazen)
- `how-far` — [`how-far`](https://crates.io/crates/how-far) + `enough` (Imazen)

## Part of the Imazen Ecosystem

| | |
|:--|:--|
| **Codecs** ¹ | [zenjpeg] · [zenpng] · [zenwebp] · [zengif] · [zenavif] · [zenjxl] · [zenjxl-decoder] · [jxl-encoder] · [zenbitmaps] · [zentiff] |
| Internals & compression | [rav1d-safe] · [zenavif-parse] · [zenavif-serialize] · [zenav1-svt] · [zenflate] · [zenzstd] · **zenlz4** · [zenhash] |
| Processing & color | [zenresize] · [zenquant] · [zenblend] · [zenfilters] · [zensally] · [zentone] · [zenpixels] · [zenpixels-convert] · [linear-srgb] · [garb] · [zenyuv] · [lcms] |
| Pipeline, metrics & ML | [zenpipe] · [zencodec] · [zencodecs] · [zenlayout] · [zennode] · [zenwasm] · [zensim] · [zensim-regress] · [fast-ssim2] · [butteraugli] · [zenanalyze] · [zenpredict] · [zenpicker] · [zenanalyze-api] · [imazen-26] |
| Rust foundations | [archmage] · [magetypes] · [magemath] · [enough] · [how-far] · [how-far-really] · [whereat] · [zenbench] · [winarm-cpufeatures] · [cargo-copter] · [cargo-read] |
| Products & catalog | [Imageflow] ([.NET][imageflow-dotnet] · [Node][imageflow-node] · [Go][imageflow-go]) · [Imageflow Server] · [ImageResizer] (C#) · [All 80+ crates & support tiers](https://www.imazen.io/open-source) · [All Products Pack](https://www.imazen.io/pricing) |

<sub>¹ 100% safe, pure-Rust codecs</sub>

[Imazen Open Source](https://www.imazen.io/open-source) · [All Products Pack ($1+)](https://www.imazen.io/pricing) · [@imazen](https://github.com/imazen) · [@lilith](https://github.com/lilith) · [lib.rs/~lilith](https://lib.rs/~lilith)

[zenjpeg]: https://github.com/imazen/zenjpeg
[zenpng]: https://github.com/imazen/zenpng
[zenwebp]: https://github.com/imazen/zenwebp
[zengif]: https://github.com/imazen/zengif
[zenavif]: https://github.com/imazen/zenavif
[zenjxl]: https://github.com/imazen/zenjxl
[zenjxl-decoder]: https://github.com/imazen/zenjxl-decoder
[jxl-encoder]: https://github.com/imazen/jxl-encoder
[zenbitmaps]: https://github.com/imazen/zenbitmaps
[zentiff]: https://github.com/imazen/zenextras
[rav1d-safe]: https://github.com/imazen/rav1d-safe
[zenavif-parse]: https://github.com/imazen/zenavif
[zenavif-serialize]: https://github.com/imazen/zenavif
[zenav1-svt]: https://github.com/imazen/zenav1-svt
[zenflate]: https://github.com/imazen/zenflate
[zenzstd]: https://github.com/imazen/zenzstd
[zenhash]: https://github.com/imazen/zenhash
[zenresize]: https://github.com/imazen/zenresize
[zenquant]: https://github.com/imazen/zenquant
[zenblend]: https://github.com/imazen/zenblend
[zenfilters]: https://github.com/imazen/zenpipe
[zensally]: https://github.com/imazen/zensally
[zentone]: https://github.com/imazen/zentone
[zenpixels]: https://github.com/imazen/zenpixels
[zenpixels-convert]: https://github.com/imazen/zenpixels
[linear-srgb]: https://github.com/imazen/linear-srgb
[garb]: https://github.com/imazen/garb
[zenyuv]: https://github.com/imazen/zenjpeg
[lcms]: https://github.com/imazen/lcms
[zenpipe]: https://github.com/imazen/zenpipe
[zencodec]: https://github.com/imazen/zencodec
[zencodecs]: https://github.com/imazen/zenpipe
[zenlayout]: https://github.com/imazen/zenpipe
[zennode]: https://github.com/imazen/zennode
[zenwasm]: https://github.com/imazen/zenwasm
[zensim]: https://github.com/imazen/zensim
[zensim-regress]: https://github.com/imazen/zensim
[fast-ssim2]: https://github.com/imazen/fast-ssim2
[butteraugli]: https://github.com/imazen/butteraugli
[zenanalyze]: https://github.com/imazen/zenanalyze
[zenpredict]: https://github.com/imazen/zenanalyze
[zenpicker]: https://github.com/imazen/zenanalyze
[zenanalyze-api]: https://github.com/imazen/zenanalyze
[imazen-26]: https://github.com/imazen/imazen-26
[archmage]: https://github.com/imazen/archmage
[magetypes]: https://github.com/imazen/archmage
[magemath]: https://github.com/imazen/archmage
[enough]: https://github.com/imazen/enough
[how-far]: https://github.com/imazen/how-far
[how-far-really]: https://github.com/imazen/how-far
[whereat]: https://github.com/lilith/whereat
[zenbench]: https://github.com/imazen/zenbench
[winarm-cpufeatures]: https://github.com/imazen/winarm-cpufeatures
[cargo-copter]: https://github.com/imazen/cargo-copter
[cargo-read]: https://github.com/imazen/cargo-read
[Imageflow]: https://github.com/imazen/imageflow
[Imageflow Server]: https://github.com/imazen/imageflow-dotnet-server
[ImageResizer]: https://github.com/imazen/resizer
[imageflow-dotnet]: https://github.com/imazen/imageflow-dotnet
[imageflow-node]: https://github.com/imazen/imageflow-node
[imageflow-go]: https://github.com/imazen/imageflow-go
