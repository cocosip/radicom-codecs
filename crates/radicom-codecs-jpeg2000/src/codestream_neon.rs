//! AArch64 NEON kernels for the classic JPEG 2000 codestream.
//!
//! `round_plane` finishes the irreversible decoder and `round_samples` feeds the
//! irreversible encoder. Both reproduce the scalar `f32::round_ties_even` cast
//! exactly: ties to even, NaN to zero and out-of-range magnitudes to the `i32`
//! extremes.

use std::arch::aarch64::*;

/// `value.round_ties_even() as i32` for four lanes.
fn round_lanes(values: float32x4_t) -> int32x4_t {
    // SAFETY: AArch64 always has Advanced SIMD and these intrinsics touch no
    // memory.
    unsafe {
        let rounded = vrndnq_f32(values);
        let low = vcltq_f32(rounded, vdupq_n_f32(-2_147_483_648.0));
        let high = vcgeq_f32(rounded, vdupq_n_f32(2_147_483_648.0));
        let as_int = vcvtq_s32_f32(rounded);
        let saturated = vbslq_s32(
            high,
            vdupq_n_s32(i32::MAX),
            vbslq_s32(low, vdupq_n_s32(i32::MIN), as_int),
        );
        // Ordered compare: the NaN lanes of `rounded` mask the whole result.
        vandq_s32(
            saturated,
            vreinterpretq_s32_u32(vceqq_f32(rounded, rounded)),
        )
    }
}

/// Rounds a reconstructed plane to integers, like `round_plane_values`.
pub(super) fn round_plane(plane: Vec<f32>) -> Vec<i32> {
    let mut out = vec![0; plane.len()];
    let (input, tail) = plane.as_chunks::<4>();
    let (dest, tail_out) = out.as_chunks_mut::<4>();
    for (values, samples) in input.iter().zip(dest) {
        // SAFETY: each chunk holds four elements and AArch64 always has
        // Advanced SIMD.
        unsafe {
            let values = vld1q_f32(values.as_ptr());
            vst1q_s32(samples.as_mut_ptr(), round_lanes(values));
        }
    }
    for (value, sample) in tail.iter().zip(tail_out) {
        *sample = value.round_ties_even() as i32;
    }
    out
}

/// Vector form of `round_samples_scalar`; the four-lane tail stays scalar.
pub(super) fn round_samples<const QUANTIZE: bool>(source: &[f32], output: &mut [i32], step: f32) {
    // SAFETY: AArch64 always has Advanced SIMD, and the chunks bound every
    // load and store; caller-checked lengths make the chunk counts equal.
    unsafe {
        let step_vector = vdupq_n_f32(step);
        let scale = vdupq_n_f32(64.0);
        let (input, tail) = source.as_chunks::<4>();
        let (dest, tail_out) = output.as_chunks_mut::<4>();
        for (values, samples) in input.iter().zip(dest) {
            let mut values = vld1q_f32(values.as_ptr());
            if QUANTIZE {
                values = vmulq_f32(vdivq_f32(values, step_vector), scale);
            }
            vst1q_s32(samples.as_mut_ptr(), round_lanes(values));
        }
        super::round_samples_scalar::<QUANTIZE>(tail, tail_out, step);
    }
}
