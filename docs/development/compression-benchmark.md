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

Measured at Rust source revision `d7dc323` with rustc 1.100.1
(`x86_64-pc-windows-msvc`). The host used an Intel Core Ultra 9 185H (16 cores,
22 logical CPUs), Windows 11 build 26300.10251, and the High Performance power
plan. Three complete Release runs used the default codec settings and were
pinned to logical CPU 4 (mask `0x10`). The table reports the median of the
three per-run values for each timing and throughput.

```text
image                    syntax                            enc ms    MB/s  ratio    dec ms    MB/s  check
------------------------------------------------------------------------------------------------------------
CT 512x512 16/16         RLE Lossless                         2.1   255.6   0.84       0.8   668.2  exact
CT 512x512 16/16         JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CT 512x512 16/16         JPEG Extended Process 2/4      unsupported: codec JPEG Extended Process 2/4: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CT 512x512 16/16         JPEG Lossless Process 14             2.2   236.2   0.71       1.7   303.5  exact
CT 512x512 16/16         JPEG Lossless Process 14 SV1         2.2   237.0   0.71       1.9   274.4  exact
CT 512x512 16/16         JPEG-LS Lossless                     5.5    95.1   0.64       5.7    92.2  exact
CT 512x512 16/16         JPEG-LS Near-Lossless                6.8    77.0   0.50       6.5    80.7  lossy
CT 512x512 16/16         JPEG 2000 Lossless                  43.0    12.2   0.64      36.1    14.5  exact
CT 512x512 16/16         JPEG 2000 Lossy                     44.6    11.8   0.06       5.9    88.3  lossy
CT 512x512 16/16         HTJ2K Lossless                       1.7   314.7   0.65       1.4   380.3  exact
CT 512x512 16/16         HTJ2K Lossless RPCL                  1.6   318.1   0.65       1.4   371.0  exact
CT 512x512 16/16         HTJ2K Lossy                          1.8   289.3   0.45       1.5   350.0  lossy
CR 2048x2048 16/12       RLE Lossless                        37.2   225.3   0.67      21.5   389.4  exact
CR 2048x2048 16/12       JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
CR 2048x2048 16/12       JPEG Extended Process 2/4           71.1   118.0   0.28      29.6   283.8  lossy
CR 2048x2048 16/12       JPEG Lossless Process 14            28.4   295.3   0.50      28.9   290.4  exact
CR 2048x2048 16/12       JPEG Lossless Process 14 SV1        26.5   316.1   0.50      28.5   294.6  exact
CR 2048x2048 16/12       JPEG-LS Lossless                    73.6   113.9   0.42      85.4    98.2  exact
CR 2048x2048 16/12       JPEG-LS Near-Lossless               98.4    85.2   0.27      68.0   123.3  lossy
CR 2048x2048 16/12       JPEG 2000 Lossless                 469.7    17.9   0.40     419.0    20.0  exact
CR 2048x2048 16/12       JPEG 2000 Lossy                    491.4    17.1   0.06     103.2    81.2  lossy
CR 2048x2048 16/12       HTJ2K Lossless                      30.2   278.2   0.42      20.2   415.6  exact
CR 2048x2048 16/12       HTJ2K Lossless RPCL                 29.4   284.9   0.42      20.1   416.9  exact
CR 2048x2048 16/12       HTJ2K Lossy                         29.8   281.3   0.20      20.6   406.3  lossy
MG 3328x4096 16/12       RLE Lossless                       116.4   234.3   0.67      60.5   450.4  exact
MG 3328x4096 16/12       JPEG Baseline Process 1        unsupported: codec JPEG Baseline Process 1: sequential JPEG supports 8-bit Process 1 or 8/12-bit Process 2/4 samples
MG 3328x4096 16/12       JPEG Extended Process 2/4          228.7   119.2   0.28      84.7   321.7  lossy
MG 3328x4096 16/12       JPEG Lossless Process 14            77.7   351.0   0.50      91.3   298.7  exact
MG 3328x4096 16/12       JPEG Lossless Process 14 SV1        77.9   350.2   0.50      90.7   300.5  exact
MG 3328x4096 16/12       JPEG-LS Lossless                   239.4   113.9   0.42     277.7    98.2  exact
MG 3328x4096 16/12       JPEG-LS Near-Lossless              323.3    84.3   0.27     249.2   109.4  lossy
MG 3328x4096 16/12       JPEG 2000 Lossless                1542.9    17.7   0.40    1678.6    16.2  exact
MG 3328x4096 16/12       JPEG 2000 Lossy                   1626.6    16.8   0.06     341.4    79.9  lossy
MG 3328x4096 16/12       HTJ2K Lossless                     111.3   244.9   0.42      76.0   358.7  exact
MG 3328x4096 16/12       HTJ2K Lossless RPCL                110.6   246.6   0.42      76.4   356.9  exact
MG 3328x4096 16/12       HTJ2K Lossy                        108.1   252.1   0.19      77.6   351.5  lossy
US 640x480 8/8 RGB       RLE Lossless                         3.7   247.2   0.84       1.2   761.0  -
US 640x480 8/8 RGB       JPEG Baseline Process 1              3.6   257.2   0.06       2.0   464.1  -
US 640x480 8/8 RGB       JPEG Extended Process 2/4            3.6   253.8   0.06       1.8   515.2  -
US 640x480 8/8 RGB       JPEG Lossless Process 14             5.3   175.1   0.54       3.6   256.0  -
US 640x480 8/8 RGB       JPEG Lossless Process 14 SV1         5.1   179.4   0.54       3.6   257.6  -
US 640x480 8/8 RGB       JPEG-LS Lossless                    12.2    75.6   0.39      12.5    74.0  -
US 640x480 8/8 RGB       JPEG-LS Near-Lossless               16.3    56.6   0.16      11.1    82.8  -
US 640x480 8/8 RGB       JPEG 2000 Lossless                  41.0    22.5   0.25      34.8    26.5  -
US 640x480 8/8 RGB       JPEG 2000 Lossy                     27.3    33.8   0.06      12.9    71.3  -
US 640x480 8/8 RGB       HTJ2K Lossless                       5.5   166.8   0.28       4.1   223.7  -
US 640x480 8/8 RGB       HTJ2K Lossless RPCL                  5.2   178.3   0.28       3.9   234.9  -
US 640x480 8/8 RGB       HTJ2K Lossy                          3.2   290.7   0.01       2.0   452.7  -
SC 1024x768 8/8          RLE Lossless                         2.3   348.1   0.84       0.2  4123.9  exact
SC 1024x768 8/8          JPEG Baseline Process 1              4.1   192.4   0.16       1.8   431.3  lossy
SC 1024x768 8/8          JPEG Extended Process 2/4            4.0   195.6   0.16       1.8   426.0  lossy
SC 1024x768 8/8          JPEG Lossless Process 14             4.0   198.8   0.57       3.0   258.6  exact
SC 1024x768 8/8          JPEG Lossless Process 14 SV1         4.2   188.7   0.57       3.1   254.8  exact
SC 1024x768 8/8          JPEG-LS Lossless                     8.6    91.0   0.42       7.9    99.3  exact
SC 1024x768 8/8          JPEG-LS Near-Lossless               15.4    51.2   0.18       9.2    85.9  lossy
SC 1024x768 8/8          JPEG 2000 Lossless                  48.7    16.2   0.38      43.1    18.3  exact
SC 1024x768 8/8          JPEG 2000 Lossy                     50.0    15.7   0.06      10.8    72.9  lossy
SC 1024x768 8/8          HTJ2K Lossless                       5.2   151.5   0.41       3.2   247.9  exact
SC 1024x768 8/8          HTJ2K Lossless RPCL                  5.0   158.1   0.41       3.1   255.9  exact
SC 1024x768 8/8          HTJ2K Lossy                          3.4   232.5   0.02       1.9   415.7  lossy
```

