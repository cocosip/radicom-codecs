# DICOM Codec Performance and Validation

## Order of Work

Proceed in this order. Complete performance, correctness, interoperability,
and regression checks for all transfer syntaxes in each family before moving
to the next family.

| Order | Family | Transfer syntaxes | fo-dicom.Codecs reference |
| --- | --- | --- | --- |
| 1 | RLE | RLE Lossless | Managed C# implementation in `DicomRleCodec.cs` |
| 2 | JPEG | Process 1, Process 2/4, Process 14, Process 14 SV1 | libjpeg-turbo |
| 3 | JPEG-LS | Lossless, Near-Lossless | CharLS |
| 4 | JPEG 2000 | Lossless, Lossy | OpenJPEG |
| 5 | HTJ2K | Lossless, Lossless RPCL, Lossy | OpenJPH |

Use the [standard validation workflow](#standard-validation-workflow) for RLE,
JPEG, JPEG-LS, and JPEG 2000. Use the [HTJ2K workflow](#htj2k-workflow) for its
three transfer syntaxes. Run JPEG 2000 and HTJ2K from extraction through
interoperability under these workflows to establish fresh results.

## JPEG 2000 AVX2

JPEG 2000 Lossless and Lossy enable AVX2 by default on supported x86 and
x86-64 CPUs. The default requires no environment variable or codec option.
The codec reads `RADICOM_J2K_AVX2` on its first JPEG 2000 SIMD dispatch and
caches the setting for the process. Set it to `0` before launching the process
to disable AVX2. The fallback can still use SSE2 wavelet lifting and SSE4.1
sample rounding and RGB packing. HTJ2K selects its kernels through runtime
CPU detection.

For SIMD comparisons, run the same Release binary in separate processes with
AVX2 enabled and disabled for the two JPEG 2000 transfer syntaxes. Use
identical inputs and codec settings and report both timings against the same
pinned OpenJPEG build. Apply the performance gate to each case and direction
for both Lossless and Lossy. With AVX2 enabled, Rust must take less time than
OpenJPEG (Rust/reference < `1.00`). With AVX2 disabled, Rust may take up to
5% longer (Rust/reference ≤ `1.05`). Benchmark HTJ2K with automatic dispatch.

## Shared Input and Timing Rules

- Extract Pixel Data once from the project's reference DICOM corpora and any
  additional DICOM test directories supplied for the run. Save one raw buffer
  per frame, including every frame in multi-frame files. Keep frames with
  different content even when their dimensions match. Decode an already
  compressed source once and record its source transfer syntax and the decoder
  revision.
- Record the sample ID, corpus-relative name, frame index, Rows, Columns,
  Samples per Pixel, Bits Allocated, Bits Stored, High Bit, Pixel
  Representation, Photometric Interpretation, Planar Configuration, byte
  order, pixel byte count, and SHA-256. Include any palette or other metadata
  required to reproduce the frame's layout.
- Apply byte-order conversion, plane reordering, and unused-bit handling once
  during extraction. Preserve the sample values, signedness, and color
  interpretation. Check the input length, SHA-256, and metadata before each
  implementation runs. Rebuild both baselines when the corpus or extraction
  rules change.
- List each frame, transfer syntax, and parameter configuration as a separate
  case. Cover small and large frames, bit depths, grayscale and color,
  signedness, and multi-frame data as supported. Record the effective codec
  options, including quality, subsampling, Huffman strategy, predictor, point
  transform, restart interval, NEAR, decomposition levels, code blocks, layers,
  and progression order where applicable. Give default and custom settings
  separate rows.
- Build both implementations in Release mode on the same machine. Record
  architecture, toolchains, source revisions, native-library build options,
  and active SIMD paths. Pin both to the same logical CPU and verify that each
  codec, including the native library, uses one worker.
- Time one implementation per process. Finish its entire series and wait for
  the last process to exit before starting the other implementation. Keep the
  case order, warm-up, and iteration counts equal. Run builds, tests, data
  preparation, and other benchmarks outside the timing window. Record process
  start and end times, the power mode, and the order in which each pair runs.
  Alternate which implementation runs first across the three round pairs.
- Time operations on preloaded buffers. Do DICOM parsing, disk I/O, process
  startup, hashing, and comparisons outside the timed interval. Align what
  counts as color conversion, packing, allocation, copying, and release.
  Document differences in buffer ownership or reuse when comparing existing
  entry points.
- Benchmark JPEG 2000 and HTJ2K against the native OpenJPEG and OpenJPH
  entry points from the pinned fo-dicom.Codecs revision. Exercise the public
  DICOM transcoders during interoperability checks.
- Start with three independent process rounds per implementation and at least
  ten measured operations per case per round after warm-up. Batch short
  operations equally on both sides. Save each round's elapsed time and
  operation count.

## Standard Validation Workflow

1. **Benchmark encoding.** Time Rust and the reference on the same raw
   Pixel Data and settings. Compare arithmetic mean time per operation across
   rounds. Weight round means by operation count when counts differ.
2. **Check the encoded bytes.** Outside the timer, compare the complete
   encoded frame payloads directly and record their lengths, SHA-256 values,
   and first differing byte, if any. Apply the same frame boundaries to both
   payloads. Inspect DICOM fragment headers and container alignment separately.
   Byte equality is required before saving one shared codestream for the
   decode benchmark. Save both artifacts when this check fails and resolve
   the difference before recording a formal decode result for that case.
3. **Check the decoded bytes.** Both implementations load the shared
   codestream and verify its length and SHA-256. Decode to the same bit depth,
   signedness, color space, planar layout, and byte order. Compare all bytes
   and check the output dimensions and length. For lossless syntaxes, also
   compare with the extracted source Pixel Data.
4. **Benchmark decoding.** Time both implementations on the same preloaded
   shared codestream. Divide each round's elapsed time by its operation count.
   Take the median of the resulting round times separately for Rust and the
   reference.
5. **Apply the performance gate.** For each case and direction, divide the
   Rust statistic by the corresponding reference statistic. Use the
   [JPEG 2000 AVX2 limits](#jpeg-2000-avx2) for its two benchmark runs. For
   the other codecs in this workflow a ratio of `1.05` or less passes. Follow the
   [retest procedure](#machine-variation-and-retests) if the result is unstable.
   After all applicable cases pass, run the [final checks](#retests-and-final-checks).

## HTJ2K Workflow

Older fo-dicom.Codecs HTJ2K output can contain substantial trailing data after
the end-of-codestream (EOC) marker, including nonzero bytes. Record the DICOM
file, encapsulated Pixel Data, and codestream sizes independently of codec
correctness and performance.

1. **Benchmark encoding with the shared timing rules.** Give Rust and OpenJPH
   the same raw frames and effective settings for each HTJ2K transfer syntax.
   Time their normal encoder outputs, including any work the implementation
   performs to produce its output. Compare the arithmetic mean using the
   same `1.05` limit.
2. **Inspect both outputs.** Preserve the original outputs. Record the file
   size when testing a DICOM file, the encapsulated frame size, the validated
   codestream length and SHA-256, and the location and length of any trailing
   bytes. Use DICOM frame boundaries and the HTJ2K tile-part lengths to locate
   EOC. Record fragment alignment and excess trailing bytes separately.
   Investigate malformed boundaries, unexpected trailing data, and
   incompatible codestream settings. Retain the complete DICOM output for
   interoperability checks.
3. **Freeze one input for decoding time.** Use the validated reference
   codestream payload as the shared input. Both decoders receive the same
   bytes and verified SHA-256. Keep DICOM parsing and padding handling
   outside the timer. Compare median decode time across independent rounds
   using the same `1.05` limit.
4. **Cross-decode the codestreams.** Feed each validated encoder output to
   both decoders. Require byte-identical Pixel Data from the two decoders
   for each codestream, with matching output metadata. Both lossless
   syntaxes must also restore the original pixels exactly. For the lossy
   syntax, record each encoder's reconstruction error against the source
   under the agreed settings. HTJ2K interoperability passes on valid structure,
   cross-decoding, and the applicable pixel checks. Encoded bytes may differ.
5. **Run final interoperability on the original DICOM outputs.** Exercise
   both directions with the padding and fragment layout that each encoder
   actually emits. Compare Pixel Data for each file and verify that both
   readers resolve the correct frame boundaries, including multi-frame
   inputs. Apply the regression checks below.

## Machine Variation and Retests

1. **Check the individual rounds.** Compare the absolute time per operation
   for both implementations and their ratio in each round pair. Investigate
   when ratios fall on both sides of the applicable limit, when the result changes with run
   order, or when the same reference build changes materially between runs.
   Check the recorded times against concurrent workloads, CPU frequency,
   thermal throttling, and power-mode changes when those observations are
   available.
2. **Replace a round pair when there is evidence of interference.** Keep both
   originals and record the affected case or time window, the observed event,
   and the replacement round. Once the machine is idle and stable, repeat the
   affected pair for both implementations with the same inputs and settings.
   Keep a slow round in the calculation if its only evidence of interference
   is the timing itself.
3. **Retest borderline cases on the same machine.** Use the same binaries,
   input hashes, logical CPU, and power mode. Run three fresh round pairs for
   the affected cases, with the first pair in reverse order and the remaining
   pairs alternating. Increase the operation count equally on both sides if
   the individual operations are short. If drift affects the entire series,
   repeat the full matrix in the same way.
4. **Report the original and retest results together.** Record absolute
   timings and ratios for each batch. Across valid rounds, use the
   operation-weighted mean for encoding and the median of per-operation
   times for decoding. If valid batches still disagree on whether a case meets
   its limit, report it as inconclusive and verify it in a stable measurement
   window before marking it as passed. A reproducible result that misses the
   limit remains a performance failure.

## Retests and Final Checks

- Report pass, fail, inconclusive, missing, and incompatible reference cases.
  Use aggregate performance figures to show trends. The acceptance gate
  applies to each frame, syntax, configuration, and direction.
- Optimize cases that remain above the tolerance. Rerun the family's full
  matrix and byte checks after changing codec behavior or performance.
- Test both public DICOM paths. Decode Rust-encoded files with fo-dicom and
  fo-dicom-encoded files with Rust. Check the transfer syntax, frame
  boundaries, Pixel Data, dimensions, bit depth, signedness, Photometric
  Interpretation, and Planar Configuration. Include existing streams and
  boundary parameters. Run formatting, Clippy, workspace tests, and rustdoc
  after the interoperability checks. Record which platforms were checked.
- Archive the extraction manifest, build and codec settings, input and
  codestream hashes, per-round data, summaries, byte differences, and
  interoperability results in the ignored `.interop/` directory. Exclude
  source DICOM files, extracted pixels, and patient metadata from shared
  replay packages.

## Notes from Earlier Tests

- Earlier RLE and JPEG-LS scripts alternated implementations in one process
  or timed each encoder's separate output. Classic JPEG's independent runner
  uses a shared codestream. Its earlier summaries used a mean for decoding,
  which can be recomputed as a median from saved per-round data. Verify
  the runner against this protocol before accepting its results.
- Very short operations on 3x3 and 32x32 images showed large single-round
  swings. Retain the round data and increase the batch size equally for
  both sides. Base product optimizations on codec rules and layouts that
  apply beyond a single test frame.
- Earlier classic JPEG runs used 4:4:4, optimized Huffman tables, and YCbCr
  output. The fo-dicom public defaults use 4:2:2 and RGB output for lossy
  color and standard Huffman tables for 8-bit sequential JPEG. Exact
  comparisons must align these settings. Matching libjpeg's integer inverse
  transform and edge handling changed some P1 and P2/4 output pixels
  compared with older Rust builds.
- For classic JPEG and JPEG-LS, the fo-dicom managed interface rejects some lossy PALETTE COLOR
  combinations. Rust supports them. Record index-plane comparisons
  separately from public-entry-point support and cross-decode the Rust
  codestream where the reference decoder accepts it.
- For JPEG 2000 and HTJ2K, classify inputs using the DICOM attribute tables.
  Monochrome permits signed samples. Color requires unsigned samples, and
  PALETTE COLOR requires a lossless-only syntax. Exercise signed RGB as an
  invalid encoder input. Compare signed 8-bit monochrome with the original
  signed samples, including negative values. Record any unsigned conversion
  by the reference bridge for that specific direction and build.
  [PS3.5 Table 8.2.4-1](https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_8.2.4.html)
  and [Table 8.2.14-1](https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_8.2.14.html).
- Check compressed YBR_RCT and YBR_ICT labels against the codestream MCT.
  After the inverse transform, native RGB samples require an RGB label.
  Report retained compressed labels separately from pixel differences.
  With MCT disabled, use the compressed Photometric Interpretation to
  distinguish RGB from YBR_FULL. For HTJ2K encoding timings also compare
  the per-component SIZ precision and quantization settings, especially
  for 12-bit samples stored in 16-bit words.
- For near-lossless JPEG-LS, check both byte equality on the shared
  codestream and the NEAR bound against the source. When signed samples
  cross the sign boundary, error measured on unsigned code values can
  differ from error measured on signed pixel values.

## Windows JPEG 2000 and HTJ2K Validation

The 2026-11-29 Windows x86-64 run used an Intel Core i5-9400, Rust 1.99.1,
and fo-dicom.Codecs revision `d026cecda31d5c0946e40e3ae4a4919a06260a66`
with OpenJPEG 2.5.4 and OpenJPH 0.21.2. Extraction produced 306 frames from
174 of 175 files. One RLE color file lacked Planar Configuration.

- The JPEG 2000 public comparison covered 555 configurations. Rust produced
  the OpenJPEG codestream byte for byte with AVX2 enabled and disabled. Each
  decoder reconstructed identical pixels, including exact source recovery
  for the lossless syntax. A separate whole-file replay covered 25 original
  JPEG 2000 files and four multi-frame outputs from the Rust and fo-dicom
  encoders. Rust with AVX2 on and off and fo-dicom agreed on every frame
  hash and decoded metadata record across the 29 files.
- The HTJ2K public comparison covered 298 Lossless, 298 Lossless RPCL, and
  255 Lossy configurations. Both cross-decode directions matched the
  reconstruction for the corresponding stream, and lossless pixels matched
  the source. Both decoders also agreed on all frame boundaries, pixel
  hashes and decoded metadata for 39 original and multi-frame test files.
- An additional signed 8-bit monochrome probe exercised every byte value.
  Both Rust lossless families preserved all 16,384 samples. For JPEG 2000,
  fo-dicom decoded the Rust stream exactly, but both decoders obtained the
  same incorrect pixels from the fo-dicom stream. For both HTJ2K lossless
  syntaxes, exactly 8,192 samples differed from the source in each
  cross-decode direction. The pinned OpenJPH bridge reads 8-bit input as
  unsigned and clamps its 8-bit decoded output to the unsigned range.
  These are separate reference-incompatible cases. All 16,384 samples also
  matched in both directions against standalone OpenJPEG and against OpenJPH
  through a test adapter that preserves signed 8-bit input and output.

### JPEG 2000 Frame Timings

Each direction covered 299 lossless and 256 lossy DICOM configurations,
represented by 266 distinct inputs. All 555 encoding configurations passed
with AVX2 on and off. All 555 decoding configurations passed with AVX2 off.
With AVX2 on, 554 decoding configurations passed the matrix and its first
retest. The last lossy frame passed a dedicated stable-window check.

| Syntax | Direction | Worst Rust/OpenJPEG, AVX2 on | Worst Rust/OpenJPEG, AVX2 off |
| --- | --- | ---: | ---: |
| Lossless | Encode | 0.913 | 0.921 |
| Lossy | Encode | 0.890 | 0.904 |
| Lossless | Decode | 0.967 | 0.988 |
| Lossy | Decode | 0.984 | 1.024 |

Process logs showed a signed-pixel probe overlapping part of the first
OpenJPEG decode round. All three backends repeated the 170 inputs whose
timings could overlap that window. The original round, its replacements,
and all retest timings are archived separately. One AVX2 lossy decode took
1.005 times the OpenJPEG time in the corrected first batch and 0.938 in the
retest. Two further batches of three round pairs used 150 operations per
process and opposite starting orders. Every ratio was between 0.956 and
0.964. The table reports worst ratios across DICOM configurations using
the full matrix and its first retest.

### HTJ2K Frame Timings

The single-worker Windows run pinned both implementations to logical CPU 4
in the high-performance power plan. The table expands timings for identical
inputs to the public DICOM configurations they represent. Each comparable
configuration received three round pairs. Cases crossing the limit between
rounds received three additional pairs in reverse starting order. The last
column gives the largest Rust/OpenJPH time ratio for each group.

| Syntax | Direction | Pass (≤1.05) | Fail | Inconclusive | Incompatible settings | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Lossless | Encode | 166 | 0 | 12 | 120 | 1.030 |
| Lossless RPCL | Encode | 177 | 0 | 1 | 120 | 1.034 |
| Lossy | Encode | 135 | 0 | 0 | 120 | 0.997 |
| Lossless | Decode | 154 | 137 | 7 | 0 | 1.314 |
| Lossless RPCL | Decode | 141 | 125 | 32 | 0 | 1.309 |
| Lossy | Decode | 144 | 60 | 51 | 0 | 1.141 |

All 491 comparable encoding and 851 decoding configurations have timings.
For the other 360 encoding comparisons, the reference used different SIZ
precision or quantization settings. Their shared-stream decoding comparisons
remain applicable. This build missed the per-configuration speed gate.

An independent OpenJPH adapter separated the 16-bit DICOM storage width
from the 12- or 14-bit SIZ precision for those 360 configurations. Across
144 distinct inputs, both encoders produced matching SIZ, COD and QCD
settings. The Rust and native decoders reconstructed identical pixels from
both encoder outputs. All 96 lossless inputs also matched the source.
The initial equal-precision timing passed 355 of 360 configurations. Two
additional three-round batches with opposite starting orders repeated the
five configurations above the limit. Two lossless configurations passed in
both batches. Two lossy configurations crossed the limit between batches.
One lossy configuration stayed above the limit at 1.117 and 1.121.

Before the fused RGB8 path, direct code-block reconstruction and batched
cleanup writes, 204 encoding and 272 decoding configurations passed. The
worst ratios were 1.591 and 1.836, respectively. The build with batched
cleanup writes passed 355 encoding and 394 decoding configurations, with
22 inconclusive configurations in each direction.

An earlier build fused horizontal analysis with row reordering, skipped
uniform-row lifting work and subthreshold code blocks on lossy encode,
placed decoded subband rows at their vertical synthesis positions, packed
irreversible monochrome samples directly, and used BMI2 to remove MagSgn
stuffed bits. All 491 comparable encoding configurations passed. Decoding
passed 315 of 851, with 495 above the limit and 41 inconclusive after
retesting. The worst decode ratio fell from 1.631 to 1.405. Both public
cross-decode directions passed all 851 configurations, and both readers
agreed on all 39 whole-file checks. Direct AVX2 packing of reversible
monochrome samples raised decode passes to 348 and lowered the worst ratio
to 1.360 in the subsequent matrix. That run passed 385 comparable encoding
configurations, with 10 above the limit and 96 inconclusive. Both public
cross-decode directions and the 39 whole-file comparisons passed again.

Generating the VLC and UVLC decode tables at compile time passed 357 decoding
configurations and reduced the worst decode ratio to 1.308. The subsequent
build generated the encode VLC tables at compile time and packed reversible
subband samples within the AVX2 cleanup loop. After retesting, 472 encoding
and 366 decoding configurations passed. The build in the table also
reconstructs incomplete AVX2 cleanup groups directly into the wavelet plane.
Decoding passed 439 configurations, with 322 above the limit and 90
inconclusive. Both public cross-decode directions passed all 851
configurations, and both readers agreed on the 39 whole-file comparisons.

The next build combined reading 16-bit monochrome words and normalizing
them into the irreversible wavelet plane. All 360 equal-precision encoding
comparisons passed against the independent OpenJPH adapter. The previously
over-limit lossy frame passed at 0.979 and 0.984 in two retests with
opposite starting orders and 30 operations per round. Both decoders agreed
on the 144 distinct inputs, and all 96 lossless inputs matched the source.

In the same build, 488 of the 491 bridge-compatible encoding configurations
passed the initial validation and three required stable-window retests. Each
of the three passed both additional batches of three round pairs with opposite
starting orders and 30 operations per round. The largest retest ratio was
1.006. Together with the 360 equal-precision adapter comparisons, all 851
encoding configurations passed their applicable benchmark.

The bridge decode matrix passed 350 of 851 configurations, with 428 above
the limit and 73 inconclusive.
The largest decode ratio was 1.469. Both public cross-decode directions
passed all 851 configurations. Both readers agreed on all 39 whole-file
comparisons.

The next build enables BMI2 for the MEL and VLC readers on supporting CPUs.
The same Windows matrix passed 538 of 851 decode configurations, with 211
above the limit and 102 inconclusive after retesting.

| Syntax | Decode passes (≤1.05) | Fail | Inconclusive | Worst Rust/OpenJPH |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 180 | 78 | 40 | 1.165 |
| Lossless RPCL | 198 | 84 | 16 | 1.158 |
| Lossy | 160 | 49 | 46 | 1.099 |

All 491 bridge-compatible encoding configurations passed. The nine configurations
that needed a stable-window encoding retest shared one timed input. Its two
batches of three round pairs with opposite starting orders and 30 operations
per round measured Rust/OpenJPH ratios of 0.999 and 1.026. Both public
cross-decode directions passed all 851 configurations. The two readers
agreed on all 39 original and multi-frame file comparisons.

Validating the VLC scratch layout once per code block removed the per-quad
scratch bounds checks. In two paired pilot runs with opposite starting orders,
all 34 decoded outputs matched OpenJPH. The median per-configuration Rust
time fell by 3.2% and 4.6% against the preceding Rust build.

In the full Windows matrix, 695 of 851 decode configurations met the 1.05
limit after retesting. The largest ratio was on the 852 × 1100 palette-color
frame `original-070-000`.

| Syntax | Decode passes (≤1.05) | Fail | Inconclusive | Worst Rust/OpenJPH |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 242 | 44 | 12 | 1.230 |
| Lossless RPCL | 233 | 46 | 19 | 1.237 |
| Lossy | 220 | 15 | 20 | 1.077 |

All 491 bridge-compatible encoding configurations passed. The RPCL case
that crossed the limit in the full matrix measured between 0.975 and 1.010
in two independent three-round batches with opposite starting orders.
The 360 equal-precision adapter configurations also passed in this build.
Both cross-decode directions with the adapter recovered identical pixels.
Both public cross-decode directions matched all 851 configurations and
both readers agreed on all 39 whole-file comparisons. The standalone native
references also matched all 16,384 signed 8-bit samples in each direction.

The subsequent build used fewer AVX2 shuffles and shifts in MagSgn
reconstruction. Its Windows matrix and the first retest yielded these counts.
The encode counts cover the 491 configurations with matching bridge settings.

| Syntax | Encode pass | Encode fail | Encode inconclusive | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lossless | 158 | 13 | 7 | 220 | 38 | 40 |
| Lossless RPCL | 153 | 3 | 22 | 221 | 34 | 43 |
| Lossy | 135 | 0 | 0 | 216 | 11 | 28 |

Two additional batches repeated the six slowest distinct inputs per
direction with 30 operations per round and opposite starting orders.
All six encode inputs and five of the six decode inputs exceeded 1.05
in both batches. The lossless palette-color decode of
`original-070-000` measured 1.360 and 1.271 times the OpenJPH time.
The lossless RGB encode of `original-118-000` measured 1.887 and 1.695.
System counters sampled after the timing series showed sustained background
load on the pinned CPU. These batches remain archived as diagnostics.

On eight of the slow RGB encoding configurations, the 5/3 transform
accounted for about 39–43% of Rust encode time in a separate instrumented
build. RGB input preparation and release accounted for about 26–31%, and
AVX2 cleanup for about 24–26%. The decoder profiles for the slow palette
and RGB frames showed most time in VLC and MagSgn. Candidate changes to
those kernels, RGB input preparation, and 5/3 lifting preserved the outputs
in their pilot runs. Their timings varied with run order, so they remained
in the local harness. Both cross-decode directions passed all 851 public
configurations on the subsequent build, and both readers agreed on the 39
whole-file checks.

The reversible encoder then kept low and high wavelet rows interleaved through
cleanup. It performs horizontal lifting as soon as the preceding odd row and
the current even row have finished vertical lifting. In a pinned diagnostic
process alternating the two layouts, eight slow Lossless and Lossless RPCL RGB
configurations took 3.0–10.2% less wall time than the packed layout. The two
layouts produced byte-identical codestreams. The Windows build with interleaved
analysis passed all 851 public cross-decode cases in each direction and all 39
whole-file comparisons.

The per-frame matrix for this build measured 491 bridge-compatible encoding
configurations and 851 decoding configurations. The table includes the
three-round retest for configurations near the 1.05 limit.

| Syntax | Encode pass | Encode fail | Encode inconclusive | Decode pass | Decode fail | Decode inconclusive | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Lossless | 176 | 0 | 2 | 221 | 56 | 21 | 1.184 |
| Lossless RPCL | 159 | 0 | 19 | 209 | 58 | 31 | 1.151 |
| Lossy | 119 | 0 | 16 | 223 | 9 | 23 | 1.067 |

Each of the 37 inconclusive encode configurations ran within the limit in the
retest and crossed it in the initial batch. The largest decode ratios for
both lossless syntaxes came from the 852 × 1100 palette-color frame
`original-070-000`. The standalone OpenJPH adapter matched all 16,384 signed
8-bit monochrome samples in both directions for both lossless syntaxes.
All 360 additional equal-precision encoding configurations met the limit.
Both cross-decode directions matched pixel for pixel with that adapter.

The next encoder fused the vertical prediction and update for interior 5/3
rows. In the paired diagnostic, all eight Lossless and Lossless RPCL RGB
configurations produced byte-identical codestreams and took 3.7–5.5% less
wall time. An eight-bit lookup for later-row UVLC pairs reduced decode time
on `original-070-000` by 1.4% for Lossless and 2.3% for Lossless RPCL in a
separate paired diagnostic. Longer UVLC words use the prefix and suffix
decoder. The build with both changes passed all 851 public cross-decodes in
each direction and all 39 whole-file comparisons. The standalone reference
also matched all signed 8-bit monochrome samples in both directions.

After the three-round retest, all 491 bridge-compatible encoding
configurations passed. All 360 additional same-precision adapter
configurations also passed and cross-decoded sample for sample in both
directions. Two batches repeated six distinct adapter inputs with opposite
starting orders. Every ratio in both batches was at most 0.990.

| Syntax | Encode pass (bridge + adapter) | Decode pass | Decode fail | Decode inconclusive | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Lossless | 178 + 120 | 230 | 40 | 28 | 1.157 |
| Lossless RPCL | 178 + 120 | 229 | 32 | 37 | 1.139 |
| Lossy | 135 + 120 | 249 | 0 | 6 | 1.056 |

The worst decode ratios use the combined measurement where a retest ran.
Both lossless maxima came from the palette-color frame `original-070-000`.

A prototype reused an AVX2 gather for two adjacent short MagSgn fields.
It matched all 851 public cross-decodes in each direction and all 39
whole-file comparisons. The Windows timing matrix yielded 632 passing
decode configurations, 67 over the limit and 152 inconclusive. In two
additional batches with the frozen binaries and opposite starting orders,
the prototype's median time relative to the previous Rust build was
1.007 and 1.012 across 18 decode inputs. The palette-color RPCL input
`original-070-000` took 4.4% and 6.0% longer. This prototype remains in
the local harness.

The next build replaced the decoder's batched MEL run queue with a table
indexed by the current state and six lookahead bits. The transition test
covers all 832 state and prefix combinations. The Windows run passed all
851 encoding configurations, including 360 using the same-precision
OpenJPH adapter. The largest ratio was 0.984 in the bridge matrix and 1.009
in the two additional adapter retests. Both public cross-decode directions
matched all 851 cases, both readers agreed on all 39 whole-file comparisons,
and the standalone references matched all signed 8-bit probe samples.

The three initial decode pairs passed 849 of 851 configurations. After the
borderline retest, 811 passed, one failed, and 39 were inconclusive. Two
further batches of three pairs with opposite starting orders repeated 14
distinct inputs with at least 30 operations per round. The counts below
include those additional stable-window checks.

| Syntax | Encode pass | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 298 | 286 | 9 | 3 |
| Lossless RPCL | 298 | 283 | 11 | 4 |
| Lossy | 255 | 255 | 0 | 0 |

The two additional batches both exceeded 1.05 for four distinct reversible
RGB inputs. The largest ratios in those batches were 1.115 and 1.241.
The two measurements for the 852 × 1100 palette-color frame
`original-070-000` fell on opposite sides of the limit in each lossless
syntax. This build missed the per-configuration decode gate.

The RGB8 decoder now packs each completed pair of rows during the final
reversible 5/3 synthesis level. Paired diagnostics matched the decoded bytes
on all 22 inputs and reduced wall time by 1.4–4.7% on four previously slow
inputs. The portable regression exercises odd and even dimensions, vector
tails, zero, one, and three decomposition levels, and both MCT settings.

The Windows matrix for this build included two additional three-round series
in opposite orders for 93 distinct decode inputs. The table applies the
additional series to the DICOM configurations that share those inputs.

| Syntax | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: |
| Lossless | 281 | 1 | 16 |
| Lossless RPCL | 271 | 0 | 27 |
| Lossy | 244 | 0 | 11 |

Lossless RGB `original-120-000` measured 1.080 and 1.055 times the OpenJPH
time in the additional series. Both palette inputs, `original-070-000` and
`original-071-000`, crossed the limit between the two orders for Lossless
and Lossless RPCL. The CPU activity samples include sustained load on the
pinned processor. The initial series, the borderline retest, and both
additional series remain available in the local harness.

The next decoder build keeps two reconstructed row pairs live during the
final 5/3 synthesis level for unsigned 8-bit RGB and single-component
frames. It also applies the vertical 9/7 gain as the horizontal synthesis
interleaves samples. Paired Rust comparisons produced byte-identical
output. The single-component change reduced wall time by 0.9–3.9% across
12 inputs. The 9/7 change reduced wall time by 1.1–2.8% across 11 inputs.
The workspace regression covers single-component and RGB row boundaries,
AVX2 tails, and RGB with and without a component transform.

For reversible RGB8, the final 5/3 synthesis can also keep its rows in
16-bit buffers and pack samples with signed saturation after the inverse
component transform. It checks the horizontal samples before narrowing.
If a row exceeds the range that keeps vertical synthesis and the component
transform exact, reconstruction restarts with 32-bit rows. A paired Rust
comparison matched every output byte across eight inputs and reduced decode
time by 2.8% and 3.3% for the Lossless and Lossless RPCL codestreams of
`original-118-000`.

#### Accepted Windows HTJ2K frame timings

The 2026-11-30 Windows x86-64 run used OpenJPH 0.21.2 and the same
fo-dicom.Codecs revision and corpus. It timed 491 encodes through the native
bridge and 360 through the equal-precision adapter. All 851 shared-stream
decodes used the native bridge. The ratios include valid initial and repeat
rounds. Eight distinct decode inputs needed two additional batches with
opposite starting orders. Both batches passed for all eight. Their largest
batch ratio was 0.993. The initial and repeat measurements are retained in
the local harness.

| Syntax | Encode pass | Worst encode ratio | Decode pass | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: |
| Lossless (.201) | 298/298 | 0.964 | 298/298 | 1.040 |
| Lossless RPCL (.202) | 298/298 | 0.959 | 298/298 | 1.012 |
| Lossy (.203) | 255/255 | 0.997 | 255/255 | 1.019 |

The same release build passed all 851 public DICOM configurations in each
cross-decode direction. Both lossless syntaxes restored the source pixels
in all 596 configurations. Both readers agreed on metadata and frame hashes
in all 39 whole-file checks, including multi-frame files. The signed 8-bit
lossless probe recovered all 16,384 samples in both directions against
standalone OpenJPH. The pinned fo-dicom bridge still differed from the source
in 8,192 samples in each cross-decode direction for both lossless syntaxes.
When decoding the Rust codestreams, the bridge clamped all negative samples
to zero. The bridge's encoder read the negative source bytes as unsigned
values, which the Rust decoder clamped to the signed 8-bit maximum of 127.

A separate check removed the bytes after the structural EOC from three
historical files. The removed tails measured 1,015,088 bytes for each
lossless syntax and 438,786 bytes for Lossy. Both readers produced identical
pixels and metadata before and after trimming. Each signed 8-bit test stream
originally had one zero alignment byte. Appending 65,536 bytes after EOC
preserved both the pixels and the signed-sample differences. All 851 current
outputs from each encoder contained at most one zero alignment byte after EOC.

## Running the Checks

Build the reference libraries from a pinned fo-dicom.Codecs revision. Pass the
reference source directory and the paths of any additional DICOM test
directories to the local validation harness. The caller chooses the number,
names, and locations of the additional directories for each run. Record each
input path and its corpus identifier in the local run configuration. Prepare
the frame manifest and buffers described above and share them between both
implementations. External-reference harnesses and private corpora are maintained
locally and require setup on each machine.

The repository provides portable regression checks for every codec family.
Run them from the repository root.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
```

For whole-dataset transcode timing, see the
[Compression-speed benchmark](compression-benchmark.md).
