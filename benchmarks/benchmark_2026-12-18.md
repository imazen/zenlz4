# zenlz4 Throughput Benchmarks (2026-12-18)

Single-threaded interleaved paired throughput comparison of `zenlz4` (`#![forbid(unsafe_code)]`) against [`lz4_flex`](https://crates.io/crates/lz4_flex) (`0.14.2`, both safe and default unsafe modes) and C `liblz4` ([`lzzzz`](https://crates.io/crates/lzzzz) `2.0.0`).

Raw median throughput table: [`baseline.csv`](baseline.csv).

## Environment

- **CPU:** AMD Ryzen 9 7900X 12-Core Processor (x86_64, 12 physical / 24 logical cores)
- **OS:** Linux x86_64
- **Compiler:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)`
- **Build profile:** `[profile.bench]` (`opt-level = 3`, `lto = true`, `codegen-units = 1`, **no** `-C target-cpu=native`)
- **Harness:** `zenbench 0.1.12` (interleaved paired rounds, all 16 groups `unreliable = false`)
- **Threading:** Single-threaded (1 thread per invocation)
- **I/O:** Excluded from timed regions; all corpora are loaded or synthesized in RAM before measurement, and all outputs are consumed via `black_box`.

## Apples-to-apples methodology

- **Workloads (4):**
  1. `source` (`191,196 B`, ~187 KiB) — concatenated Rust source files from `src/`
  2. `json_64k` (`65,536 B`, 64 KiB) — deterministic structured JSON proxy logs
  3. `json_1m` (`1,048,576 B`, 1 MiB) — deterministic structured JSON proxy logs
  4. `screen_720p` (`3,686,400 B`, 3.5 MiB) — synthetic `1280×720` RGBA desktop screen capture (title bar gradient, dark sidebar, anti-aliased syntax-highlighted code canvas, embedded `320×180` photographic region)
- **Block compression:** Preallocated output buffers; both `zenlz4` and `lz4_flex` reuse `CompressTable::large()`.
- **Block decompression:** All contenders decode the exact same `zenlz4`-compressed block into a preallocated buffer.
- **Frame compression:** All contenders enable `xxHash32` content checksum and declare exact `content_size` in the frame header.
- **Frame decompression:** All contenders decode the exact same `zenlz4`-compressed frame into a `Vec<u8>`.

## Reproduction

```sh
git clone https://github.com/imazen/zenlz4 && cd zenlz4
cargo bench --bench throughput
```

To compare `lz4_flex 0.14.2` default (unsafe) mode on the same machine, temporarily switch the `lz4_flex` dev-dependency in `Cargo.toml` to default features (`features = ["std", "frame"]`) and re-run `cargo bench --bench throughput`.

## Summary takeaway

With unconditional `#![forbid(unsafe_code)]`, `zenlz4` matches or beats both safe and unsafe `lz4_flex 0.14.2` across every decompression workload (+18–27% on 1 MiB / 720p screen block decode; 2.0–2.1× on 720p screen frame decode) and outperforms C `liblz4` on 7 of 8 frame benchmarks, while C `liblz4` retains the lead on raw block decompression.
