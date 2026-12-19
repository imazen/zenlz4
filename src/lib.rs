//! Unconditionally safe (`#![forbid(unsafe_code)]`), zero-dependency pure Rust
//! implementation of LZ4 block and frame compression and decompression.
//!
//! Forked from Pascal Seitz's [`lz4_flex`](https://github.com/PSeitz/lz4_flex)
//! (`main` `e2e2e51`) for Imazen's production supply chain, with all `unsafe`
//! code and external production dependencies removed, fallible allocations,
//! decompression limits, and hardened frame parsing.
//!
//! # Overview
//!
//! This crate supports both standard LZ4 formats:
//!
//! - **LZ4 Frame format** (`frame` module, enabled by default, works in
//!   `no_std + alloc`): sans-I/O `frame::StreamEncoder` and
//!   `frame::StreamDecoder`, one-shot `compress_frame`,
//!   `compress_frame_with_info`, `decompress_frame`, and
//!   `decompress_frame_with_limit`, plus `std::io` adapters
//!   `frame::FrameEncoder` (`Write`) and `frame::FrameDecoder`
//!   (`Read` / `BufRead`) when `std` is enabled. Prefer the frame format
//!   unless you specifically need raw blocks: frames carry magic bytes, block
//!   sizes, and xxHash32 integrity checksums (enabled by default).
//! - **LZ4 Block format** ([`block`], works in `no_std`, even without `alloc`):
//!   raw blocks ([`block::compress_into`], [`block::decompress_into`]),
//!   size-prepended blocks, external dictionaries, and reusable
//!   [`block::CompressTable`]s.
//!
//! # Example: one-shot frame roundtrip
//!
//! ```
//! # #[cfg(feature = "frame")] {
//! let input = b"Hello, zenlz4! Hello, zenlz4! Hello, zenlz4!";
//! let compressed = zenlz4::compress_frame(input).unwrap();
//! let decompressed = zenlz4::decompress_frame(&compressed).unwrap();
//! assert_eq!(decompressed, input);
//! # }
//! ```
//!
//! # Example: streaming frame format (`std`)
//!
//! ```no_run
//! # #[cfg(all(feature = "frame", feature = "std"))] {
//! use std::io;
//! let stdin = io::stdin();
//! let stdout = io::stdout();
//! let mut rdr = stdin.lock();
//! let mut wtr = zenlz4::frame::FrameEncoder::new(stdout.lock());
//! io::copy(&mut rdr, &mut wtr).expect("I/O operation failed");
//! wtr.finish().unwrap();
//! # }
//! ```
//!
//! # Example: bounded block format roundtrip
//!
//! ```
//! # #[cfg(feature = "alloc")] {
//! use zenlz4::block::{compress_prepend_size, decompress_size_prepended_with_limit};
//! let input: &[u8] = b"Hello people, what's up?";
//! let compressed = compress_prepend_size(input);
//! let uncompressed = decompress_size_prepended_with_limit(&compressed, 1024).unwrap();
//! assert_eq!(input, uncompressed);
//! # }
//! ```
//!
//! # Feature Flags
//!
//! - `frame` *(default, implies `alloc`)*: LZ4 frame format (sans-I/O
//!   `StreamEncoder`/`StreamDecoder` and one-shot frame helpers, `no_std + alloc`,
//!   internal pure-safe xxHash32 checksums, zero external dependencies).
//! - `std` *(default, implies `alloc`)*: `std::io` streaming adapters
//!   (`FrameEncoder`, `FrameDecoder`, `AutoFinishEncoder`) and `std::io::Error`
//!   integration.
//! - `alloc` *(implied by `std`)*: allocating convenience APIs returning `Vec<u8>`.
//! - `enough` *(optional)*: cooperative cancellation via `enough::Stop` (works
//!   in heapless `no_std`, MSRV 1.85).
//! - `how-far` *(optional, implies `alloc` and `enough`)*: cooperative
//!   cancellation and byte progress reporting via `how_far::Pulse` (Rust 1.88+).
//!
//! With `default-features = false`, `zenlz4` is `no_std` and heapless, providing
//! the `_into` block APIs and [`block::CompressTable`].

#![forbid(unsafe_code)]
#![cfg_attr(not(feature = "std"), no_std)]
#![deny(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]
#![deny(rustdoc::bare_urls)]
#![warn(unreachable_pub)]
#![warn(missing_debug_implementations)]
#![warn(future_incompatible)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod block;
#[cfg(feature = "frame")]
#[cfg_attr(docsrs, doc(cfg(feature = "frame")))]
pub mod frame;

mod fastcpy;
mod progress;
mod sink;
#[cfg(feature = "frame")]
mod xxhash32;

#[cfg(feature = "frame")]
#[cfg_attr(docsrs, doc(cfg(feature = "frame")))]
pub use frame::{
    compress as compress_frame, compress_with_info as compress_frame_with_info,
    decompress as decompress_frame, decompress_with_limit as decompress_frame_with_limit,
};
#[cfg(all(feature = "frame", feature = "how-far"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "frame", feature = "how-far"))))]
pub use frame::{
    compress_with_pulse as compress_frame_with_pulse,
    decompress_with_limit_and_pulse as decompress_frame_with_limit_and_pulse,
};
#[cfg(all(feature = "frame", feature = "enough"))]
#[cfg_attr(docsrs, doc(cfg(all(feature = "frame", feature = "enough"))))]
pub use frame::{
    compress_with_stop as compress_frame_with_stop,
    decompress_with_limit_and_stop as decompress_frame_with_limit_and_stop,
};
