//! AArch64 NEON fast reject for HTJ2K code blocks below the first coded
//! bit-plane.
//!
//! This mirrors the AVX2 kernel of the same name: nonnegative IEEE float words
//! sort in integer order apart from NaN, so the largest magnitude word of each
//! lane group is picked with an integer maximum, scaled once and compared
//! against the cut-off of the first coded bit-plane. NaN keeps a word above
//! infinity, so the final ordered comparison fails and the block is not
//! rejected, exactly like the scalar path.

use std::arch::aarch64::*;

pub(super) fn below_coding_plane(
    plane: &[f32],
    stride: usize,
    width: usize,
    height: usize,
    delta_inv: f32,
    missing: u32,
) -> bool {
    // A strictly smaller scaled magnitude rounds below the first coded bit,
    // regardless of whether a half-way tie at the boundary rounds up or down.
    let cutoff = (1u32 << (30 - missing)) as f32 - 0.5;
    // SAFETY: AArch64 always has Advanced SIMD, and every load below starts at
    // the beginning of a row of `width` samples or of a four-lane chunk of it.
    unsafe {
        let cutoff_vector = vdupq_n_f32(cutoff);
        let scale = vdupq_n_f32(delta_inv);
        let magnitude_mask = vdupq_n_u32(0x7FFF_FFFF);
        for y in 0..height {
            let row = &plane[y * stride..][..width];
            let (groups, tail) = row.as_chunks::<4>();
            let mut max = vdupq_n_u32(0);
            for group in groups {
                let bits = vreinterpretq_u32_f32(vld1q_f32(group.as_ptr()));
                max = vmaxq_u32(max, vandq_u32(bits, magnitude_mask));
            }
            let scaled = vmulq_f32(vreinterpretq_f32_u32(max), scale);
            // `vcltq_f32` is an ordered compare, so a NaN lane clears its mask
            // bit and the reduction below reports the row as not rejected.
            if vminvq_u32(vcltq_f32(scaled, cutoff_vector)) != u32::MAX
                || !tail.iter().all(|&value| value.abs() * delta_inv < cutoff)
            {
                return false;
            }
        }
    }
    true
}
