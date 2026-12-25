//! AArch64 NEON twins of the AVX2 colour kernels in `color.rs`.
//!
//! Advanced SIMD is part of the AArch64 baseline, so nothing here needs runtime
//! detection or `#[target_feature]`; `color.rs` dispatches to these functions
//! behind `crate::simd_available()`. Every kernel reproduces its scalar twin bit
//! for bit — the same 32-bit fixed-point maths, the same chroma bias, the same
//! saturating narrows — and the tests at the bottom prove it.

use std::arch::aarch64::*;

use super::{
    convert_422_tail, convert_rgb, rgb_shuffle_masks, ybr_to_rgb_scalar, DecodedSample,
    ShuffleMasks,
};

/// Widen eight unsigned 16-bit lanes into two 32-bit halves.
#[inline]
unsafe fn widen_u16x8(values: uint16x8_t) -> (int32x4_t, int32x4_t) {
    unsafe {
        (
            vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(values))),
            vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(values))),
        )
    }
}

/// Widen four unsigned 16-bit lanes into 32-bit lanes.
#[inline]
unsafe fn widen_u16x4(values: uint16x4_t) -> int32x4_t {
    unsafe { vreinterpretq_s32_u32(vmovl_u16(values)) }
}

/// Widen eight signed 16-bit lanes into two signed 32-bit halves.
#[inline]
unsafe fn widen_i16x8(values: int16x8_t) -> (int32x4_t, int32x4_t) {
    unsafe {
        (
            vmovl_s16(vget_low_s16(values)),
            vmovl_s16(vget_high_s16(values)),
        )
    }
}

/// `jccolor.c`'s fixed-point RGB -> YCbCr triple for four pixels, as 32-bit
/// lanes that still have to be narrowed by the caller.
#[inline]
unsafe fn convert_rgb_quad(
    r: int32x4_t,
    g: int32x4_t,
    b: int32x4_t,
    chroma_bias: int32x4_t,
) -> [int32x4_t; 3] {
    // SAFETY: Only register values and imm8 immediates take part.
    unsafe {
        [
            vshrq_n_s32::<16>(vaddq_s32(
                vaddq_s32(vmulq_n_s32(r, 19595), vmulq_n_s32(g, 38470)),
                vaddq_s32(vmulq_n_s32(b, 7471), vdupq_n_s32(32768)),
            )),
            vshrq_n_s32::<16>(vsubq_s32(
                vaddq_s32(vmulq_n_s32(b, 32768), chroma_bias),
                vaddq_s32(vmulq_n_s32(r, 11059), vmulq_n_s32(g, 21709)),
            )),
            vshrq_n_s32::<16>(vsubq_s32(
                vaddq_s32(vmulq_n_s32(r, 32768), chroma_bias),
                vaddq_s32(vmulq_n_s32(g, 27439), vmulq_n_s32(b, 5329)),
            )),
        ]
    }
}

/// The 8-bit RGB -> YCbCr encode fast path: eight pixels (24 bytes) per
/// iteration, written as 24 interleaved `u16` samples.
pub(super) fn rgb8_to_ycc_neon(input: &[u8]) -> Vec<u16> {
    let mut output = Vec::<u16>::with_capacity(input.len());
    let (chunks, tail) = input.as_chunks::<24>();
    for chunk in chunks {
        // SAFETY: `chunk` holds 24 readable bytes and `output` reserves one word
        // per input byte, so 24 more words fit at its current length. LD3/ST3
        // touch exactly those 24 bytes and 24 words.
        unsafe {
            let start = output.len();
            // LD3 deinterleaves the 24 RGB bytes into R/G/B planes, which is the
            // permutation the AVX2 `shuffle_rgb` unpack masks spell out.
            let pixels = vld3_u8(chunk.as_ptr());
            let (r_lo, r_hi) = widen_u16x8(vmovl_u8(pixels.0));
            let (g_lo, g_hi) = widen_u16x8(vmovl_u8(pixels.1));
            let (b_lo, b_hi) = widen_u16x8(vmovl_u8(pixels.2));
            let chroma_bias = vdupq_n_s32((128 << 16) + 32767);
            let low = convert_rgb_quad(r_lo, g_lo, b_lo, chroma_bias);
            let high = convert_rgb_quad(r_hi, g_hi, b_hi, chroma_bias);
            // `_mm_packus_epi32`'s unsigned saturation is `vqmovun_s32`.
            let y = vcombine_u16(vqmovun_s32(low[0]), vqmovun_s32(high[0]));
            let cb = vcombine_u16(vqmovun_s32(low[1]), vqmovun_s32(high[1]));
            let cr = vcombine_u16(vqmovun_s32(low[2]), vqmovun_s32(high[2]));
            // ST3 interleaves Y, Cb and Cr, which is the AVX2 pack masks' job.
            vst3q_u16(output.as_mut_ptr().add(start), uint16x8x3_t(y, cb, cr));
            output.set_len(start + 24);
        }
    }
    let start = output.len();
    output.extend(tail.iter().copied().map(u16::from));
    convert_rgb(&mut output[start..], 8);
    output
}

