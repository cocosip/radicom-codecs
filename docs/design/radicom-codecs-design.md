# radicom-codecs overall design

## 1. Purpose

`radicom-codecs` contains the concrete Rust implementations of the DICOM image
codecs that are intentionally absent from the `radicom` core library. The core
library owns the codec contract, parameter types, registry, pixel-data facade,
and transcoder. This project implements that contract and registers the concrete
codecs, mirroring the relationship between `fo-dicom` and `fo-dicom.Codecs`.

The implementation depends on the published `radicom` crate from crates.io. The
workspace is released as the `radicom-codecs` family; its version and the internal
path-dependency pins are centralized at the workspace root, and publishing is
tag-driven.

## 2. Reference boundary

The behavior and class coverage are derived from:

- `fo-dicom.Codecs DicomRleCodec.cs reference implementation`
- `fo-dicom.Codecs DicomJpegCodec.cs reference implementation`
- `fo-dicom.Codecs DicomJpegLsCodec.cs reference implementation`
- `fo-dicom.Codecs DicomJpeg2000Codec.cs reference implementation`
- `fo-dicom.Codecs DicomHtJpeg2000Codec.cs reference implementation`
- the PureCodecs RLE design
- the PureCodecs JPEG design
- the PureCodecs JPEG-LS design
- the PureCodecs JPEG 2000 design

The C/C++ implementation is a format and behavior reference only. It is never
copied, translated, compiled, linked, loaded, or called by production Rust code.
The C# implementation is used to compare public behavior and test cases; it is
not a Rust dependency.

No third-party JPEG, JPEG 2000, HTJ2K, OpenJPEG, OpenJPH, or native codec source
may be vendored into this repository. External implementations are test oracles
only; every production codec algorithm is implemented in Rust in this workspace.

The standards documents are the normative source for codestream syntax. The
separate family documents in this directory record the applicable standard,
supported profiles, algorithm stages, DICOM metadata rules, and rejection rules.

## 3. Dependency on the radicom codec interface

The implementation depends on the published `radicom` crate from crates.io:

```toml
[dependencies]
radicom = "0.6.0"
```

It must not use a local path dependency, so CI and consumers build exactly the
released package.

The implementation must use these existing types from `radicom::pixel::codec`:

- `Codec`
- `CodecRegistry`
- `CodecParams`, `JpegParams`, `JpegLsParams`, `J2kParams`, and `HtJ2kParams`
- `CodecError` through `radicom::error::Error::Codec`

It must also use the existing pixel-data boundary:

- `PixelDataRef<'_>` for reading source frames;
- `PixelData<'_>` for writing destination frames and updating DICOM metadata;
- `PixelData::get_frame`, `PixelData::add_frame`, `PixelData::dataset_mut`, and
  the metadata accessors in `radicom::pixel`.

Concrete codecs do not define a second `Codec` trait, a second parameter enum, or
a second pixel-frame model. Each concrete type implements `radicom::pixel::codec::Codec`:

```rust
pub trait Codec: Send + Sync {
    fn name(&self) -> &str;
    fn transfer_syntax(&self) -> &'static TransferSyntax;
    fn default_params(&self) -> CodecParams;
    fn encode(
        &self,
        src: &PixelDataRef<'_>,
        dst: &mut PixelData<'_>,
        params: &CodecParams,
    ) -> Result<(), radicom::error::Error>;
    fn decode(
        &self,
        src: &PixelDataRef<'_>,
        dst: &mut PixelData<'_>,
        params: &CodecParams,
    ) -> Result<(), radicom::error::Error>;
    // Added by radicom 0.5.0; default `None` means "decode the whole frame".
    fn decode_frame_to(
        &self,
        src: &PixelDataRef<'_>,
        frame: u32,
        sink: &mut dyn StreamSink,
    ) -> Option<Result<(), radicom::error::Error>> {
        None
    }
}
```

