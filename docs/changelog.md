# Changelog

## [Unreleased]

## [0.5.2] - 2026-12-23

### Changed

- Updated `radicom` to 0.5.2, which resolves `radicom-dict` to 0.5.2. The codec contract,
  parameter types and transfer-syntax constants are unchanged, so no production codec code
  changed. `PhotometricInterpretation::parse` now trims NUL padding and accepts the legacy
  `MONOCHROME` value as `MONOCHROME2`, and the additive
  `PhotometricInterpretation::from_dataset` reads `(0028,0004)`. The codecs resolve the label
  through `PixelDataRef::photometric_interpretation`, so sources with NUL-padded or legacy
  photometric values now transcode instead of being rejected. A facade integration test
  round-trips such a source through JPEG 2000 Lossless.
- No shared third-party dependency moved: both lockfiles only update `radicom`, `radicom-dict`
  and the workspace crates.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.5.2.

## [0.5.1] - 2026-12-23

### Changed

- Updated `radicom` to 0.5.1, which resolves `radicom-dict` to 0.5.1. The codec contract,
  parameter types and transfer-syntax constants are unchanged, so no codec code changed.
  `ReadOptions` gained `convert_wrong_length_to_un` (default `false`); this workspace constructs
  no `ReadOptions` literal, so the additive field needed no change.
- Dependency patches realigned with `radicom 0.5.1`: `autocfg` 1.5.2, `cc` 1.15.0, `libc`
  0.2.192, `tracing` 0.1.45 and `uuid` 1.30.0. This workspace declares no base package of its
  own, so every one of them arrives through `radicom` and no manifest requirement changed.
- The changelog moved to `docs/changelog.md`.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.5.1.

## [0.5.0] - 2026-12-12

### Changed

- Updated `radicom` to 0.5.0, which resolves `radicom-dict` to 0.5.0. The codec contract,
  parameter types and transfer-syntax constants are unchanged, so no codec code changed. The
  `Codec` trait gained one additive method, `decode_frame_to` (default `None`) plus the
  `StreamSink` trait it writes to: an opt-in streaming decode these codecs do not advertise, so
  the core keeps calling `decode` for a whole frame.
- The `render` feature's new image pipeline (`DicomImage`, `Band`, `RectData`, `ImageSink`,
  `RowFormat`, …) is surface this workspace neither enables nor uses, so `Band` and `RectData`
  becoming `#[non_exhaustive]` had no callers to fix.
- `radicom 0.5.0` unpacks a multi-frame single-bit frame MSB first for the Multi-frame Single Bit
  Secondary Capture SOP class. Frame extraction stays core behavior, and the codecs here read
  frames through it unchanged.
- Dependency patches realigned with `radicom 0.5.0`: `chrono` 0.4.46, `cc` 1.14, `find-msvc-tools`
  0.1.18, `r-efi` 7.2, `memchr` 2.8.4, `getrandom` 0.4.4, `crc32fast` 1.5.6, `pin-project-lite`
  0.2.19, `android_system_properties` 0.1.7, `tracing-core` 0.1.37 and `tracing-attributes`
  0.1.32; the benchmarks crate also picks up `serde` 1.0.230 and `serde_json` 1.0.157. This
  workspace declares no base package of its own, so every one of them arrives through `radicom`
  and no manifest requirement changed.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.5.0.

## [0.4.3] - 2026-12-10

### Changed

- Updated `radicom` to 0.4.3, which resolves `radicom-dict` to 0.4.3. The codec contract,
  parameter types and transfer-syntax constants are unchanged, so no codec code changed; the
  new `ReadOptions` fields (`deflated_memory_limit`, `temp_dir`) and the dataset-body openers
  are reader APIs this workspace does not use, and it constructs no `ReadOptions` literal.
- `radicom 0.4.3` decodes an encapsulated-to-encapsulated transcode one frame at a time, so the
  native intermediate stays at a single frame instead of the whole image. The target codec
  receives one decoded frame per call and appends it, which is the contract these codecs
  already implement; a new facade integration test transcodes two RLE Lossless frames to
  JPEG 2000 Lossless and checks that both frames survive.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.4.3.

## [0.4.2] - 2026-12-09

### Changed

- JPEG 2000 and HTJ2K encode unsigned PALETTE COLOR datasets to the lossy syntaxes (`.91`,
  `.203`), matching `fo-dicom.Codecs`. Previously the frame adapter rejected them with
  "PALETTE COLOR requires a lossless-only JPEG 2000 transfer syntax"; the index plane now
  degrades with the irreversible transform and the Photometric Interpretation is preserved.
- `HtJpeg2000LossyCodec::default_params()` sets `quality = 20` instead of 0. OpenJPH's
  reference step (quality 0) quantizes at about one sample unit, so a "lossy" `.203` encode
  could be *larger* than `.201` of the same image: 269,456 bytes against 222,270 on an
  8-bit 1100x852 frame. Quality 20 reaches roughly 10:1 there with a mean absolute error
  under 2. Pass `quality = 0` for byte parity with the OpenJPH reference; the benchmark
  harness pins that value so its codestream comparison is unaffected.