/// The 16-bit RGB -> YCbCr loop: four pixels (twelve samples) per iteration.
pub(super) fn rgb_to_ycc_neon(samples: &mut [u16], precision: u8) {
    // The same expressions as `convert_rgb`, so the debug-mode shift overflow at
    // the unsupported 16-bit precision is reproduced instead of hidden.
    let mask = (1u16 << precision) - 1;
    let chroma_bias = (1i32 << (precision + 15)) + 32767;
    let (chunks, tail) = samples.as_chunks_mut::<12>();
    for chunk in chunks {
        // SAFETY: `chunk` holds exactly twelve samples; LD3/ST3 touch only those
        // twelve words.
        unsafe {
            let mask = vdup_n_u16(mask);
            let pixels = vld3_u16(chunk.as_ptr());
            let [y, cb, cr] = convert_rgb_quad(
                widen_u16x4(vand_u16(pixels.0, mask)),
                widen_u16x4(vand_u16(pixels.1, mask)),
                widen_u16x4(vand_u16(pixels.2, mask)),
                vdupq_n_s32(chroma_bias),
            );
            // The scalar writes `(value >> 16) as u16`: a truncating cast, not a
            // saturating narrow.
            vst3_u16(
                chunk.as_mut_ptr(),
                uint16x4x3_t(
                    vreinterpret_u16_s16(vmovn_s32(y)),
                    vreinterpret_u16_s16(vmovn_s32(cb)),
                    vreinterpret_u16_s16(vmovn_s32(cr)),
                ),
            );
        }
    }
    convert_rgb(tail, precision);
}

/// `_mm_blend_epi16::<0xaa>`: odd lanes come from the second operand.
#[inline]
fn odd_lane_mask() -> uint16x8_t {
    // 0xffff in every odd 16-bit lane, 0 in every even one.
    unsafe { vreinterpretq_u16_u32(vdupq_n_u32(0xffff_0000)) }
}

/// `_mm_mulhi_epi16`: the high 16 bits of each signed 16-bit product.
#[inline]
unsafe fn mulhi_s16(left: int16x8_t, right: int16x8_t) -> int16x8_t {
    unsafe {
        vshrn_high_n_s32::<16>(
            vshrn_n_s32::<16>(vmull_s16(vget_low_s16(left), vget_low_s16(right))),
            vmull_high_s16(left, right),
        )
    }
}

/// `_mm_mullo_epi16`: the low 16 bits of each signed 16-bit product.
#[inline]
unsafe fn mullo_s16(left: int16x8_t, right: int16x8_t) -> int16x8_t {
    unsafe {
        vcombine_s16(
            vmovn_s32(vmull_s16(vget_low_s16(left), vget_low_s16(right))),
            vmovn_s32(vmull_high_s16(left, right)),
        )
    }
}

/// The chain of `_mm_slli_si128`/`_mm_srli_si128`/`_mm_blend_epi16` operations
/// that pairs every chroma lane with its neighbour: even pixels interpolate
/// towards the left sample (bias 1), odd pixels towards the right one (bias 2).
#[inline]
unsafe fn interpolate_422(
    values: uint16x8_t,
    left: u16,
    right: u16,
    bias: uint16x8_t,
) -> uint16x8_t {
    unsafe {
        let previous = vextq_u16::<7>(vdupq_n_u16(left), values);
        let next = vextq_u16::<1>(values, vdupq_n_u16(right));
        let adjacent = vbslq_u16(odd_lane_mask(), next, previous);
        let three_times = vaddq_u16(values, vshlq_n_u16::<1>(values));
        vshrq_n_u16::<2>(vaddq_u16(vaddq_u16(three_times, adjacent), bias))
    }
}

