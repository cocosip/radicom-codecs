# Compression-speed benchmark

For the real-DICOM Pixel Data benchmark and acceptance rules, see
[DICOM Codec Performance and Validation](codec-performance-validation.md).

`radicom-bench` reports how fast each transfer syntax encodes and decodes. It is
a development tool shipped in the internal `radicom-codecs-tool` crate; it is not
part of CI and never runs under `cargo test`.

```powershell
cargo run --release -p radicom-codecs-tool --bin radicom-bench
```

## What it measures

- **Encode**: one `Dataset::clone_with_syntax(target, params)` call from an
  uncompressed Explicit VR Little Endian dataset to the target syntax. This is
  the same path `radicom-compress` uses, so the number includes the dataset copy
  and the encapsulated Pixel Data assembly. File I/O, DICOM parsing and process
  startup are excluded.
- **Decode**: `clone_with_syntax` back to Explicit VR Little Endian of the
  encoded dataset, with the encode done once outside the timed loop.
- **MB/s** gives raw pixel bytes divided by the median time (1 MB = 10^6 bytes).
- **Ratio** divides the sum of encoded frame payload lengths by the raw pixel
  length. A value below 1 means the encoded payload is smaller.
- **Check** reports `exact` when lossless grayscale decoding reproduces the
  source bytes. The tool reports `lossy` for lossy grayscale cases and skips
  the pixel comparison for color cases, marked `-`.

## Protocol

- One untimed encode prepares the decode input and determines the number of
  timed operations per direction. The default is five, reduced to three
  when the initial encode takes at least 500 ms and one when it takes at least
  2 s. The tool reports the median per case.
- Single-threaded codec calls. Set CPU affinity externally when comparing runs.
- Release builds only. The binary refuses to run with `debug_assertions`, where
  the numbers are meaningless.
- Absolute numbers are machine-specific. The relative ordering between syntaxes
  is the useful part.

## Inputs

By default the binary generates five deterministic images with integer-only
math, so every machine and commit encodes the same bytes:

| Name | Rows x columns | Bits allocated/stored | Samples | Photometric |
|---|---|---|---|---|
| CT 512x512 16/16 | 512 x 512 | 16/16, signed | 1 | MONOCHROME2 |
| CR 2048x2048 16/12 | 2048 x 2048 | 16/12 | 1 | MONOCHROME2 |
| MG 3328x4096 16/12 | 3328 x 4096 | 16/12 | 1 | MONOCHROME2 |
| US 640x480 8/8 RGB | 480 x 640 | 8/8 | 3 | RGB |
| SC 1024x768 8/8 | 768 x 1024 | 8/8 | 1 | MONOCHROME2 |

Each image is a smooth bilinear field from a coarse random grid, integer noise
and three hard-edged rectangles, so the entropy is in the range of real medical
images rather than a checkerboard. It is still synthetic: use `--corpus` for
clinical realism.

- `--corpus <dir>` benchmarks uncompressed `.dcm` files instead. Compressed
  sources are rejected; measuring them would time decode plus encode.
- `--dump <dir>` writes the raw pixel frames so external implementations can
  encode the identical bytes.
- `--format <suffix>` limits the run to one target, exactly like
  `radicom-compress`.
- `--runs <n>` overrides the default timed count for cases below 500 ms.

Supply real DICOM files locally. The synthetic generator is tracked in
[radicom-bench.rs](../../crates/radicom-codecs-tool/src/bin/radicom-bench.rs).
Keep private corpora and generated results outside version control.

## Reference run

Measured on December 2, 2026 at Rust source revision `5b95da0`. The host
used an Intel Core Ultra 9 185H (16 cores, 22 logical CPUs), Windows 11
build 26300.9974, the High Performance power plan, and rustc 1.99.1
(`x86_64-pc-windows-msvc`). Three complete Release runs used the default
codec settings and were pinned to logical CPU 4 (mask `0x10`). The table
reports the median of the three per-run values for each timing and throughput.

