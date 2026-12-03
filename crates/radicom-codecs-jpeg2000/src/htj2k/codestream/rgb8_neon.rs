//! AArch64 NEON twin of the fused RGB8 unpack, level shift, and MCT kernels.
//!
//! Advanced SIMD is part of the AArch64 baseline, so these are ordinary
//! functions: no `target_feature` gate and no runtime probe. Eight pixels form
//! two 128-bit registers (low and high half), the same split the AVX2 kernel
//! gets from one 256-bit register. Every value is bit-exact against the scalar
//! formulas the parent module falls back to.

use std::arch::aarch64::*;

use super::super::{ict_sample, ICT_B, ICT_CB, ICT_CR, ICT_G, ICT_R};

/// One channel of eight pixels, split into the two 128-bit halves.
type Lanes = [int32x4_t; 2];

#[inline]
fn splat(value: i32) -> int32x4_t {
    // SAFETY: NEON is part of the AArch64 baseline; the operand is a scalar.
    unsafe { vdupq_n_s32(value) }
}

/// Widens eight byte samples into one [`Lanes`] value.
#[inline]
fn widen(values: uint8x8_t) -> Lanes {
    // SAFETY: widening conversions only; every operand is a register.
    unsafe {
        let words = vmovl_u8(values);
        [
            vreinterpretq_s32_u32(vmovl_u16(vget_low_u16(words))),
            vreinterpretq_s32_u32(vmovl_u16(vget_high_u16(words))),
        ]
    }
}

#[inline]
fn store_i32(lanes: Lanes) -> [i32; 8] {
    let mut samples = [0i32; 8];
    // SAFETY: each register holds four i32 lanes and `samples` has eight slots.
    unsafe {
        vst1q_s32(samples.as_mut_ptr(), lanes[0]);
        vst1q_s32(samples.as_mut_ptr().add(4), lanes[1]);
    }
    samples
}

#[inline]
fn store_f32(lanes: [float32x4_t; 2]) -> [f32; 8] {
    let mut samples = [0f32; 8];
    // SAFETY: each register holds four f32 lanes and `samples` has eight slots.
    unsafe {
        vst1q_f32(samples.as_mut_ptr(), lanes[0]);
        vst1q_f32(samples.as_mut_ptr().add(4), lanes[1]);
    }
    samples
}

fn record_nonzero(accumulators: &mut [Lanes; 3], values: [Lanes; 3]) {
    for (accumulator, value) in accumulators.iter_mut().zip(values) {
        for half in 0..2 {
            // SAFETY: every operand is a register.
            accumulator[half] = unsafe { vorrq_s32(accumulator[half], value[half]) };
        }
    }
}

/// `_mm256_testz_si256`: true when every bit of both halves is zero.
fn all_zero(lanes: Lanes) -> bool {
    // SAFETY: every operand is a register.
    unsafe {
        vmaxvq_u32(vreinterpretq_u32_s32(lanes[0])) == 0
            && vmaxvq_u32(vreinterpretq_u32_s32(lanes[1])) == 0
    }
}

pub(super) fn reversible(pixels: &[[u8; 3]]) -> ([Vec<i32>; 3], [bool; 3]) {
    transform(
        pixels,
        |[red, green, blue], nonzero| {
            let mut values = [[splat(0); 2]; 3];
            for half in 0..2 {
                // SAFETY: every operand is a register.
                let (y, cb, cr) = unsafe {
                    let sum = vaddq_s32(
                        vaddq_s32(red[half], blue[half]),
                        vaddq_s32(green[half], green[half]),
                    );
                    (
                        vsubq_s32(vshrq_n_s32::<2>(sum), splat(128)),
                        vsubq_s32(blue[half], green[half]),
                        vsubq_s32(red[half], green[half]),
                    )
                };
                for (slot, value) in values.iter_mut().zip([y, cb, cr]) {
                    slot[half] = value;
                }
            }
            record_nonzero(nonzero, values);
            values.map(store_i32)
        },
        |[r, g, b]| [((r + 2 * g + b) >> 2) - 128, b - g, r - g],
    )
}