`decode_frame_to` is an additive, opt-in streaming capability: a codec that
returns `None` keeps the whole-frame `decode` path the core falls back to, which
is what every codec here does. Streaming a frame into a `StreamSink` only pays
off for multi-GB encapsulated frames, so the codecs adopt it when such a frame
is actually the target workload, not before.

The facade registers an `Arc<dyn Codec>` for every supported transfer syntax and
injects one `Arc<dyn CodecRegistry>` with `radicom::pixel::codec::set_codec_registry`.
`radicom::pixel::transcoder::Transcoder` then selects the codec by transfer
syntax. This is the only integration path required by the core library.

## 4. Existing radicom boundary that must be preserved

The `radicom` core deliberately ships an empty codec registry. It already exposes
the following standard transfer syntax constants used by codec registration:

- `RLE_LOSSLESS`
- `JPEG_PROCESS_1`
- `JPEG_PROCESS_2_4`
- `JPEG_LOSSLESS_PROCESS_14`
- `JPEG_LOSSLESS_PROCESS_14_SV1`
- `JPEG_LS_LOSSLESS`
- `JPEG_LS_NEAR_LOSSLESS`
- `JPEG_2000_LOSSLESS`
- `JPEG_2000_LOSSY`
- `HTJ2K_LOSSLESS`
- `HTJ2K_LOSSLESS_RPCL`
- `HTJ2K_LOSSY`

The released `radicom 0.6.0` transfer-syntax table is reconciled with its
generated UID dictionary, the DICOM transfer syntax definitions, and fo-dicom:
HTJ2K uses `.201`, `.202`, and `.203`. The codec project must assert those values
and must not silently register under a different UID.

## 5. Cargo workspace layout

The workspace is split by codec family, with a facade that owns registration:

```text
radicom-codecs/
├── Cargo.toml
├── crates/
│   ├── radicom-codecs/              # registry, registration, public re-exports
│   ├── radicom-codecs-rle/          # RLE implementation
│   ├── radicom-codecs-jpeg/         # classic JPEG implementation
│   ├── radicom-codecs-jpeg-ls/      # JPEG-LS implementation
│   └── radicom-codecs-jpeg2000/     # one crate: classic JPEG 2000 + HTJ2K
├── tests/                           # cross-crate and radicom integration tests
└── docs/
```

Each family crate depends on `radicom` and implements its concrete `Codec` types.
The facade depends on all family crates, constructs the registry, and provides a
single registration function for applications. No codec is discovered through
reflection or dynamic library loading.

The JPEG 2000 crate contains both classic JPEG 2000 and HTJ2K because they share
codestream geometry, DICOM frame adaptation, and marker infrastructure. HTJ2K is
an alternate Part 15 code-block algorithm inside that crate, not a separate
top-level codec family. Their wavelet transforms, quantization, packet policy,
and Tier-1 block coding remain separate modules and separate compatibility tests.

## 6. Codec registration surface

The facade exposes one explicit registration entry point, for example:

```rust
pub fn register_codecs() -> Arc<dyn CodecRegistry>;
```

The exact function name follows the existing `radicom` naming conventions, but
its behavior is fixed:

1. construct one codec object for each supported transfer syntax;
2. map the syntax UID to the codec object;
3. return a `CodecRegistry` whose `has_codec`, `can_transcode`, and `get_codec`
   behavior follows the core `CodecRegistry` contract;
4. let the application call `set_codec_registry` once during setup.

The facade does not modify the transcoder decision table, move lossy-history
ownership out of `radicom`, or require applications to register family crates
individually.

## 7. Supported codec registrations

The implementation covers the twelve registrations below. The transfer syntax
constants and UIDs must match `radicom` and the DICOM standard before a row is
marked complete.

