//! Decode eight MagSgn quads from a common, unstuffed bit buffer (AArch64 NEON).
//!
//! NEON twin of `decode_avx2.rs`. Each `__m256i` lane group of the x86 kernel
//! becomes the low and high 128-bit halves of a [`V8`] here, keeping every lane
//! in the same position, so both kernels read the same unstuffed words and
//! produce the same sign-magnitude samples and neighbour propagation.

use super::{BlockOutput, ForwardSegmentReader, SHORT_QUAD_ENDS};
use std::arch::aarch64::*;

/// One 256-bit lane group as its low and high NEON halves, in lane order.
type V8 = [uint32x4_t; 2];

#[inline(always)]
unsafe fn signed(value: uint32x4_t) -> int32x4_t {
    vreinterpretq_s32_u32(value)
}

#[inline(always)]
unsafe fn unsigned(value: int32x4_t) -> uint32x4_t {
    vreinterpretq_u32_s32(value)
}

#[inline(always)]
unsafe fn splat(value: i32) -> V8 {
    let lanes = vdupq_n_u32(value as u32);
    [lanes, lanes]
}

#[inline(always)]
unsafe fn and(a: V8, b: V8) -> V8 {
    [vandq_u32(a[0], b[0]), vandq_u32(a[1], b[1])]
}

/// `a & !b`, the `andnot` of the x86 kernel.
#[inline(always)]
unsafe fn andnot(a: V8, b: V8) -> V8 {
    [vbicq_u32(b[0], a[0]), vbicq_u32(b[1], a[1])]
}