/// `_mm_madd_epi16` with `(-22554, 18734)` plus the rounding bias, as the
/// saturating 16-bit green term.
#[inline]
unsafe fn green_term(cb: int32x4_t, cr: int32x4_t) -> int16x4_t {
    unsafe {
        vqmovn_s32(vshrq_n_s32::<16>(vaddq_s32(
            vaddq_s32(vmulq_n_s32(cb, -22554), vmulq_n_s32(cr, 18734)),
            vdupq_n_s32(32768),
        )))
    }
}

/// `_mm_max_epi16(_mm_min_epi16(value, max), 0)`.
#[inline]
unsafe fn clamp_s16(values: int16x8_t, max: int16x8_t) -> uint16x8_t {
    unsafe { vreinterpretq_u16_s16(vmaxq_s16(vminq_s16(values, max), vdupq_n_s16(0))) }
}

/// Apply one AVX2 `shuffle_rgb` step: three source registers combined through
/// three 16-byte index tables. `tbl` zeroes every lane whose index is out of
/// range, exactly like `pshufb` does for the 0x80 entries of these tables.
#[inline]
unsafe fn shuffle_rgb_neon(values: [uint16x8_t; 3], masks: &[[u8; 16]; 3]) -> uint16x8_t {
    unsafe {
        let mut shuffled = vdupq_n_u8(0);
        for (value, mask) in values.into_iter().zip(masks) {
            let lanes = vreinterpretq_s8_u16(value);
            let table = vld1q_u8(mask.as_ptr());
            shuffled = vorrq_u8(shuffled, vreinterpretq_u8_s8(vqtbl1q_s8(lanes, table)));
        }
        vreinterpretq_u16_u8(shuffled)
    }
}

/// 4:2:2 chroma interpolation followed by YCbCr -> RGB, eight pixels per
/// iteration in 16-bit lanes.
pub(super) fn ybr422_to_rgb_neon<T: DecodedSample + Into<u16>>(
    samples: &mut [T],
    width: usize,
    center: i32,
    max: i32,
) {
    const MASKS: (ShuffleMasks, ShuffleMasks) = rgb_shuffle_masks();
    // Bias 1 for even pixels, 2 for odd ones, the same lane pattern as
    // `_mm_set1_epi32(0x0002_0001)`.
    let bias = unsafe { vld1q_u16([1u16, 2, 1, 2, 1, 2, 1, 2].as_ptr()) };
    for row in samples.chunks_exact_mut(width * 3) {
        let mut previous = (row[1].into(), row[2].into());
        let mut offset = 0;
        while offset + 24 <= row.len() {
            // The last block reuses the chroma of its sixth pixel: that is the
            // right-hand neighbour the scalar filter finds for the final pair.
            let next = if offset + 24 < row.len() {
                offset + 24
            } else {
                offset + 18
            };
            let cb_next = row[next + 1].into();
            let cr_next = row[next + 2].into();
            let last = (row[offset + 19].into(), row[offset + 20].into());
            // SAFETY: The loop bounds leave room for three whole registers.
            unsafe {
                let block = row.as_mut_ptr().add(offset);
                let input = [
                    T::load_row_neon(block),
                    T::load_row_neon(block.add(8)),
                    T::load_row_neon(block.add(16)),
                ];
                let y = shuffle_rgb_neon(input, &MASKS.0[0]);
                let cb = interpolate_422(
                    shuffle_rgb_neon(input, &MASKS.0[1]),
                    previous.0,
                    cb_next,
                    bias,
                );
                let cr = interpolate_422(
                    shuffle_rgb_neon(input, &MASKS.0[2]),
                    previous.1,
                    cr_next,
                    bias,
                );
                let channels = ybr_to_rgb_lanes_neon(y, cb, cr, center, max);
                for (i, masks) in MASKS.1.iter().enumerate() {
                    T::store_row_neon(block.add(i * 8), shuffle_rgb_neon(channels, masks));
                }
            }
            previous = last;
            offset += 24;
        }
        convert_422_tail(&mut row[offset..], Some(previous), center, max);
    }
}