| Family | `radicom` registration | UID | Standard family | Implementation crate |
| --- | --- | --- | --- | --- |
| RLE | `RLE_LOSSLESS` | `1.2.840.10008.1.2.5` | DICOM RLE | `radicom-codecs-rle` |
| JPEG | `JPEG_PROCESS_1` | `1.2.840.10008.1.2.4.50` | JPEG Baseline | `radicom-codecs-jpeg` |
| JPEG | `JPEG_PROCESS_2_4` | `1.2.840.10008.1.2.4.51` | JPEG Extended | `radicom-codecs-jpeg` |
| JPEG | `JPEG_LOSSLESS_PROCESS_14` | `1.2.840.10008.1.2.4.57` | JPEG Lossless | `radicom-codecs-jpeg` |
| JPEG | `JPEG_LOSSLESS_PROCESS_14_SV1` | `1.2.840.10008.1.2.4.70` | JPEG Lossless SV1 | `radicom-codecs-jpeg` |
| JPEG-LS | `JPEG_LS_LOSSLESS` | `1.2.840.10008.1.2.4.80` | JPEG-LS Lossless | `radicom-codecs-jpeg-ls` |
| JPEG-LS | `JPEG_LS_NEAR_LOSSLESS` | `1.2.840.10008.1.2.4.81` | JPEG-LS Near-Lossless | `radicom-codecs-jpeg-ls` |
| JPEG 2000 | `JPEG_2000_LOSSLESS` | `1.2.840.10008.1.2.4.90` | JPEG 2000 Lossless | `radicom-codecs-jpeg2000` |
| JPEG 2000 | `JPEG_2000_LOSSY` | `1.2.840.10008.1.2.4.91` | JPEG 2000 Lossy | `radicom-codecs-jpeg2000` |
| HTJ2K | `HTJ2K_LOSSLESS` | `1.2.840.10008.1.2.4.201` | HTJ2K Lossless | `radicom-codecs-jpeg2000` |
| HTJ2K | `HTJ2K_LOSSLESS_RPCL` | `1.2.840.10008.1.2.4.202` | HTJ2K Lossless RPCL | `radicom-codecs-jpeg2000` |
| HTJ2K | `HTJ2K_LOSSY` | `1.2.840.10008.1.2.4.203` | HTJ2K Lossy | `radicom-codecs-jpeg2000` |

JPEG XL, JPEG 2000 Part 2 multi-component syntaxes, JPIP/JPT, and unsupported
subsampling or photometric combinations are explicit out-of-scope or failure
cases, not silently accepted aliases.

## 8. Shared DICOM frame adapter

The family-specific bitstream code must not read arbitrary Dataset tags directly.
The adapter layer at each codec boundary uses `PixelDataRef` and `PixelData` to:

- validate rows, columns, frame count, and frame length;
- read `BitsAllocated`, `BitsStored`, `HighBit`, `PixelRepresentation`,
  `SamplesPerPixel`, `PlanarConfiguration`, and `PhotometricInterpretation`;
- normalize planar/interleaved component layout before encoding;
- convert supported YBR/RGB layouts according to the family design;
- write decoded frames with `PixelData::add_frame` or `add_frame_buffer`;
- update only the metadata required by the codec contract through `dataset_mut`.

Each codec call processes all frames in `src` and appends the same number of
frames to `dst`. A frame failure returns `Error::Codec` with the transfer syntax,
operation, and frame index; it must not leave a successful-looking partial result.
The core `PixelData` implementation owns encapsulation fragments and DICOM
even-length padding, so codec implementations must keep logical codestream length
separate from DICOM padding.

### 8.1 Multi-frame metadata ordering

A codec that rewrites a metadata value used by the frame-size calculation must
do so **before** it appends any decoded frame. `PixelData::add_frame` places
frame `n` at `n * uncompressed_frame_size()` using the dataset metadata at that
moment and trims the previous frame to that boundary. `uncompressed_frame_size()`
depends on `PhotometricInterpretation` when the layout is subsampled:
`YBR_FULL_422` is two bytes per pixel, while the RGB result of a converted decode
is three. Updating `PhotometricInterpretation` to `RGB` after the append loop
therefore leaves frame 2 at a two-thirds offset: a two-frame 4x4 decode holds 80
bytes instead of 96 and `get_frame(1)` fails. A codec that converts
`YBR_FULL`/`YBR_FULL_422` to RGB, or that changes `BitsAllocated` or the planar
layout, updates the destination metadata before the first `add_frame`.
Encoding may update metadata after appending because encapsulated fragments are
positioned by their own lengths, not by `uncompressed_frame_size()`.