```text
image                    syntax                            enc ms    MB/s  ratio    dec ms    MB/s  check
------------------------------------------------------------------------------------------------------------
CT 512x512 16/16         RLE Lossless                         1.5   359.9   0.84       0.5  1123.4  exact
CT 512x512 16/16         JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CT 512x512 16/16         JPEG Extended Process 2/4      unsupported: codec JPEG Extended Process 2/4: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CT 512x512 16/16         JPEG Lossless Process 14             2.0   257.0   0.71       1.6   333.9  exact
CT 512x512 16/16         JPEG Lossless Process 14 SV1         2.0   264.0   0.71       1.7   315.6  exact
CT 512x512 16/16         JPEG-LS Lossless                     4.8   110.2   0.64       5.0   104.7  exact
CT 512x512 16/16         JPEG-LS Near-Lossless                5.6    93.2   0.50       5.1   102.8  lossy
CT 512x512 16/16         JPEG 2000 Lossless                  43.7    12.0   0.64      37.8    13.9  exact
CT 512x512 16/16         JPEG 2000 Lossy                     45.2    11.6   0.06       6.2    84.3  lossy
CT 512x512 16/16         HTJ2K Lossless                       1.8   294.9   0.65       1.4   375.3  exact
CT 512x512 16/16         HTJ2K Lossless RPCL                  1.9   279.1   0.65       1.3   406.2  exact
CT 512x512 16/16         HTJ2K Lossy                          2.0   261.7   0.67       1.5   355.5  lossy
CR 2048x2048 16/12       RLE Lossless                        32.5   258.1   0.67      19.2   436.9  exact
CR 2048x2048 16/12       JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CR 2048x2048 16/12       JPEG Extended Process 2/4           68.0   123.4   0.28      29.9   280.9  lossy
CR 2048x2048 16/12       JPEG Lossless Process 14            28.3   296.3   0.50      29.1   287.8  exact
CR 2048x2048 16/12       JPEG Lossless Process 14 SV1        27.6   303.7   0.50      29.5   284.7  exact
CR 2048x2048 16/12       JPEG-LS Lossless                    80.2   104.6   0.42      86.4    97.1  exact
CR 2048x2048 16/12       JPEG-LS Near-Lossless              100.4    83.6   0.27      86.9    96.5  lossy
CR 2048x2048 16/12       JPEG 2000 Lossless                 494.2    17.0   0.40     444.7    18.9  exact
CR 2048x2048 16/12       JPEG 2000 Lossy                    520.9    16.1   0.06      95.0    88.3  lossy
CR 2048x2048 16/12       HTJ2K Lossless                      27.1   310.1   0.42      19.9   421.1  exact
CR 2048x2048 16/12       HTJ2K Lossless RPCL                 26.9   311.5   0.42      19.7   426.3  exact
CR 2048x2048 16/12       HTJ2K Lossy                         30.3   277.3   0.43      22.5   372.8  lossy
MG 3328x4096 16/12       RLE Lossless                       105.5   258.3   0.67      57.5   473.8  exact
MG 3328x4096 16/12       JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
MG 3328x4096 16/12       JPEG Extended Process 2/4          204.6   133.2   0.28      85.9   317.3  lossy
MG 3328x4096 16/12       JPEG Lossless Process 14            84.3   323.6   0.50      96.7   282.0  exact
MG 3328x4096 16/12       JPEG Lossless Process 14 SV1        91.4   298.3   0.50     100.3   271.7  exact
MG 3328x4096 16/12       JPEG-LS Lossless                   281.3    96.9   0.42     305.1    89.4  exact
MG 3328x4096 16/12       JPEG-LS Near-Lossless              326.2    83.6   0.27     286.7    95.1  lossy
MG 3328x4096 16/12       JPEG 2000 Lossless                1754.7    15.5   0.40    1550.8    17.6  exact
MG 3328x4096 16/12       JPEG 2000 Lossy                   1703.6    16.0   0.06     341.8    79.8  lossy
MG 3328x4096 16/12       HTJ2K Lossless                     101.0   269.9   0.42      71.7   380.4  exact
MG 3328x4096 16/12       HTJ2K Lossless RPCL                101.9   267.5   0.42      74.3   367.1  exact
MG 3328x4096 16/12       HTJ2K Lossy                        115.1   236.8   0.43      84.1   324.3  lossy
US 640x480 8/8 RGB       RLE Lossless                         3.1   294.6   0.84       1.1   834.3  -
US 640x480 8/8 RGB       JPEG Baseline Process 1              3.2   290.4   0.06       1.8   524.2  -
US 640x480 8/8 RGB       JPEG Extended Process 2/4            3.1   293.7   0.06       1.8   517.2  -
US 640x480 8/8 RGB       JPEG Lossless Process 14             4.8   193.8   0.54       3.3   280.8  -
US 640x480 8/8 RGB       JPEG Lossless Process 14 SV1         5.0   185.6   0.54       3.3   278.3  -
US 640x480 8/8 RGB       JPEG-LS Lossless                    13.8    66.9   0.39      14.2    65.1  -
US 640x480 8/8 RGB       JPEG-LS Near-Lossless               20.1    45.8   0.16      13.0    71.1  -
US 640x480 8/8 RGB       JPEG 2000 Lossless                  46.5    19.8   0.25      40.0    23.0  -
US 640x480 8/8 RGB       JPEG 2000 Lossy                     28.6    32.2   0.06      14.7    62.9  -
US 640x480 8/8 RGB       HTJ2K Lossless                       5.7   161.8   0.28       4.4   207.9  -
US 640x480 8/8 RGB       HTJ2K Lossless RPCL                  5.5   166.7   0.28       4.0   229.7  -
US 640x480 8/8 RGB       HTJ2K Lossy                          5.1   180.4   0.13       3.7   252.4  -
SC 1024x768 8/8          RLE Lossless                         1.7   458.6   0.84       0.3  2643.5  exact
SC 1024x768 8/8          JPEG Baseline Process 1              3.6   216.3   0.16       1.8   438.9  lossy
SC 1024x768 8/8          JPEG Extended Process 2/4            3.6   216.2   0.16       1.8   445.8  lossy
SC 1024x768 8/8          JPEG Lossless Process 14             3.6   221.5   0.57       2.6   301.8  exact
SC 1024x768 8/8          JPEG Lossless Process 14 SV1         3.6   216.0   0.57       2.6   304.0  exact
SC 1024x768 8/8          JPEG-LS Lossless                    10.6    74.5   0.42      10.5    75.2  exact
SC 1024x768 8/8          JPEG-LS Near-Lossless               15.8    49.9   0.18      10.7    73.4  lossy
SC 1024x768 8/8          JPEG 2000 Lossless                  51.8    15.2   0.38      45.9    17.1  exact
SC 1024x768 8/8          JPEG 2000 Lossy                     51.3    15.3   0.06      11.2    70.0  lossy
SC 1024x768 8/8          HTJ2K Lossless                       5.1   154.0   0.41       3.1   253.3  exact
SC 1024x768 8/8          HTJ2K Lossless RPCL                  4.6   170.8   0.41       3.1   250.7  exact
SC 1024x768 8/8          HTJ2K Lossy                          6.1   129.5   0.39       3.7   215.3  lossy
```

