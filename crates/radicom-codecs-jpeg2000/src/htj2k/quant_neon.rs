//! AArch64 NEON kernels for OpenJPH-compatible quantization.
//!
//! These mirror the AVX2 kernels in `quant.rs`: the scaled magnitude is rounded
//! half-to-even (the rounding OpenJPH's SSE2/AVX2 codestream kernels perform),
//! NaN becomes zero, out-of-range magnitudes saturate to the `i32` extremes and
//! sign-magnitude is `abs | sign`. The vector path therefore emits exactly the
//! words the scalar path emits.

use std::arch::aarch64::*;

/// The `i32` value of one group of already-rounded lanes.
///
/// AArch64's float-to-integer conversion clamps out-of-range values, but the
/// AVX2 twin patches both ends of the range itself; doing the same keeps the
/// two backends visibly identical.
fn saturate(rounded: float32x4_t) -> int32x4_t {
    // SAFETY: AArch64 always has Advanced SIMD and these intrinsics touch no
    // memory.
    unsafe {
        let low = vcltq_f32(rounded, vdupq_n_f32(-2_147_483_648.0));
        let high = vcgeq_f32(rounded, vdupq_n_f32(2_147_483_648.0));
        let as_int = vcvtq_s32_f32(rounded);
        vbslq_s32(
            high,
            vdupq_n_s32(i32::MAX),
            vbslq_s32(low, vdupq_n_s32(i32::MIN), as_int),
        )
    }
}

/// Vector form of `quantize_row` for one four-lane group.
pub(crate) fn quantize_lanes<const SIGN_MAGNITUDE: bool>(
    values: float32x4_t,
    scale: float32x4_t,
) -> int32x4_t {
    // SAFETY: AArch64 always has Advanced SIMD and these intrinsics touch no
    // memory.
    unsafe {
        let scaled = vmulq_f32(values, scale);
        // Ordered compare: NaN lanes are cleared before rounding, as on AVX2.
        let ordered = vceqq_f32(scaled, scaled);
        let clean = vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(scaled), ordered));
        let as_int = saturate(vrndnq_f32(clean));
        if SIGN_MAGNITUDE {
            // `vabsq_s32` maps `i32::MIN` to itself, matching the scalar cast.
            vorrq_s32(vabsq_s32(as_int), vandq_s32(as_int, vdupq_n_s32(i32::MIN)))
        } else {
            as_int
        }
    }
}

/// Vector form of `quantize_row`; the four-lane tail stays scalar.
pub(crate) fn quantize_row<const SIGN_MAGNITUDE: bool>(
    coefficients: &[f32],
    out: &mut [i32],
    delta_inv: f32,
) {
    // SAFETY: AArch64 always has Advanced SIMD, and the chunks bound every
    // load and store; caller-checked lengths make the chunk counts equal.
    unsafe {
        let scale = vdupq_n_f32(delta_inv);
        let (source, tail) = coefficients.as_chunks::<4>();
        let (dest, tail_out) = out.as_chunks_mut::<4>();
        for (row, output) in source.iter().zip(dest) {
            let values = vld1q_f32(row.as_ptr());
            vst1q_s32(
                output.as_mut_ptr(),
                quantize_lanes::<SIGN_MAGNITUDE>(values, scale),
            );
        }
        super::quantize_row::<SIGN_MAGNITUDE>(tail, tail_out, delta_inv);
    }
}