`HighBit` is read but never shifts samples. PS3.3 requires
`HighBit = BitsStored - 1`, so conforming frames are right-justified inside
`BitsStored` and the adapter masks to `BitsStored`, exactly like libjpeg, CharLS,
OpenJPEG, and fo-dicom's codecs. A non-conforming left-aligned frame must be
normalized by the caller before transcoding (the `radicom` renderer's
`BitDepth::normalize` does this); the codecs do not reinterpret the bits, and
decoded frames keep the dataset's `HighBit` because the output is right-justified.

## 9. Error and safety rules

All public codec methods return `Result<(), radicom::error::Error>`. External
codestreams, DICOM metadata, lengths, offsets, dimensions, tile bounds, packet
bounds, and parameter values are untrusted input. Implementations must validate
before allocation and before advancing a parser or decoder.

Errors must identify:

- codec family and transfer syntax;
- encode or decode operation;
- frame index when processing a Dataset;
- marker, segment, tile, packet, component, or bitstream location when known.

No codec may panic on malformed input. Native libraries, P/Invoke, build scripts
that compile C/C++, runtime native fallback, and vendored third-party codec
engines are forbidden.

### 9.1 Decode allocation limits

A decode path must reject an implausible declared frame before allocating it.
The unified caps apply per frame (not per dataset):

| Family | Unified cap |
| --- | --- |
| RLE | `frame_length <= 128 * (payload_len - 64)` and `<= 1 GiB` |
| JPEG | `width * height * samples_per_pixel <= 2^28` samples |
| JPEG-LS | `width * height * samples_per_pixel <= 2^28` samples |
| JPEG 2000 / HTJ2K | sum of all component samples `<= 2^28` |

The `128x` RLE factor is the PackBits maximum expansion: one input control byte
can produce at most 128 output bytes, so a 64-byte-header payload cannot expand
past that bound. JPEG's `u16` SOF dimensions do not bound a frame on their own
(65535 x 65535 is far above `2^28` samples). Exceeding a cap returns
`Error::Codec` with the codec, operation, and declared size; the decoder must not
allocate the declared frame first. Checked `usize`/`u64` arithmetic is necessary
but not sufficient, because a valid yet huge declaration still exhausts memory.
Each family document records the constant name and the exact error text.

### 9.2 Trailing bytes after the codestream

After the final EOI/EOC marker a decoder accepts at most one trailing `0x00`
byte — the DICOM even-length pad — and nothing else. JPEG-LS additionally
accepts one `0x00` between the last scan and EOI, as T.87 padding allows. Any
other trailing byte returns `Error::Codec`. Silently ignoring trailing data
would accept spliced or concatenated codestreams that the DICOM single-frame
fragment model does not represent, and would hide a misaligned fragment
boundary.

### 9.3 Unimplemented parameters

A parameter must never be silently ignored. If a field is exposed but the
implementation cannot honor a non-default value, the codec returns `Error::Codec`
naming the codec, the operation, the field, and the value. Default values keep
the documented default behavior. `J2kParams::rate` defaults to `20`; an empty
`rate_levels` selects the reference rate ladder. Both fields drive implemented
multi-layer rate control, with a final lossless layer for `.90` at positive
rates. HTJ2K supports one quality layer and rejects multi-layer codestreams.
`encode_signed_as_unsigned = true` is rejected explicitly on encode. Layout and colour
fields (`allow_mct`, `update_photometric_interpretation`,
`employ_color_transform`) must change the codestream and metadata, or be
rejected; they are never accepted and ignored.

