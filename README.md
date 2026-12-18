# zenlz

<!-- crates.io:skip-start -->
[![MSRV](https://img.shields.io/badge/MSRV-1.85-52525b?style=flat-square)](https://github.com/imazen/zenlz/blob/main/Cargo.toml)
[![license](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](https://github.com/imazen/zenlz/blob/main/LICENSE)
<!-- crates.io:skip-end -->

Unconditionally safe (`#![forbid(unsafe_code)]`), zero-dependency pure Rust LZ4 block and frame compression and decompression.

`no_std` (heapless) · `#![forbid(unsafe_code)]` · 0 production dependencies · MSRV 1.85 · MIT

## Quick start

```toml
[dependencies]
zenlz = "0.1.0"
```

One-shot LZ4 frame roundtrip (content size and xxHash32 checksum enabled by default):

```rust
let input = b"Hello, zenlz! Hello, zenlz! Hello, zenlz!";
let compressed = zenlz::compress_frame(input)?;
let decompressed = zenlz::decompress_frame(&compressed)?;
assert_eq!(decompressed, input);
# Ok::<(), zenlz::frame::Error>(())
```

Bounded block format (works in `no_std + alloc`; `_into` variants work heapless with `default-features = false`):

```rust
use zenlz::block::{compress_prepend_size, decompress_size_prepended_with_limit};

let input = b"Hello people, what's up?";
let compressed = compress_prepend_size(input);
let uncompressed = decompress_size_prepended_with_limit(&compressed, 1024)?;
assert_eq!(uncompressed, input);
# Ok::<(), zenlz::block::DecompressError>(())
```

## Status

**Preview** — fork prepared for Imazen's production supply chain; not yet published on crates.io. See [CHANGELOG.md](https://github.com/imazen/zenlz/blob/main/CHANGELOG.md).

### Not supported

- **LZ4 frame dictionary IDs** (`FLG.DictID`): frames referencing an external dictionary ID return `frame::Error::DictionaryNotSupported`. Raw block dictionaries (`block::compress_with_dict` / `decompress_with_dict`) are supported.
- **LZ4-HC (high-compression) encoding**: `zenlz` implements standard fast LZ4 encoding; it decodes LZ4-HC blocks and frames produced by `liblz4` seamlessly.
- **`no_std` frame streaming**: the `frame` module implements `std::io::{Read, BufRead, Write}` and requires `std`. The `block` module supports `no_std` both with and without `alloc`.

## Origin and design goals

`zenlz` is forked from Pascal Seitz's excellent [`lz4_flex`](https://github.com/PSeitz/lz4_flex) (`main` `e2e2e51`, post-`0.14.2` including the safe block decoder optimization from PR #265), with full credit to Pascal Seitz, Arthur Silva, ticki, and the `lz4_flex` contributors.

We maintain `zenlz` for Imazen's image-proxy and codec supply chain because our production requirements call for:

- **Unconditional `#![forbid(unsafe_code)]`**: no Cargo feature flag can re-enable `unsafe` in the crate or in any production dependency.
- **Zero production dependencies**: LZ4 frame checksums use an internal pure-safe `xxhash32` implementation rather than pulling in an external hashing crate with `unsafe` blocks, giving zero transitive `unsafe` and sub-second cold builds.
- **Untrusted-input hardening**:
  - Fallible allocations (`try_reserve_exact`) across block and frame APIs so OOM returns an error instead of aborting.
  - Block decompression caps initial allocation to the mathematical LZ4 expansion bound (`255 × compressed_len`) so forged 4-byte size headers on tiny inputs cannot trigger gigabyte allocations.
  - Explicit limits via `block::decompress_size_prepended_with_limit`, `decompress_frame_with_limit` (1 GiB default in `decompress_frame`), `FrameDecoder::with_max_output_size`, and `FrameDecoder::with_max_block_size`.
  - Strict frame truncation checks (standard frames truncated before `EndMark` return `UnexpectedEof` instead of silent EOF), multi-byte UTF-8 across block boundaries in `read_to_string`, and exact `LZ4_compressBound` compatibility (`n + n / 255 + 16`).
- **Full LZ4 interoperability**: continuously verified in both directions against C `liblz4` (`lzzzz`) and `lz4_flex` across block, dictionary, standard frame (all block sizes, independent/linked modes, block & content checksums, concatenated frames), and legacy frame formats.

## Feature flags

| Feature | Default | Implies | Description |
|---|---:|---|---|
| `frame` | yes | `std` | LZ4 frame format (`FrameEncoder`, `FrameDecoder`, one-shot frame helpers) |
| `std` | yes | `alloc` | Standard library support (`std::io`, `std::error::Error`) |
| `alloc` | yes | — | Allocating block APIs (`compress`, `decompress`, `try_compress*`) |

For heapless `no_std` (e.g. embedded or minimal WebAssembly), set `default-features = false` and use `block::compress_into`, `block::compress_into_with_table`, and `block::decompress_into`.

### Production Supply Chain

`zenlz` has **zero** production (`[dependencies]`) crates across all feature combinations (`cargo tree -e normal` contains only `zenlz`). All third-party crates (`lzzzz`, `lz4_flex`, `twox-hash`, `proptest`, `zenbench`) are strictly `[dev-dependencies]` used for differential oracle testing and benchmarking.

## License

Licensed under the [MIT License](https://github.com/imazen/zenlz/blob/main/LICENSE) (Copyright (c) 2020 Pascal Seitz; Copyright (c) 2026 Imazen).

## AI-Generated Code Notice

Fork adaptations, hardening, internal pure-safe xxHash32, and test suites were developed with AI coding assistance. Not all code has been manually line-reviewed; review critical paths before production use.

## Image tech I maintain

| | |
|:--|:--|
| **Codecs** ¹ | [zenjpeg] · [zenpng] · [zenwebp] · [zengif] · [zenavif] · [zenjxl] · [zenjxl-decoder] · [jxl-encoder] · [zenbitmaps] · [heic] · [zentiff] · [zenpdf] · [zensvg] · [zenjp2] · [zenraw] · [ultrahdr] · [zenjpegai] |
| Codec internals | [zenrav1e] · [rav1d-safe] · [zenravif] · [zenavif-parse] · [zenavif-serialize] · [zenav1-svt] · [zenav1-aom] · [jxl-gpu] |
| Compression | [zenflate] · [zenzop] · [zenzstd] · [zenhash] |
| Processing | [zenresize] · [zenquant] · [zenblend] · [zenfilters] · [zensally] · [zentone] · [zensr] |
| Pixels & color | [zenpixels] · [zenpixels-convert] · [linear-srgb] · [garb] · [zenyuv] |
| Pipeline & framework | [zenpipe] · [zencodec] · [zencodecs] · [zenlayout] · [zennode] · [zenwasm] · [zentract] |
| Psychovisual metrics | [zensim] · [fast-ssim2] · [butteraugli] · [zenmetrics] · [resamplescope-rs] · [squintly] · [codec-eval] |
| Pickers & ML | [zenanalyze] · [zenpredict] · [zenpicker] · [zenanalyze-api] |
| Test corpora | [codec-corpus] · [imazen-26] · [all-the-images] · [zentrain-corpus] |
| Products | [Imageflow] image engine ([.NET][imageflow-dotnet] · [Node][imageflow-node] · [Go][imageflow-go]) · [Imageflow Server] · [ImageResizer] (C#) |

<sub>¹ pure-Rust, `#![forbid(unsafe_code)]` codecs, as of 2026</sub>

### General Rust awesomeness

[zenbench] · [archmage] · [magetypes] · [enough] · [whereat] · [cargo-copter] · [zenutils] · [errat] · [how-far] · [cargo-superwork] · [cargo-read] · [crate-mcp] · [winarm-cpufeatures] · [multiversed] · [org-watch] · [efficient-ui]

[Open source](https://www.imazen.io/open-source) · [@imazen](https://github.com/imazen) · [@lilith](https://github.com/lilith) · [lib.rs/~lilith](https://lib.rs/~lilith)

[zenjpeg]: https://github.com/imazen/zenjpeg
[zenpng]: https://github.com/imazen/zenpng
[zenwebp]: https://github.com/imazen/zenwebp
[zengif]: https://github.com/imazen/zengif
[zenavif]: https://github.com/imazen/zenavif
[zenjxl]: https://github.com/imazen/zenjxl
[zenjxl-decoder]: https://github.com/imazen/zenjxl-decoder
[jxl-encoder]: https://github.com/imazen/jxl-encoder
[zenbitmaps]: https://github.com/imazen/zenbitmaps
[heic]: https://github.com/imazen/heic
[zentiff]: https://github.com/imazen/zenextras
[zenpdf]: https://github.com/imazen/zenextras
[zensvg]: https://github.com/imazen/zenextras
[zenjp2]: https://github.com/imazen/zenextras
[zenraw]: https://github.com/imazen/zenraw
[ultrahdr]: https://github.com/imazen/ultrahdr
[zenjpegai]: https://github.com/imazen/zenjpegai
[zenrav1e]: https://github.com/imazen/zenrav1e
[rav1d-safe]: https://github.com/imazen/rav1d-safe
[zenravif]: https://github.com/imazen/cavif-rs
[zenavif-parse]: https://github.com/imazen/zenavif
[zenavif-serialize]: https://github.com/imazen/zenavif
[zenav1-svt]: https://github.com/imazen/zenav1-svt
[zenav1-aom]: https://github.com/imazen/zenav1-aom
[jxl-gpu]: https://github.com/imazen/jxl-gpu
[zenflate]: https://github.com/imazen/zenflate
[zenzop]: https://github.com/imazen/zenzop
[zenzstd]: https://github.com/imazen/zenzstd
[zenhash]: https://github.com/imazen/zenhash
[zenresize]: https://github.com/imazen/zenresize
[zenquant]: https://github.com/imazen/zenquant
[zenblend]: https://github.com/imazen/zenblend
[zenfilters]: https://github.com/imazen/zenpipe
[zensally]: https://github.com/imazen/zensally
[zentone]: https://github.com/imazen/zentone
[zensr]: https://github.com/imazen/zensr
[zenpixels]: https://github.com/imazen/zenpixels
[zenpixels-convert]: https://github.com/imazen/zenpixels
[linear-srgb]: https://github.com/imazen/linear-srgb
[garb]: https://github.com/imazen/garb
[zenyuv]: https://github.com/imazen/zenjpeg
[zenpipe]: https://github.com/imazen/zenpipe
[zencodec]: https://github.com/imazen/zencodec
[zencodecs]: https://github.com/imazen/zenpipe
[zenlayout]: https://github.com/imazen/zenpipe
[zennode]: https://github.com/imazen/zennode
[zenwasm]: https://github.com/imazen/zenwasm
[zentract]: https://github.com/imazen/zentract
[zensim]: https://github.com/imazen/zensim
[fast-ssim2]: https://github.com/imazen/fast-ssim2
[butteraugli]: https://github.com/imazen/butteraugli
[zenmetrics]: https://github.com/imazen/zenmetrics
[resamplescope-rs]: https://github.com/imazen/resamplescope-rs
[squintly]: https://github.com/imazen/squintly
[codec-eval]: https://github.com/imazen/codec-eval
[zenanalyze]: https://github.com/imazen/zenanalyze
[zenpredict]: https://github.com/imazen/zenanalyze
[zenpicker]: https://github.com/imazen/zenanalyze
[zenanalyze-api]: https://github.com/imazen/zenanalyze
[codec-corpus]: https://github.com/imazen/codec-corpus
[imazen-26]: https://github.com/imazen/imazen-26
[all-the-images]: https://github.com/imazen/all-the-images
[zentrain-corpus]: https://github.com/imazen/zentrain-corpus
[zenbench]: https://github.com/imazen/zenbench
[archmage]: https://github.com/imazen/archmage
[magetypes]: https://github.com/imazen/archmage
[enough]: https://github.com/imazen/enough
[whereat]: https://github.com/lilith/whereat
[cargo-copter]: https://github.com/imazen/cargo-copter
[zenutils]: https://github.com/imazen/zenutils
[errat]: https://github.com/imazen/errat
[how-far]: https://github.com/imazen/how-far
[cargo-superwork]: https://github.com/imazen/cargo-superwork
[cargo-read]: https://github.com/imazen/cargo-read
[crate-mcp]: https://github.com/imazen/crate-mcp
[winarm-cpufeatures]: https://github.com/imazen/winarm-cpufeatures
[multiversed]: https://github.com/imazen/multiversed
[org-watch]: https://github.com/imazen/org-watch
[efficient-ui]: https://github.com/imazen/efficient-ui
[Imageflow]: https://github.com/imazen/imageflow
[Imageflow Server]: https://github.com/imazen/imageflow-dotnet-server
[ImageResizer]: https://github.com/imazen/resizer
[imageflow-dotnet]: https://github.com/imazen/imageflow-dotnet
[imageflow-node]: https://github.com/imazen/imageflow-node
[imageflow-go]: https://github.com/imazen/imageflow-go
