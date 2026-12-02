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

The comparison loads the fixture directory once and starts one C/C++ process
for the entire matrix. Rust calls its own codec in the main process. It sends
frames and parameters through a binary pipe to the native process, which calls
its own codecs. The runner compares encoded bytes and both cross-decoded pixel outputs.
It reports exact equality, including any codestream headers or comments that
differ. A decode-only fixture sends the same stored frame payload to both
decoders. File I/O, startup, pipe transfer, and one warm-up call precede the
timed iterations.
The validation document describes additional controls for performance acceptance.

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
