# radicom-codecs

[![Crates.io](https://img.shields.io/crates/v/radicom-codecs.svg)](https://crates.io/crates/radicom-codecs)
[![Docs.rs](https://docs.rs/radicom-codecs/badge.svg)](https://docs.rs/radicom-codecs)
[![CI](https://github.com/cocosip/radicom-codecs/actions/workflows/ci.yml/badge.svg)](https://github.com/cocosip/radicom-codecs/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Concrete DICOM image codecs for the [`radicom`](https://crates.io/crates/radicom)
core library. `radicom` owns the codec contract, parameter types, pixel-data facade
and transcoder; this workspace implements that contract in pure Rust for twelve
transfer syntaxes. It mirrors the split between the C# `fo-dicom` and
`fo-dicom.Codecs` packages.

## Highlights

- **Twelve transfer syntaxes**: RLE Lossless, classic JPEG, JPEG-LS, JPEG 2000 and HTJ2K.
- **Pure Rust**: no native libraries, no FFI and no vendored third-party codec source.
- **One registration call**: `radicom_codecs::install()` wires every codec into
  `radicom`'s process-wide registry, so its transcoder resolves them by UID.
- **Interop-checked**: validated against `fo-dicom.Codecs` 5.16.7 and OpenJPEG/OpenJPH
  reference output; see the [design docs](docs/design/radicom-codecs-design.md).

## Installation

```toml
[dependencies]
radicom = "0.6.0"
radicom-codecs = "0.6.0"
```

Version `0.6.0` targets `radicom 0.6.0` and requires Rust 1.100.1 or newer. When
upgrading from an earlier `radicom-codecs` release, update your direct `radicom`
dependency to `0.6.0` as well: codec types and the global registry belong to that
core version.

The facade crate re-exports every codec type and owns registration. Depend on a
family crate directly only when you want its codec types without the facade.

## Quick start

```rust
use radicom::io::file::DicomFile;
use radicom::model::transfer_syntax::syntaxes;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Register all twelve codecs in the process-wide radicom registry once.
    radicom_codecs::install();

    // Re-encode an existing DICOM file as JPEG 2000 Lossless.
    let file = DicomFile::open("input.dcm")?;
    let j2k = file.clone_with_syntax(syntaxes::JPEG_2000_LOSSLESS.clone(), None)?;
    j2k.save("output.dcm")?;
    Ok(())
}
```

`install()` returns the registry it installed. To build a registry without touching
global state, use `radicom_codecs::codec_registry()`.

## Supported transfer syntaxes

| Transfer syntax | UID | Crate |
|---|---|---|
| RLE Lossless | `1.2.840.10008.1.2.5` | `radicom-codecs-rle` |
| JPEG Baseline (Process 1) | `1.2.840.10008.1.2.4.50` | `radicom-codecs-jpeg` |
| JPEG Extended (Process 2 & 4) | `1.2.840.10008.1.2.4.51` | `radicom-codecs-jpeg` |
| JPEG Lossless (Process 14) | `1.2.840.10008.1.2.4.57` | `radicom-codecs-jpeg` |
| JPEG Lossless (Process 14 SV1) | `1.2.840.10008.1.2.4.70` | `radicom-codecs-jpeg` |
| JPEG-LS Lossless | `1.2.840.10008.1.2.4.80` | `radicom-codecs-jpeg-ls` |
| JPEG-LS Near-Lossless | `1.2.840.10008.1.2.4.81` | `radicom-codecs-jpeg-ls` |
| JPEG 2000 Lossless | `1.2.840.10008.1.2.4.90` | `radicom-codecs-jpeg2000` |
| JPEG 2000 Lossy | `1.2.840.10008.1.2.4.91` | `radicom-codecs-jpeg2000` |
| HTJ2K Lossless | `1.2.840.10008.1.2.4.201` | `radicom-codecs-jpeg2000` |
| HTJ2K Lossless RPCL | `1.2.840.10008.1.2.4.202` | `radicom-codecs-jpeg2000` |
| HTJ2K Lossy | `1.2.840.10008.1.2.4.203` | `radicom-codecs-jpeg2000` |

HTJ2K writes `radicom-codecs <version>` as its codestream comment. Cargo
supplies the workspace package version at build time via `CARGO_PKG_VERSION`.
The standard release version bump in `Cargo.toml` updates the comment in the
next build. For a byte-for-byte test against a reference encoder, set
`RADICOM_HTJ2K_COM` in the Rust process environment before its first HTJ2K
encode. The override accepts up to 65,531 ASCII bytes.

## Performance

`radicom-bench` measures encode and decode throughput per transfer syntax on
deterministic synthetic images. It also accepts local uncompressed DICOM files
with `--corpus`. The table shows the Release measurements at revision
`d7dc323` on a 512x512 signed 16-bit CT image with an Intel Core Ultra 9 185H
and Windows 11.

| Transfer syntax | Encode MB/s | Ratio | Decode MB/s |
| --- | ---: | ---: | ---: |
| RLE Lossless | 255.6 | 0.84 | 668.2 |
| JPEG Lossless Process 14 | 236.2 | 0.71 | 303.5 |
| JPEG Lossless Process 14 SV1 | 237.0 | 0.71 | 274.4 |
| JPEG-LS Lossless | 95.1 | 0.64 | 92.2 |
| JPEG-LS Near-Lossless | 77.0 | 0.50 | 80.7 |
| JPEG 2000 Lossless | 12.2 | 0.64 | 14.5 |
| JPEG 2000 Lossy | 11.8 | 0.06 | 88.3 |
| HTJ2K Lossless | 314.7 | 0.65 | 380.3 |
| HTJ2K Lossless RPCL | 318.1 | 0.65 | 371.0 |
| HTJ2K Lossy | 289.3 | 0.45 | 350.0 |

Sequential JPEG has no row for this 16-bit image. MB/s uses raw pixel bytes
per second. The ratio divides encoded frame payload bytes by raw pixel bytes.

- [Compression-speed benchmark](docs/development/compression-benchmark.md) covers the five-image matrix and timing protocol.
- [Rust and C/C++ codec benchmark report](docs/development/codec-performance-results.md) covers the fixed DICOM corpus, byte comparisons, and timing against the pinned native reference.

## Workspace layout

| Crate | Contents |
|---|---|
| **`radicom-codecs`** | Public facade: registry, one-call registration and re-exports |
| **`radicom-codecs-rle`** | RLE Lossless |
| **`radicom-codecs-jpeg`** | Classic JPEG (Process 1, Process 2/4, Lossless 14, Lossless 14 SV1) |
| **`radicom-codecs-jpeg-ls`** | JPEG-LS Lossless and Near-Lossless |
| **`radicom-codecs-jpeg2000`** | Classic JPEG 2000 and HTJ2K |
| **`radicom-codecs-tool`** | `radicom-compress` CLI; see its [README](crates/radicom-codecs-tool/README.md) |

## Requirements

Rust 1.100.1 or newer. No C/C++ toolchain, CMake or native codec library is required.

## CLI

`radicom-compress` writes compressed DICOM copies for any subset of the twelve
transfer syntaxes. It is an internal debugging/utility CLI and is not published
to crates.io; install it from the repository:

```powershell
cargo install --path crates/radicom-codecs-tool
radicom-compress study.dcm --output-dir out --format j2k_lossless
```

See [the tool README](crates/radicom-codecs-tool/README.md) for format suffixes and
behavior notes.

## Development

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
cargo +1.100.1 check --workspace --all-features
```

CI runs these gates on `master`/`main` for pushes and pull requests on Linux x64
and Windows x64, runs the workspace tests on Linux arm64 (`test-linux-arm64`),
and adds a `cargo package` metadata check, an MSRV build, and an AArch64
cross-check. Pushing a `v<version>` tag runs the release workflow: it verifies the
tag against every crate version, re-runs the gates on Linux x64 and Linux arm64,
publishes the crates to crates.io in dependency order, and creates a GitHub
release whose notes compare the previous and current version. The version-bump,
tagging, and recovery steps are in
[docs/development/releasing.md](docs/development/releasing.md). Release history is
recorded in [docs/changelog.md](docs/changelog.md).

## License

MIT. See [LICENSE](LICENSE).