## 10. Verification and compatibility gates

Every family has four test layers:

1. standards-level primitive tests for marker, header, bitstream, transform, and
   entropy behavior;
2. family round-trip tests for 8/16-bit, monochrome/RGB, planar/interleaved, and
   multi-frame data where the transfer syntax permits it;
3. invalid-input tests for truncation, bounds, unsupported precision, metadata
   mismatch, and invalid parameters;
4. integration tests through `radicom::pixel::transcoder::Transcoder` using the
   injected registry.

Reference interoperability tests call the public `fo-dicom.Codecs` API. They do
not link the local C# source, replace assemblies, inspect package identity, or
call native libraries directly.

For the `radicom 0.3.0` dependency upgrade, the Windows workspace suite passes
417 tests, along with fmt, Clippy, rustdoc, and the Rust 1.89 all-features check.
The only codec change required is the native `YBR_FULL_422` frame size: it now
follows the core's `Rows * Columns * 2` formula (PS3.3 C.7.6.3.1.2 Note 2), so an
odd column count is rejected with a managed error instead of being written with
padded rows. External reference matrices quoted in the family documents are
historical evidence and have not been re-run for this upgrade.

For the `radicom 0.4.0` dependency upgrade, the Windows workspace suite passes
518 tests, along with fmt, Clippy (default and all features), rustdoc, the
Rust 1.89 all-features check, and the packaged-metadata check for the five
published crates. The codec contract, parameter types, and transfer-syntax
constants are unchanged between `radicom 0.3.1` and `0.4.0`, so no codec code
changed. The dependency update is `radicom 0.4.0`, which resolves its companion
`radicom-dict` to `0.4.0`; both core versions cannot be mixed because codec types
and the global registry belong to one core version. External reference matrices
quoted in the family documents are historical evidence and have not been re-run
for this upgrade.

For the `radicom 0.4.1` dependency upgrade, the Windows workspace suite passes
521 tests, along with fmt, Clippy (default and all features), rustdoc, the
Rust 1.89 all-features check, the AArch64 all-targets check, and the
packaged-metadata check for the five published crates. The codec contract,
parameter types, and transfer-syntax constants are unchanged between
`radicom 0.4.0` and `0.4.1`, so no codec code changed. The dependency update is
`radicom 0.4.1`, which resolves its companion `radicom-dict` to `0.4.1`; both
core versions cannot be mixed because codec types and the global registry belong
to one core version. External reference matrices quoted in the family documents
are historical evidence and have not been re-run for this upgrade.

For the `radicom 0.4.2` dependency upgrade, the Windows workspace suite passes
524 tests, along with fmt, Clippy (default and all features), rustdoc, the
Rust 1.89 all-features check, the AArch64 all-targets check, and the
packaged-metadata check for the five published crates. The codec contract,
parameter types, and transfer-syntax constants are unchanged between
`radicom 0.4.1` and `0.4.2`, so no codec code changed. The `0.4.2` removals
(the `anonymize` feature, `render::reverse_bits`, `render::pixel_converter`, and
`BitDepth::next_power_of_two`) had no users here, and this workspace enables no
`radicom` features. The dependency update is `radicom 0.4.2`, which resolves its
companion `radicom-dict` to `0.4.2`; both core versions cannot be mixed because
codec types and the global registry belong to one core version. External
reference matrices quoted in the family documents are historical evidence and
have not been re-run for this upgrade.

