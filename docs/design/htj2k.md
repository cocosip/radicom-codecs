# HTJ2K codec design

This document is the implementation contract for the three HTJ2K DICOM
transfer syntaxes.

## Standards and reference

- ISO/IEC 15444-15 / ITU-T T.814, High Throughput JPEG 2000.
- DICOM PS3.3 and PS3.5, HTJ2K transfer syntaxes and encapsulated Pixel Data.
- `fo-dicom.Codecs DicomHtJpeg2000Codec.cs reference implementation`.
- OpenJPH/OpenJPEG output and fo-dicom acceptance tests may be used as external
  oracles only; their source is not copied, vendored, linked, or called.

## Registrations

| Type | UID | Coding mode | Status |
| --- | --- | --- | --- |
| `HtJpeg2000LosslessCodec` | `1.2.840.10008.1.2.4.201` | HT blocks, lossless | encode/decode |
| `HtJpeg2000LosslessRpclCodec` | `1.2.840.10008.1.2.4.202` | HT blocks, lossless, RPCL | encode/decode |
| `HtJpeg2000LossyCodec` | `1.2.840.10008.1.2.4.203` | HT blocks, lossy | encode/decode |

The released `radicom 0.4.2` transfer-syntax table resolves HTJ2K through its
generated UID dictionary. The dictionary, fo-dicom, and DICOM use `.201/.202/.203`;
`.108` and `.110` remain other transfer syntaxes. The codec implementation
checks these assignments in unit and facade integration tests.

All three types implement the existing `Codec` trait and accept only
`CodecParams::HtJpeg2000(HtJ2kParams)`. `.201/.202` force reversible 5/3,
`.203` forces irreversible 9/7, and `.202` forces RPCL regardless of a
caller-supplied progression value. PCRL and CPRL are not implemented: requesting
them on encode, or decoding a codestream that declares them, fails with an
explicit error instead of producing packets in the wrong order.

## DICOM and shared codestream contract

HTJ2K is a module in the JPEG 2000 crate. It reuses classic JPEG 2000 marker
parsing, SIZ geometry, tile/component layout, wavelet/quantization selection,
Tier-2 packet assembly, and the DICOM frame adapter. It accepts the same
8/16-bit signed or unsigned monochrome, unsigned RGB, planar RGB, YBR_FULL/YBR_FULL_422 normalization,
checked dimensions, and encapsulation rules described in the shared design.
Unsigned PALETTE COLOR is supported by all three syntaxes, matching
`fo-dicom.Codecs`; a lossy `.203` encode keeps the palette indices decodable and
leaves the Photometric Interpretation untouched.
JP2/JPT wrappers, partial YBR, CMYK, unknown photometric
interpretations, and unsupported Part 2 extensions fail with managed errors.

SIZ width/height, component count, precision, signedness, and decoded byte size
are checked against the destination before HT decoding, with checked `u64`
arithmetic and the shared `1 << 28` sample cap over all components, so a
malformed maximum-size SIZ is rejected before any allocation. The encoder writes
`BitsStored` as the component precision in SIZ. On decode the precision may
lie between the destination's `BitsStored` and `BitsAllocated`: fo-dicom's
OpenJPH encoder writes `BitsAllocated` into SIZ for a 12-bit dataset, so unsigned
samples are re-centred on the destination's level shift; signed samples are not
level shifted and are only range-checked. Lossless codestreams refuse values
that do not fit `BitsStored`; irreversible (lossy) reconstruction overshoot is
clamped. The check uses the actual destination capacity, covering the overrun
regression in fo-dicom's `HtJpeg2000GeometryUnitTest`.

## HT block pipeline

The HT path writes the normal J2K geometry and packet markers, emits the Part 15
capability marker when required by the selected profile, and sets the HT
code-block style in COD/COC. Each code block is encoded or decoded independently:

1. cleanup-pass significance state and stripe traversal;
2. MEL run-length coding for zero/significance runs;
3. VLC coding for significance and magnitude metadata;
4. MagSgn coding for sign and magnitude bits;
5. legal HT termination and refinement segments;
6. Tier-2 inclusion/zero-bit-plane tag trees and progression packets.

Classic MQ and HT block coders share no state. The declared code-block style
selects the coder; the DICOM HTJ2K profiles require HT blocks, so a codestream
without the HT bit, or with any other unsupported style bit, is rejected. The
HT decoder accepts only RESET/VSC/SEGSYM together with the HT bit. TLM markers
are optional on encode and accepted on decode when their bounded segment lengths
are consistent; there is no consumer for the table itself, so its entries are
validated for length and otherwise ignored. HTJ2K codestreams with explicit
precinct sizes (`Scod` precinct bit or COC precincts) are rejected instead of
being silently decoded as one precinct per resolution.