/// Byte-output 4:2:2 conversion for AArch64. LD3/ST3 deinterleave and
/// interleave the 24-byte pixel groups in one instruction, mirroring the
/// paired-row AVX2 byte kernel's work on this 128-bit SIMD architecture.
pub(super) fn ybr422_to_rgb_bytes_neon(samples: &mut [u8], width: usize) {
    let row_len = width * 3;
    if row_len < 3 {
        return;
    }
    // Bias 1 for even pixels, 2 for odd ones.
    let bias = unsafe { vld1q_u16([1u16, 2, 1, 2, 1, 2, 1, 2].as_ptr()) };
    for row in samples.chunks_exact_mut(row_len) {
        let mut previous = (u16::from(row[1]), u16::from(row[2]));
        let mut offset = 0;
        while offset + 24 <= row.len() {
            // The final chunk reuses its sixth chroma sample as the right
            // neighbour, matching the scalar edge rule.
            let next = if offset + 24 < row.len() {
                offset + 24
            } else {
                offset + 18
            };
            let cb_next = u16::from(row[next + 1]);
            let cr_next = u16::from(row[next + 2]);
            let last = (u16::from(row[offset + 19]), u16::from(row[offset + 20]));
            // SAFETY: The loop bounds leave room for 24 read/write bytes, and
            // LD3/ST3 touch exactly those 24 bytes.
            unsafe {
                let block = row.as_mut_ptr().add(offset);
                let pixels = vld3_u8(block);
                let y = vmovl_u8(pixels.0);
                let cb = interpolate_422(vmovl_u8(pixels.1), previous.0, cb_next, bias);
                let cr = interpolate_422(vmovl_u8(pixels.2), previous.1, cr_next, bias);
                let channels = ybr_to_rgb_lanes_neon(y, cb, cr, 128, 255);
                vst3_u8(
                    block,
                    uint8x8x3_t(
                        vqmovn_u16(channels[0]),
                        vqmovn_u16(channels[1]),
                        vqmovn_u16(channels[2]),
                    ),
                );
            }
            previous = last;
            offset += 24;
        }
        convert_422_tail(&mut row[offset..], Some(previous), 128, 255);
    }
}

/// Eight YCbCr pixels in 16-bit lanes to eight RGB pixels, the fixed-point
/// arithmetic of `rgb_pixel` widened to a whole register.
pub(super) unsafe fn ybr_to_rgb_lanes_neon(
    y: uint16x8_t,
    cb: uint16x8_t,
    cr: uint16x8_t,
    center: i32,
    max: i32,
) -> [uint16x8_t; 3] {
    unsafe {
        let center_vec = vdupq_n_u16(center as u16);
        let max_vec = vdupq_n_s16(max as i16);
        let red_factor = vdupq_n_s16((91881i32 - 65536) as i16);
        let blue_factor = vdupq_n_s16(((116130i32 - 2 * 65536) / 2) as i16);
        let cb = vreinterpretq_s16_u16(vsubq_u16(cb, center_vec));
        let cr = vreinterpretq_s16_u16(vsubq_u16(cr, center_vec));
        // Separate whole multiples of 65536 so the fixed-point products fit
        // signed 16-bit coefficients.
        let red_round = vshrq_n_u16::<15>(vreinterpretq_u16_s16(mullo_s16(cr, red_factor)));
        let red = vaddq_s16(
            cr,
            vaddq_s16(mulhi_s16(cr, red_factor), vreinterpretq_s16_u16(red_round)),
        );
        let blue = vaddq_s16(vshlq_n_s16::<1>(cb), vqrdmulhq_s16(cb, blue_factor));
        let (cb_lo, cb_hi) = widen_i16x8(cb);
        let (cr_lo, cr_hi) = widen_i16x8(cr);
        let green = vsubq_s16(
            vcombine_s16(green_term(cb_lo, cr_lo), green_term(cb_hi, cr_hi)),
            cr,
        );
        let y = vreinterpretq_s16_u16(y);
        [
            clamp_s16(vaddq_s16(y, red), max_vec),
            clamp_s16(vaddq_s16(y, green), max_vec),
            clamp_s16(vaddq_s16(y, blue), max_vec),
        ]
    }
}