All three runs measured 56 of the 60 image and syntax combinations. The
four unsupported cases are the two sequential JPEG syntaxes for the
16-bit CT image and baseline JPEG for the 12-bit CR and MG images.
All 28 measured lossless grayscale cases reproduced the source bytes.

### Comparison with the previous published snapshot

At the displayed precision, the previous snapshot used revision `5b95da0` and
this one uses revision `d7dc323`. Encode was faster in 30 of the 56 comparable
cases and decode in 29; 25 improved in both directions. The remaining cases
moved within the expected run-to-run machine variation. RLE is unchanged
between the two revisions and is included as a control: its times also moved,
showing that absolute milliseconds are host-load dependent.

| Image | Transfer syntax | `5b95da0` encode / decode (ms) | `d7dc323` encode / decode (ms) |
| --- | --- | ---: | ---: |
| SC 1024x768 8/8 | JPEG-LS Lossless | 10.6 / 10.5 | 8.6 / 7.9 |
| US 640x480 8/8 RGB | JPEG-LS Near-Lossless | 20.1 / 13.0 | 16.3 / 11.1 |
| MG 3328x4096 16/12 | JPEG-LS Lossless | 281.3 / 305.1 | 239.4 / 277.7 |
| MG 3328x4096 16/12 | JPEG-LS Near-Lossless | 326.2 / 286.7 | 323.3 / 249.2 |
| MG 3328x4096 16/12 | HTJ2K Lossless | 101.0 / 71.7 | 111.3 / 76.0 |
| CR 2048x2048 16/12 | RLE Lossless | 32.5 / 19.2 | 37.2 / 21.5 |

At the displayed precision, payload ratios match the previous snapshot for 51
of the 56 cases. The five changed ratios are the HTJ2K Lossy rows, where the
current lossy quality configuration produces smaller payloads.

## Comparing with other implementations

Follow [DICOM Codec Performance and Validation](codec-performance-validation.md)
for native-reference acceptance. It specifies raw frame extraction, matching
codec parameters, same-core interleaved timing, shared codestreams, byte
comparisons, and the applicable performance limits. The
[Rust and C/C++ codec benchmark report](codec-performance-results.md) records
the measured results on the fixed DICOM corpus against the native reference.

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