- Updated `radicom` to 0.4.2, which resolves `radicom-dict` to 0.4.2. The codec contract,
  parameter types and transfer-syntax constants are unchanged, so no codec code changed; the
  removed `0.4.2` items (`anonymize` feature, `render::reverse_bits`, `render::pixel_converter`,
  `BitDepth::next_power_of_two`) were unused here.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.4.2.

## [0.4.1] - 2026-12-08

### Added

- AArch64 NEON backends for the vector kernels: the JPEG colour conversion and the JPEG 2000 wavelet,
  HTJ2K and RGB8 packing paths, each bit-exact against the scalar implementation it accelerates.
- Batch Rust and native codec comparisons in `radicom-bench`, so one run measures every Rust codec
  against its reference encoder per transfer syntax.

### Changed

- Updated `radicom` to 0.4.1, which resolves `radicom-dict` to 0.4.1. The codec contract, parameter
  types and transfer-syntax constants are unchanged, so no codec code changed.
- The workspace release version and the five internal `radicom-codecs*` pins to 0.4.1.
- CI runs the workspace suite on an AArch64 runner and cross-checks the MSRV build for
  `aarch64-unknown-linux-gnu`, so the NEON kernels are executed there instead of only being
  type-checked from an x86 host.

### Fixed

- `radicom-compress` classifies RLE and JPEG-LS subsampled layouts as unsupported instead of
  attempting the conversion.
- The NEON RGB8 packing tail compares against the shifted sample range, so the last samples of a row
  pack identically to the scalar path.
- `radicom-bench` uses the JPEG lossless codec's predictor and the reference encoders' own settings,
  so the published comparison measures the codecs rather than harness defaults.

## [0.4.0] - 2026-12-02

### Added

- AVX2 kernels for the JPEG 2000 cleanup pass and wavelet lifting.
- Per-syntax compression-speed benchmarks in `radicom-compress`, and a configurable HTJ2K codestream
  comment (`RADICOM_HTJ2K_COM`) for byte-exact reference comparisons.

### Changed

- Encoding and decoding no longer rebuild their working storage per frame: JPEG 2000 reuses pooled
  scratch planes and Tier-1 and wavelet workspaces, HTJ2K reconstructs detail bands straight into
  wavelet rows, and Tier-1 stripe flags are packed.
- The sequential JPEG, JPEG lossless and JPEG-LS frame coders take faster paths while lossless output
  stays byte-identical to the reference encoders.
- Updated `radicom` to 0.4.0, with the workspace release version and pins.
- The validation workflow is consolidated and the Windows x64 benchmark results are refreshed.

### Fixed

- JPEG-LS near-lossless and sampling edge cases.

## [0.3.1] - 2026-11-19

### Changed

- Updated `radicom` to 0.3.1, with the workspace release version and pins. No codec code changed.

## [0.3.0] - 2026-11-19

### Changed

- The native `YBR_FULL_422` frame size follows `Rows * Columns * 2` (PS3.3 C.7.6.3.1.2 Note 2) with no
  column rounding, so an odd column count is rejected with a managed error instead of being written
  with padded rows.
- Updated `radicom` to 0.3.0, with the workspace release version and pins.

### Fixed

- The JPEG 2000 tag tree iterates the stored resolution-level widths instead of indexing them, so a
  decomposition count larger than the level table cannot read out of bounds.

## [0.2.0] - 2026-11-09

### Changed

- Updated `radicom` to 0.2.0, with the workspace release version and pins, and aligned the
  documentation with the new core.
- Added `AGENTS.md` with the repository structure, build, test and commit conventions.

## [0.1.2] - 2026-11-05

### Added

- `radicom-compress` classifies unsupported targets and matches the reference encoder parameters.

### Fixed

- Sequential JPEG writes per-image optimal Huffman tables, matching libjpeg output sizes.
- JPEG-LS accepts PALETTE COLOR and signed RGB samples like CharLS.
- JPEG 2000 reaches the requested rate, and reversible HTJ2K coding is corrected.
- Compressed Pixel Data matches `fo-dicom.Codecs` byte for byte, and the codecs no longer rewrite the
  Pixel Data VR after appending frames.

## [0.1.0] - 2026-11-04

### Added

- Pure Rust codecs for the twelve transfer syntaxes: RLE Lossless, classic JPEG (Process 1, Process
  2 and 4, Lossless 14 and Lossless 14 SV1), JPEG-LS (lossless and near-lossless), JPEG 2000
  (lossless and lossy) and HTJ2K (lossless, lossless RPCL and lossy).
- The `radicom-codecs` facade with one-call registration into `radicom`'s process-wide codec
  registry, and the four family crates it re-exports.
- The `radicom-compress` CLI for writing compressed DICOM copies, installable from the repository.
- Tag-driven CI and crates.io release workflows, plus design documents for every codec family.

### Changed

- The workspace consumes the published `radicom` crate pinned to the matching core version;
  `radicom-codecs-tool` is `publish = false`.

### Fixed

- Untrusted DICOM input is rejected with managed errors: stricter marker validation, precision
  limits, and the findings of the 2026-11-03 codec review. Sequential JPEG `.51` output and the
  JPEG 2000 lossy paths were aligned with the reference encoders.