For the `radicom 0.4.3` dependency upgrade, the Windows workspace suite passes
525 tests, along with fmt, Clippy (default and all features), rustdoc, the
Rust 1.89 all-features check, the AArch64 all-targets check, and the
packaged-metadata check for the five published crates. The codec contract,
parameter types, and transfer-syntax constants are unchanged between
`radicom 0.4.2` and `0.4.3`, so no codec code changed. The `0.4.3` additions
(`ReadOptions::deflated_memory_limit`, `ReadOptions::temp_dir`,
`DicomFile::open_dataset_body`, `DicomFile::with_backing`) are reader APIs this
workspace does not use, and it constructs no `ReadOptions` literal, so the added
fields needed no change. The transcoder now decodes an
encapsulated-to-encapsulated transcode one frame at a time; the codecs here
already append each encoded frame to the destination Pixel Data, which is the
contract that path relies on, and a new facade integration test transcodes two
RLE Lossless frames to JPEG 2000 Lossless and checks they decode exactly. The
dependency update is `radicom 0.4.3`, which resolves its companion
`radicom-dict` to `0.4.3`; both core versions cannot be mixed because codec
types and the global registry belong to one core version. External reference
matrices quoted in the family documents are historical evidence and have not
been re-run for this upgrade.

For the `radicom 0.5.0` dependency upgrade, the Windows workspace suite passes
525 all-features tests, along with fmt, Clippy (default and all features),
rustdoc with `-D warnings`, the Rust 1.89 all-features check, the AArch64
all-targets check, and the packaged-metadata check for the five published
crates. The parameter types, the transfer-syntax constants and every method the
codecs already implement are unchanged, so no codec code changed. `Codec` gained
one additive method, `decode_frame_to` (default `None`) plus the `StreamSink`
trait it writes to, an
opt-in streaming decode that every codec here leaves at the default, so the core
keeps calling `decode` for a whole frame. The `render` feature's new image
pipeline is surface this workspace neither enables nor uses, so `Band` and
`RectData` becoming `#[non_exhaustive]` had no callers to fix. Frame extraction
for the Multi-frame Single Bit Secondary Capture SOP class now unpacks MSB first
inside the core, which these codecs inherit unchanged. The dependency update is
`radicom 0.5.0`, which resolves its companion `radicom-dict` to `0.5.0`; both
core versions cannot be mixed because codec types and the global registry belong
to one core version. The published crates declare no base package of their own,
so the patches `radicom 0.5.0` moved (`chrono` 0.4.46, `cc` 1.14, `find-msvc-tools`
0.1.18 and the rest) arrive through it; every package the two lockfiles share
resolves to the core's version except `tracing-core`/`tracing-attributes`, where
the published `tracing = "0.1"` range lets this workspace take one patch newer
than the core's own lockfile. The benchmarks crate's direct `serde` and
`serde_json` resolve to 1.0.230 and 1.0.157, the same as `radicom`. External
reference matrices quoted in the family documents are historical evidence and
have not been re-run for this upgrade.

For the `radicom 0.5.1` dependency upgrade, the Windows workspace suite passes
525 all-features tests, along with fmt, Clippy (default and all features),
rustdoc with `-D warnings`, the Rust 1.89 all-features check, the AArch64
all-targets check, and the packaged-metadata check for the five published
crates. The codec contract, parameter types and transfer-syntax constants are
unchanged, so no codec code changed. `ReadOptions` gained
`convert_wrong_length_to_un` (default `false`); this workspace constructs no
`ReadOptions` literal, so the additive field needed no change. The dependency
update is `radicom 0.5.1`, which resolves its companion `radicom-dict` to
`0.5.1`; both core versions cannot be mixed because codec types and the global
registry belong to one core version. The published crates declare no base
package of their own, so the patches `radicom 0.5.1` moved (`autocfg` 1.5.2,
`cc` 1.15.0, `libc` 0.2.192, `tracing` 0.1.45 and `uuid` 1.30.0) arrive through
it; every package the two lockfiles share resolves to the core's version. The
benchmarks crate's direct `serde` and `serde_json` resolve to 1.0.230 and
1.0.157, the same as `radicom`. External reference matrices quoted in the
family documents are historical evidence and have not been re-run for this
upgrade.