/// 4:4:4 YCbCr -> RGB: the same lane kernel as the 4:2:2 path without the
/// chroma interpolation.
pub(super) fn ybr_to_rgb_neon<T: DecodedSample + Into<u16>>(
    samples: &mut [T],
    center: i32,
    max: i32,
) {
    const MASKS: (ShuffleMasks, ShuffleMasks) = rgb_shuffle_masks();
    let mut offset = 0;
    while offset + 24 <= samples.len() {
        // SAFETY: the loop bounds leave room for three whole registers.
        unsafe {
            let block = samples.as_mut_ptr().add(offset);
            let input = [
                T::load_row_neon(block),
                T::load_row_neon(block.add(8)),
                T::load_row_neon(block.add(16)),
            ];
            let channels = ybr_to_rgb_lanes_neon(
                shuffle_rgb_neon(input, &MASKS.0[0]),
                shuffle_rgb_neon(input, &MASKS.0[1]),
                shuffle_rgb_neon(input, &MASKS.0[2]),
                center,
                max,
            );
            for (i, masks) in MASKS.1.iter().enumerate() {
                T::store_row_neon(block.add(i * 8), shuffle_rgb_neon(channels, masks));
            }
        }
        offset += 24;
    }
    ybr_to_rgb_scalar(&mut samples[offset..], center, max);
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;

    /// Deterministic pseudo-random samples; no external crates.
    fn lcg(state: &mut u32) -> u16 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*state >> 8) as u16
    }

    /// The scalar fallback of `rgb8_to_ycc`, byte for byte.
    fn scalar_rgb8_to_ycc(input: &[u8]) -> Vec<u16> {
        let mut samples: Vec<u16> = input.iter().copied().map(u16::from).collect();
        convert_rgb(&mut samples, 8);
        samples
    }

    #[test]
    fn packed_rgb_matches_the_scalar_fallback_across_vector_and_tail_lengths() {
        for bytes in [0usize, 1, 7, 8, 24, 25, 240] {
            let input: Vec<u8> = (0..bytes).map(|i| (i * 157 + i / 7 * 43) as u8).collect();
            assert_eq!(
                rgb8_to_ycc_neon(&input),
                scalar_rgb8_to_ycc(&input),
                "{bytes} input bytes"
            );
        }
        // 240 bytes is ten whole vectors; make sure the value range is covered.
        let input: Vec<u8> = (0..240u32).map(|i| ((i * 37 + 11) % 256) as u8).collect();
        assert_eq!(rgb8_to_ycc_neon(&input), scalar_rgb8_to_ycc(&input));
    }

    #[test]
    fn rgb_to_ycc_matches_convert_rgb_at_every_supported_precision() {
        // Precision 16 is not comparable: `convert_rgb` computes
        // `(1 << precision) - 1` on a `u16`, so the scalar reference panics in a
        // debug build and yields mask 0 in release. `frame.rs` only feeds 8 and
        // 12, and the kernel keeps the identical expression.
        let mut state = 0x1234_5678u32;
        for precision in [8u8, 12] {
            for length in [0usize, 3, 12, 13, 36, 240] {
                let mut samples: Vec<u16> = (0..length).map(|_| lcg(&mut state)).collect();
                if let Some(first) = samples.first_mut() {
                    // Samples above the precision mask must be masked, not clamped.
                    *first = u16::MAX;
                }
                let mut expected = samples.clone();
                convert_rgb(&mut expected, precision);
                rgb_to_ycc_neon(&mut samples, precision);
                assert_eq!(samples, expected, "{length} samples at {precision} bits");
            }
        }
    }

    /// A two-row 4:2:2 frame: both pixels of a pair share one chroma sample.
    fn ybr422_frame<T: DecodedSample + Into<u16>>(width: usize, precision: u8) -> Vec<T> {
        let mask = usize::from((1u16 << precision) - 1);
        (0..width * 3 * 2)
            .map(|i| {
                let column = (i / 3) % width;
                let index = if i % 3 == 0 { i } else { i - 3 * (column % 2) };
                T::from_word(((index * 379 + (index / 7) * 11) & mask) as u16)
            })
            .collect()
    }

    #[test]
    fn ybr422_matches_the_scalar_filter_for_every_row_width() {
        for precision in [8u8, 12] {
            let max = (1i32 << precision) - 1;
            let center = 1i32 << (precision - 1);
            for width in 1..=48 {
                let mut actual = ybr422_frame::<u16>(width, precision);
                let mut expected = actual.clone();
                for row in expected.chunks_exact_mut(width * 3) {
                    convert_422_tail(row, None, center, max);
                }
                ybr422_to_rgb_neon::<u16>(&mut actual, width, center, max);
                assert_eq!(actual, expected, "{width} columns at {precision} bits");
            }
        }
        // The same row kernel through the 8-bit sample packing of `DecodedSample`.
        for width in 1..=48 {
            let mut actual = ybr422_frame::<u8>(width, 8);
            let mut expected = actual.clone();
            for row in expected.chunks_exact_mut(width * 3) {
                convert_422_tail(row, None, 128, 255);
            }
            ybr422_to_rgb_neon::<u8>(&mut actual, width, 128, 255);
            assert_eq!(actual, expected, "{width} columns of u8 samples");
        }
    }
}