The encoder writes a CAP segment with the profile's `Pcap` and a `Ccap[0]` value
derived from the declared precision and the transform: `Bp = B - 8` for the
magnitude bound `B = precision + 2` (bucket 0 when `B <= 8`), with bit 5 set for
the irreversible transform. This reproduces fo-dicom/OpenJPH's 0x0002 (8-bit
lossless), 0x000A (16-bit lossless) and 0x002A (16-bit lossy) values.

## Parameters and progression

`decompositions` selects the DWT level count (0..=32, default 5).
`employ_color_transform` applies RCT for reversible RGB and ICT for irreversible
RGB when there are exactly three components. The codec `default_params()` enables
it, matching the native fo-dicom.Codecs (OpenJPH) encoder, which turns the colour
transform on whenever there is more than one component. With it enabled the
encoded dataset is labelled `YBR_RCT` (`.201`/`.202`) or `YBR_ICT` (`.203`), as
PS3.5 requires for a codestream whose MCT flag is set; decoding converts back and
labels the native dataset `RGB`. The reversible path writes its step table with
two reserved bit-planes (`precision + 2`, the same magnitude bound the CAP marker
advertises), which covers the extra range the RCT and the 5/3 gain introduce.
The bare `radicom 0.4.2` `HtJ2kParams::default()` differs: colour transform and
TLM markers are disabled, and progression is LRCP. Use the codec's
`default_params()` for the reference defaults.
All three HT codecs default to RPCL and to writing a TLM, matching
`fo-dicom.Codecs`: `.201` and `.203` pass `PROG_UNKNOWN` to OpenJPH, whose
default is RPCL, and `.202` explicitly requests RPCL. `.203` uses OpenJPH's
default scalar-expounded steps (`baseDelta = 1 / 2^precision`) when `quality`
is 0 and the fo-dicom quality table for `quality` 1..=100, which is pinned to
the reference `CreateQualityScalarExpoundedSteps` output. A requested
LRCP/RLCP/RPCL is still honoured when a caller sets it explicitly; PCRL/CPRL
are rejected.

`.203`'s `default_params()` sets `quality = 20`, not 0. OpenJPH's reference step
(`quality = 0`, `baseDelta = 1 / 2^precision`) quantizes at roughly one sample
unit, so it codes the 9/7 coefficients more finely than reversible 5/3 and a
"lossy" `.203` encode can come out *larger* than `.201` of the same image; on an
8-bit 1100x852 frame it produced 269,456 codestream bytes against `.201`'s
222,270. A quality of 20 lands near 10:1 on typical 8-bit frames (93,642 bytes
there) while keeping the mean absolute sample error under 2. Callers that need
byte parity with the OpenJPH reference pass `quality = 0` explicitly; the
benchmark harness does exactly that through its own comparison parameters, so
the codestream equality check against `native.cpp` still holds.

The reference encoder is the native
`Native/Common/OpenJPH/interface/ojph_interface.cpp`
(`HTJpeg2000EncodeStream`), whose hard-coded defaults are `decompositions_ = 5`,
64×64 code blocks, `quantizationStep_ = -1.0f` (derive the irreversible steps,
the same table `quality = 0` selects), `request_tlm_marker_ = true` and
`set_tilepart_divisions(resolutions = true, components = false)`. The encoder
therefore writes one tile-part per resolution (six parts with the default five
decompositions) and a TLM with one entry per part, plus the OpenJPH COM marker
`OpenJPH Ver 0.21.2.` (`Rcom=1`); these are part of the byte-identical reference
output.


HTJ2K quality layers are fixed at 1: the cleanup pass codes every bit plane, so
a second layer would need SigProp/MagRef refinement passes. OpenJPH's decoder
rejects such codestreams too (`0x00030053`, "supports 1 quality layer only") and
its encoder asserts `num_passes == 1`, so a codestream declaring more layers is
rejected with a managed error instead of being partially decoded.

Lossless `.201/.202` comparisons are sample-exact, while lossy `.203` tests use
a mean-absolute-error tolerance and require a decodable codestream.

## Stages and checks

