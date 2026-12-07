# Codec Benchmarks

The fixed corpus in [fixtures/](fixtures/) contains 24 de-identified DICOM
files with descriptive filenames. The benchmark is an independent Cargo
project. Run it manually from the repository root.

## Rust

```powershell
cargo build --release --locked --manifest-path benchmarks/Cargo.toml --target-dir target
target/release/radicom-codec-benchmarks.exe verify benchmarks/fixtures
target/release/radicom-codec-benchmarks.exe run benchmarks/fixtures 7
```

`run` reports whole-dataset transcode timing by case, syntax, and direction.
Pass a format and a case stem after the run count to restrict the measurement.
Decode fixtures time the supplied codestream. Native fixtures also check that
the lossless round trip preserves every pixel byte.

Targets whose syntax cannot represent a fixture are skipped up front by
`radicom_codecs_tool::unsupported_reason`, the same table the compression CLI
uses, so a skip line always states the real limit. A lossless target may still
normalize the native layout: the JPEG 2000 adapter converts packed `YBR_FULL` /
`YBR_FULL_422` to full-resolution RGB, so `ybr422.dcm` round-trips exactly in
RGB while the native frame grows from 131072 to 196608 bytes. Such a widening is
accepted only when the decoded frame length equals `Rows * Columns * 3 * frames`
and the destination is labelled `RGB`, and only when re-encoding that decoded
frame reproduces the original codestream byte for byte; every other pixel
difference fails.

## Rust and C/C++

Use an x64 Visual Studio Developer PowerShell. Follow the
[reference build instructions](../docs/development/codec-performance-validation.md#fo-dicomcodecs-reference-build)
for the pinned native source and HTJ2K bridge. Supply the built
`Dicom.Native.dll` and keep its import library beside it.

```powershell
benchmarks/reference/build.ps1 -FoCodecs $foCodecs -NativeDll $nativeDll
benchmarks/compare.ps1
benchmarks/compare.ps1 -Case mono12-detail -Format j2k_lossless -Runs 7
```

The Rust executable calls the Rust codec through its frame interface. The
native executable calls libjpeg-turbo, CharLS, OpenJPEG, or OpenJPH. It builds
OpenJPEG from the pinned C sources and sets the codec thread count to one.
The supplied native library provides the other codec exports. The RLE samples
are supported by the Rust benchmark. The reference native library has no
C/C++ RLE codec.

Both sides run the same effective settings, so the byte comparison measures the
codestream rather than a configuration difference. The native runner configures
OpenJPEG with the rate list the Rust encoder builds, keeps the HTJ2K bridge on
OpenJPH's default progression order (RPCL, which is what fo-dicom and Rust
request), and asks CharLS for the sample interleaving Rust derives for an
interleaved source. HTJ2K comments still carry the encoder version, so set
`RADICOM_HTJ2K_COM` to the reference string for the byte check as described in
the validation document.

PALETTE COLOR input is coded as one grayscale component by both sides: the
reference maps the index plane to `TJPF_GRAY` and Rust selects the grayscale
color space, so the JFIF APP0 and component ID match as well. The DICOM LUT is
left in the dataset.

The comparison loads the fixture directory once and starts one C/C++ process
for the entire matrix. Rust calls its own codec in the main process. It sends
frames and parameters through a binary pipe to the native process, which calls
its own codecs. The runner compares encoded bytes and both cross-decoded pixel outputs.
It reports exact equality, including any codestream headers or comments that
differ. A decode-only fixture sends the same stored frame payload to both
decoders. File I/O, startup, pipe transfer, and one warm-up call precede the
timed iterations.
The validation document describes additional controls for performance acceptance.

The native adapter requires interleaved RGB or one sample per pixel, so the
packed `ybr422.dcm` fixture is decode-comparable only through
`ref-jpeg422.dcm`. The two 4:2:2 directions are already covered without it:
Rust decoding a real 4:2:2 codestream runs on `ref-jpeg422.dcm`, and RGB to
4:2:2 encoding runs on `rgb8-odd.dcm`. Feeding the packed frame to the adapter
would compare different inputs, because Rust passes `YBR_FULL_422` through as
YCbCr while the reference begins from RGB, so the codestreams could never match.
`compare ... all ybr422` therefore reports `layout is outside the native adapter`
and exits with `comparison did not complete successfully`, which is expected.

## Regenerate the Corpus

[selection.json](selection.json) lists the selected corpus-relative paths,
original zero-based frame indices, and crop coordinates. The source roots are
radicom `tests-data`, fo-dicom `Tests/FO-DICOM.Tests/Test Data`,
fo-dicom.Codecs `Tests/Acceptance`, and the local extension corpus.

```powershell
$roots = @("radicom=$radicomFixtures", "fo-dicom=$foDicomFixtures", "fo-codecs=$foCodecFixtures", "extension=$extensionFixtures")
target/release/radicom-codec-benchmarks.exe extract benchmarks/selection.json .interop/rebuilt-fixtures @roots
benchmarks/reference/generate.ps1 -Fixtures .interop/rebuilt-fixtures -Output .interop/rebuilt-fixtures
```

Extraction creates fresh DICOM datasets from an Image Pixel Module allowlist.
It keeps sample geometry, bit depth, signedness, photometric interpretation,
sample layout, and palette data. It assigns deterministic fixture UIDs and
discards the original file metadata, patient attributes, sequences, overlays,
and private tags. The selected pixels were also reviewed visually for burned-in
identifiers and identifiable facial features. The lossless JPEG 2000 fixture
uses the fo-dicom.Codecs test pattern following that review.

The rebuilt fixture `mono12-smooth.dcm` contains original frames 0 and 3.
Frame index 1 in the rebuilt file generates the 12-bit Extended JPEG and
three HTJ2K reference files. The Process 14 JPEG fixture uses the cropped RGB
file. The original `GH184.dcm` carries a nonzero byte after JPEG EOI.
Extraction replaces it with standard DICOM zero padding.

Compiler outputs, temporary frames, and comparisons live below the ignored
`target/` and `.interop/` directories.
