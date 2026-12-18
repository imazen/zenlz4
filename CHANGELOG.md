# Changelog

All notable changes to `zenlz` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### QUEUED BREAKING CHANGES

*(none)*

### Added
- Initial fork of [`PSeitz/lz4_flex`](https://github.com/PSeitz/lz4_flex) (`main` `e2e2e51`, post-`0.14.2` + safe decoder optimization PR #265) as `zenlz` `0.1.0`, targeting Rust edition 2024 and MSRV 1.85.
- Unconditional `#![forbid(unsafe_code)]` across the entire crate and tests, removing all unsafe encoder/sink paths and feature toggles.
- Internal pure-safe, zero-dependency `xxhash32` implementation for LZ4 frame header, block, and content checksums (removing `twox-hash` so `zenlz` has zero production dependencies and zero transitive `unsafe`).
- One-shot LZ4 frame helpers (`compress_frame`, `compress_frame_with_info`, `decompress_frame`, `decompress_frame_with_limit`) with a 1 GiB default decompression cap and concatenated-frame support.
- Bounded block decompression helpers (`block::decompress_size_prepended_with_limit`, `block::decompress_size_prepended_with_dict_and_limit`) and fallible block compression helpers (`block::try_compress*`, `CompressTable::try_small`/`try_large`).
- Configurable `FrameDecoder::with_max_output_size` and `FrameDecoder::with_max_block_size` limits enforced prior to buffer allocation and per block.
- Encapsulated `FrameInfo` (private fields with `with_*` builders and getters, content checksum enabled by default) and `CompressTable` (opaque wrapper without exposing internal hash table types).
- `checked_maximum_output_size` and exact `LZ4_COMPRESSBOUND`-compatible `get_maximum_output_size` (`n + n / 255 + 16`).

### Fixed
- **Block decompression OOM hardening:** initial buffer allocation in `block::decompress` / `decompress_size_prepended` is capped to the mathematical LZ4 expansion bound (`255 * input.len()`) and allocated fallibly (`try_reserve_exact`), preventing forged 4-byte size headers from aborting the process.
- **32-bit length-extension overflow:** checked arithmetic in LZ4 variable-length integer decoding (`DecompressError::IntegerOverflow`).
- **Frame truncation integrity bypass:** standard LZ4 frames hitting EOF before `EndMark` or right after the 4-byte magic now return `UnexpectedEof` instead of silent EOF; only legacy LZ4 frames terminate cleanly at EOF.
- **Multi-byte UTF-8 across frame block boundaries:** removed the per-block UTF-8 override in `FrameDecoder::read_to_string` so multi-byte characters spanning block boundaries decode cleanly.
- **Concatenated mixed-block-size frames and custom allocators:** replaced `debug_assert_eq!(buf.capacity(), ...)` assumptions with explicit limit tracking in `FrameDecoder` and `>=` assertions in `FrameEncoder`.
- **Legacy frame incompressible blocks:** allowed compressed block lengths up to `get_maximum_output_size(8 MiB)` when reading legacy frames, and rejected `BlockSize::Max8MB` / `BlockSize::Auto` in `FrameInfo::write`.
- **Big-endian 64-bit `hash5`:** hash the leading 5 bytes (`sequence >> 24`) instead of trailing bytes on big-endian targets.