#[inline(always)]
unsafe fn or(a: V8, b: V8) -> V8 {
    [vorrq_u32(a[0], b[0]), vorrq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn add(a: V8, b: V8) -> V8 {
    [vaddq_u32(a[0], b[0]), vaddq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn sub(a: V8, b: V8) -> V8 {
    [vsubq_u32(a[0], b[0]), vsubq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn signed_max(a: V8, b: V8) -> V8 {
    [
        unsigned(vmaxq_s32(signed(a[0]), signed(b[0]))),
        unsigned(vmaxq_s32(signed(a[1]), signed(b[1]))),
    ]
}

#[inline(always)]
unsafe fn equal(a: V8, b: V8) -> V8 {
    [vceqq_u32(a[0], b[0]), vceqq_u32(a[1], b[1])]
}

#[inline(always)]
unsafe fn greater(a: V8, b: V8) -> V8 {
    [
        vcgtq_s32(signed(a[0]), signed(b[0])),
        vcgtq_s32(signed(a[1]), signed(b[1])),
    ]
}

/// Selects `when_set` where `mask` is all ones, else `when_clear`.
#[inline(always)]
unsafe fn select(mask: V8, when_set: V8, when_clear: V8) -> V8 {
    [
        vbslq_u32(mask[0], when_set[0], when_clear[0]),
        vbslq_u32(mask[1], when_set[1], when_clear[1]),
    ]
}

/// Logical right shift by a constant.
#[inline(always)]
unsafe fn shr<const N: i32>(value: V8) -> V8 {
    [vshrq_n_u32::<N>(value[0]), vshrq_n_u32::<N>(value[1])]
}

/// Logical right shift by a scalar count.
#[inline(always)]
unsafe fn shr_by(value: V8, count: i32) -> V8 {
    let counts = vdupq_n_s32(-count);
    shlv(value, [unsigned(counts), unsigned(counts)])
}

/// Left shift by a scalar count.
#[inline(always)]
unsafe fn shl_by(value: V8, count: i32) -> V8 {
    let counts = vdupq_n_s32(count);
    shlv(value, [unsigned(counts), unsigned(counts)])
}

/// Left shift by a per-lane count; lanes shifted out become zero.
#[inline(always)]
unsafe fn shlv(value: V8, counts: V8) -> V8 {
    [
        vshlq_u32(value[0], signed(counts[0])),
        vshlq_u32(value[1], signed(counts[1])),
    ]
}

/// Logical right shift by a per-lane count; lanes shifted out become zero.
#[inline(always)]
unsafe fn shrv(value: V8, counts: V8) -> V8 {
    [
        vshlq_u32(value[0], vnegq_s32(signed(counts[0]))),
        vshlq_u32(value[1], vnegq_s32(signed(counts[1]))),
    ]
}

/// Arithmetic shift right by 31, i.e. an all-ones lane for negative values.
#[inline(always)]
unsafe fn srai31(value: V8) -> V8 {
    [
        unsigned(vshrq_n_s32::<31>(signed(value[0]))),
        unsigned(vshrq_n_s32::<31>(signed(value[1]))),
    ]
}

#[inline(always)]
unsafe fn shl31(value: V8) -> V8 {
    [vshlq_n_u32::<31>(value[0]), vshlq_n_u32::<31>(value[1])]
}

/// Negates the lanes whose sign lane is negative; zero stays zero.
#[inline(always)]
unsafe fn apply_sign(value: V8, sign: V8) -> V8 {
    let zero = vdupq_n_s32(0);
    select(
        [
            vcltq_s32(signed(sign[0]), zero),
            vcltq_s32(signed(sign[1]), zero),
        ],
        [
            unsigned(vnegq_s32(signed(value[0]))),
            unsigned(vnegq_s32(signed(value[1]))),
        ],
        value,
    )
}

/// Exponent fields of the integer-to-float conversion, the x86 kernel's
/// branchless `floor(log2(value)) + 1` for positive lanes.
#[inline(always)]
unsafe fn float_bits(value: V8) -> V8 {
    [
        vreinterpretq_u32_f32(vcvtq_f32_s32(signed(value[0]))),
        vreinterpretq_u32_f32(vcvtq_f32_s32(signed(value[1]))),
    ]
}

/// Shifts each 128-bit half toward the high lanes by one 32-bit lane.
#[inline(always)]
unsafe fn half_one(value: V8) -> V8 {
    let zero = vdupq_n_u32(0);
    [
        unsigned(vextq_s32::<3>(signed(zero), signed(value[0]))),
        unsigned(vextq_s32::<3>(signed(zero), signed(value[1]))),
    ]
}

/// Shifts each 128-bit half toward the high lanes by two 32-bit lanes.
#[inline(always)]
unsafe fn half_two(value: V8) -> V8 {
    let zero = vdupq_n_u32(0);
    [
        unsigned(vextq_s32::<2>(signed(zero), signed(value[0]))),
        unsigned(vextq_s32::<2>(signed(zero), signed(value[1]))),
    ]
}

/// Pairs two lane groups: `[a0,b0,a1,b1,a2,b2,a3,b3]` and the high half.
///
/// The x86 kernel reaches the same order with `unpacklo`/`unpackhi` plus
/// `permute2x128`; the two NEON halves use the corresponding zips.
#[inline(always)]
unsafe fn pair_order(a: V8, b: V8) -> [V8; 2] {
    [
        [
            unsigned(vzip1q_s32(signed(a[0]), signed(b[0]))),
            unsigned(vzip2q_s32(signed(a[0]), signed(b[0]))),
        ],
        [
            unsigned(vzip1q_s32(signed(a[1]), signed(b[1]))),
            unsigned(vzip2q_s32(signed(a[1]), signed(b[1]))),
        ],
    ]
}

/// True when any lane is nonzero.
#[inline(always)]
unsafe fn any_lane(value: V8) -> bool {
    vmaxvq_u32(vorrq_u32(value[0], value[1])) != 0
}

#[inline(always)]
unsafe fn load_info(states: &[u16], offset: usize) -> V8 {
    let base = states.as_ptr().add(offset);
    [
        vreinterpretq_u32_u16(vld1q_u16(base)),
        vreinterpretq_u32_u16(vld1q_u16(base.add(8))),
    ]
}

#[inline(always)]
unsafe fn load_north(north: &[u32], offset: usize) -> V8 {
    let base = north.as_ptr().add(offset);
    [vld1q_u32(base), vld1q_u32(base.add(4))]
}

#[inline(always)]
unsafe fn store_north(north: &mut [u32], offset: usize, value: V8) {
    let base = north.as_mut_ptr().add(offset);
    vst1q_u32(base, value[0]);
    vst1q_u32(base.add(4), value[1]);
}

/// Gathers the 32-bit word at each lane's byte offset, clamped to the buffer.
///
/// AArch64 has no gather instruction; the eight offsets are spilled and read
/// one at a time. The x86 kernel reads the same eight words with
/// `_mm256_i32gather_epi32::<1>`.
#[inline]
unsafe fn gather_words(base: *const u8, offsets: uint32x4_t, end: u32) -> uint32x4_t {
    let mut index = [0u32; 4];
    vst1q_u32(index.as_mut_ptr(), offsets);
    let mut loaded = [0u32; 4];
    for (value, offset) in loaded.iter_mut().zip(index) {
        let offset = offset.min(end) as usize;
        *value = base.add(offset).cast::<u32>().read_unaligned();
    }
    vld1q_u32(loaded.as_ptr())
}

/// Stores `cols` lanes, the twin of `_mm256_maskstore_epi32`.
#[inline]
unsafe fn store_partial(output: *mut i32, cols: usize, value: V8) {
    let mut lanes = [0i32; 8];
    vst1q_s32(lanes.as_mut_ptr(), signed(value[0]));
    vst1q_s32(lanes.as_mut_ptr().add(4), signed(value[1]));
    for (index, lane) in lanes.into_iter().take(cols).enumerate() {
        output.add(index).write(lane);
    }
}

pub(super) struct MagSgnBlock<'a> {
    pub(super) data: &'a [u8],
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) stride: usize,
    pub(super) states: &'a [u16],
    pub(super) bit_plane: i32,
}

pub(super) unsafe fn decode_rows(
    block: MagSgnBlock<'_>,
    output: BlockOutput<'_>,
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
) -> Result<(), String> {
    // SAFETY: The caller checked NEON is present, provided sufficient scratch
    // and output storage, and every converter returns valid bits for its type.
    unsafe {
        match output {
            BlockOutput::Raw(out) => {
                decode_rows_to(block, out, out_stride, north, words, |bits| bits)
            }
            BlockOutput::Shifted(out, shift) => {
                decode_rows_to(block, out, out_stride, north, words, |bits| {
                    let magnitude = shr_by(and(bits, splat(i32::MAX)), shift as i32);
                    apply_sign(magnitude, bits)
                })
            }
            BlockOutput::Dequantized(out, delta) => {
                let delta = vdupq_n_f32(delta);
                decode_rows_to(block, out, out_stride, north, words, |bits| {
                    let magnitude = and(bits, splat(i32::MAX));
                    let scaled = [
                        vreinterpretq_u32_f32(vmulq_f32(
                            vcvtq_f32_s32(signed(magnitude[0])),
                            delta,
                        )),
                        vreinterpretq_u32_f32(vmulq_f32(
                            vcvtq_f32_s32(signed(magnitude[1])),
                            delta,
                        )),
                    ];
                    let sign = and(bits, splat(i32::MIN));
                    [veorq_u32(scaled[0], sign[0]), veorq_u32(scaled[1], sign[1])]
                })
            }
        }
    }
}

unsafe fn decode_rows_to<T: Copy + Default>(
    block: MagSgnBlock<'_>,
    out: &mut [T],
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
    convert: impl Fn(V8) -> V8,
) -> Result<(), String> {
    // SAFETY: The caller validated the buffers and selected NEON. Only
    // the partial kernel handles a final incomplete group or row pair.
    unsafe {
        if block.width.is_multiple_of(16) && block.height.is_multiple_of(2) {
            decode_groups::<T, false>(block, out, out_stride, north, words, convert)
        } else {
            decode_groups::<T, true>(block, out, out_stride, north, words, convert)
        }
    }
}

unsafe fn decode_groups<T: Copy + Default, const PARTIAL: bool>(
    block: MagSgnBlock<'_>,
    out: &mut [T],
    out_stride: usize,
    north: &mut [u32],
    words: &mut Vec<u32>,
    convert: impl Fn(V8) -> V8,
) -> Result<(), String> {
    debug_assert_eq!(std::mem::size_of::<T>(), 4);
    // SAFETY: Every load and store below stays inside the storage the caller
    // validated; the padding words and lanes make the last group readable.
    unsafe {
        let MagSgnBlock {
            data,
            width,
            height,
            stride,
            states,
            bit_plane,
        } = block;
        // Beyond the segment, HT MagSgn supplies an unlimited string of one bits.
        let word_count = data.len().div_ceil(4).min(width * height);
        unstuff_words(data, word_count, words);
        words.extend_from_slice(&[u32::MAX; 4]);
        let end = (word_count * 4) as u32;
        let byte_base = words.as_ptr().cast::<u8>();
        let zero = splat(0);
        let one = splat(1);
        let limit = splat(32 - bit_plane);
        let indexes = [
            vld1q_u32([0u32, 1, 2, 3].as_ptr()),
            vld1q_u32([4u32, 5, 6, 7].as_ptr()),
        ];
        let mut position = 0i32;
        let full_width = if PARTIAL {
            width.next_multiple_of(16)
        } else {
            width
        };
        for y in 0..if PARTIAL {
            height.div_ceil(2)
        } else {
            height / 2
        } {
            let row = &mut out[y * 2 * out_stride..];
            let (top, bottom) = if !PARTIAL || y * 2 + 1 < height {
                let (first, second) = row.split_at_mut(out_stride);
                (&mut first[..width], &mut second[..width])
            } else {
                (&mut row[..width], &mut [][..])
            };
            let mut carry = 0i32;
            for q in (0..full_width / 2).step_by(8) {
                let cols = if PARTIAL { (width - 2 * q).min(16) } else { 16 };
                // SAFETY: The state stride includes eight complete or padded pairs.
                let info = load_info(states, y * stride + 2 * q);
                let mut rho = and(info, splat(0xF0));
                let mut u = shr::<16>(info);
                if y != 0 {
                    // SAFETY: north includes one extra boundary after its last quad.
                    let neighbors = or(load_north(north, q), load_north(north, q + 1));
                    // Halve the unsigned magnitude before converting to a signed float.
                    // Truncating low bits above 2^24 prevents rounding to the next exponent.
                    let half = signed_max(shr::<1>(neighbors), one);
                    let small = equal(shr::<24>(half), zero);
                    let exact = and(half, or(small, splat(!255)));
                    let log = sub(shr::<23>(float_bits(exact)), splat(126));
                    let multiple = greater(and(rho, sub(rho, one)), zero);
                    u = add(u, select(multiple, log, one));
                }
                if any_lane(greater(u, limit)) {
                    return Err("HTJ2K cleanup pass has an invalid U value".into());
                }
                // Kappa and U validation use the original tuple. Mask missing
                // samples before counting any MagSgn bits.
                if PARTIAL && cols % 2 != 0 {
                    // The scalar path ignores the right side of the last quad.
                    let last = splat((cols / 2) as i32);
                    rho = andnot(and(equal(last, indexes), splat(0xC0)), rho);
                }
                if PARTIAL && bottom.is_empty() {
                    rho = and(rho, splat(0x50));
                }
                if !any_lane(rho) {
                    top[2 * q..2 * q + cols].fill(T::default());
                    if !PARTIAL || !bottom.is_empty() {
                        bottom[2 * q..2 * q + cols].fill(T::default());
                    }
                    north[q..q + 8].fill(0);
                    north[q] = carry as u32;
                    carry = 0;
                    continue;
                }
                let mut widths = [zero; 4];
                let mut sig = [zero; 4];
                let mut total = zero;
                for i in 0..4 {
                    // Move the sample's significance bit into the lane sign bit.
                    sig[i as usize] = srai31(shl_by(rho, 27 - i));
                    let embed = and(one, shr_by(info, 12 + i));
                    widths[i as usize] = and(sig[i as usize], sub(u, embed));
                    total = add(total, widths[i as usize]);
                }
                // Prefix sum of preceding quads within each half, then across the halves.
                let mut prefix = add(total, half_one(total));
                prefix = add(prefix, half_two(prefix));
                let across = unsigned(vdupq_laneq_s32::<3>(signed(prefix[0])));
                prefix[1] = vaddq_u32(prefix[1], across);
                let mut starts = add(sub(prefix, total), splat(position));
                let first_bit = position;
                let middle_bit = position + vgetq_lane_s32::<3>(signed(prefix[0]));
                position += vgetq_lane_s32::<3>(signed(prefix[1]));
                let mut samples = [zero; 4];
                let mut vn = [zero; 4];
                // A four-byte window starting at a byte boundary covers at least
                // 25 bits from each quad's first bit. Reserve one for the sign
                // inspected by a trailing zero-length field without advancing.
                let short = !any_lane(greater(total, splat(24)));
                let window_at = |bits: V8| -> V8 {
                    let offset = [
                        vminq_u32(shr::<3>(bits)[0], vdupq_n_u32(end)),
                        vminq_u32(shr::<3>(bits)[1], vdupq_n_u32(end)),
                    ];
                    let word = [
                        gather_words(byte_base, offset[0], end),
                        gather_words(byte_base, offset[1], end),
                    ];
                    shrv(word, and(bits, splat(7)))
                };
                let mut packed = if short {
                    // Four short quads occupy at most 12 bytes plus a partial
                    // byte. Select their four-byte windows within each half.
                    let first_byte = (first_bit / 8) as usize;
                    let middle_byte = (middle_bit / 8) as usize;
                    let window_end = word_count * 4;
                    let load = |offset: usize| vld1q_u8(byte_base.add(offset.min(window_end)));
                    let window = [load(first_byte), load(middle_byte)];
                    let bases = [
                        vdupq_n_u32(first_byte as u32),
                        vdupq_n_u32(middle_byte as u32),
                    ];
                    let offset = sub(shr::<3>(starts), bases);
                    // Each lane repeats the low byte of its byte offset four times.
                    const REPLICATE: [u8; 16] =
                        [0, 0, 0, 0, 4, 4, 4, 4, 8, 8, 8, 8, 12, 12, 12, 12];
                    let replicate = vld1q_u8(REPLICATE.as_ptr());
                    let replicated = [
                        vqtbl1q_u8(vreinterpretq_u8_u32(offset[0]), replicate),
                        vqtbl1q_u8(vreinterpretq_u8_u32(offset[1]), replicate),
                    ];
                    const ADVANCE: [u8; 16] = [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3];
                    let advance = vld1q_u8(ADVANCE.as_ptr());
                    let bytes = [
                        vqtbl1q_u8(window[0], vaddq_u8(replicated[0], advance)),
                        vqtbl1q_u8(window[1], vaddq_u8(replicated[1], advance)),
                    ];
                    shrv(
                        [
                            vreinterpretq_u32_u8(bytes[0]),
                            vreinterpretq_u32_u8(bytes[1]),
                        ],
                        and(starts, splat(7)),
                    )
                } else {
                    zero
                };
                for i in 0..4 {
                    let raw = if short { packed } else { window_at(starts) };
                    let leading = srai31(shl_by(info, 23 - i));
                    let power = shlv(one, widths[i as usize]);
                    let mask = sub(power, one);
                    let mag = or(one, or(and(raw, mask), and(leading, power)));
                    vn[i as usize] = and(mag, sig[i as usize]);
                    samples[i as usize] = and(
                        sig[i as usize],
                        or(shl31(raw), shl_by(add(mag, splat(2)), bit_plane - 1)),
                    );
                    if short {
                        packed = shrv(packed, widths[i as usize]);
                    } else {
                        starts = add(starts, widths[i as usize]);
                    }
                }
                let left = [
                    unsigned(vsetq_lane_s32::<0>(
                        carry,
                        vextq_s32::<3>(signed(vn[3][0]), signed(vn[3][0])),
                    )),
                    unsigned(vextq_s32::<3>(signed(vn[3][0]), signed(vn[3][1]))),
                ];
                carry = vgetq_lane_s32::<3>(signed(vn[3][1]));
                // SAFETY: Eight padded north entries remain for this group.
                store_north(north, q, or(left, vn[1]));
                for (row, a, b) in [
                    (&mut *top, samples[0], samples[2]),
                    (&mut *bottom, samples[1], samples[3]),
                ] {
                    if PARTIAL && row.is_empty() {
                        continue;
                    }
                    let cells = &mut row[2 * q..][..cols];
                    let output = cells.as_mut_ptr().cast::<i32>();
                    if !PARTIAL || cols == 16 {
                        // Store the four groups in row order without exchanging halves.
                        // SAFETY: The destination contains sixteen samples.
                        let outer = convert([
                            unsigned(vzip1q_s32(signed(a[0]), signed(b[0]))),
                            unsigned(vzip1q_s32(signed(a[1]), signed(b[1]))),
                        ]);
                        let inner = convert([
                            unsigned(vzip2q_s32(signed(a[0]), signed(b[0]))),
                            unsigned(vzip2q_s32(signed(a[1]), signed(b[1]))),
                        ]);
                        vst1q_s32(output, signed(outer[0]));
                        vst1q_s32(output.add(4), signed(inner[0]));
                        vst1q_s32(output.add(8), signed(outer[1]));
                        vst1q_s32(output.add(12), signed(inner[1]));
                    } else {
                        let [left, right] = pair_order(a, b);
                        // SAFETY: Only lanes inside the destination are written.
                        store_partial(output, cols, convert(left));
                        if cols > 8 {
                            store_partial(output.add(8), cols - 8, convert(right));
                        }
                    }
                }
            }
            north[full_width / 2] = carry as u32;
        }
        Ok(())
    }
}

/// AArch64 has no `PDEP`/`PEXT` twin, so MagSgn unstuffing stays on the scalar
/// forward reader of `decode_mag_sgn` here. It yields the same 32-bit words by
/// construction: one insertion per byte, skipping the bit after a `0xff`.
fn unstuff_words(data: &[u8], count: usize, words: &mut Vec<u32>) {
    words.clear();
    if count == 0 {
        return;
    }
    let mut reader = ForwardSegmentReader::new(data, data.len(), 255);
    for _ in 0..count {
        words.push(reader.fetch(32));
        reader.advance(32);
    }
}

/// Decodes one complete quad pair as four samples plus their magnitude words.
///
/// NEON twin of `decode_short_quad_avx2`, which uses one 128-bit register for
/// the same four lanes.
#[inline]
pub(super) unsafe fn short_quad(
    reader: &mut ForwardSegmentReader<'_>,
    inf: u16,
    u: u32,
    bit_plane: i32,
) -> ([i32; 4], [u32; 2]) {
    // SAFETY: Every lane operation stays inside the four-lane register; the
    // reader bounds its own fetches.
    unsafe {
        if inf & 0xf0 == 0 {
            return ([0; 4], [0; 2]);
        }
        let info = vdupq_n_u32(u32::from(inf));
        let lanes = vld1q_u32([0u32, 1, 2, 3].as_ptr());
        let ones = vdupq_n_u32(1);
        let sig_bits = vld1q_u32([0x10u32, 0x20, 0x40, 0x80].as_ptr());
        let significance = vceqq_u32(vandq_u32(info, sig_bits), sig_bits);
        let ends =
            SHORT_QUAD_ENDS[u as usize - 1][usize::from((inf >> 4) & 15)][usize::from(inf >> 12)];
        let total = ends >> 24;
        let sums = vld1q_u32(
            [
                ends & 0xFF,
                (ends >> 8) & 0xFF,
                (ends >> 16) & 0xFF,
                ends >> 24,
            ]
            .as_ptr(),
        );
        let starts = unsigned(vextq_s32::<3>(vdupq_n_s32(0), signed(sums)));
        let widths = vsubq_u32(sums, starts);
        // A significant sample with zero width still reads its sign bit.
        let stream = vdupq_n_u32(reader.fetch((total + 1).min(32)) as i32 as u32);
        reader.advance(total);
        // Logical right shifts take a negated count in the NEON variable shift.
        let raw = vshlq_u32(stream, vnegq_s32(signed(starts)));
        let sign = vshlq_n_u32::<31>(raw);
        let mask = vsubq_u32(vshlq_u32(ones, signed(widths)), ones);
        let e_1 = vandq_u32(
            vshlq_u32(vshrq_n_u32::<8>(info), vnegq_s32(signed(lanes))),
            ones,
        );
        let vn = vorrq_u32(
            vorrq_u32(vandq_u32(raw, mask), vshlq_u32(e_1, signed(widths))),
            ones,
        );
        let magnitude = vshlq_u32(vaddq_u32(vn, vdupq_n_u32(2)), vdupq_n_s32(bit_plane - 1));
        let result = vandq_u32(vorrq_u32(magnitude, sign), significance);
        let vn = vandq_u32(vn, significance);
        let mut samples = [0i32; 4];
        vst1q_s32(samples.as_mut_ptr(), signed(result));
        (
            samples,
            [
                vgetq_lane_u32::<1>(vn) as u32,
                vgetq_lane_u32::<3>(vn) as u32,
            ],
        )
    }
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::super::{
        decode_mag_sgn_row_pairs, decode_mel_vlc, encode_quad_rows, BlockOutput, CleanupEncoder,
        ForwardSegmentReader,
    };
    use super::{decode_rows, MagSgnBlock};

    /// Deterministic 32-bit LCG, so the test data needs no crate.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
    }

    /// The scalar row-pair decoder every dispatcher falls back to.
    fn scalar_samples(
        data: &[u8],
        width: usize,
        height: usize,
        stride: usize,
        states: &[u16],
        bit_plane: i32,
    ) -> Result<Vec<i32>, String> {
        let mmsbp2 = 32 - bit_plane as u32;
        let mut coefficients = vec![0; width * height];
        let mut scratch = vec![0u32; width + 4];
        let mut reader = ForwardSegmentReader::new(data, data.len(), 0xFF);
        let mut y = 0;
        while y < height {
            let start = (y >> 1) * stride;
            let row = &states[start..start + width.div_ceil(2) * 2];
            let rows = &mut coefficients[y * width..(y + (height - y).min(2)) * width];
            let (top, bottom) = rows.split_at_mut(width);
            let initial = y == 0;
            if bottom.is_empty() {
                decode_mag_sgn_row_pairs::<false, false>(
                    &mut reader,
                    top,
                    bottom,
                    row,
                    &mut scratch,
                    y,
                    bit_plane,
                    mmsbp2,
                    initial,
                )?;
            } else {
                decode_mag_sgn_row_pairs::<true, false>(
                    &mut reader,
                    top,
                    bottom,
                    row,
                    &mut scratch,
                    y,
                    bit_plane,
                    mmsbp2,
                    initial,
                )?;
            }
            y += 2;
        }
        Ok(coefficients)
    }

    /// Encodes one block with the scalar quad encoder and splits the MagSgn
    /// segment off exactly as `CleanupDecoder::prepare` does.
    fn segment(
        samples: &[i32],
        width: usize,
        height: usize,
        bit_plane: i32,
    ) -> (Vec<u8>, Vec<u16>, usize) {
        let data = encode_quad_rows(
            &mut CleanupEncoder::default(),
            samples,
            width,
            height,
            bit_plane,
        )
        .unwrap();
        let lcup = data.len();
        let scup = (usize::from(data[lcup - 1]) << 4) + usize::from(data[lcup - 2] & 0x0F);
        let stride = width.next_multiple_of(16) + 8;
        let mut states = vec![0u16; stride * (height.div_ceil(2) + 1)];
        decode_mel_vlc(&data, width, height, lcup, scup, stride, &mut states).unwrap();
        (data[..lcup - scup].to_vec(), states, stride)
    }

    /// Signs every other sample and widens magnitudes so both the empty-group
    /// and the dense-field paths of the kernel are exercised.
    fn samples(random: &mut Lcg, count: usize) -> Vec<i32> {
        (0..count)
            .map(|_| {
                let sign = if random.next() & 1 == 0 { i32::MIN } else { 0 };
                match random.next() % 4 {
                    0 => 0,
                    1 => sign | 1,
                    _ => {
                        let magnitude = random.next() >> (random.next() % 26);
                        sign | (magnitude as i32 & i32::MAX)
                    }
                }
            })
            .collect()
    }

    #[test]
    fn neon_mag_sgn_matches_scalar_rows_across_block_shapes() {
        // The dispatcher only selects this kernel for width >= 16, height >= 2
        // and missing_msb <= 23, i.e. bit planes 7..=30; the sweep covers that
        // whole range (bit planes 22..=30 are missing_msb 8..=0) plus every odd
        // width and odd height, which take the PARTIAL path.
        let mut random = Lcg(7);
        for width in 16..=33usize {
            for height in 2..=5usize {
                let samples = samples(&mut random, width * height);
                for bit_plane in 7..=30 {
                    let (data, states, stride) = segment(&samples, width, height, bit_plane);
                    let case = format!("width={width} height={height} plane={bit_plane}");
                    let scalar = scalar_samples(&data, width, height, stride, &states, bit_plane);
                    let mut north = vec![0u32; width.max(16) + 4];
                    let mut words = Vec::new();
                    let mut actual = vec![0; width * height];
                    let vector = unsafe {
                        decode_rows(
                            MagSgnBlock {
                                data: &data,
                                width,
                                height,
                                stride,
                                states: &states,
                                bit_plane,
                            },
                            BlockOutput::Raw(&mut actual),
                            width,
                            &mut north,
                            &mut words,
                        )
                    };
                    assert_eq!(vector.is_ok(), scalar.is_ok(), "{case}");
                    let scalar = scalar.unwrap();
                    vector.unwrap();
                    assert_eq!(actual, scalar, "{case}");

                    // Reversible integer output.
                    let shift = 5;
                    let mut integers = vec![0; width * height];
                    let mut north = vec![0u32; width.max(16) + 4];
                    unsafe {
                        decode_rows(
                            MagSgnBlock {
                                data: &data,
                                width,
                                height,
                                stride,
                                states: &states,
                                bit_plane,
                            },
                            BlockOutput::Shifted(&mut integers, shift),
                            width,
                            &mut north,
                            &mut words,
                        )
                    }
                    .unwrap();
                    // Irreversible (dequantised) output.
                    let delta = 0.000_976_562_5f32;
                    let mut floats = vec![0f32; width * height];
                    let mut north = vec![0u32; width.max(16) + 4];
                    unsafe {
                        decode_rows(
                            MagSgnBlock {
                                data: &data,
                                width,
                                height,
                                stride,
                                states: &states,
                                bit_plane,
                            },
                            BlockOutput::Dequantized(&mut floats, delta),
                            width,
                            &mut north,
                            &mut words,
                        )
                    }
                    .unwrap();
                    for (index, &bits) in scalar.iter().enumerate() {
                        let magnitude = (bits & i32::MAX) >> shift;
                        let expected = if bits < 0 { -magnitude } else { magnitude };
                        assert_eq!(integers[index], expected, "{case}");
                        let value = (bits & i32::MAX) as f32 * delta;
                        let expected = if bits < 0 { -value } else { value };
                        assert_eq!(floats[index].to_bits(), expected.to_bits(), "{case}");
                    }
                }
            }
        }
    }
}