pub(super) fn irreversible(pixels: &[[u8; 3]]) -> ([Vec<f32>; 3], [bool; 3]) {
    transform(
        pixels,
        |channels, nonzero| {
            let mut values = [[unsafe { vdupq_n_f32(0.0) }; 2]; 3];
            let mut bits = [[splat(0); 2]; 3];
            for half in 0..2 {
                // SAFETY: every operand is a register.
                let scaled = channels.map(|channel| unsafe {
                    let centered = vsubq_s32(channel[half], splat(128));
                    vmulq_n_f32(vcvtq_f32_s32(centered), 1.0 / 256.0)
                });
                let [r, g, b] = scaled;
                // SAFETY: every operand is a register.
                let (y, cb, cr) = unsafe {
                    // The association order matches the AVX2 and scalar paths.
                    let y = vaddq_f32(
                        vaddq_f32(vmulq_n_f32(r, ICT_R), vmulq_n_f32(g, ICT_G)),
                        vmulq_n_f32(b, ICT_B),
                    );
                    (
                        y,
                        vmulq_n_f32(vsubq_f32(b, y), ICT_CB),
                        vmulq_n_f32(vsubq_f32(r, y), ICT_CR),
                    )
                };
                for (slot, value) in values.iter_mut().zip([y, cb, cr]) {
                    slot[half] = value;
                }
                for (slot, value) in bits.iter_mut().zip([y, cb, cr]) {
                    slot[half] = unsafe { vreinterpretq_s32_f32(value) };
                }
            }
            record_nonzero(nonzero, bits);
            values.map(store_f32)
        },
        |values| {
            let [r, g, b] = values.map(|value| (value - 128) as f32 * (1.0 / 256.0));
            ict_sample(r, g, b)
        },
    )
}

fn transform<T: crate::scratch::Word + PartialEq>(
    pixels: &[[u8; 3]],
    vector: impl Fn([Lanes; 3], &mut [Lanes; 3]) -> [[T; 8]; 3],
    scalar: impl Fn([i32; 3]) -> [T; 3],
) -> ([Vec<T>; 3], [bool; 3]) {
    let (groups, tail) = pixels.as_chunks::<8>();
    let mut planes: [Vec<T>; 3] =
        std::array::from_fn(|_| crate::scratch::with_capacity(pixels.len()));
    let mut nonzero: [Lanes; 3] = [[splat(0); 2]; 3];
    for group in groups {
        // SAFETY: A group is eight pixels, the 24 bytes `vld3_u8` reads.
        let lanes = unsafe { vld3_u8(group.as_ptr().cast::<u8>()) };
        let (red, green, blue) = (lanes.0, lanes.1, lanes.2);
        let values = vector([red, green, blue].map(widen), &mut nonzero);
        for (plane, samples) in planes.iter_mut().zip(values) {
            plane.extend_from_slice(&samples);
        }
    }
    let mut empty = nonzero.map(all_zero);
    for pixel in tail {
        let values = scalar(pixel.map(i32::from));
        for c in 0..3 {
            planes[c].push(values[c]);
            empty[c] &= values[c] == T::default();
        }
    }
    (planes, empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parent module's test proves the fused kernels against the scalar
    /// formulas; this one pins the two properties the rest of the codec relies
    /// on: byte-exact widening across the vector boundary and the empty flags.
    #[test]
    fn neon_rgb8_matches_the_scalar_formulas_across_vector_boundaries() {
        for length in [1, 7, 8, 9, 16, 17, 33] {
            let varied: Vec<[u8; 3]> = (0..length)
                .map(|i| [(i * 127) as u8, (i * 57) as u8, (i * 9) as u8])
                .collect();
            let mut saturated = vec![[128; 3]; length];
            saturated[length - 1] = [0, 255, 1];
            for pixels in [vec![[128; 3]; length], saturated, varied] {
                let (integer, integer_empty) = reversible(&pixels);
                let (float, float_empty) = irreversible(&pixels);
                for (i, pixel) in pixels.iter().enumerate() {
                    let [r, g, b] = pixel.map(|value| i32::from(value) - 128);
                    assert_eq!(
                        integer.each_ref().map(|plane| plane[i]),
                        [(r + 2 * g + b) >> 2, b - g, r - g]
                    );
                    let expected = ict_sample(r as f32 / 256.0, g as f32 / 256.0, b as f32 / 256.0);
                    assert_eq!(
                        float.each_ref().map(|plane| plane[i].to_bits()),
                        expected.map(f32::to_bits)
                    );
                }
                assert_eq!(
                    integer_empty,
                    integer
                        .each_ref()
                        .map(|plane| plane.iter().all(|&value| value == 0))
                );
                assert_eq!(
                    float_empty,
                    float
                        .each_ref()
                        .map(|plane| plane.iter().all(|&value| value == 0.0))
                );
            }
        }
    }
}
