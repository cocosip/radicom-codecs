# DICOM Codec Performance and Validation

## Order of Work

Proceed in this order. Complete performance, correctness, interoperability, and regression checks for all transfer syntaxes in each family before moving to the next family.

| Order | Family | Transfer syntaxes | fo-dicom.Codecs reference |
| --- | --- | --- | --- |
| 1 | RLE | RLE Lossless | Managed C# implementation in `DicomRleCodec.cs` |
| 2 | JPEG | Process 1, Process 2/4, Process 14, Process 14 SV1 | libjpeg-turbo |
| 3 | JPEG-LS | Lossless, Near-Lossless | CharLS |
| 4 | JPEG 2000 | Lossless, Lossy | OpenJPEG |
| 5 | HTJ2K | Lossless, Lossless RPCL, Lossy | OpenJPH |

Use the [standard validation workflow](#standard-validation-workflow) for RLE, JPEG, JPEG-LS, and JPEG 2000. Use the [HTJ2K workflow](#htj2k-workflow) for its three transfer syntaxes. Run JPEG 2000 and HTJ2K from extraction through interoperability under these workflows to establish fresh results.

## fo-dicom.Codecs Reference Build

The reference is fo-dicom.Codecs [`d026cecda31d5c0946e40e3ae4a4919a06260a66`](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/d026cecda31d5c0946e40e3ae4a4919a06260a66). It vendors OpenJPEG 2.5.4 and OpenJPH 0.32.0. Older releases could put pooled array capacity into the DICOM fragment instead of the bytes written by the encoder. This produced large tails after EOC, sometimes with nonzero bytes left by a previous renter. The pinned revision includes the upstream fix that copies exactly the native result before returning the rented array. [Upstream fix `56a2da0`](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/56a2da0)

The local HTJ2K reference changes span the managed C# codec and its C++ bridge to OpenJPH. The bridge takes the output capacity and sample storage width explicitly, supports signed samples and planar input, and reconstructs into the declared Bits Stored range. The managed codec retries with a larger buffer when needed. The source appendix contains all four production files and the C# regression test. [HTJ2K reference source](reference-sources/fo-dicom-codecs/htj2k.md)

Enter the location of a clean fo-dicom.Codecs checkout and select the pinned revision.

```powershell
$foCodecs = (Resolve-Path -LiteralPath (Read-Host 'fo-dicom.Codecs checkout') -ErrorAction Stop).Path
git -C $foCodecs switch --detach d026cecda31d5c0946e40e3ae4a4919a06260a66
if ($LASTEXITCODE -ne 0) { throw 'Unable to select the reference revision.' }
```

Replace the four production files with their full contents from the source appendix using the listed checkout-relative paths. For an existing reference checkout, compare those files against the appendix before reusing it. Use a Visual Studio Developer PowerShell with the indicated Windows SDK and x64 toolset installed for the native build.

```powershell
$nativeProject = Join-Path $foCodecs 'Native/Windows64/build_x64/Dicom.Native.vcxproj'
msbuild $nativeProject /t:Rebuild /p:Configuration=Release /p:Platform=x64 /p:PlatformToolset=v143 /p:VCToolsVersion=14.44.35207 /p:WindowsTargetPlatformVersion=10.0.26100.0
if ($LASTEXITCODE -ne 0) { throw 'The reference native build failed.' }
$nativeDll = Join-Path $foCodecs 'Native/Windows64/build_x64/bin/x64/Release/Dicom.Native/Dicom.Native.dll'
Get-FileHash $nativeDll -Algorithm SHA256
```

Build the public reference harness in Release from that checkout's `Codec/*.cs` with .NET 10, fo-dicom 5.2.6, CommunityToolkit.HighPerformance 8.4.0 and unsafe code enabled. Stage the rebuilt native DLL next to the harness and register `NativeTranscoderManager`. Use the managed HTJ2K codec and native library from the same source snapshot. Record the base revision, the four production file hashes, the DLL hash and the build options.

Locate structural EOC before measuring the tail. An odd codestream length requires one zero DICOM alignment byte. A larger tail or a nonzero alignment byte fails the output check. Keep the original files for cross-decoding through both public DICOM transcoders.

## JPEG 2000 SIMD (AVX2 / NEON)

Every hand-written JPEG 2000 kernel has an AVX2 backend on x86/x86-64 and a NEON backend on AArch64. Both are enabled by default and need no codec option: the x86 backend requires AVX2 at runtime, while AArch64 always has Advanced SIMD in its baseline, so the NEON backend is selected at compile time with no CPU detection.

The codec reads `RADICOM_J2K_SIMD` on its first JPEG 2000 SIMD dispatch and caches the setting for the process. Set it to `0` before launching the process to disable the vector kernels; the pre-NEON name `RADICOM_J2K_AVX2` is still honoured with the same meaning. The x86 fallback can still use SSE2 wavelet lifting and SSE4.1 sample rounding and RGB packing. HTJ2K selects its kernels through the same dispatch.

The scalar and vector paths produce byte-identical output, so the switch only changes timing. That is what makes it usable as the A/B control below and as the way to keep the scalar paths covered on AArch64, where the vector backend is otherwise always present; the `arm64` CI job re-runs the codecs with `RADICOM_J2K_SIMD=0` for exactly that reason.

For SIMD comparisons, run the same Release binary in separate processes with the vector kernels enabled and disabled for the two JPEG 2000 transfer syntaxes. Use identical inputs and codec settings and report both timings against the same pinned OpenJPEG build. Apply the performance gate to each case and direction for both Lossless and Lossy. With the kernels enabled, Rust must take less time than OpenJPEG (Rust/reference < `1.00`). With them disabled, Rust may take up to 5% longer (Rust/reference ≤ `1.05`). Benchmark HTJ2K with automatic dispatch.

## Shared Input and Timing Rules

- Extract Pixel Data once from the project's reference DICOM corpora and any additional DICOM test directories supplied for the run. Save one raw buffer per frame, including every frame in multi-frame files. Keep frames with different content even when their dimensions match. Decode an already compressed source once and record its source transfer syntax and the decoder revision.
- Record the sample ID, corpus-relative name, frame index, Rows, Columns, Samples per Pixel, Bits Allocated, Bits Stored, High Bit, Pixel Representation, Photometric Interpretation, Planar Configuration, byte order, pixel byte count, and SHA-256. Include any palette or other metadata required to reproduce the frame's layout.
- Apply byte-order conversion, plane reordering, and unused-bit handling once during extraction. Preserve the sample values, signedness, and color interpretation. Check the input length, SHA-256, and metadata before each implementation runs. Rebuild both baselines when the corpus or extraction rules change.
- List each frame, transfer syntax, and parameter configuration as a separate case. Cover small and large frames, bit depths, grayscale and color, signedness, and multi-frame data as supported. Record the effective codec options, including quality, subsampling, Huffman strategy, predictor, point transform, restart interval, NEAR, decomposition levels, code blocks, layers, and progression order where applicable. Give default and custom settings separate rows.
- Build both implementations in Release mode on the same machine. Record architecture, toolchains, source revisions, native-library build options, and active SIMD paths. Pin both to the same logical CPU and verify that each codec, including the native library, uses one worker.
- Use [interleaved timing](#interleaved-timing-on-a-shared-machine) for the Rust and reference comparison. For separate-process diagnostics, time one implementation per process. Finish its entire series and let the process exit before starting the other implementation. Keep the case order, warm-up, and iteration counts equal. Run builds, tests, data preparation, and other benchmarks outside the timing window. Record process start and end times, the power mode, and the order in which each pair runs. Alternate which implementation runs first across the three round pairs.
- Time operations on preloaded buffers. Do DICOM parsing, disk I/O, process startup, hashing, and comparisons outside the timed interval. Align what counts as color conversion, packing, allocation, copying, and release. Document differences in buffer ownership or reuse when comparing existing entry points.
- Benchmark JPEG 2000 and HTJ2K against the native OpenJPEG and OpenJPH entry points from the pinned fo-dicom.Codecs revision. Exercise the public DICOM transcoders during interoperability checks.
- Start with three independent process rounds per implementation and at least ten measured operations per case per round after warm-up. Batch short operations equally on both sides. Save each round's elapsed time and operation count.

### Interleaved timing on a shared machine

Use one worker process and pin it to one logical CPU. Load both the reference and Rust adapters into that process. Invoke them synchronously from the same thread, one at a time. Before each case, warm up both sides and verify their output hashes. Pass the same preloaded input and operation count to both sides of each pair. Start with a target batch length of about 20 ms for the slower implementation, or one operation when a frame takes longer. Reverse the starting side between consecutive batches and independent rounds. Use separate worker processes for Rust with AVX2 enabled and disabled, each paired with OpenJPEG. The 2026-12-01 run used logical CPU 4, affinity mask `0x10`, and the Windows High Performance plan.

Save wall time, thread CPU time, order, and count for every batch. CPU time can help identify preemption. Use elapsed wall time to calculate the performance gate. Sum the batches for each implementation within a round before calculating the weighted encode mean or median of decode round means. Close spacing reduces exposure to changes in background load between measurements. Shared caches, memory bandwidth and scheduling can still affect either batch. Report separate-process and interleaved series independently. If their threshold classifications disagree, record the case as inconclusive and repeat it under a stable configuration.

The 2026-12-01 JPEG 2000 pilot reused the same inputs and binaries for 24 distinct comparisons. The median range of the three round ratios, expressed relative to each comparison's median ratio, decreased from 10.54% in separate processes to 2.53% with interleaving. The range decreased for 21 of the 24 comparisons.

### Align codestream comments for binary comparison

JPEG 2000 codestreams can include a COM marker (`0xFF64`). A difference in its text changes the full codestream bytes and hash. For classic JPEG 2000 (.90 and .91), the Rust encoder and the pinned OpenJPEG 2.5.4 build emit `Created by OpenJPEG version 2.5.4`. `RADICOM_HTJ2K_COM` applies to HTJ2K (.201, .202 and .203).

Rust defaults to `radicom-codecs <version>`. Cargo supplies the package version at build time. For HTJ2K binary tests, read the exact COM text from a reference codestream and set `RADICOM_HTJ2K_COM` before starting the Rust process. The process reads the variable on its first HTJ2K encode. For the pinned OpenJPH 0.32.0 build, use `OpenJPH Ver 0.32.0.`, including the final period.

```powershell
$env:RADICOM_HTJ2K_COM = 'OpenJPH Ver 0.32.0.'
target/release/radicom-codec-benchmarks.exe compare benchmarks/fixtures `
    .interop/benchmarks-native/radicom-native-bench.exe 10 htj2k_lossless
Remove-Item Env:RADICOM_HTJ2K_COM
```

The [standalone benchmark](#standalone-frame-benchmark) and `radicom-compress` both honour the variable.

With the comments aligned, require byte-for-byte equality of the complete codestreams through structural EOC, including COM. Record the original SHA-256, lengths and first differing offset. Check the encapsulated Pixel Data and fragment alignment. Decode each encoder's original DICOM with both public decoders. Require byte-identical native Pixel Data and matching layout for the same input codestream.

## Standard Validation Workflow

1. **Benchmark encoding.** Time Rust and the reference on the same raw Pixel Data and settings. Compare arithmetic mean time per operation across rounds. Weight round means by operation count when counts differ.
2. **Check the encoded bytes.** Outside the timer, compare the complete encoded frame payloads directly and record their lengths, SHA-256 values, and first differing byte, if any. Apply the same frame boundaries to both payloads. Inspect DICOM fragment headers and container alignment separately. Byte equality is required before saving one shared codestream for the decode benchmark. Save both artifacts when this check fails and resolve the difference before recording a formal decode result for that case.
3. **Check the decoded bytes.** Both implementations load the shared codestream and verify its length and SHA-256. Decode to the same bit depth, signedness, color space, planar layout, and byte order. Compare all bytes and check the output dimensions and length. For lossless syntaxes, also compare with the extracted source Pixel Data.
4. **Benchmark decoding.** Time both implementations on the same preloaded shared codestream. Divide each round's elapsed time by its operation count. Take the median of the resulting round times separately for Rust and the reference.
5. **Apply the performance gate.** For each case and direction, divide the Rust statistic by the corresponding reference statistic. Use the [JPEG 2000 SIMD limits](#jpeg-2000-simd-avx2--neon) for its two benchmark runs. For the other codecs in this workflow a ratio of `1.05` or less passes. Follow the [retest procedure](#machine-variation-and-retests) if the result is unstable. After all applicable cases pass, run the [final checks](#retests-and-final-checks).

## HTJ2K Workflow

Older fo-dicom.Codecs HTJ2K output can contain substantial trailing data after the end-of-codestream (EOC) marker, including nonzero bytes. Record the DICOM file, encapsulated Pixel Data, and codestream sizes independently of codec correctness and performance.

Apply the [COM alignment procedure](#align-codestream-comments-for-binary-comparison) before timing the HTJ2K encoder or comparing its output.

1. **Benchmark encoding with the shared timing rules.** Give Rust and OpenJPH the same raw frames and effective settings for each HTJ2K transfer syntax. Time their normal encoder outputs, including any work the implementation performs to produce its output. Compare the arithmetic mean using the same `1.05` limit.
2. **Inspect both outputs.** Preserve the original outputs. Record the file size when testing a DICOM file, the encapsulated frame size, the validated codestream length and SHA-256, and the location and length of any trailing bytes. Use DICOM frame boundaries and the HTJ2K tile-part lengths to locate EOC. Record fragment alignment and excess trailing bytes separately. Compare the original codestreams byte for byte through EOC with the test COM override in effect. Investigate malformed boundaries, unexpected trailing data, and incompatible codestream settings. Retain the complete DICOM output for interoperability checks.
3. **Freeze one input for decoding time.** Use the validated reference codestream payload as the shared input. Both decoders receive the same bytes and verified SHA-256. Keep DICOM parsing and padding handling outside the timer. Compare median decode time across independent rounds using the same `1.05` limit.
4. **Cross-decode the codestreams.** Feed each validated encoder output to both decoders. Require byte-identical Pixel Data from the two decoders for each codestream, with matching output metadata. Both lossless syntaxes must also restore the original pixels exactly. For the lossy syntax, calculate `max(abs(decoded_sample - source_sample))` separately for each encoder output. Compare decoder outputs byte for byte with zero tolerance, including for the lossy syntax.
5. **Run final interoperability on the original DICOM outputs.** Exercise both directions with the padding and fragment layout that each encoder actually emits. Compare Pixel Data for each file and verify that both readers resolve the correct frame boundaries, including multi-frame inputs. Apply the regression checks below.

For optimization, freeze the pre-change Rust encoder and decoder, the reference build, the input frames, and the effective settings. Compare the optimized encoder's codestream through structural EOC with the frozen Rust output byte for byte. Record raw hashes and the first differing offset. Record any encoder COM difference in historical or unaligned runs separately from the comparison using the same COM text. Require byte-identical decoded Pixel Data and layout from the frozen and optimized Rust decoders on the same codestreams. Check DICOM fragment alignment separately. An odd codestream length can produce one zero alignment byte after EOC. Any further bytes after EOC are a payload regression. A codestream difference requires investigation even if both decoders reconstruct the same pixels and pass interoperability.

## Machine Variation and Retests

1. **Check the individual rounds.** Compare the absolute time per operation for both implementations and their ratio in each round pair. Investigate when ratios fall on both sides of the applicable limit, when the result changes with run order, or when the same reference build changes materially between runs. Check the recorded times against concurrent workloads, CPU frequency, thermal throttling, and power-mode changes when those observations are available.
2. **Replace a round pair when there is evidence of interference.** Keep both originals and record the affected case or time window, the observed event, and the replacement round. Once the machine is idle and stable, repeat the affected pair for both implementations with the same inputs and settings. Keep a slow round in the calculation if its only evidence of interference is the timing itself.
3. **Retest borderline cases on the same machine.** Use the same binaries, input hashes, logical CPU, and power mode. Run three fresh round pairs for the affected cases, with the first pair in reverse order and the remaining pairs alternating. Increase the operation count equally on both sides if the individual operations are short. If drift affects the entire series, repeat the full matrix in the same way.
4. **Report the original and retest results together.** Record absolute timings and ratios for each batch. Across valid rounds, use the operation-weighted mean for encoding and the median of per-operation times for decoding. If valid batches still disagree on whether a case meets its limit, report it as inconclusive and verify it in a stable measurement window before marking it as passed. A reproducible result that misses the limit remains a performance failure.

## Retests and Final Checks

- Report pass, fail, inconclusive, missing, and incompatible reference cases. Use aggregate performance figures to show trends. The acceptance gate applies to each frame, syntax, configuration, and direction.
- Optimize cases that remain above the tolerance. Rerun the family's full matrix and byte checks after changing codec behavior or performance.
- Test both public DICOM paths. Decode Rust-encoded files with fo-dicom and fo-dicom-encoded files with Rust. Check the transfer syntax, frame boundaries, Pixel Data, dimensions, bit depth, signedness, Photometric Interpretation, and Planar Configuration. Include existing streams and boundary parameters. Run formatting, Clippy, workspace tests, and rustdoc after the interoperability checks. Record which platforms were checked.
- Archive the extraction manifest, build and codec settings, input and codestream hashes, per-round data, summaries, byte differences, and interoperability results in the ignored `.interop/` directory. Exclude source DICOM files, extracted pixels, and patient metadata from shared replay packages.

## Notes from Earlier Tests

- Earlier RLE and JPEG-LS scripts alternated implementations in one process or timed each encoder's separate output. Classic JPEG's independent runner uses a shared codestream. Its earlier summaries used a mean for decoding, which can be recomputed as a median from saved per-round data. Verify the runner against this protocol before accepting its results.
- Very short operations on 3x3 and 32x32 images showed large single-round swings. Retain the round data and increase the batch size equally for both sides. Base product optimizations on codec rules and layouts that apply beyond a single test frame.
- Earlier classic JPEG runs used 4:4:4, optimized Huffman tables, and YCbCr output. The fo-dicom public defaults use 4:2:2 and RGB output for lossy color and standard Huffman tables for 8-bit sequential JPEG. Exact comparisons must align these settings. Matching libjpeg's integer inverse transform and edge handling changed some P1 and P2/4 output pixels compared with older Rust builds.
- For classic JPEG and JPEG-LS, the fo-dicom managed interface rejects some lossy PALETTE COLOR combinations. Rust supports them. Record index-plane comparisons separately from public-entry-point support and cross-decode the Rust codestream where the reference decoder accepts it.
- For JPEG 2000 and HTJ2K, classify inputs using the DICOM attribute tables. Monochrome permits signed samples. Color requires unsigned samples, and PALETTE COLOR requires a lossless-only syntax. Exercise signed RGB as an invalid encoder input. Compare signed 8-bit monochrome with the original signed samples, including negative values. Record any unsigned conversion by the reference bridge for that specific direction and build. [PS3.5 Table 8.2.4-1](https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_8.2.4.html) and [Table 8.2.14-1](https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_8.2.14.html).

  **Lossy palette policy.** PS3.5 Table 8.2.4-1 lists `.90` only for PALETTE COLOR, but the attribute table constrains consistency between the data set and the codestream rather than forbidding a lossy encode, and `fo-dicom.Codecs` does encode one. The codecs therefore accept an unsigned palette index plane for `.91` and `.203` as well; the indices degrade with the irreversible transform, and this is a quality tradeoff, not a conformance error. Do not treat a decoded pixel difference on a lossy palette case as a failure: compare it as an index-plane degradation, like any other lossy sample.
- Check compressed YBR_RCT and YBR_ICT labels against the codestream MCT. After the inverse transform, native RGB samples require an RGB label. Report retained compressed labels separately from pixel differences. With MCT disabled, use the compressed Photometric Interpretation to distinguish RGB from YBR_FULL. For HTJ2K encoding timings also compare the per-component SIZ precision and quantization settings, especially for 12-bit samples stored in 16-bit words.
- For near-lossless JPEG-LS, check both byte equality on the shared codestream and the NEAR bound against the source. When signed samples cross the sign boundary, error measured on unsigned code values can differ from error measured on signed pixel values.

## Windows JPEG 2000 and HTJ2K Validation

The 2026-11-29 Windows x86-64 run recorded an Intel Core i5-9400, Rust 1.99.1, fo-dicom.Codecs revision `d026cec`, OpenJPEG 2.5.4, and OpenJPH 0.21.2. The earlier native build provenance needs verification because `d026cec` vendors OpenJPH 0.32.0. Extraction produced 306 frames from 174 of 175 files. One RLE color file lacked Planar Configuration.

- The JPEG 2000 public comparison covered 555 configurations. Rust produced the OpenJPEG codestream byte for byte with AVX2 enabled and disabled. Each decoder reconstructed identical pixels, including exact source recovery for the lossless syntax. A separate whole-file replay covered 25 original JPEG 2000 files and four multi-frame outputs from the Rust and fo-dicom encoders. Rust with AVX2 on and off and fo-dicom agreed on every frame hash and decoded metadata record across the 29 files.
- The HTJ2K public comparison covered 298 Lossless, 298 Lossless RPCL, and 255 Lossy configurations. Both cross-decode directions matched the reconstruction for the corresponding stream, and lossless pixels matched the source. Both decoders also agreed on all frame boundaries, pixel hashes and decoded metadata for 39 original and multi-frame test files.
- An additional signed 8-bit monochrome probe exercised every byte value. Both Rust lossless families preserved all 16,384 samples. For JPEG 2000, fo-dicom decoded the Rust stream exactly, but both decoders obtained the same incorrect pixels from the fo-dicom stream. For both HTJ2K lossless syntaxes, exactly 8,192 samples differed from the source in each cross-decode direction. The pinned OpenJPH bridge reads 8-bit input as unsigned and clamps its 8-bit decoded output to the unsigned range. These are separate reference-incompatible cases. All 16,384 samples also matched in both directions against standalone OpenJPEG and against OpenJPH through a test adapter that preserves signed 8-bit input and output.

### JPEG 2000 Frame Timings

Each direction covered 299 lossless and 256 lossy DICOM configurations, represented by 266 distinct inputs. All 555 encoding configurations passed with AVX2 on and off. All 555 decoding configurations passed with AVX2 off. With AVX2 on, 554 decoding configurations passed the matrix and its first retest. The last lossy frame passed a dedicated stable-window check.

| Syntax | Direction | Worst Rust/OpenJPEG, AVX2 on | Worst Rust/OpenJPEG, AVX2 off |
| --- | --- | ---: | ---: |
| Lossless | Encode | 0.913 | 0.921 |
| Lossy | Encode | 0.890 | 0.904 |
| Lossless | Decode | 0.967 | 0.988 |
| Lossy | Decode | 0.984 | 1.024 |

Process logs showed a signed-pixel probe overlapping part of the first OpenJPEG decode round. All three backends repeated the 170 inputs whose timings could overlap that window. The original round, its replacements, and all retest timings are archived separately. One AVX2 lossy decode took 1.005 times the OpenJPEG time in the corrected first batch and 0.938 in the retest. Two further batches of three round pairs used 150 operations per process and opposite starting orders. Every ratio was between 0.956 and 0.964. The table reports worst ratios across DICOM configurations using the full matrix and its first retest.

### HTJ2K Frame Timings

The single-worker Windows run pinned both implementations to logical CPU 4 in the high-performance power plan. The table expands timings for identical inputs to the public DICOM configurations they represent. Each comparable configuration received three round pairs. Cases crossing the limit between rounds received three additional pairs in reverse starting order. The last column gives the largest Rust/OpenJPH time ratio for each group.

| Syntax | Direction | Pass (≤1.05) | Fail | Inconclusive | Incompatible settings | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Lossless | Encode | 166 | 0 | 12 | 120 | 1.030 |
| Lossless RPCL | Encode | 177 | 0 | 1 | 120 | 1.034 |
| Lossy | Encode | 135 | 0 | 0 | 120 | 0.997 |
| Lossless | Decode | 154 | 137 | 7 | 0 | 1.314 |
| Lossless RPCL | Decode | 141 | 125 | 32 | 0 | 1.309 |
| Lossy | Decode | 144 | 60 | 51 | 0 | 1.141 |

All 491 comparable encoding and 851 decoding configurations have timings. For the other 360 encoding comparisons, the reference used different SIZ precision or quantization settings. Their shared-stream decoding comparisons remain applicable. This build missed the per-configuration speed gate.

An independent OpenJPH adapter separated the 16-bit DICOM storage width from the 12- or 14-bit SIZ precision for those 360 configurations. Across 144 distinct inputs, both encoders produced matching SIZ, COD and QCD settings. The Rust and native decoders reconstructed identical pixels from both encoder outputs. All 96 lossless inputs also matched the source. The initial equal-precision timing passed 355 of 360 configurations. Two additional three-round batches with opposite starting orders repeated the five configurations above the limit. Two lossless configurations passed in both batches. Two lossy configurations crossed the limit between batches. One lossy configuration stayed above the limit at 1.117 and 1.121.

Before the fused RGB8 path, direct code-block reconstruction and batched cleanup writes, 204 encoding and 272 decoding configurations passed. The worst ratios were 1.591 and 1.836, respectively. The build with batched cleanup writes passed 355 encoding and 394 decoding configurations, with 22 inconclusive configurations in each direction.

An earlier build fused horizontal analysis with row reordering, skipped uniform-row lifting work and subthreshold code blocks on lossy encode, placed decoded subband rows at their vertical synthesis positions, packed irreversible monochrome samples directly, and used BMI2 to remove MagSgn stuffed bits. All 491 comparable encoding configurations passed. Decoding passed 315 of 851, with 495 above the limit and 41 inconclusive after retesting. The worst decode ratio fell from 1.631 to 1.405. Both public cross-decode directions passed all 851 configurations, and both readers agreed on all 39 whole-file checks. Direct AVX2 packing of reversible monochrome samples raised decode passes to 348 and lowered the worst ratio to 1.360 in the subsequent matrix. That run passed 385 comparable encoding configurations, with 10 above the limit and 96 inconclusive. Both public cross-decode directions and the 39 whole-file comparisons passed again.

Generating the VLC and UVLC decode tables at compile time passed 357 decoding configurations and reduced the worst decode ratio to 1.308. The subsequent build generated the encode VLC tables at compile time and packed reversible subband samples within the AVX2 cleanup loop. After retesting, 472 encoding and 366 decoding configurations passed. The build in the table also reconstructs incomplete AVX2 cleanup groups directly into the wavelet plane. Decoding passed 439 configurations, with 322 above the limit and 90 inconclusive. Both public cross-decode directions passed all 851 configurations, and both readers agreed on the 39 whole-file comparisons.

The next build combined reading 16-bit monochrome words and normalizing them into the irreversible wavelet plane. All 360 equal-precision encoding comparisons passed against the independent OpenJPH adapter. The previously over-limit lossy frame passed at 0.979 and 0.984 in two retests with opposite starting orders and 30 operations per round. Both decoders agreed on the 144 distinct inputs, and all 96 lossless inputs matched the source.

In the same build, 488 of the 491 bridge-compatible encoding configurations passed the initial validation and three required stable-window retests. Each of the three passed both additional batches of three round pairs with opposite starting orders and 30 operations per round. The largest retest ratio was 1.006. Together with the 360 equal-precision adapter comparisons, all 851 encoding configurations passed their applicable benchmark.

The bridge decode matrix passed 350 of 851 configurations, with 428 above the limit and 73 inconclusive. The largest decode ratio was 1.469. Both public cross-decode directions passed all 851 configurations. Both readers agreed on all 39 whole-file comparisons.

The next build enables BMI2 for the MEL and VLC readers on supporting CPUs. The same Windows matrix passed 538 of 851 decode configurations, with 211 above the limit and 102 inconclusive after retesting.

| Syntax | Decode passes (≤1.05) | Fail | Inconclusive | Worst Rust/OpenJPH |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 180 | 78 | 40 | 1.165 |
| Lossless RPCL | 198 | 84 | 16 | 1.158 |
| Lossy | 160 | 49 | 46 | 1.099 |

All 491 bridge-compatible encoding configurations passed. The nine configurations that needed a stable-window encoding retest shared one timed input. Its two batches of three round pairs with opposite starting orders and 30 operations per round measured Rust/OpenJPH ratios of 0.999 and 1.026. Both public cross-decode directions passed all 851 configurations. The two readers agreed on all 39 original and multi-frame file comparisons.

Validating the VLC scratch layout once per code block removed the per-quad scratch bounds checks. In two paired pilot runs with opposite starting orders, all 34 decoded outputs matched OpenJPH. The median per-configuration Rust time fell by 3.2% and 4.6% against the preceding Rust build.

In the full Windows matrix, 695 of 851 decode configurations met the 1.05 limit after retesting. The largest ratio was on the 852 × 1100 palette-color frame `original-070-000`.

| Syntax | Decode passes (≤1.05) | Fail | Inconclusive | Worst Rust/OpenJPH |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 242 | 44 | 12 | 1.230 |
| Lossless RPCL | 233 | 46 | 19 | 1.237 |
| Lossy | 220 | 15 | 20 | 1.077 |

All 491 bridge-compatible encoding configurations passed. The RPCL case that crossed the limit in the full matrix measured between 0.975 and 1.010 in two independent three-round batches with opposite starting orders. The 360 equal-precision adapter configurations also passed in this build. Both cross-decode directions with the adapter recovered identical pixels. Both public cross-decode directions matched all 851 configurations and both readers agreed on all 39 whole-file comparisons. The standalone native references also matched all 16,384 signed 8-bit samples in each direction.

The subsequent build used fewer AVX2 shuffles and shifts in MagSgn reconstruction. Its Windows matrix and the first retest yielded these counts. The encode counts cover the 491 configurations with matching bridge settings.

| Syntax | Encode pass | Encode fail | Encode inconclusive | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Lossless | 158 | 13 | 7 | 220 | 38 | 40 |
| Lossless RPCL | 153 | 3 | 22 | 221 | 34 | 43 |
| Lossy | 135 | 0 | 0 | 216 | 11 | 28 |

Two additional batches repeated the six slowest distinct inputs per direction with 30 operations per round and opposite starting orders. All six encode inputs and five of the six decode inputs exceeded 1.05 in both batches. The lossless palette-color decode of `original-070-000` measured 1.360 and 1.271 times the OpenJPH time. The lossless RGB encode of `original-118-000` measured 1.887 and 1.695. System counters sampled after the timing series showed sustained background load on the pinned CPU. These batches remain archived as diagnostics.

On eight of the slow RGB encoding configurations, the 5/3 transform accounted for about 39–43% of Rust encode time in a separate instrumented build. RGB input preparation and release accounted for about 26–31%, and AVX2 cleanup for about 24–26%. The decoder profiles for the slow palette and RGB frames showed most time in VLC and MagSgn. Candidate changes to those kernels, RGB input preparation, and 5/3 lifting preserved the outputs in their pilot runs. Their timings varied with run order, so they remained in the local harness. Both cross-decode directions passed all 851 public configurations on the subsequent build, and both readers agreed on the 39 whole-file checks.

The reversible encoder then kept low and high wavelet rows interleaved through cleanup. It performs horizontal lifting as soon as the preceding odd row and the current even row have finished vertical lifting. In a pinned diagnostic process alternating the two layouts, eight slow Lossless and Lossless RPCL RGB configurations took 3.0–10.2% less wall time than the packed layout. The two layouts produced byte-identical codestreams. The Windows build with interleaved analysis passed all 851 public cross-decode cases in each direction and all 39 whole-file comparisons.

The per-frame matrix for this build measured 491 bridge-compatible encoding configurations and 851 decoding configurations. The table includes the three-round retest for configurations near the 1.05 limit.

| Syntax | Encode pass | Encode fail | Encode inconclusive | Decode pass | Decode fail | Decode inconclusive | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Lossless | 176 | 0 | 2 | 221 | 56 | 21 | 1.184 |
| Lossless RPCL | 159 | 0 | 19 | 209 | 58 | 31 | 1.151 |
| Lossy | 119 | 0 | 16 | 223 | 9 | 23 | 1.067 |

Each of the 37 inconclusive encode configurations ran within the limit in the retest and crossed it in the initial batch. The largest decode ratios for both lossless syntaxes came from the 852 × 1100 palette-color frame `original-070-000`. The standalone OpenJPH adapter matched all 16,384 signed 8-bit monochrome samples in both directions for both lossless syntaxes. All 360 additional equal-precision encoding configurations met the limit. Both cross-decode directions matched pixel for pixel with that adapter.

The next encoder fused the vertical prediction and update for interior 5/3 rows. In the paired diagnostic, all eight Lossless and Lossless RPCL RGB configurations produced byte-identical codestreams and took 3.7–5.5% less wall time. An eight-bit lookup for later-row UVLC pairs reduced decode time on `original-070-000` by 1.4% for Lossless and 2.3% for Lossless RPCL in a separate paired diagnostic. Longer UVLC words use the prefix and suffix decoder. The build with both changes passed all 851 public cross-decodes in each direction and all 39 whole-file comparisons. The standalone reference also matched all signed 8-bit monochrome samples in both directions.

After the three-round retest, all 491 bridge-compatible encoding configurations passed. All 360 additional same-precision adapter configurations also passed and cross-decoded sample for sample in both directions. Two batches repeated six distinct adapter inputs with opposite starting orders. Every ratio in both batches was at most 0.990.

| Syntax | Encode pass (bridge + adapter) | Decode pass | Decode fail | Decode inconclusive | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Lossless | 178 + 120 | 230 | 40 | 28 | 1.157 |
| Lossless RPCL | 178 + 120 | 229 | 32 | 37 | 1.139 |
| Lossy | 135 + 120 | 249 | 0 | 6 | 1.056 |

The worst decode ratios use the combined measurement where a retest ran. Both lossless maxima came from the palette-color frame `original-070-000`.

A prototype reused an AVX2 gather for two adjacent short MagSgn fields. It matched all 851 public cross-decodes in each direction and all 39 whole-file comparisons. The Windows timing matrix yielded 632 passing decode configurations, 67 over the limit and 152 inconclusive. In two additional batches with the frozen binaries and opposite starting orders, the prototype's median time relative to the previous Rust build was 1.007 and 1.012 across 18 decode inputs. The palette-color RPCL input `original-070-000` took 4.4% and 6.0% longer. This prototype remains in the local harness.

The next build replaced the decoder's batched MEL run queue with a table indexed by the current state and six lookahead bits. The transition test covers all 832 state and prefix combinations. The Windows run passed all 851 encoding configurations, including 360 using the same-precision OpenJPH adapter. The largest ratio was 0.984 in the bridge matrix and 1.009 in the two additional adapter retests. Both public cross-decode directions matched all 851 cases, both readers agreed on all 39 whole-file comparisons, and the standalone references matched all signed 8-bit probe samples.

The three initial decode pairs passed 849 of 851 configurations. After the borderline retest, 811 passed, one failed, and 39 were inconclusive. Two further batches of three pairs with opposite starting orders repeated 14 distinct inputs with at least 30 operations per round. The counts below include those additional stable-window checks.

| Syntax | Encode pass | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: | ---: |
| Lossless | 298 | 286 | 9 | 3 |
| Lossless RPCL | 298 | 283 | 11 | 4 |
| Lossy | 255 | 255 | 0 | 0 |

The two additional batches both exceeded 1.05 for four distinct reversible RGB inputs. The largest ratios in those batches were 1.115 and 1.241. The two measurements for the 852 × 1100 palette-color frame `original-070-000` fell on opposite sides of the limit in each lossless syntax. This build missed the per-configuration decode gate.

The RGB8 decoder now packs each completed pair of rows during the final reversible 5/3 synthesis level. Paired diagnostics matched the decoded bytes on all 22 inputs and reduced wall time by 1.4–4.7% on four previously slow inputs. The portable regression exercises odd and even dimensions, vector tails, zero, one, and three decomposition levels, and both MCT settings.

The Windows matrix for this build included two additional three-round series in opposite orders for 93 distinct decode inputs. The table applies the additional series to the DICOM configurations that share those inputs.

| Syntax | Decode pass | Decode fail | Decode inconclusive |
| --- | ---: | ---: | ---: |
| Lossless | 281 | 1 | 16 |
| Lossless RPCL | 271 | 0 | 27 |
| Lossy | 244 | 0 | 11 |

Lossless RGB `original-120-000` measured 1.080 and 1.055 times the OpenJPH time in the additional series. Both palette inputs, `original-070-000` and `original-071-000`, crossed the limit between the two orders for Lossless and Lossless RPCL. The CPU activity samples include sustained load on the pinned processor. The initial series, the borderline retest, and both additional series remain available in the local harness.

The next decoder build keeps two reconstructed row pairs live during the final 5/3 synthesis level for unsigned 8-bit RGB and single-component frames. It also applies the vertical 9/7 gain as the horizontal synthesis interleaves samples. Paired Rust comparisons produced byte-identical output. The single-component change reduced wall time by 0.9–3.9% across 12 inputs. The 9/7 change reduced wall time by 1.1–2.8% across 11 inputs. The workspace regression covers single-component and RGB row boundaries, AVX2 tails, and RGB with and without a component transform.

For reversible RGB8, the final 5/3 synthesis can also keep its rows in 16-bit buffers and pack samples with signed saturation after the inverse component transform. It checks the horizontal samples before narrowing. If a row exceeds the range that keeps vertical synthesis and the component transform exact, reconstruction restarts with 32-bit rows. A paired Rust comparison matched every output byte across eight inputs and reduced decode time by 2.8% and 3.3% for the Lossless and Lossless RPCL codestreams of `original-118-000`.

#### Accepted Windows HTJ2K frame timings

The 2026-11-30 Windows x86-64 timing run recorded the same reference versions and corpus. It timed 491 encodes through the native bridge and 360 through the equal-precision adapter. All 851 shared-stream decodes used the native bridge. The ratios include valid initial and repeat rounds. Eight distinct decode inputs needed two additional batches with opposite starting orders. Both batches passed for all eight. Their largest batch ratio was 0.993. The initial and repeat measurements are retained in the local harness.

| Syntax | Encode pass | Worst encode ratio | Decode pass | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: |
| Lossless (.201) | 298/298 | 0.964 | 298/298 | 1.040 |
| Lossless RPCL (.202) | 298/298 | 0.959 | 298/298 | 1.012 |
| Lossy (.203) | 255/255 | 0.997 | 255/255 | 1.019 |

The same release build passed all 851 public DICOM configurations in each cross-decode direction. Both lossless syntaxes restored the source pixels in all 596 configurations. Both readers agreed on metadata and frame hashes in all 39 whole-file checks, including multi-frame files. The signed 8-bit lossless probe recovered all 16,384 samples in both directions against standalone OpenJPH. The pinned fo-dicom bridge still differed from the source in 8,192 samples in each cross-decode direction for both lossless syntaxes. When decoding the Rust codestreams, the bridge clamped all negative samples to zero. The bridge's encoder read the negative source bytes as unsigned values, which the Rust decoder clamped to the signed 8-bit maximum of 127.

A separate check removed the bytes after the structural EOC from three historical files. The removed tails measured 1,015,088 bytes for each lossless syntax and 438,786 bytes for Lossy. Both readers produced identical pixels and metadata before and after trimming. Each signed 8-bit test stream originally had one zero alignment byte. Appending 65,536 bytes after EOC preserved both the pixels and the signed-sample differences. All 851 current outputs from each encoder contained at most one zero alignment byte after EOC.

#### HTJ2K codestream and pixel differences on the expanded corpus

The 2026-11-30 diagnostic run used Rust commit `a147eb5` and a fresh Windows x64 build of fo-dicom.Codecs `d026cec` (tag `6.1.1`). The vendored OpenJPH for that checkout is 0.32.0. The 0.21.2 version string seen in historical streams also appears in a COM marker emitted by the Rust encoder. Use the native source revision and build provenance to identify the reference library.

Pixel Data extraction processed 134 files from the project reference corpora and the extension directory. It produced 413 frames from 101 files, including all 78 frames from the 18 extension files. The extraction log accounts for the remaining 33 fixtures, including 24 without Pixel Data. Both encoders received the same verified frame bytes. For YBR_FULL, both received the same RGB conversion. Lossless comparisons use the pixels in that shared input representation.

| Transfer syntax | Frames accepted by both | Same codestream after removing COM, stock bridge | Same codestream after removing COM, matched precision |
| --- | ---: | ---: | ---: |
| Lossless (.201) | 410 | 351 | 410 |
| Lossless RPCL (.202) | 410 | 351 | 410 |
| Lossy (.203) | 299 | 240 | 299 |

Both decoders recovered the source samples for all 820 comparable lossless configurations. The stock bridge used Bits Allocated for SIZ precision, while Rust used Bits Stored. With equal precision and both input and output storage widths preserved in the reference adapter, all 1,119 comparable configurations matched through EOC after omitting the encoder comment. The stock bridge produced no bytes beyond EOC at the native API. The paired Rust frames carried at most one zero byte after EOC. The size gate in the stock bridge rejected two fixture entries for each syntax, and Rust rejected one signed RGB fixture for each syntax. The lossy matrix excluded 111 PALETTE COLOR frames.

On the stock lossy path, 24 project frames had a reconstruction difference between the two decoders on at least one codestream. With equal precision, 22 frames still showed the difference. Rust clamps to the declared Bits Stored range. In these cases, the native bridge clamps to the 16-bit storage range. Clamping the reference output to the declared range reproduced the Rust pixels on both streams for every affected frame. The 49 comparable lossy configurations from the extension directory agreed without adjustment.

The three archived fo-dicom HTJ2K files with excessive tails had 1,015,088, 1,015,088, and 438,786 bytes after the structural EOC, including 955,911, 955,911, and 429,262 nonzero bytes, respectively. Removing the tails produced identical pixels with both decoders. fo-dicom.Codecs commit `56a2da0` fixed the managed buffer ownership and length error by copying the exact native result before returning the rented array to the pool. The old code could also leave a dataset referencing a rented array that another operation could overwrite.

The stock 8-bit bridge still loads signed input as unsigned and clamps decoded output to the unsigned range. The signed monochrome probe reproduced 8,192 changed samples out of 16,384 in each cross-decode direction for both lossless syntaxes. A reference adapter that preserves signed input and output recovered all samples in both directions. The extension's signed 8-bit RGB fixture is a separate invalid DICOM encoder input under Table 8.2.14-1.

#### Retest with the repaired fo-dicom.Codecs bridge

The 2026-11-30 Windows x64 retest used the local HTJ2K bridge changes on fo-dicom.Codecs `d026cec` (OpenJPH 0.32.0) and Rust `a147eb5`. The native entry points receive sample storage width separately from codestream precision. The encoder handles signed input, interleaved and planar components, and outputs larger than the uncompressed frame. The decoder writes samples in the requested storage width and limits them to the declared stored range.

The public transcoders encoded the same normalized Pixel Data from the 413 extracted frames above. The harness grouped frames back into files in their original order and preserved palette lookup tables. Each reader reopened each encoder's DICOM output, decoded every frame, and saved native DICOM for pixel and layout checks. The paired corpus covers 293 file/syntax configurations. The one signed RGB input and 111 lossy palette configurations fall outside the applicable syntax attribute tables.

| Syntax | Frame configurations | Same reconstruction and decoded layout in both readers | Exact lossless source recovery |
| --- | ---: | ---: | ---: |
| Lossless (.201) | 412 | 412 | 412 |
| Lossless RPCL (.202) | 412 | 412 | 412 |
| Lossy (.203) | 301 | 301 | n/a |

All 1,125 codestream pairs agreed through structural EOC after removing the encoder COM marker. Quality comparisons for .203 use the per-encoder maximum sample error recorded for each frame. The 48 YBR_FULL frames used a common full-range RGB conversion before encoding. The comparison covers the codecs' behavior on that shared RGB representation.

The maximum absolute .203 sample error across this corpus was 5. All paired DICOM frames contained zero or one alignment byte after EOC. Six additional layouts covered signed 8-bit and 12-bit monochrome, 8-bit samples in 16-bit words, and planar/interleaved RGB. Both lossless syntaxes passed all 48 encoder/decoder combinations on those layouts. Both readers also reopened the three original historical DICOM files with excessive tails and produced identical pixels and decoded layout.

The frame timing run on an Intel Core Ultra 9 185H used the Windows high-performance plan, logical CPU 4, Release binaries and automatic SIMD dispatch. The 1,125 configurations mapped to 943 distinct input/settings combinations per direction. The decoders read identical preloaded reference streams through structural EOC, with SHA-256 checked before timing. Both encoders consumed the same normalized pixel bytes. The Rust frame wrapper copied its owned result into a caller buffer. The native decoder wrote directly to its caller buffer. Each round ran 10 operations after warm-up, or 60 for frames at most 32 KiB. Of 1,886 distinct direction/input cases, 248 received three reverse-order retest pairs. Another three longer pairs covered 102 short or unstable cases. Counts below expand the timings back to the original frames; worst is the largest aggregate Rust/OpenJPH ratio.

| Syntax | Direction | Pass | Over 1.05 | Inconclusive | Worst |
| --- | --- | ---: | ---: | ---: | ---: |
| .201 | Encode | 377 | 34 | 1 | 2.22 |
| .201 | Decode | 337 | 60 | 15 | 2.47 |
| .202 | Encode | 377 | 34 | 1 | 3.36 |
| .202 | Decode | 358 | 49 | 5 | 2.47 |
| .203 | Encode | 259 | 40 | 2 | 2.93 |
| .203 | Decode | 251 | 44 | 6 | 2.42 |

The repaired-reference run missed the per-case performance gate. The slowest ratio occurred on a 3-by-3 RGB .202 encode at 68.2 microseconds for Rust and 20.3 microseconds for OpenJPH. The full local results retain frame IDs, raw and stream hashes, per-batch ratios, absolute timings and classifications.

#### Rust HTJ2K optimization retest

The 2026-11-30 Rust working tree based on `a147eb5` used the same repaired OpenJPH binary, extracted pixels, options, CPU affinity and timing procedure as the preceding run. The extension directory contributed all 78 frames from its 18 files. The same signed RGB and lossy palette exclusions apply.

The encoder now writes tile parts into the final buffer, fills in SOT and TLM lengths after each part, and reuses MEL and VLC storage across code blocks. Both directions handle single-block packet headers directly. The decoder borrows packet payloads from tile parts, reuses a bit window for short MagSgn fields, and packs reversible monochrome output as the last wavelet rows become available.

The public transcoders passed all 293 file/syntax configurations. Both decoders restored the source pixels for 412/412 frames in each lossless syntax. For .203 they agreed for all 301 frames, with a maximum absolute source sample error of 5. All 1,125 pairs agreed through EOC after removing COM, and all decoded layouts matched. The 48 additional layout checks and the three historical DICOM files with excess tails also passed.

Of 1,886 distinct input/direction measurements, 323 received three additional paired rounds and 93 received three longer pairs. Counts below include each original frame. The ratios use per-frame arithmetic means for encoding and medians of round means for decoding.

| Syntax | Direction | Pass | Over 1.05 | Inconclusive | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: |
| .201 | Encode | 412 | 0 | 0 | 1.041 |
| .201 | Decode | 403 | 7 | 2 | 1.314 |
| .202 | Encode | 412 | 0 | 0 | 1.034 |
| .202 | Decode | 406 | 6 | 0 | 1.315 |
| .203 | Encode | 301 | 0 | 0 | 1.048 |
| .203 | Decode | 295 | 6 | 0 | 1.275 |

Encoding met the gate for all applicable cases. Decoding passed 1,104 of 1,125 cases. The slowest relative decode was frame `F00138`, a 1890-by-2457 12-bit monochrome image using .202. Rust took 19.15 ms and OpenJPH took 14.56 ms. The two inconclusive .201 decodes were `F00164` and `F00378`. Per-frame measurements are in the local `.interop/htj2k-root-cause/performance-results.tsv`.

#### HTJ2K stripe reconstruction and cleanup retest

Sampling 2,500 instruction pointers on the large RGB frame `F00319` attributed 946 samples to MagSgn reconstruction and 776 to the MEL/VLC loop. Further experiments on reverse-bitstream expansion and a narrow MagSgn kernel slowed full-frame decode. On the large grayscale frames, the profiles also showed substantial time in wavelet synthesis, native sample conversion and packing.

The decoder now keeps the low-pass plane at its own resolution. It decodes the final detail bands one code-block row at a time, carries eight boundary rows between stripes, and packs grayscale samples or applies the reversible RGB transform as each stripe becomes available. Short MagSgn fields share register windows, and the VLC reader advances once for a pair of short codes. The encoder skips wholly zero reversible blocks and processes constant 9/7 row prefixes using the same floating-point lifting sequence as other samples.

The final Release binaries passed 293 public file/syntax configurations on the same corpus. Both readers restored all 412 source frames for each lossless syntax and agreed on all 301 lossy reconstructions. The maximum absolute lossy sample error was 5. All 1,125 codestream pairs matched through structural EOC after COM removal. The 48 additional layout checks and three original DICOM files with historical trailing bytes passed.

| Syntax | Encode pass | Worst encode ratio | Decode pass | Decode inconclusive | Worst decode ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| .201 | 412/412 | 1.0442 | 412/412 | 0 | 1.0297 |
| .202 | 412/412 | 1.0420 | 411/412 | 1 | 1.0798 |
| .203 | 301/301 | 1.0484 | 301/301 | 0 | 1.0294 |

Of 1,886 distinct timing cases, 359 triggered reverse-order retests and 136 triggered longer retests. Ten disputed cases then received three additional paired rounds with five times the previous operation counts. The 1890-by-2457 grayscale frame `F00138` improved from 19.15 ms to 14.60 ms on .202 decode against 14.49 ms for OpenJPH.

The sole unresolved case was `F00313` on .202 decode. Its .201 and .202 input streams have identical SHA-256. Nine additional independent process pairs measured both syntaxes at 100 decodes per round. Six more pairs reused the same preloaded input and output buffers for the two syntaxes, reversing case and implementation order. In the latter window Rust took 5.075 ms and OpenJPH took 5.448 ms on .202 (0.9314). Across all valid rounds their medians were 6.034 ms and 5.588 ms (1.0798). The full performance gate remains open. The final timing DLL SHA-256 was `F4B3E1429FA9D72DAC32348CA186C237DA366759BE8CC58D3976E71E84919E92`.

Stage timing in a separate diagnostic build reproduced the slow case in four of five processes. The fast and slow runs spent about 2.09 and 2.33 ms in MagSgn, 0.14 and 0.35 ms packing the output, 0.10 and 0.17 ms copying it to the caller, and 0.001 and 0.18 ms releasing it. Final stripe wavelet synthesis stayed near 0.49 ms. Swapping syntax labels preserved the timing difference in the second position. Reserving the output earlier in the decode did not resolve it. The diagnostic timings are excluded from the performance statistics.

#### HTJ2K native pixel buffer retest

For large grayscale frames on the stripe path, the decoder now packs each reconstructed stripe into its own byte buffer. The public DICOM decoder passes ownership of those buffers to the destination frame. In the frame benchmark, Rust copies the complete decoded frame into the caller's contiguous buffer using `get_byte_range` before returning. This includes both the copy and release of the decoder's buffers in the measured interval. OpenJPH writes directly into its caller's buffer.

The Release build passed all 293 public DICOM file/syntax configurations, 48 additional layout checks and three historical files with trailing bytes. Both decoders recovered the shared source pixels on all 412 frames for each lossless syntax and agreed on all 301 lossy reconstructions (maximum absolute sample error 5). All 1,125 codestream pairs matched through EOC after COM removal. The timing DLL SHA-256 was `E1B07399A530CD9F0D26759B742E83A3C9107EB5B20981DADC452250BEA2F4A7`.

| Syntax | Decode pass | Worst decode ratio | Encode pass | Worst encode ratio |
| --- | ---: | ---: | ---: | ---: |
| .201 | 412/412 | 1.03790 | 412/412 | 0.98141 |
| .202 | 412/412 | 1.02661 | 412/412 | 1.00436 |
| .203 | 301/301 | 1.04985 | 300/301 | 1.06729 |

The three full round pairs triggered 353 reverse-order retests. Short or unstable timings triggered 131 longer retests. Nine remaining cases received three further round pairs at five times the longer operation counts. Results include every valid round. The previously unresolved `F00313` .202 decode took 5.353 ms in Rust and 5.547 ms in OpenJPH (0.96491). The slowest relative decode was `F00334` .203 at 3.196 ms versus 3.045 ms (1.04985). All applicable decodes passed the per-frame gate on this machine.

The sole performance failure was `F00378` .203 encode, an 800-by-1422 RGB8 frame. Six final paired rounds at 100 encodes per round produced ratios of 1.06458 and 1.08916 in consecutive three-pair batches. The operation-weighted means across all valid rounds were 29.291 ms for Rust and 27.444 ms for OpenJPH (1.06729). No classifications remained inconclusive. The archived timings, pixels comparison table and binaries are under `.interop/htj2k-root-cause/optimization/native-stripes/`.

#### HTJ2K quantization and cleanup retest

Sampling 2,500 instruction pointers on the failing `F00378` .203 encode found 962 in the AVX2 cleanup row kernel, 338 in the RGB transform, 209 in row quantization, 377 in the forward 9/7 row and lifting kernels, 124 in the MEL writer and 83 in the MagSgn pair writer. On the borderline `F00334` .203 decode, 763 of 2,500 samples landed in horizontal inverse 9/7 synthesis. MEL/VLC decoding accounted for 428 and RGB packing for 316.

For irreversible AVX2 blocks at least 16 columns wide with a positive cleanup bit plane, the encoder now quantizes subband coefficients as it loads each group of quads. This removes the intermediate sign-magnitude block and its separate emptiness scan. The kernel shares the row quantizer's ties-to-even rounding and saturation rules. A unit test compares its coded bytes and empty-block decisions with packed cleanup on strided input, including odd dimensions and partial vector groups.

Two inverse 9/7 row experiments passed through the frame benchmark. On `F00334`, combining scaling and interleaving with adjacent lifts measured 3.221 ms versus 3.219 ms for the previous decoder. A single AVX2 scan across all four lifts measured 3.696 ms versus 3.212 ms. The release decoder retains the preceding implementation.

The release matrix passed 1,125/1,125 decodes and 1,124/1,125 encodes. The previously failing `F00378` .203 encode measured 27.124 ms versus 28.254 ms for OpenJPH (0.96001). The remaining `F00133` .203 encode measured 43.758 ms versus 40.859 ms across all rounds (1.07095). Its final two three-pair batches measured 0.94670 and 1.02811, leaving the classification inconclusive. The release timing DLL SHA-256 was `C88A81C84978397FFC19100BAF7F720E4C5A966559AC4A1C14E1A8745E7891C6`. Raw measurements and classifications are in `.interop/htj2k-root-cause/optimization/encode-stages/`.

#### Classic JPEG 2000 before and after the local fo-dicom HTJ2K changes

The 2026-11-30 Windows x64 A/B run compared fo-dicom.Codecs `d026cec` with that revision plus the local HTJ2K changes. Verification against Git covered 402 managed and native source and project files. The four changed production files belong to the HTJ2K managed codec, native bridge and OpenJPH interface. Both native DLLs were built with MSVC 14.44.35207 and Windows SDK 10.0.26100.0. Each public transcoder loaded its matching managed and native build with fo-dicom.core 5.2.6. The upstream pooled-buffer fix `56a2da0` predates both builds and also touched JPEG-LS. Classic JPEG 2000 received its own pooled-output fix in `f04b9ce`, also in both builds.

Both encoders consumed the same extracted Pixel Data. Both readers decoded both versions' outputs. The checks covered complete encapsulated Pixel Data (including fragment items and offset tables), each frame through structural EOC, trailing bytes, native samples and decoded layout.

| Syntax | Comparable frame configurations | Same complete Pixel Data and decoded pixels | Zero / one trailing byte | Rejected by both encoders |
| --- | ---: | ---: | ---: | ---: |
| .90 lossless | 410 | 410 | 227 / 183 | 2 |
| .91 lossy | 299 | 299 | 146 / 153 | 2 |

All lossless samples matched the shared source. Both versions rejected the same two 3-by-3 inputs (`F00010` and `F00091`) for each syntax. The extension corpus contributed 77 lossless and 49 lossy comparisons. Old and patched native DLL SHA-256 values were respectively `9AC65C61B86AC824C7EFB2D4A69D22CFCAAD283A7E2731811A70E672C8300842` and `13A73B1ED8CF5D6D1237BF249B2A7C4CE482F163426E035B0DFD77C1B483C2D4`. The local report is `.interop/htj2k-root-cause/fo-classic-ab/frame-comparison.tsv`.

Five distinct inputs ran in both directions for both syntaxes against the actual stock and patched native DLLs, with the same frame adapter. Each operation first reproduced the expected public bytes. Three independent paired rounds alternated implementation order on logical CPU 4. Three operations with single-round ratios above 1.05 received three reverse-order retest pairs. Across the 20 operations the aggregate patched/stock ratios ranged from 0.99416 to 1.01815. The largest was `F00009` .90 encode at 39.148 ms patched versus 38.450 ms stock. Per-round results are under `.interop/htj2k-root-cause/fo-classic-ab/timings.tsv`.

With the current Rust decoder, both AVX2 settings and fo-dicom agreed on all available public outputs. Enabling MCT and the photometric metadata update in the Rust encoder aligned its settings with fo-dicom and produced identical codestreams through EOC on all 709 comparable configurations. The four configurations without reference encoder output also passed cross-decoding on Rust-produced streams. The public results are in `.interop/htj2k-root-cause/classic-matched/public.tsv`.

The separate Rust/OpenJPEG pilot on the same five distinct inputs found `F00133` .90 decode at 610.521 ms for Rust AVX2 versus 577.893 ms for OpenJPEG (1.05646, target below 1.00). With AVX2 disabled the same frame took 609.380 ms (1.05449, target at most 1.05). These three-pair pilot results do not establish full-matrix performance on the expanded corpus.

#### F00133 entropy coding and decoding

On the 1593-by-2430 grayscale frame, 2,437 of 2,500 classic lossless decode samples were in Tier-1 and its MQ decoder. A second diagnostic build separated the coding passes. Refinement accounted for 1,246 samples and significance propagation for 739. The MQ reader now consumes four ordinary bytes per refill and handles stuffing and markers one byte at a time. A column of four previously refined samples shares one known magnitude context. A paired diagnostic measured 531.54 ms for the new lossless decoder, 612.76 ms for its predecessor and 578.21 ms for OpenJPEG.

For HTJ2K lossy encoding, 1,099 of 2,500 samples landed in the cleanup row kernel and 305 in the MagSgn writer's single-field method. The AVX2 encoder combines both halves of a long quad into one writer call when each half fits in 32 bits. In three independent round pairs on logical CPU 4, with 20 encodes per round, Rust took 36.49 ms and OpenJPH took 43.42 ms per frame (0.84038). This is a single-frame result.

Public DICOM tests on the updated binaries matched all 709 available classic reference codestreams through EOC with both AVX2 settings. The four configurations without a reference encoding again passed cross-decoding of Rust output. For HTJ2K all 1,125 codestream pairs matched through EOC after COM removal, both readers agreed on decoded samples and layout, and both lossless syntaxes recovered all 412 source frames. Results and individual timings are archived under `.interop/htj2k-root-cause/optimization/f133-profile/`.

### Windows x64 reference and interoperability retest, 2026-12-01

The retest used Rust `88d6a8d` and fo-dicom.Codecs `d026cec` with the local HTJ2K changes described in the reference build section.

Fresh extraction produced 413 frames from 101 files, including all 78 frames from the 18 files in the extension directory. The tests used shared, normalized frame bytes. Signed RGB was outside the tested syntax attribute tables. The two lossy syntaxes excluded palette images.

| Syntax | Comparable frames | Encoded comparison | Decoded comparison |
| --- | ---: | --- | --- |
| JPEG 2000 Lossless (.90) | 410 | Identical encapsulated Pixel Data | Exact source recovery |
| JPEG 2000 Lossy (.91) | 299 | Identical encapsulated Pixel Data | Identical reconstruction |
| HTJ2K Lossless (.201) | 412 | All complete codestreams differ in COM only | Exact source recovery |
| HTJ2K Lossless RPCL (.202) | 412 | All complete codestreams differ in COM only | Exact source recovery |
| HTJ2K Lossy (.203) | 301 | All complete codestreams differ in COM only | Zero Rust/fo-dicom pixel differences, maximum absolute difference from the source 5 |

Both fo-dicom builds and both Rust AVX2 settings agreed on the 709 comparable classic configurations. Both fo-dicom builds rejected the same two 3-by-3 inputs for each classic syntax. Both readers decoded the Rust outputs for those four configurations. HTJ2K covered 293 public file/syntax configurations. All four encoder/decoder combinations produced identical complete native Pixel Data, including DICOM padding, for every HTJ2K configuration. The HTJ2K encoder comments carry `OpenJPH Ver 0.32.0.` in the reference and `OpenJPH Ver 0.21.2.` in Rust. The complete encapsulated Pixel Data differs on every HTJ2K configuration, and all 1,125 codestreams match through EOC after removing COM. Decoded layout agreed. Each new HTJ2K frame had either no tail or a single zero DICOM alignment byte. The additional 48 layout checks and the cross-decode of three historical files with excessive tails also passed. Re-encoding the historical sample removed 1,015,088 bytes after EOC for each lossless syntax and 438,786 bytes for the lossy syntax. Each new codestream had the same structural length as its historical counterpart.

The fo-dicom source suite passed all 75 tests. The stock build failed two of those cases by using 16-bit codestream precision for 8-bit and 12-bit stored samples. Rust formatting, Clippy, workspace tests, and rustdoc passed. The run configuration, extraction manifest, frame hashes, and interoperability results are under `.interop/validation-20261201/`. `encoded-byte-exact.tsv` records the encapsulated Pixel Data, complete codestream and COM-excluded comparisons. `decoded-pixel-data-exact.tsv` records the full native Pixel Data hash for each decoder and input.

With `RADICOM_HTJ2K_COM` set to `OpenJPH Ver 0.32.0.`, a fresh run of all 293 HTJ2K file/syntax configurations matched the complete codestream and encapsulated Pixel Data for all 1,125 frames. All four encoder/decoder combinations again returned identical native Pixel Data. The matching hashes and byte comparisons are in `.interop/validation-20261201/configured-com/`.

### Same-core interleaved retest on Windows x64, 2026-12-01

The retest used Rust `fa724cd` and the patched fo-dicom.Codecs reference. It extracted 413 frames from 101 files, including all 78 frames from the 18 extension files. Both Rust AVX2 settings matched the reference's full codestreams and encapsulated Pixel Data for all 709 comparable classic JPEG 2000 frames. The reference again rejected two 3-by-3 inputs for each classic syntax. A diagnostic build encoded all four configurations after reducing the resolution level count from six to two. Both public decoders agreed on the Rust outputs for those configurations. HTJ2K matched all 1,125 complete codestreams and encapsulated Pixel Data with the COM override. Both public decoders returned identical native Pixel Data and layout. Lossless frames restored the source exactly. The largest absolute source sample error for `.203` was 5.

Classic JPEG 2000 completed three separate-process rounds per mode and three interleaved rounds for 451 selected operations. HTJ2K used three full interleaved rounds and three targeted rounds for 37 operations. Identical input, syntax and settings shared measurements and expanded back to every applicable frame. The classic counts omit the four configurations without a public reference codestream.

| Family and Rust mode | Pass | Over the limit | Inconclusive |
| --- | ---: | ---: | ---: |
| JPEG 2000, AVX2 | 1,406 | 1 | 11 |
| JPEG 2000, AVX2 disabled | 1,342 | 0 | 76 |
| HTJ2K, automatic dispatch | 2,244 | 0 | 6 |

The 800-by-1422 RGB8 frame `F00377` exceeded the `.90` AVX2 decode limit in both series. Rust took 189.48 ms against OpenJPEG's 180.41 ms in separate processes and 253.04 ms against 225.80 ms in the interleaved series. The six inconclusive HTJ2K configurations were all encodes. Every HTJ2K decode met the limit. The original and interleaved timings, frame comparisons, hashes and logs are in `.interop/retest-20261201/`.

The follow-up isolated `F00377` and used the original separate-process method on logical CPU 4. The same Release binaries decoded the same codestream after verifying the input and output hashes. Each side ran 10 measured decodes in each of six pairs, alternating the starting side. The first three pairs produced a Rust/OpenJPEG median ratio of 0.9138 and the last three produced 0.9154. Across all six new pairs the medians were 165.72 ms for Rust and 180.91 ms for OpenJPEG, a ratio of 0.9160. Including the original three separate-process pairs gives 167.04 ms and 180.55 ms, a ratio of 0.9251. The isolated measurement met the strict `< 1.00` limit in both batches. The earlier measurements remain in the full-run results. Per-pair data is in `.interop/retest-20261201/validated/f00377-90-avx2-separate-retest.tsv`.

## Running the Checks

Use the [standalone codec benchmark](../../benchmarks/README.md) to reproduce Rust and C/C++ frame comparisons on the fixed de-identified DICOM fixtures.

### Standalone frame benchmark

The `benchmarks/` Cargo project is the executable form of this protocol for the fixed 24-fixture corpus. Every input comes from `benchmarks/fixtures/`. Both executables are built from source with the steps below; `.interop/` only receives build output and run archives that those steps regenerate.

#### Build the C/C++ reference executable

Prepare the reference checkout and its native library as described in [fo-dicom.Codecs reference build](#fo-dicomcodecs-reference-build), which sets `$foCodecs` and `$nativeDll` and produces `Dicom.Native.dll` beside its import library.

Open a Visual Studio Developer PowerShell for x64 with the Desktop C++ workload and the Windows SDK installed. Build the benchmark executable from `benchmarks/reference/native.cpp`:

```powershell
benchmarks/reference/build.ps1 -FoCodecs $foCodecs -NativeDll $nativeDll
```

The script compiles `native.cpp` and the 22 OpenJPEG C files from the checkout with `cl /O2 /MD` and links them against `Dicom.Native.lib`. It writes `.interop/benchmarks-native/radicom-native-bench.exe` with a copy of the DLL beside it. `.interop/` is git-ignored, so the executable is a build product: always create it with this command instead of copying a binary from another run, and re-run the command after changing `native.cpp`, the reference checkout or the build options.

Confirm what will run:

```powershell
dumpbin /imports .interop/benchmarks-native/radicom-native-bench.exe |
    Select-String Dicom.Native.dll
Get-FileHash .interop/benchmarks-native/radicom-native-bench.exe -Algorithm SHA256
Get-FileHash $nativeDll -Algorithm SHA256
```

The imports must list `Dicom.Native.dll`; they include `Tj3*` (libjpeg-turbo), `Charls_jpegls_*` (CharLS) and `InvokeHTJ2K*` (OpenJPH).

#### Build the Rust executable

```powershell
cargo build --release --locked --manifest-path benchmarks/Cargo.toml --target-dir target
cargo build --release -p radicom-codecs-tool --target-dir target
```

The first command builds the comparison binary; the second builds `radicom-compress`, which writes encoded DICOM datasets for the explicit byte checks below.

#### Extract Pixel Data from the fixtures

The fixture files themselves are produced by the `extract` command from `selection.json`; see [Regenerate the Corpus](../../benchmarks/README.md#regenerate-the-corpus). This section covers the per-run extraction that feeds the codecs.

The fixtures are DICOM Part 10 files, so the benchmark extracts Pixel Data itself with the Rust `radicom` crate; no external DICOM tool or pre-extracted raw corpus is involved. `corpus::load` opens every `.dcm`, rejects a partial file, and resolves the pixel module through `PixelDataRef::from_dataset`. `corpus::single_frame` then puts the same frame bytes in a single-frame dataset for the Rust codec and sends the raw payload to the native executable. This extraction runs in memory on every run; the raw frame manifest described above is for external harnesses, not for this benchmark.

For one frame, `frame` writes the frame payload and prints its layout as `WIDTH HEIGHT BITS_STORED BYTES_PER_SAMPLE SAMPLES SIGNED RGB`:

```powershell
target/release/radicom-codec-benchmarks.exe frame benchmarks/fixtures/mono8-tiny.dcm 0 raw.bin
# 32 32 8 1 1 0 0
$shape = 32,32,8,1,1,0,0
```

What the payload contains depends on the fixture:

- A native fixture writes its stored Pixel Data bytes. `extract` already swapped 16-bit big-endian source words once, so the native fixtures are little endian.
- An encapsulated fixture such as `ref-j2k90.dcm` writes the stored codestream for that frame, which is what the decoders receive. To write decoded samples instead, decode it through the registered Rust codec:

  ```powershell
  target/release/radicom-codec-benchmarks.exe frame-run `
      benchmarks/fixtures/ref-j2k90.dcm 0 j2k_lossless decode 1 decoded.bin
  ```

The native executable receives the payload and `$shape`; the Rust codec receives the same payload in a dataset that carries the same pixel module. `frame_shape` rejects layouts the native adapter cannot represent: a native multi-sample frame must be interleaved `RGB` with `Planar Configuration` 0, and `High Bit + 1` must equal `Bits Stored`, so samples are right aligned. The per-run extraction does not repack bits, reorder planes, or convert colour; each codec performs the conversions its settings require, and `verify` fails on a fixture whose Pixel Data cannot be resolved.

Run the Rust-only pass first. It covers RLE, for which the reference library has no C/C++ codec, and validates every lossless round trip before timing:

```powershell
target/release/radicom-codec-benchmarks.exe verify benchmarks/fixtures
target/release/radicom-codec-benchmarks.exe run benchmarks/fixtures 7 rle
```

`run` prints `case syntax operation median_ms input_bytes output_bytes` and fails when a lossless transcode changes pixels.

Run the paired comparison with the HTJ2K comment override:

```powershell
$env:RADICOM_HTJ2K_COM = 'OpenJPH Ver 0.32.0.'
target/release/radicom-codec-benchmarks.exe compare benchmarks/fixtures `
    .interop/benchmarks-native/radicom-native-bench.exe 10 all
```

Both implementations run in one worker process and are invoked synchronously per case on preloaded frames. The native executable is one long-lived child process fed frame bytes over a binary pipe; process startup, file I/O, pipe transfer and one warm-up call per case stay outside the timer. The printed columns are:

| Column | Meaning |
| --- | --- |
| `case`, `frame`, `syntax` | Fixture name, zero-based frame index and coded syntax number (`.50` to `.203`). |
| `operation`, `stream` | `encode` with `generated`, or `decode` with `rust`, `native` or `fixture` as the producer of the codestream. |
| `rust_ms`, `native_ms` | Median of the measured operations for each implementation. |
| `bytes_equal` | Encode: the two encoded frame payloads are byte-identical, including the DICOM pad byte. Decode: both decoders returned identical pixel bytes. |
| `rust_matches_source`, `native_matches_source` | Decode only: each decoder recovered the original native frame. `-` when no source frame exists, such as a pre-encoded fixture. |

The command exits nonzero only when no case ran or a codec call failed. A byte difference appears in its row and is a failed case even though the process completes.

#### Encoder and decoder settings

The Rust codec defaults are the source of truth: `params_for` in `radicom-codecs-tool` overrides them for JPEG 2000, and `Codec::default_params` supplies the rest. The native runner mirrors those values so a byte difference measures the codec rather than a configuration difference. Decoding has no encoder setting to align; the only decode-side choice is colour conversion, described below.

| Syntax | Effective encoding setting | Rust | `native.cpp` |
| --- | --- | --- | --- |
| JPEG Process 1, Process 2/4 | Quality 90, 4:2:2 colour, RGB input converted to YCbCr, predictor 1, no restart interval | `JpegProcess1Codec`/`JpegProcess2_4Codec::default_params`: `JpegParams` quality 90 and `SampleFactor::Half` | `EncodeFrame` with mode 0/1, quality 90 and `TJSAMP_422` for RGB; the wrapper selects `TJCS_YCbCr` |
| JPEG Process 14, SV1 | Predictor 1, zero point transform, 4:4:4 colour | `JpegParams::default` (predictor 1); SV1 rejects any other value | `EncodeFrame` with mode 4, predictor 1 and `TJSAMP_444` for RGB |
| JPEG-LS | NEAR 0 (`.80`) or 3 (`.81`), sample interleaving for three components, no colour transform, no restart interval | `JpegLsParams::default`; `JpegLsNearLosslessCodec` sets NEAR 3 | `Charls_jpegls_encoder_set_near_lossless(0 or 3)` and `set_interleave_mode(2)` for three components |
| JPEG 2000 | Rate 20 (`.90`) or 16 (`.91`); default levels 1280..5 above the rate, then `rate * BitsStored / BitsAllocated`, plus a final 0 layer for `.90`; MCT for three components; 5 decompositions; 64x64 code blocks; LRCP; one tile | `params_for` (`J2kParams`), the `operate` rate list, `DEFAULT_LEVELS = 5` and `DEFAULT_CODE_BLOCK = 64` | `openjpeg`: the same rate list, `tcp_mct = rgb`, `irreversible = syntax == 91`, and OpenJPEG defaults for 6 resolution levels, 64x64 blocks and LRCP |
| HTJ2K | 5 decompositions; 64x64 blocks; TLM; RPCL; MCT for three components; reversible for `.201`/`.202` and irreversible for `.203`; OpenJPH default quantization for lossy | `ht_params` (`employ_color_transform`, `insert_tlm_markers`, progression) and `HtJ2kParams` defaults; quality 0 selects `create_openjph_steps(..., -1.0)` | `InvokeHTJ2KEncodeFrame` with progression `2` for `.202` and `-1` (OpenJPH default, RPCL) otherwise, `isReversible`, `isUsingColorTransform = rgb`, and storage width separate from precision |

On decode, both sides produce the layout in `$shape`. Rust applies the dataset's Photometric Interpretation; for sequential JPEG, `convert_colorspace_to_rgb` turns YBR_FULL and YBR_FULL_422 into RGB, which is what the native JPEG wrapper requests for three components. JPEG 2000 and HTJ2K decoders undo MCT and return RGB.

`compare` checks the table: an encode row must be byte-identical and both decoders must return the same pixels for a decode row. A `false` in `bytes_equal` is a failed case even though the process exits zero, and it points at a changed codec or a setting that drifted rather than at the harness.

#### Compare encoded bytes and decoded pixels explicitly

`compare` reports the three checks as booleans. Run the same checks by hand when a run must archive lengths, SHA-256 values and the first differing offset. The example uses `mono8-tiny`, syntax 90 (JPEG 2000 Lossless); replace the fixture, frame index, format name and syntax number per case.

1. Extract the frame and its layout. `frame` writes the native frame bytes and prints `WIDTH HEIGHT BITS_STORED BYTES_PER_SAMPLE SAMPLES SIGNED RGB`; keep those seven integers for `$shape`, which is `32,32,8,1,1,0,0` for `mono8-tiny`.

   ```powershell
   target/release/radicom-codec-benchmarks.exe frame benchmarks/fixtures/mono8-tiny.dcm 0 raw.bin
   $shape = 32,32,8,1,1,0,0
   ```

2. Encode the same bytes independently. `radicom-compress` writes the encoded DICOM dataset and its codestream; `frame` extracts the compared payload, and the dataset itself is the metadata carrier for step 4. The native executable takes the raw frame and `$shape` from step 1. The CLI and the benchmark both take their settings from `params_for`, so the payload is the one the comparison times.

   ```powershell
   target/release/radicom-compress.exe benchmarks/fixtures/mono8-tiny.dcm `
       --output-dir encoded --format j2k_lossless
   target/release/radicom-codec-benchmarks.exe frame `
       encoded/mono8-tiny_j2k_lossless.dcm 0 rust.j2k
   .interop/benchmarks-native/radicom-native-bench.exe `
       raw.bin native.j2k 90 encode 1 @shape
   ```

3. Compare the encoded payloads. The Rust file is the stored encapsulated payload, so an odd-length codestream carries one zero DICOM pad byte. Require equal lengths and bytes, or a difference of exactly one trailing `0x00` byte on the Rust side. Record both lengths, SHA-256 values and the first differing offset.

   ```powershell
   Get-FileHash rust.j2k, native.j2k -Algorithm SHA256
   ```

4. Decode each codestream with both decoders. Wrap the codestream in the encoded dataset from step 2 with `pack-stream`; the Rust DICOM entry point then decodes that dataset, and the native executable decodes the raw buffer. Use the encoded dataset as the wrapper, not the original fixture: classic JPEG and JPEG 2000 encoders update the Photometric Interpretation, and a wrapper built from the source decodes the same codestream with the wrong colour conversion.

   ```powershell
   # Rust stream: strip the DICOM pad byte for the native decoder
   $bytes = [IO.File]::ReadAllBytes('rust.j2k')
   $comparable = 'rust.j2k'
   if ($bytes.Length -eq 1 + (Get-Item native.j2k).Length -and $bytes[-1] -eq 0) {
       $comparable = 'rust-stripped.j2k'
       [IO.File]::WriteAllBytes($comparable, [byte[]]($bytes[0..($bytes.Length - 2)]))
   }
   target/release/radicom-codec-benchmarks.exe pack-stream `
       encoded/mono8-tiny_j2k_lossless.dcm 1.2.840.10008.1.2.4.90 rust.j2k rust.dcm
   target/release/radicom-codec-benchmarks.exe frame-run rust.dcm 0 j2k_lossless decode 1 rust-dec-rust.bin
   .interop/benchmarks-native/radicom-native-bench.exe `
       $comparable native-dec-rust.bin 90 decode 1 @shape

   # Native stream: both decoders
   target/release/radicom-codec-benchmarks.exe pack-stream `
       encoded/mono8-tiny_j2k_lossless.dcm 1.2.840.10008.1.2.4.90 native.j2k native.dcm
   target/release/radicom-codec-benchmarks.exe frame-run native.dcm 0 j2k_lossless decode 1 rust-dec-native.bin
   .interop/benchmarks-native/radicom-native-bench.exe `
       native.j2k native-dec-native.bin 90 decode 1 @shape
   ```

5. Check the four decoded files. The pair decoded from the Rust codestream must be identical, and so must the pair decoded from the native codestream; those are the two interoperability directions, C/C++ decoding Rust output and Rust decoding C/C++ output. For a lossless syntax every file must also equal `raw.bin`.

Archive one row per case with the fixture, frame, syntax, both encoded lengths and hashes, the first differing offset, both decoded hashes for each codestream, and the source-match result. `compare` performs exactly these steps for every case and prints them as `bytes_equal`, `rust_matches_source` and `native_matches_source`. The frame payloads exclude the DICOM wrapper; `pack-stream` writes a single-frame encapsulated dataset, and the whole-file interoperability checks cover fragment headers, offset tables and bytes after EOC. An odd codestream needs one zero alignment byte; more than one byte after EOC is a payload regression.

#### Turning the output into the gate

For every `(case, frame, syntax, operation, stream)`:

1. Divide `rust_ms` by `native_ms` in each round.
2. Run three independent process rounds with at least ten measured operations per case, then take the median of the three per-case ratios.
3. Apply the limit: JPEG 2000 `.90` and `.91` below `1.00` with SIMD enabled and at most `1.05` with `RADICOM_J2K_SIMD=0`; every other family at most `1.05`. Run the disabled case as a separate process:

   ```powershell
   $env:RADICOM_J2K_SIMD = '0'
   target/release/radicom-codec-benchmarks.exe compare benchmarks/fixtures `
       .interop/benchmarks-native/radicom-native-bench.exe 10 j2k_lossless
   ```

4. Repeat cases above the limit in three additional rounds with a larger operation count, for example 300 operations for frames under 32 KiB, and record each case as pass, fail or inconclusive with all valid rounds.

One `compare` process times Rust before the native codec for every case, so a ratio close to the limit keeps its uncertainty until a reversed-order or separate-process run confirms it. The Rust frame wrapper clones the dataset and allocates the destination `PixelData` inside the timed interval while the native adapter writes into a preallocated buffer; record this difference when small frames are compared, because that overhead is not codec time. Encoded payloads are compared as stored encapsulated data; DICOM fragment layout and bytes after EOC are covered by `pack-stream`, `frame-run` and the whole-file interoperability checks.

Report one row per transfer syntax and direction: cases compared, cases with identical encoded bytes or decoded pixels, cases within the limit, and the worst ratio. A family without a C/C++ reference, such as RLE, is reported as a Rust-only round-trip result and is excluded from the ratio gate.

See the [Windows x64 codec benchmark and interoperability results](codec-performance-results.md) for measured codec timings, binary comparisons, and interoperability results on the fixed DICOM corpus against the pinned native reference.

Follow the [fo-dicom.Codecs reference build](#fo-dicomcodecs-reference-build) to prepare the matching managed and native code. Pass the reference source directory and any additional DICOM test directories to the local validation harness at runtime. The caller chooses the number and locations of the additional directories for each run. Record absolute paths in the local run configuration. Use corpus identifiers and repository-relative paths in published reports and examples. Prepare the frame manifest and buffers described above and share them between both implementations. External-reference harnesses and private corpora are maintained locally and require setup on each machine.

The repository provides portable regression checks for every codec family. Run them from the repository root.

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo doc --workspace --all-features --no-deps
```

For whole-dataset transcode timing, see the [Compression-speed benchmark](compression-benchmark.md).