For the `radicom 0.5.2` dependency upgrade, the Windows workspace suite passes
525 tests with default features and with all features, along with fmt, Clippy
(default and all features), rustdoc with `-D warnings`, the Rust 1.89
all-features check, the AArch64 all-targets check, the packaged-metadata check
for the five published crates, and the benchmarks locked check. The codec
contract, parameter types and transfer-syntax constants are unchanged, so no
production codec code changed. `PhotometricInterpretation::parse` now trims NUL
padding and accepts the legacy `MONOCHROME` value as `MONOCHROME2`; the additive
`PhotometricInterpretation::from_dataset` reads `(0028,0004)` for the core
reader, renderer and icon paths. Every codec reads the label through
`PixelDataRef::photometric_interpretation`, so it inherits the tolerant parse
already covered by the core's tests. The dependency update is `radicom 0.5.2`, which
resolves its companion `radicom-dict` to `0.5.2`; both core versions cannot be
mixed because codec types and the global registry belong to one core version.
No shared third-party dependency moved: both lockfiles change only `radicom`,
`radicom-dict` and the workspace crates, and the benchmarks crate's direct
`serde` and `serde_json` stay at 1.0.230 and 1.0.157. External reference
matrices quoted in the family documents are historical evidence and have not
been re-run for this upgrade.

For the `radicom 0.6.0` dependency upgrade, the Windows workspace suite passes
529 tests with default features and with all features, along with fmt, Clippy
(default and all features), rustdoc with `-D warnings`, the Rust 1.100.1
all-features check, the AArch64 all-targets check, the packaged-metadata check
for the five published crates, and the benchmarks locked check. `radicom 0.6.0`
has no public API changes, so no production codec code changed; the only source
change is the `isolate_lowest_one()` rewrite in the JPEG 2000 tier-1 decoder to
clear Clippy 1.100's `manual_isolate_lowest_one` lint. The dependency update is
`radicom 0.6.0`, which resolves its companion `radicom-dict` to `0.6.0`; both
core versions cannot be mixed because codec types and the global registry belong
to one core version. Both lockfiles refresh the shared dependency patches
(including `quick-xml` 0.43.0, `flate2` 1.2.0, `thiserror` 2.0.27 and `syn`
3.0.12); the benchmarks crate's direct `serde` and `serde_json` stay at 1.0.230
and 1.0.157. External reference matrices quoted in the family documents are
historical evidence and have not been re-run for this upgrade.

Acceptance rules are:

- lossless codecs: exact decoded sample/byte equality;
- lossy codecs: fixed per-fixture sample tolerances;
- all codecs: frame count, dimensions, pixel metadata, transfer syntax, and
  managed error behavior;
- all registry rows: both `can_transcode(raw, compressed)` and
  `can_transcode(compressed, raw)` are true after registration.

### 10.1 External-reference validation

Follow [DICOM Codec Performance and Validation](../development/codec-performance-validation.md)
for shared Pixel Data, independent timing processes, byte comparisons, and
public DICOM interoperability. Native reference libraries, harnesses, and
private corpora require local setup and remain outside version control.
Use the workspace's published `radicom` version in any Rust harness so its
codec traits match the registered implementations.

The tracked JPEG 2000 inspection example can be built with:

```powershell
cargo build -p radicom-codecs-jpeg2000 --example j2k_tool
```

## 11. Implementation order and release boundary

The implementation order is part of the design, not a suggestion:

1. RLE and its registration/integration tests;
2. four classic JPEG registrations;
3. two JPEG-LS registrations;
4. two classic JPEG 2000 registrations;
5. three HTJ2K registrations;
6. full cross-family compatibility matrix and package validation.

The family contracts describe supported behavior and limitations. A stage is
complete only when its family tests, registry tests, and reference
interoperability tests pass without weakening an earlier stage.

JPEG 2000 and HTJ2K encode/decode are implemented in the shared Rust crate, with
unit, integration, and historical interop coverage. Unsupported profiles and
remaining coverage gaps are listed in the family documents. Performance
acceptance follows the validation workflow linked above.
