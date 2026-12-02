# Windows x64 Codec Benchmark and Interoperability, 2026-12-01

This run compares the Rust workspace at
[`5b95da0`](https://github.com/cocosip/radicom-codecs/commit/5b95da0afab75b1427417f9d0356e2ff169f4d84)
with fo-dicom.Codecs
[`d026cec`](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/d026cecda31d5c0946e40e3ae4a4919a06260a66)
and the local [HTJ2K reference source](reference-sources/fo-dicom-codecs/htj2k.md).
The [validation procedure](codec-performance-validation.md) defines the
per-frame acceptance criteria and retest rules.

## Inputs and builds

The run inspected 134 DICOM files and extracted 413 frames from 101 files.
The normalized inputs include 12 frames from radicom fixtures, 309 from
fo-dicom fixtures, 12 from fo-dicom.Codecs acceptance fixtures, 2 from its
unit fixtures, and 78 from all 18 files in the additional DICOM corpus. The
extraction log accounts for the 33 files that produced no frame. The
reference decoder prepared compressed sources once. Both sides received
the same normalized little-endian samples, including planar reordering,
stored-bit normalization, and conversion of eligible YBR sources to RGB.
The manifest records the source transfer syntax, sample layout, and
SHA-256 for every frame.

| Build | Configuration |
| --- | --- |
| Rust | Rust 1.99.1, x86_64-pc-windows-msvc, Release, radicom 0.3.1 |
| fo-dicom.Codecs | .NET SDK 10.0.403, fo-dicom 5.2.6, CommunityToolkit.HighPerformance 8.4.0, Release |
| Native reference | MSVC 14.44.35207, v143, Windows SDK 10.0.26100.0, Release x64 |
| Reference engines | Managed C# RLE, libjpeg-turbo 3.2.0, CharLS 2.4.5, OpenJPEG 2.5.4, OpenJPH 0.32.0 |
| Timing host | Intel Core Ultra 9 185H, Windows High Performance power plan, logical CPU 4 (affinity mask 0x10) |

RLE, JPEG, and JPEG-LS time in-memory public DICOM transcodes on
single-frame datasets. The timed intervals include each API's dataset and
Pixel Data handling, including output allocation and copying. Parsing,
file I/O, process startup, and hash comparisons are outside the timers.
The managed host disables tiered compilation and loads the Rust Release
adapter into the same process. Both implementations run synchronously on
the same thread on logical CPU 4. Consecutive equal-count batches reverse
which implementation starts. Independent rounds also reverse their
starting side. The logs retain wall time and thread CPU time for each batch.

The JPEG 2000 and HTJ2K comparisons use frame adapters and the
source-built OpenJPEG and OpenJPH entry points. Each interleaved worker
runs both sides synchronously on the same thread with separate caller
output buffers. The run uses separate AVX2 and fallback workers for classic
JPEG 2000 and automatic dispatch for HTJ2K. The public DICOM paths are
also exercised in both directions on the original multi-frame outputs.

Identical timed inputs with the same syntax and sample layout share
measurements. Counts below expand those measurements to each DICOM frame.
Encoding uses the operation-weighted arithmetic mean. Decoding uses the
median of per-round means. The ratio is Rust time divided by reference
time. The limit is 1.05, except classic JPEG 2000 with AVX2 must be
strictly below 1.00.

The native reference DLL SHA-256 is
`E945962B03F976337BF6D4F7746BA33C025C2E152D6C10AAE092CA1DD0E8C915`.
The separate OpenJPEG adapter SHA-256 is
`2CFF21D3F0E7462B4783059960E36CA8C4B88F7135D9B861DB48D20E417AA068`.
The Rust frame adapter SHA-256 is
`C5831FD03BA4A2FD4147CCD00D1B1AB7485A3A43514D5553C8717686DB3CBC40`.
The Rust public-transcode adapter SHA-256 is
`323F4F93D3B78CA7867589E976BA813AC0993748ACDEA6E2100DCEE9523C3AE3`.

| Reference patch file | SHA-256 |
| --- | --- |
| `Codec/DicomHtJpeg2000Codec.cs` | `119D8C46B5D7275312F88CF878EEBAA273ABF6DDFF2EC5FCF49987E48B6A5710` |
| `Native/Dicom.Imaging.Codec.HtJpeg2000.cpp` | `B9BAA92791C088A12ABAB2426D33F1E1BA8B51CF54A92D1DADF30A91F5EAE925` |
| `Native/Common/OpenJPH/interface/ojph_interface.cpp` | `1C468FDA5D01382B873638BE5CF566DB3B01216AC7788B14594397A56D48F4B6` |
| `Native/Common/OpenJPH/interface/ojph_interface.h` | `35BF045457C2267B12B04D9A4BF3D3404ABD8F5DE3B9B91615570E74A6F3A804` |

## RLE

All 413 frames matched at the encoded payload and complete encapsulated
Pixel Data levels. All four encoder and decoder combinations on all
101 files matched the original native Pixel Data and layout, including
all 78 extension frames.

| Direction | Pass / measured | Median Rust ms | Median reference ms | Median ratio | P95 ratio | Worst ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Encode | 413 / 413 | 1.17050 | 3.08106 | 0.4045 | 0.6349 | 0.8166 |
| Decode | 413 / 413 | 0.39824 | 1.21812 | 0.4114 | 0.6408 | 0.9677 |

Three same-core rounds covered 704 distinct operations. Three operations
received three additional rounds. The highest encode ratio was frame
`F00001` at 0.01822 ms versus 0.02232 ms. The highest decode ratio was
frame `F00152` at 0.45507 ms versus 0.47026 ms.

## JPEG

| Syntax | Applicable frames | Both encoded | Identical codestream and encapsulation | Interop on Rust output | Interop on reference output |
| --- | ---: | ---: | ---: | ---: | ---: |
| Baseline Process 1 (.50) | 221 | 221 | 221 | 221 | 221 |
| Extended Process 2/4 (.51) | 276 | 267 | 267 | 267 | 267 |
| Lossless Process 14 (.57) | 412 | 412 | 399 | 412 | 399 |
| Lossless Process 14 SV1 (.70) | 412 | 412 | 399 | 412 | 399 |

Interop requires both public decoders to return the same native Pixel Data,
agree on the decoded layout, preserve source geometry, and recover the
source bytes for lossless syntaxes. For .51, Rust rejected nine 10-bit
input frames in three files. The reference encoded those inputs as
12-bit JPEG. Rust rejected all three reference files on decode because
their codestream precision did not match Bits Stored.

For each lossless syntax, 13 codestreams across five files first differed
at byte offset 24, the start-of-frame precision field. The reference
wrote precision 12 for 10-bit input and precision 16 for 14-bit and
15-bit input. Rust wrote the stored precision. Both decoders recovered
the source from the Rust streams. The Rust decoder rejected the reference
streams because the advertised precisions disagree. These frames have
incompatible encode settings, and their reference streams have no
shared-stream decode benchmark.

The accepted sequential comparisons used quality 90, grayscale sampling
for monochrome and 4:2:2 sampling for color. The lossless comparisons
used predictor 1 and point transform 0. The run excluded 331 frame/syntax
pairs for sequential precision, lossy palette, or signed color constraints.
The fo-dicom.Codecs Windows x64 build uses the vendored libjpeg-turbo
configuration with `WITH_SIMD` unset.

| Syntax | Direction | Pass / comparable | Inconclusive | Median Rust ms | Median reference ms | Median ratio | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| .50 | Encode | 220 / 221 | 1 | 1.26630 | 2.58118 | 0.5668 | 0.9894 |
| .50 | Decode | 221 / 221 | 0 | 0.50896 | 0.99699 | 0.5907 | 0.9314 |
| .51 | Encode | 266 / 267 | 1 | 1.07281 | 2.11920 | 0.5337 | 1.0012 |
| .51 | Decode | 265 / 267 | 2 | 0.43913 | 0.80121 | 0.5893 | 1.0604 |
| .57 | Encode | 399 / 399 | 0 | 1.63169 | 6.37776 | 0.2442 | 0.4702 |
| .57 | Decode | 399 / 399 | 0 | 0.82618 | 2.36428 | 0.4424 | 0.9440 |
| .70 | Encode | 399 / 399 | 0 | 1.74751 | 7.35737 | 0.2427 | 0.4657 |
| .70 | Decode | 399 / 399 | 0 | 0.85748 | 2.44769 | 0.4443 | 0.9308 |

The three full rounds covered 2,152 distinct timed operations, including
the diagnostic encodes. Sixteen operations received three additional
rounds. The .50 encode of `F00324` and .51 encode of `F00327` crossed
the limit between the original and retest series. The .51 decodes
`F00154` and `F00374` share the same measured input. Their combined ratio
was 1.0604, with 1.2592 in the initial series and 1.0455 in the retest.

## JPEG-LS

| Syntax | Applicable frames | Identical codestream and encapsulation | Interop on each encoder output | Extension frames |
| --- | ---: | ---: | ---: | ---: |
| Lossless (.80) | 412 | 412 | 412 | 77 |
| Near-Lossless (.81) | 301 | 301 | 301 | 49 |

Both decoders reproduced the source bytes for all .80 frames. Both
encoders used `NEAR=3` for .81, and both decoders produced byte-identical
reconstructions with matching layout for every .81 stream. Six signed
16-bit grayscale frames in four files exceeded an absolute error of 3
when interpreted as signed pixels. The largest signed error was 65,535
where 32,767 reconstructed as -32,768. The corresponding 16-bit unsigned
code values stayed within three in all six frames. This signed sample
error applies to both implementations. The extraction manifest and
decoded hash table retain the file identifiers and layouts.

| Syntax | Direction | Pass / measured | Over | Inconclusive | Median Rust ms | Median reference ms | Median ratio | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| .80 | Encode | 410 / 412 | 0 | 2 | 3.44167 | 4.46817 | 0.7064 | 0.8829 |
| .80 | Decode | 408 / 412 | 2 | 2 | 2.91456 | 3.44199 | 0.8387 | 1.1323 |
| .81 | Encode | 297 / 301 | 0 | 4 | 3.02549 | 3.47330 | 0.7858 | 1.0769 |
| .81 | Decode | 299 / 301 | 0 | 2 | 1.95842 | 2.30351 | 0.8730 | 1.0084 |

The full series covered 1,184 distinct operations. Thirty-seven operations
received three additional rounds. The two .80 decode rows over the limit
share one measured input (`F00007` and `F00161`). The combined medians
were 0.78507 ms in Rust and 0.69333 ms in fo-dicom with CharLS. The
Rust/reference ratio was 1.0666 from the initial rounds and 1.0827
from the retest rounds.

## Classic JPEG 2000

The OpenJPEG reference uses six resolution levels and 64-by-64 code blocks.
Both syntaxes use the multiple-component transform for RGB. Lossless .90
uses the reversible transform and ends with an unrestricted layer. Lossy
.91 uses the irreversible transform. Both use rate targets of 1280, 640,
320, 160, 80, 40, and `20 * Bits Stored / Bits Allocated`.

| Syntax | Comparable frames | Identical codestream and encapsulation in both Rust modes | Identical decoded Pixel Data and layout | Reference encode unavailable |
| --- | ---: | ---: | ---: | ---: |
| Lossless (.90) | 410 | 410 | 410 | 2 |
| Lossy (.91) | 299 | 299 | 299 | 2 |

Both Rust AVX2 settings and the reference agreed on the complete
codestreams through structural EOC, encapsulation, and decoded native
Pixel Data. All comparable lossless frames recovered the source. The
reference encoder rejected frames `F00010` and `F00091`, both
3-by-3, under each syntax. Both public decoders successfully decoded
the Rust outputs for those four configurations. Their encode comparison
and shared-stream timing remain unavailable.

The syntax matrix excluded one signed RGB frame per syntax and 111 palette
frames from .91. The 709 comparable frame and syntax pairs yielded 590
distinct sets of timing inputs. All 1,180 encode and decode operations
passed the public-output hash check in both Rust modes and OpenJPEG before
timing.

| Syntax | Rust mode | Direction | Pass / measured | Inconclusive | Median Rust ms | Median OpenJPEG ms | Median ratio | P95 ratio | Worst ratio |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| .90 | AVX2 | Encode | 410 / 410 | 0 | 14.24999 | 17.27224 | 0.8191 | 0.8556 | 0.9094 |
| .90 | AVX2 | Decode | 407 / 410 | 3 | 10.88965 | 11.75843 | 0.9083 | 0.9481 | 0.9862 |
| .90 | AVX2 disabled | Encode | 410 / 410 | 0 | 13.79364 | 16.52458 | 0.8265 | 0.8641 | 0.9139 |
| .90 | AVX2 disabled | Decode | 410 / 410 | 0 | 10.88777 | 11.67976 | 0.9214 | 0.9656 | 1.0209 |
| .91 | AVX2 | Encode | 298 / 299 | 1 | 14.06690 | 17.64206 | 0.7630 | 0.8431 | 0.9525 |
| .91 | AVX2 | Decode | 299 / 299 | 0 | 4.18930 | 4.63004 | 0.8868 | 0.9451 | 0.9811 |
| .91 | AVX2 disabled | Encode | 299 / 299 | 0 | 10.74482 | 13.47733 | 0.7650 | 0.8395 | 0.8912 |
| .91 | AVX2 disabled | Decode | 299 / 299 | 0 | 3.90642 | 4.30415 | 0.8968 | 0.9433 | 0.9693 |

Both Rust modes completed three full same-core rounds, followed by three
additional rounds for 62 distinct operations. There were no confirmed
over-limit results after the retest. These four AVX2 cases crossed the
strict 1.00 limit between the initial series and retest.

| Frame | Syntax | Direction | Initial ratio | Retest ratio | Combined ratio |
| --- | --- | --- | ---: | ---: | ---: |
| `F00256` | .90 | Decode | 1.1666 | 0.9438 | 0.9363 |
| `F00270` | .90 | Decode | 1.0335 | 0.9057 | 0.9240 |
| `F00386` | .90 | Decode | 1.0147 | 0.9155 | 0.9072 |
| `F00247` | .91 | Encode | 1.0870 | 0.7736 | 0.9525 |

## HTJ2K

Rust used automatic dispatch and set `RADICOM_HTJ2K_COM` to
`OpenJPH Ver 0.32.0.` to match the reference encoder comment. Each comparison
includes the complete codestream through structural EOC, the comment, and
the encapsulated Pixel Data, including fragment padding.

| Syntax | Frames | Identical codestream and encapsulation | Interop on each encoder output | Additional corpus frames |
| --- | ---: | ---: | ---: | ---: |
| Lossless (.201) | 412 | 412 | 412 | 77 |
| Lossless RPCL (.202) | 412 | 412 | 412 | 77 |
| Lossy configuration (.203) | 301 | 301 | 301 | 49 |

Both public decoders returned identical native Pixel Data and layout on all
four encoder and decoder combinations for 293 file and syntax pairs. Both
lossless syntaxes recovered the source bytes. The maximum absolute decoded
sample error for .203 was 5. The matrix excluded one signed RGB frame per
syntax and 111 palette frames from .203.

All 1,886 distinct encode and decode operations passed the native adapter
output-hash check before timing. Round one ran on December 1. The full
second and third rounds and three additional rounds for 27 distinct
operations ran on December 2 with the same adapter binaries, CPU affinity,
and power plan. The abandoned partial second round is excluded from the
statistics.

| Syntax | Direction | Pass / measured | Inconclusive | Median Rust ms | Median OpenJPH ms | Median ratio | P95 ratio | Worst ratio |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| .201 | Encode | 410 / 412 | 2 | 1.67487 | 2.04772 | 0.7780 | 0.8859 | 0.9417 |
| .201 | Decode | 412 / 412 | 0 | 1.19710 | 1.49850 | 0.7732 | 0.9696 | 1.0357 |
| .202 | Encode | 412 / 412 | 0 | 1.59516 | 2.00676 | 0.7699 | 0.9326 | 0.9599 |
| .202 | Decode | 412 / 412 | 0 | 1.11429 | 1.41182 | 0.7748 | 0.9468 | 0.9963 |
| .203 | Encode | 296 / 301 | 5 | 2.08845 | 2.12555 | 0.8725 | 1.0044 | 1.0579 |
| .203 | Decode | 301 / 301 | 0 | 1.25806 | 1.66812 | 0.7510 | 0.8619 | 0.9975 |

The run classified 2,243 timing rows as passing and seven as inconclusive,
with zero confirmed over-limit results. All seven inconclusive rows are
encodes that crossed the 1.05 threshold between the initial and retest
series. `F00127` and `F00188` share one measured input.

| Frame | Syntax | Initial ratio | Retest ratio | Combined ratio |
| --- | --- | ---: | ---: | ---: |
| `F00132` | .201 | 1.9912 | 0.3070 | 0.8336 |
| `F00137` | .201 | 1.0593 | 0.6088 | 0.8439 |
| `F00127`, `F00188` | .203 | 1.0747 | 0.8209 | 0.9642 |
| `F00208` | .203 | 1.0687 | 0.9841 | 1.0264 |
| `F00275` | .203 | 1.1264 | 0.9900 | 1.0579 |
| `F00296` | .203 | 1.0763 | 0.8716 | 0.9795 |

## Original compressed DICOM replay

The public decoders replayed 51 independently encoded DICOM files from the
input corpora and historical fixtures. The matching files had identical
native Pixel Data and layout. Each HTJ2K syntax contributed one matching file.

| Transfer syntax | Files | Matching output | Reference only | Rust only | Neither decoded |
| --- | ---: | ---: | ---: | ---: | ---: |
| RLE | 6 | 6 | 0 | 0 | 0 |
| JPEG .50 | 9 | 5 | 1 | 1 | 2 |
| JPEG .51 | 2 | 1 | 0 | 1 | 0 |
| JPEG .57 | 1 | 1 | 0 | 0 | 0 |
| JPEG .70 | 17 | 9 | 8 | 0 | 0 |
| JPEG-LS .80 | 4 | 3 | 1 | 0 | 0 |
| JPEG-LS .81 | 2 | 2 | 0 | 0 | 0 |
| JPEG 2000 .90 | 3 | 2 | 1 | 0 | 0 |
| JPEG 2000 .91 | 4 | 3 | 1 | 0 | 0 |
| HTJ2K .201, .202, and .203 | 3 | 3 | 0 | 0 | 0 |
| Total | 51 | 35 | 12 | 2 | 2 |

Classic JPEG 2000 produced the same results with Rust AVX2 enabled and
disabled on the seven replay files. The per-file replay table and decoder
logs are in `.interop/validation-20261201-current/`.

## Workspace checks

On December 2, formatting, Clippy with warnings denied, and Rustdoc passed.
The all-features workspace test run passed all 518 tests after setting
`TEMP` and `TMP` to a writable location for the Windows CLI fixtures.

## Evidence

The ignored local directory
`.interop/validation-20261201-current/` contains the Release build logs
and adapters. Its `data/` subdirectory contains the frame manifest and
extraction skips, public encoder and decoder logs, original encoded DICOM
outputs, per-frame encoded hashes and offsets, decoded pixel hashes and
layout comparisons, case selection, and raw timing rounds. The source
DICOM data and extracted samples stay in the local evidence directory.
