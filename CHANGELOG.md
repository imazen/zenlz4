# Changelog

All notable changes to `zenlz4` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### QUEUED BREAKING CHANGES

*(none)*

## [0.1.0] - 2026-12-18

Initial release of `zenlz4`, forked from Pascal Seitz's [`lz4_flex`](https://github.com/PSeitz/lz4_flex) (`main` `e2e2e51`, post-`0.14.2` including the safe block decoder optimization from PR #265) for Rust edition 2024 and MSRV 1.85.

### Added
- **Unconditionally safe, zero-dependency core:** `#![forbid(unsafe_code)]` across the entire crate and test suite with an internal pure-safe `xxhash32` implementation (`cargo tree -e normal` contains only `zenlz4`).
- **One-shot LZ4 frame APIs (`no_std + alloc`):** `compress_frame`, `compress_frame_with_info`, `decompress_frame` (1 GiB default cap), and `decompress_frame_with_limit` (also exposed under `frame::*`), with concatenated-frame support and `xxHash32` content checksums enabled by default.
- **Sans-I/O `no_std + alloc` frame streaming:** `frame::StreamEncoder`, `frame::StreamDecoder`, and `frame::DecodeStatus` with 1-byte chunking support, zero-copy compressed-block fast path, exact `next_input_len()` framing (Tokio and WebAssembly friendly), and `frame::Error::UnexpectedEof`. `FrameEncoder` / `FrameDecoder` (`std`) are thin `std::io` wrappers on top.
- **Untrusted-input bounds & fallible APIs:** `block::decompress_size_prepended_with_limit`, `block::decompress_size_prepended_with_limit_and_dict`, `block::decompress_size_prepended_into` (heapless), `block::try_compress*`, `CompressTable::{try_small, try_large, compress_into, try_compress, try_compress_prepend_size}`, `StreamDecoder` / `FrameDecoder` `with_max_output_size` and `with_max_block_size`, `block::max_compressed_size`, `block::checked_max_compressed_size`, and `block::split_uncompressed_size`.
- **Optional cooperative cancellation & progress (off by default, zero-cost when unused):**
  - `enough` (0 deps, heapless `no_std`, MSRV 1.85): `*_with_stop`, `StreamDecoder::decode_with_stop`, `FrameEncoder::with_stop`, `FrameDecoder::with_stop`, and `enough::AsStopReason` on all error types.
  - `how-far` (`alloc + enough`, MSRV 1.88): `*_with_pulse`, `StreamDecoder::decode_with_pulse`, `FrameEncoder::with_pulse`, `FrameDecoder::with_pulse`, checked and reported every 64 KiB (verified with `how-far-really` at <20 ms cancel latency).
- **Encapsulated forwards-compatible types:** private fields and `with_*` builders on `FrameInfo`, writer-first `FrameEncoder::with_info(wtr, info)` with lazy fallible hash-table allocation, opaque `CompressTable`, `#[non_exhaustive]` on all error enums and `DecodeStatus`, and diagnostic `{ expected, actual }` fields on `block::CompressError::OutputTooSmall`.

### Fixed
- **Block decompression OOM hardening:** initial buffer allocation in `block::decompress` / `decompress_size_prepended` is bounded by LZ4's provable `255 × input.len()` wire-format ceiling and allocated fallibly (`try_reserve_exact`), preventing forged 4-byte size headers from aborting while never rejecting valid high-ratio payloads (verified on 4 MiB pure-whitespace and LZ4-HC inputs).
- **Truncated standard frame integrity:** standard LZ4 frames hitting EOF after the 4-byte magic or before `EndMark` now return `UnexpectedEof` instead of silent EOF; only legacy LZ4 frames terminate cleanly at EOF.
- **32-bit length-extension overflow:** checked arithmetic in LZ4 variable-length integer decoding (`DecompressError::IntegerOverflow`).
- **Multi-byte UTF-8 across frame block boundaries:** removed the per-block UTF-8 override in `FrameDecoder::read_to_string` so multi-byte characters spanning block boundaries decode cleanly.
- **Concatenated mixed-block-size frames & custom allocators:** replaced `debug_assert_eq!(buf.capacity(), ...)` assumptions with explicit limit tracking in `FrameDecoder` and `>=` assertions in `FrameEncoder`.
- **Auto block sizing, lazy frame input buffer & legacy frames:** included `BlockSize::Max1MB` in `BlockSize::from_buf_length`, deferred `FrameDecoder::src` allocation to actual block lengths, allowed legacy compressed blocks up to `max_compressed_size(8 MiB)`, and rejected `BlockSize::Max8MB` / `BlockSize::Auto` in `FrameInfo::write`.
- **Big-endian 64-bit `hash5`:** hash leading 5 bytes (`sequence >> 24`) rather than trailing bytes on big-endian targets.