On AVX2 CPUs the cleanup encoder processes eight adjacent quads together,
including their VLC contexts and MagSgn fields. It zero-fills the unused
lanes of a partial stripe and emits only the quads present in the code block.
The MagSgn decoder can gather eight fields from an unstuffed segment when
the block has complete 16-column groups, an even height, and at most 25 bits
per field. A four-byte window then covers a field at any bit alignment.
Other block shapes and precisions use the quad decoder. Both paths supply
one bits beyond the MagSgn segment as required by HT cleanup termination.

1. Bounded HT marker/bit structures and capability-marker parsing are
   implemented; the cleanup pass is pinned to a reference byte vector.

2. The HT cleanup pass and exact `.201` round trips are implemented; blocks
   declaring refinement passes are rejected rather than mis-decoded, and a
   codestream asking for more than one quality layer is rejected at COD parse.
3. Forced RPCL packet iteration and `.202` checks, including TLM parsing, are
   implemented, and TLM emission is covered by a marker-layout test.
4. Irreversible quantization and `.203` tolerance tests are implemented,
   including OpenJPH-compatible 9/7 analysis and synthesis scaling and the
   explicit quality table.
5. Rejection tests cover PCRL/CPRL encode and decode, unsupported style bits,
   explicit precinct codestreams, multi-layer codestreams, TLM layout, and
   Ccap values; signed 12-in-16 decode and multi-frame transcoding are covered
   through the DICOM adapter.
6. Earlier fo-dicom.Codecs 5.16.7 DICOM-level checks passed
   in both directions for mono `.201`/`.202`/`.203` at 8 bits and `.201`
   at 12 bits stored in 16: each codec's decode of the other's codestream is
   sample-exact, and both decoders agree exactly on the same codestream. That
   run replaces the earlier fo-dicom fixture pass, which predated the 9/7 gain
   corrections. RGB and profile-matrix coverage remains a follow-up.

The public registry keeps one JPEG 2000 family entry point. The classic and
HTJ2K codec types remain inside the same crate. The released `radicom` boundary
is aligned with the generated dictionary and the DICOM `.201/.202/.203`
assignments.

The native matrix results above predate the `radicom 0.3` upgrades. These upgrades
re-run the portable workspace tests, including HTJ2K boundary checks, without
claiming a new native-reference matrix run.

On Windows x64, a subsequent public DICOM run against fo-dicom.Codecs revision
`d026cec` covered 298 lossless, 298 RPCL lossless, and 255 lossy frame and
parameter combinations. The decoders produced identical pixel bytes in both
directions for all 851 combinations. All 596 lossless reconstructions matched
the source. Both encoders produced at most one alignment byte after EOC in
this run. Among 51 original HTJ2K frames, three had excess trailing data.
The largest tail occupied 1,015,088 bytes in a 2,097,152-byte frame with
a 1,082,064-byte codestream. The decoder accepts trailing data after a
structurally validated EOC.

The reference bridge retained compressed color labels or used a different
component precision in some cases. Pixel agreement and DICOM metadata
conformance are assessed separately. A separate signed 8-bit monochrome
fixture had 8,192 differing samples out of 16,384 in each lossless
cross-decoding direction. Rust restored its own signed source exactly.

The Windows x64 single-worker run on an Intel Core i5-9400 compared the
eight-quad cleanup kernels and streamed forward 9/7 row lifting with OpenJPH
from the same reference revision. The table counts DICOM configurations
after three paired rounds and retesting configurations that crossed the
1.05 time-ratio limit. Each syntax had 120 encoding configurations with
different effective reference precision, excluded from the encoding gate.
All 851 configurations had a shared input for decoding.

| Syntax | Encode pass / fail / inconclusive | Decode pass / fail / inconclusive |
| --- | --- | --- |
| .201 | 40 / 123 / 15 | 91 / 207 / 0 |
| .202 | 42 / 120 / 16 | 91 / 207 / 0 |
| .203 | 36 / 99 / 0 | 53 / 191 / 11 |

For a 1920 by 1080 lossy RGB frame, mean Rust encoding time fell from
68.93 ms with eight-quad cleanup alone to 46.68 ms with the RGB input and
wavelet changes. OpenJPH took 32.05 ms. For a 1024 by 1024 lossy RGB frame
the corresponding times were 30.72, 18.92, and 13.02 ms. The largest
remaining decode ratio was 1.971 on lossy RGB.

Fresh performance and interoperability acceptance uses the dedicated
[HTJ2K workflow](../development/codec-performance-validation.md#htj2k-workflow),
including structural inspection of padding and a shared decode input.