All three runs measured 56 of the 60 image and syntax combinations. The
four unsupported cases are the two sequential JPEG syntaxes for the
16-bit CT image and baseline JPEG for the 12-bit CR and MG images.
All 28 measured lossless grayscale cases reproduced the source bytes.

### Comparison with the November 26 snapshot

The published November 26 snapshot used revision `216a565` plus the local
benchmark change. Encode and decode took less time in the December 2
snapshot for all 56 comparable cases. The snapshots came from separate
sessions without background-load or CPU-frequency measurements. The three
December runs alone measured 91.5 to 108.5 ms for MG HTJ2K lossless encoding
on the same logical CPU. The timing differences between snapshots can
include both implementation changes and machine variation.

| Image | Transfer syntax | November 26 encode / decode (ms) | December 2 encode / decode (ms) |
| --- | --- | ---: | ---: |
| CT 512x512 16/16 | JPEG-LS Lossless | 43.1 / 42.2 | 4.8 / 5.0 |
| MG 3328x4096 16/12 | JPEG Extended Process 2/4 | 507.0 / 1962.6 | 204.6 / 85.9 |
| MG 3328x4096 16/12 | JPEG-LS Lossless | 2199.7 / 2381.5 | 281.3 / 305.1 |
| MG 3328x4096 16/12 | JPEG 2000 Lossless | 2435.7 / 2308.1 | 1754.7 / 1550.8 |
| MG 3328x4096 16/12 | HTJ2K Lossless | 718.3 / 489.4 | 101.0 / 71.7 |

At the displayed precision, 54 of the 56 ratios matched the older
snapshot. On the 8-bit SC image, both sequential JPEG ratios were 0.14
in the older snapshot and 0.16 in all three December runs. These ratios
come from encoded payload lengths and have no timing component.

## Comparing with other implementations

Follow [DICOM Codec Performance and Validation](codec-performance-validation.md)
for native-reference acceptance. It specifies raw frame extraction, matching
codec parameters, same-core interleaved timing, shared codestreams, byte
comparisons, and the applicable performance limits. The
[fo-dicom.Codecs report](codec-performance-results-2026-12-01.md) records
the measured results on real DICOM inputs.

The dataset benchmark includes dataset copying and Pixel Data assembly.
A direct frame comparison must use matching operation boundaries and record
allocation and color-processing costs for both implementations. Use codec
library calls on preloaded buffers to exclude process startup and file I/O.

## Updating these numbers

Re-run the tracked tool and record the source revision, machine, parameters,
and timing method alongside any published measurements. Keep local logs and
private inputs outside version control. Reference results included in this
document should be understandable from the document itself.

The current acceptance procedure is defined in the validation document linked
above. Timing assertions are unsuitable for shared CI runners.
