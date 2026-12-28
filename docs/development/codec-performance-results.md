# Windows x64 Codec Benchmark and Interoperability

This report compares the Rust workspace at
[`d7dc323`](https://github.com/cocosip/radicom-codecs/commit/d7dc323ba04ab3c009ddea67cfb6989a7789fa14)
with the native C/C++ reference adapters. The native side is built from the
pinned fo-dicom.Codecs [`d026cec`](https://github.com/Efferent-Health/fo-dicom.Codecs/commit/d026cecda31d5c0946e40e3ae4a4919a06260a66)
sources and the local [HTJ2K bridge](reference-sources/fo-dicom-codecs/htj2k.md),
using libjpeg-turbo 3.2.1, CharLS 2.4.5, OpenJPEG 2.5.4 and OpenJPH 0.32.0.
The [validation procedure](codec-performance-validation.md) defines the
acceptance criteria and retest rules.

## Inputs and builds

The run uses the fixed public corpus in
[`benchmarks/fixtures`](../../benchmarks/README.md): 24 de-identified DICOM
files covering grayscale/color, signed/unsigned, 8–16-bit, sub-sampled,
multi-frame, palette, and pre-encoded reference inputs. The full matrix
contains 324 frame/syntax/operation rows per round: 104 encode and 220 decode
rows across 11 transfer syntaxes. RLE has no native reference adapter and is
covered by a separate Rust-only round-trip check.

| Build | Configuration |
| --- | --- |
| Rust | Rust 1.100.1, x86_64-pc-windows-msvc, Release |
| Native reference | MSVC 14.44.35207, v143, Windows SDK 10.0.26100.0, Release x64 |
| Reference engines | libjpeg-turbo 3.2.1, CharLS 2.4.5, OpenJPEG 2.5.4, OpenJPH 0.32.0 |
| Timing host | Intel Core Ultra 9 185H, Windows 11 build 26300, High Performance power plan, affinity `0xFFF`, Normal priority |

The benchmark executable SHA-256 is
`1CBD12EB73A365A6F16D3B34A3940AC342A8FAC1B833ED0C3262B62580517C7B`.
The native adapter SHA-256 is
`6A8FFD09FCD7BEFAD6C5B98B4541A5C88CAA68756CCF928E5C0562AFD197CDB9`.

The comparison runs one native process for the whole matrix and calls the Rust
codec in the main process. Each side loads the same input bytes and uses the
same effective syntax settings. Rust timing includes the dataset copy and
destination allocation performed by the public frame entry point; the native
adapter writes into a preallocated buffer. For 8–10 µs cases this harness
overhead is a material part of the measured time.

`RADICOM_HTJ2K_COM` was set to `OpenJPH Ver 0.32.0.`; `RADICOM_J2K_SIMD` was
unset, so JPEG 2000 and HTJ2K used automatic dispatch. The ratio is Rust wall
time divided by native wall time. The gate is strictly below 1.00 for
JPEG 2000 `.90` and `.91`, and at most 1.05 for every other syntax.

## Method

- Full matrix: three process rounds of
  `compare benchmarks/fixtures .interop/benchmarks-native/radicom-native-bench.exe 10 all`.
  Each case's gate value is the median of its three per-round ratios.
- JPEG-LS confirmation: three rounds of the same comparison with 300
  operations per case, for `.80` and `.81`.
- Every encode, decode and cross-decode row compares the complete output bytes
  outside the timer (`bytes_equal`). Lossless decode rows also record whether
  each implementation restores the source pixels.
- The JPEG-LS confirmation uses 300 operations per case to reduce the timing
  uncertainty of the 8 µs `mono8-tiny` fixture.

## Performance gate: full matrix

All **324 / 324** cases pass the gate using the three-round median. All 972
comparison rows have `bytes_equal=true`. Encode and decode columns show the
number of cases, the median case ratio, and the worst per-case median ratio.

| Syntax | Encode cases | Encode median | Decode cases | Decode median | Worst | Pass / total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| JPEG Baseline .50 | 4 | 0.723 | 10 | 0.781 | 1.033 | 14 / 14 |
| JPEG Extended P2/4 .51 | 7 | 0.608 | 15 | 0.724 | 0.902 | 22 / 22 |
| JPEG Lossless P14 .57 | 9 | 0.204 | 19 | 0.567 | 0.924 | 28 / 28 |
| JPEG Lossless P14 SV1 .70 | 9 | 0.201 | 19 | 0.588 | 0.903 | 28 / 28 |
| JPEG-LS Lossless .80 | 11 | 0.746 | 23 | 0.798 | 0.962 | 34 / 34 |
| JPEG-LS Near-Lossless .81 | 11 | 0.841 | 23 | 0.812 | 0.993 | 34 / 34 |
| JPEG 2000 Lossless .90 | 11 | 0.758 | 23 | 0.835 | 0.889 | 34 / 34 |
| JPEG 2000 Lossy .91 | 10 | 0.691 | 21 | 0.746 | 0.805 | 31 / 31 |
| HTJ2K Lossless .201 | 11 | 0.540 | 23 | 0.480 | 0.767 | 34 / 34 |
| HTJ2K Lossless RPCL .202 | 11 | 0.564 | 23 | 0.482 | 0.694 | 34 / 34 |
| HTJ2K Lossy .203 | 10 | 0.500 | 21 | 0.494 | 0.788 | 31 / 31 |

## JPEG-LS confirmation

All **68 / 68** JPEG-LS cases pass the three-round gate: the worst `.80`
median is 0.952 (`ref-jls80` decode) and the worst `.81` median is 1.023
(`mono12-smooth` encode). All 204 rows have `bytes_equal=true`.

The eight-bit cases below show the effect of the dedicated 8-bit mono decoders
and the Rice lookup paths. Ratios are the median of the three round ratios;
min/max show individual rounds; times are medians across the three rounds.

| Case / syntax / operation / stream | Median ratio | Min | Max | Rust µs | Native µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| mono8-tiny .80 encode / generated | 0.840 | 0.837 | 0.842 | 8.20 | 9.80 |
| mono8-tiny .80 decode / rust | 0.924 | 0.886 | 0.948 | 7.30 | 7.90 |
| mono8-tiny .80 decode / native | 0.935 | 0.877 | 0.935 | 7.20 | 7.70 |
| mono8-flat .80 encode / generated | 0.810 | 0.799 | 0.831 | 381.30 | 477.05 |
| mono8-flat .80 decode / rust | 0.765 | 0.731 | 0.771 | 286.50 | 371.70 |
| mono8-flat .80 decode / native | 0.770 | 0.767 | 0.821 | 285.30 | 371.95 |
| mono8-tiny .81 encode / generated | 0.979 | 0.852 | 1.028 | 14.40 | 14.40 |
| mono8-tiny .81 decode / rust | 0.763 | 0.753 | 0.835 | 6.10 | 7.90 |
| mono8-tiny .81 decode / native | 0.750 | 0.660 | 0.753 | 6.00 | 8.00 |
| mono8-flat .81 encode / generated | 0.976 | 0.965 | 0.977 | 716.70 | 733.30 |
| mono8-flat .81 decode / rust | 0.782 | 0.709 | 0.796 | 332.80 | 418.35 |
| mono8-flat .81 decode / native | 0.782 | 0.775 | 0.817 | 332.70 | 427.25 |

Two individual `.81` rows on `mono12-smooth` in round 3 crossed 1.05 during a
loaded window (encode 1.055, decode-rust 1.072); their three-round medians are
1.023 and 1.011, both within the limit.

## Correctness and interoperability

- 972 / 972 full-matrix rows and 204 / 204 JPEG-LS confirmation rows have
  `bytes_equal=true`. A separate post-commit recheck repeated the matrix and
  confirmation and again observed 1,176 / 1,176 equal rows.
- Lossless decode source recovery is `true/true` for every applicable `.57`,
  `.70`, `.80`, `.90`, `.201` and `.202` row. Near-lossless and lossy syntaxes
  are intentionally `false/false` against the source.
- `mono8-tiny` and `mono8-flat` `.80` rows restore the source exactly; the
  `.81` rows match between Rust and native but are not source-exact by design.
- The frozen-baseline parity check reports `PARITY cases=22 mismatches=0`.
- RLE round trip: 10 encode/decode pairs have matching byte counts and exit 0.
- All-format `run` exits 0 with 247 measured operations. Seven `ybr422` rows
  expand from 131072 packed YBR_FULL_422 bytes to 196608 full-resolution RGB
  bytes; the tool checks the documented RGB normalization and re-encode
  identity. All `ybr422` comparison rows in the matrix are still
  `bytes_equal=true`.
- Non-JPEG-LS control: three alternating rounds of the previous baseline and
  this build over 256 non-JPEG-LS cases showed bidirectional median-ratio
  changes (maximum absolute delta 0.195; 24 cases > +0.05 and 19 < -0.05), with
  no one-direction regression. Those crates' source is unchanged.
- Workspace checks: `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets --all-features -- -D warnings`,
  `cargo test --workspace --all-features`,
  `cargo test -p radicom-codecs-jpeg-ls --release`, and
  `cargo doc --workspace --all-features --no-deps` all pass.

## Machine variation

The host was shared with other CPU-heavy jobs during this session. On
8–15 µs cases and on short full-matrix rounds, individual ratios moved across
1.05 between quiet and loaded windows; the bytes always remained equal. The
numbers above are the three consecutive matrix/confirmation rounds from a quiet
window. Absolute milliseconds also depend on CPU frequency and background
load; compare ratios and repeated runs rather than treating one machine's
milliseconds as a constant.

## Evidence

- `.interop/validation-20261228-final/round-*.tsv`: full three-round matrix.
- `.interop/validation-20261228-final/full-jpegls_*.tsv`: JPEG-LS 300-op
  confirmation.
- `.interop/validation-20261228-final/rle-roundtrip.txt`,
  `run-all.txt`, `ab-*.tsv`: round-trip and baseline-control logs.
- `.interop/validation-20261228-final/report.md`: complete local validation
  report.
- `.interop/validation-20261228-recheck/`: post-commit byte-identity recheck.
- `.interop/bench-results/compression-current-*.txt`: synthetic `radicom-bench`
  runs reported in [compression-benchmark.md](compression-benchmark.md).
