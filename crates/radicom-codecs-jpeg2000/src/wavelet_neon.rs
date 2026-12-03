//! AArch64 NEON kernels mirroring the x86 AVX2/SSE2 kernels in `wavelet.rs`.
//!
//! Advanced SIMD is part of the AArch64 baseline, so none of these functions
//! need `#[target_feature]` or runtime detection. They stay `unsafe` to mirror
//! the x86 contract: every caller has already checked `simd_available()` and
//! supplies the same slice lengths and layout the AVX2 kernel expects.
//!
//! Each kernel is bit-exact against the scalar twin in `wavelet.rs`, including
//! the symmetric-extension edges and the scalar tail of a partial vector. The
//! AVX2 originals process eight lanes; these process four (`vuzp`/`vzip` split
//! and re-interleave 32-bit lanes two at a time), so the thresholds that gate
//! them in `wavelet.rs` are halved.

use std::arch::aarch64::*;

use super::{ALPHA, BETA, DELTA, GAMMA, INV_K, K};

/// Reversible 5/3 row lifting with the crate's symmetric-extension edges.
///
/// Mirrors `wavelet::lift_53_row`: the scalar twin stays responsible for the
/// tail, and the `zip` length rules (current against one or two neighbors) are
/// preserved so a shorter neighbor simply stops the row.
pub(super) unsafe fn lift_53_row<const PREDICT: bool, const INVERSE: bool>(
    current: &mut [i32],
    above: &[i32],
    below: &[i32],
    edge: bool,
) {
    if edge && PREDICT {
        let length = current.len().min(above.len());
        let mut i = 0;
        while i + 4 <= length {
            let sample = vld1q_s32(current.as_ptr().add(i));
            let neighbor = vld1q_s32(above.as_ptr().add(i));
            let value = if INVERSE {
                vaddq_s32(sample, neighbor)
            } else {
                vsubq_s32(sample, neighbor)
            };
            vst1q_s32(current.as_mut_ptr().add(i), value);
            i += 4;
        }
        super::lift_53_row::<PREDICT, INVERSE>(&mut current[i..], &above[i..], below, edge);
        return;
    }
    if edge && INVERSE {
        let length = current.len().min(above.len());
        let one = vdupq_n_s32(1);
        let mut i = 0;
        while i + 4 <= length {
            let sample = vld1q_s32(current.as_ptr().add(i));
            let neighbor = vld1q_s32(above.as_ptr().add(i));
            let correction = vshrq_n_s32::<1>(vaddq_s32(neighbor, one));
            vst1q_s32(current.as_mut_ptr().add(i), vsubq_s32(sample, correction));
            i += 4;
        }
        super::lift_53_row::<PREDICT, INVERSE>(&mut current[i..], &above[i..], below, edge);
        return;
    }
    let length = current.len().min(above.len()).min(below.len());
    let two = vdupq_n_s32(2);
    let mut i = 0;
    while i + 4 <= length {
        let sample = vld1q_s32(current.as_ptr().add(i));
        let a = vld1q_s32(above.as_ptr().add(i));
        let b = vld1q_s32(below.as_ptr().add(i));
        let sum = vaddq_s32(a, b);
        let correction = if PREDICT {
            vshrq_n_s32::<1>(sum)
        } else {
            vshrq_n_s32::<2>(vaddq_s32(sum, two))
        };
        let value = if PREDICT == INVERSE {
            vaddq_s32(sample, correction)
        } else {
            vsubq_s32(sample, correction)
        };
        vst1q_s32(current.as_mut_ptr().add(i), value);
        i += 4;
    }
    super::lift_53_row::<PREDICT, INVERSE>(&mut current[i..], &above[i..], &below[i..], edge);
}

/// Fused horizontal 5/3 analysis of one row: de-interleave, lift, re-interleave.
///
/// Mirrors `wavelet::forward_53_fused_row`. The scalar tail reuses the same
/// carry state as the AVX2 kernel so a partial vector ends on the same values.
pub(super) unsafe fn forward_53_fused_row(src: &[i32], dst: &mut [i32]) {
    debug_assert_eq!(src.len(), dst.len());
    let (lo, hi) = dst.split_at_mut(src.len().div_ceil(2));
    let two = vdupq_n_s32(2);
    let mut p = 0;
    let mut carry = 0;
    // A full group uses eight pixels and the first even pixel of the next group.
    while p + 4 < lo.len() {
        let base = src.as_ptr().add(2 * p);
        let head = vld1q_s32(base);
        let tail = vld1q_s32(base.add(4));
        let even = vuzp1q_s32(head, tail);
        let odd = vuzp2q_s32(head, tail);
        let next = vextq_s32(even, vdupq_n_s32(src[2 * p + 8]), 1);
        let high = vsubq_s32(odd, vshrq_n_s32::<1>(vaddq_s32(even, next)));
        if p == 0 {
            carry = vgetq_lane_s32::<0>(high);
        }
        let previous = vextq_s32(vdupq_n_s32(carry), high, 3);
        carry = vgetq_lane_s32::<3>(high);
        let update = vshrq_n_s32::<2>(vaddq_s32(vaddq_s32(previous, high), two));
        vst1q_s32(hi.as_mut_ptr().add(p), high);
        vst1q_s32(lo.as_mut_ptr().add(p), vaddq_s32(even, update));
        p += 4;
    }
    for i in p..hi.len() {
        let even = src[2 * i];
        let prediction = if i + 1 < lo.len() {
            (even + src[2 * i + 2]) >> 1
        } else {
            even
        };
        let high = src[2 * i + 1] - prediction;
        if i == 0 {
            carry = high;
        }
        lo[i] = even + ((carry + high + 2) >> 2);
        hi[i] = high;
        carry = high;
    }
    if lo.len() > hi.len() {
        lo[hi.len()] = src[src.len() - 1] + ((carry + carry + 2) >> 2);
    }
}

/// Interleaved 5/3 analysis used by the HTJ2K interleaved coefficient layout.
///
/// Mirrors `wavelet::forward_53_interleaved`; only the fused-row width gate and
/// the row packing kernel differ (NEON handles a 16-sample row).
pub(super) unsafe fn forward_53_interleaved(
    data: &mut [i32],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut [i32],
) {
    let pack = |row: &mut [i32], scratch: &mut [i32]| {
        if width >= 16 {
            // SAFETY: The caller selected the vector backend and scratch spans the row.
            unsafe { forward_53_fused_row(row, scratch) };
        } else if width > 1 {
            super::forward_53_row(row, scratch, true);
        } else {
            return;
        }
        row.copy_from_slice(scratch);
    };
    if height == 1 {
        pack(&mut data[..width], scratch);
        return;
    }
    for y in (0..height).step_by(2) {
        let (above, rest) = data.split_at_mut(y * stride);
        let (_, previous) = above.split_at_mut(above.len().saturating_sub(stride));
        let (current, below) = rest.split_at_mut(width);
        let (odd, next) = if y + 1 < height {
            below[stride - width..].split_at_mut(width)
        } else {
            (&mut [][..], below)
        };
        if y > 0 && y + 2 < height {
            let previous = &mut previous[..width];
            let next = &next[stride - width..][..width];
            // Update each even sample while the new odd prediction is still in a register.
            for (((even, odd), &previous), &next) in
                current.iter_mut().zip(odd).zip(previous.iter()).zip(next)
            {
                *odd -= (*even + next) >> 1;
                *even += (previous + *odd + 2) >> 2;
            }
            pack(previous, scratch);
            pack(current, scratch);
            continue;
        }
        if y + 1 < height {
            if y + 2 < height {
                let next = &next[stride - width..][..width];
                lift_53_row::<true, false>(odd, current, next, false);
            } else {
                lift_53_row::<true, false>(odd, current, current, true);
            }
        }
        // Once the even row has used both predictions, the preceding odd
        // row and this even row can be packed horizontally while still hot.
        if y == 0 {
            lift_53_row::<false, false>(current, odd, odd, true);
        } else {
            let previous = &mut previous[..width];
            let at_end = y + 1 == height;
            lift_53_row::<false, false>(
                current,
                previous,
                if at_end { previous } else { odd },
                at_end,
            );
            pack(previous, scratch);
        }
        pack(current, scratch);
        if y + 2 == height {
            pack(odd, scratch);
        }
    }
}

/// In-place 5/3 synthesis of one band line, then interleave into the output.
///
/// Mirrors `wavelet::inverse_53_subbands_avx2` (whose body is scalar on x86);
/// here the three lifting passes and the pair interleave are vectorized.
pub(super) unsafe fn inverse_53_subbands(line: &mut [i32], output: &mut [i32]) {
    debug_assert_eq!(line.len(), output.len());
    debug_assert!(line.len() >= 2);
    let (low, high) = line.split_at_mut(line.len().div_ceil(2));
    let last_low = low.len() - 1;
    let last_high = high.len() - 1;
    let odd_length = low.len() != high.len();
    low[0] -= (high[0] + 1) >> 1;
    lift_53_row::<false, true>(&mut low[1..high.len()], high, &high[1..], false);
    if odd_length {
        low[last_low] -= (high[last_high] + 1) >> 1;
    }
    let high_interior = high.len() - usize::from(!odd_length);
    lift_53_row::<true, true>(&mut high[..high_interior], low, &low[1..], false);
    if !odd_length {
        high[last_high] += low[last_low];
    }
    let pairs = low.len().min(high.len());
    let mut i = 0;
    while i + 4 <= pairs {
        let lo = vld1q_s32(low.as_ptr().add(i));
        let hi = vld1q_s32(high.as_ptr().add(i));
        vst1q_s32(output.as_mut_ptr().add(2 * i), vzip1q_s32(lo, hi));
        vst1q_s32(output.as_mut_ptr().add(2 * i + 4), vzip2q_s32(lo, hi));
        i += 4;
    }
    for j in i..pairs {
        output[2 * j] = low[j];
        output[2 * j + 1] = high[j];
    }
    if low.len() > high.len() {
        output[line.len() - 1] = low[last_low];
    }
    line.copy_from_slice(output);
}

/// Interleaved 5/3 synthesis of one line, optionally narrowing to i16.
///
/// Mirrors `wavelet::inverse_53_horizontal`. The narrow variant returns `false`
/// when a sample does not fit the signed 13-bit range the RGB8 packer needs;
/// the caller discards the partial output in that case.
pub(super) unsafe fn inverse_53_horizontal<const NARROW: bool>(
    line: &[i32],
    wide: &mut [i32],
    narrow: &mut [i16],
) -> bool {
    debug_assert_eq!(line.len(), if NARROW { narrow.len() } else { wide.len() });
    debug_assert!(line.len() >= 2);
    let (low, high) = line.split_at(line.len().div_ceil(2));
    let two = vdupq_n_s32(2);
    let mut i = 1;
    let mut previous = vdupq_n_s32(low[0] - ((high[0] + 1) >> 1));
    let mut out_of_range = vdupq_n_s16(0);
    // The full group loads high[i - 1..i + 3] and low[i..i + 4].
    while i + 4 <= high.len() {
        let left = vld1q_s32(high.as_ptr().add(i - 1));
        let right = vld1q_s32(high.as_ptr().add(i));
        let base = vld1q_s32(low.as_ptr().add(i));
        let update = vshrq_n_s32::<2>(vaddq_s32(vaddq_s32(left, right), two));
        let even_next = vsubq_s32(base, update);
        let even = vextq_s32(previous, even_next, 3);
        let odd = vaddq_s32(left, vshrq_n_s32::<1>(vaddq_s32(even, even_next)));
        let a = vzip1q_s32(even, odd);
        let b = vzip2q_s32(even, odd);
        if NARROW {
            let packed = vcombine_s16(vqmovn_s32(a), vqmovn_s32(b));
            // Saturation to i16 also yields values outside the signed 13-bit range.
            let range = veorq_s16(vshrq_n_s16::<12>(packed), vshrq_n_s16::<15>(packed));
            out_of_range = vorrq_s16(out_of_range, range);
            vst1q_s16(narrow.as_mut_ptr().add(2 * (i - 1)), packed);
        } else {
            let dest = wide.as_mut_ptr().add(2 * (i - 1));
            vst1q_s32(dest, a);
            vst1q_s32(dest.add(4), b);
        }
        previous = even_next;
        i += 4;
    }
    if NARROW {
        let mut range = [0i16; 8];
        vst1q_s16(range.as_mut_ptr(), out_of_range);
        if range.iter().any(|&value| value != 0) {
            return false;
        }
    }
    let mut even = vgetq_lane_s32::<3>(previous);
    for j in i - 1..high.len() {
        let next = if j + 1 < high.len() {
            low[j + 1] - ((high[j] + high[j + 1] + 2) >> 2)
        } else if low.len() > high.len() {
            low[j + 1] - ((high[j] + 1) >> 1)
        } else {
            even
        };
        let odd = high[j] + ((even + next) >> 1);
        if NARROW {
            if !(-4096..4096).contains(&even) || !(-4096..4096).contains(&odd) {
                return false;
            }
            narrow[2 * j] = even as i16;
            narrow[2 * j + 1] = odd as i16;
        } else {
            wide[2 * j] = even;
            wide[2 * j + 1] = odd;
        }
        even = next;
    }
    if low.len() > high.len() {
        if NARROW {
            if !(-4096..4096).contains(&even) {
                return false;
            }
            narrow[line.len() - 1] = even as i16;
        } else {
            wide[line.len() - 1] = even;
        }
    }
    true
}

/// Four-lane f32 lifting: `current += (above + below) * coefficient`.
///
/// Mirrors `wavelet::lift_97_f32_row_sse2`; the multiply and add stay separate
/// so the rounding matches the scalar expression exactly.
pub(super) unsafe fn lift_97_row_f32(
    current: &mut [f32],
    above: &[f32],
    below: &[f32],
    coefficient: f32,
) {
    let length = current.len().min(above.len()).min(below.len());
    let factor = vdupq_n_f32(coefficient);
    let mut i = 0;
    while i + 4 <= length {
        let sample = vld1q_f32(current.as_ptr().add(i));
        let a = vld1q_f32(above.as_ptr().add(i));
        let b = vld1q_f32(below.as_ptr().add(i));
        let lifted = vaddq_f32(sample, vmulq_f32(vaddq_f32(a, b), factor));
        vst1q_f32(current.as_mut_ptr().add(i), lifted);
        i += 4;
    }
    super::lift_97_row(&mut current[i..], &above[i..], &below[i..], coefficient);
}

/// Generic 9/7 lifting: a real NEON kernel for f32, the scalar path otherwise.
///
/// Mirrors `wavelet::lift_97_row_avx2`, which is a scalar stub for every `T`;
/// the f32 case is the one the SSE2 fallback vectorizes on x86.
pub(super) unsafe fn lift_97_row<T>(current: &mut [T], above: &[T], below: &[T], coefficient: T)
where
    T: 'static + Copy + std::ops::Add<Output = T> + std::ops::Mul<Output = T> + std::ops::AddAssign,
{
    if std::any::TypeId::of::<T>() == std::any::TypeId::of::<f32>() && current.len() >= 4 {
        // SAFETY: T is exactly f32, so the casts keep each slice's length and aliasing.
        let coefficient = *(&coefficient as *const T).cast::<f32>();
        let current =
            std::slice::from_raw_parts_mut(current.as_mut_ptr().cast::<f32>(), current.len());
        let above = std::slice::from_raw_parts(above.as_ptr().cast::<f32>(), above.len());
        let below = std::slice::from_raw_parts(below.as_ptr().cast::<f32>(), below.len());
        lift_97_row_f32(current, above, below, coefficient);
        return;
    }
    super::lift_97_row(current, above, below, coefficient);
}

/// In-place 9/7 synthesis of one line.
///
/// Mirrors `wavelet::inverse_97_line_avx2`; the f32 case now uses the NEON
/// lifting instead of the scalar one, which is bit-identical.
pub(super) unsafe fn inverse_97_line<T>(
    line: &mut [T],
    output: &mut [T],
    gains: [T; 2],
    steps: [T; 4],
) where
    T: 'static
        + Copy
        + std::ops::Add<Output = T>
        + std::ops::Mul<Output = T>
        + std::ops::AddAssign
        + std::ops::MulAssign,
{
    super::inverse_97_subbands(
        line,
        output,
        gains,
        steps,
        |current, above, below, coefficient| unsafe {
            lift_97_row(current, above, below, coefficient)
        },
    );
}

/// In-place 9/7 synthesis of one line with a per-sample finishing scale.
///
/// Mirrors `wavelet::inverse_97_line_finish_avx2`; used by the interleaved HTJ2K
/// layout to fold the vertical gain into the horizontal interleave.
pub(super) unsafe fn inverse_97_line_finish(
    line: &mut [f32],
    output: &mut [f32],
    gains: [f32; 2],
    steps: [f32; 4],
    finish: impl Fn(f32) -> f32,
) {
    super::inverse_97_subbands_finish(
        line,
        output,
        gains,
        steps,
        |current, above, below, coefficient| unsafe {
            lift_97_row(current, above, below, coefficient)
        },
        finish,
    );
}

/// Fused horizontal 9/7 analysis of one row with the analysis gains applied.
///
/// Mirrors `wavelet::forward_97_fused_row`, processing four pairs per group.
/// The constant-prefix fast path, the lifting order and the scalar tail are the
/// same, so the rounding sequence is identical.
pub(super) unsafe fn forward_97_fused_row(src: &[f32], dst: &mut [f32], scale: f32) {
    debug_assert_eq!(src.len(), dst.len());
    debug_assert!(src.len() >= 3);
    let (low, high) = dst.split_at_mut(src.len().div_ceil(2));
    let step =
        |center: f32, left: f32, right: f32, factor: f64| center + (left + right) * factor as f32;
    let lift = |center: float32x4_t, left: float32x4_t, right: float32x4_t, factor: f64| {
        vaddq_f32(
            center,
            vmulq_f32(vaddq_f32(left, right), vdupq_n_f32(factor as f32)),
        )
    };
    let raw = |i: usize| src[i] * scale;
    let first_a = step(raw(1), raw(0), raw(2), ALPHA);
    let first_b = step(raw(0), first_a, first_a, BETA);
    let mut last_a = vdupq_n_f32(first_a);
    let mut last_b = vdupq_n_f32(first_b);
    let mut last_c = vdupq_n_f32(0.0);
    let mut i = 1usize;
    // A constant border has identical lifting intermediates at each pair.
    // Check complete groups bitwise before advancing the wavelet state.
    if src.len() >= 128 && src[1..=2].iter().all(|v| v.to_bits() == src[0].to_bits()) {
        let limit = src[0].to_bits();
        let mut end = 0;
        for group in src[2..].as_chunks::<32>().0 {
            if !group.iter().all(|v| v.to_bits() == limit) {
                break;
            }
            end += 16;
        }
        if end > 16 {
            // The lookahead for the final group may be outside the prefix.
            let pairs = end - 8;
            let c = step(first_a, first_b, first_b, GAMMA);
            let d = step(first_b, c, c, DELTA);
            high[..pairs].fill(c * K as f32);
            low[..pairs].fill(d * INV_K as f32);
            last_c = vdupq_n_f32(c);
            i += pairs;
        }
    }
    let scale_vector = vdupq_n_f32(scale);
    let gain_k = vdupq_n_f32(K as f32);
    let gain_inv_k = vdupq_n_f32(INV_K as f32);
    while i + 4 < low.len() {
        // The extra even sample initializes the next prediction at this group's right edge.
        // SAFETY: i + 4 < low.len() leaves at least nine source samples at 2 * i.
        let p = src.as_ptr().add(2 * i);
        let head = vmulq_f32(vld1q_f32(p), scale_vector);
        let tail = vmulq_f32(vld1q_f32(p.add(4)), scale_vector);
        let even = vuzp1q_f32(head, tail);
        let odd = vuzp2q_f32(head, tail);
        let next = vextq_f32(even, vdupq_n_f32(raw(2 * i + 8)), 1);
        let a = lift(odd, even, next, ALPHA);
        let above_a = vextq_f32(last_a, a, 3);
        let b = lift(even, above_a, a, BETA);
        let above_b = vextq_f32(last_b, b, 3);
        let c = lift(above_a, above_b, b, GAMMA);
        let mut above_c = vextq_f32(last_c, c, 3);
        if i == 1 {
            above_c = vsetq_lane_f32::<0>(vgetq_lane_f32::<0>(c), above_c);
        }
        let d = lift(above_b, above_c, c, DELTA);
        // SAFETY: The Gamma and Delta vectors start at pair i - 1. Both bands
        // contain all four positions because i + 4 < low.len().
        vst1q_f32(high.as_mut_ptr().add(i - 1), vmulq_f32(c, gain_k));
        vst1q_f32(low.as_mut_ptr().add(i - 1), vmulq_f32(d, gain_inv_k));
        last_a = a;
        last_b = b;
        last_c = c;
        i += 4;
    }
    let (mut a0, mut b0, mut c0) = (
        vgetq_lane_f32::<3>(last_a),
        vgetq_lane_f32::<3>(last_b),
        vgetq_lane_f32::<3>(last_c),
    );
    while i < low.len() {
        let even = raw(2 * i);
        let a = if i >= high.len() {
            a0
        } else {
            let next = if i + 1 < low.len() {
                raw(2 * i + 2)
            } else {
                even
            };
            step(raw(2 * i + 1), even, next, ALPHA)
        };
        let b = step(even, a0, a, BETA);
        let c = step(a0, b0, b, GAMMA);
        let d = step(b0, if i == 1 { c } else { c0 }, c, DELTA);
        high[i - 1] = c * K as f32;
        low[i - 1] = d * INV_K as f32;
        (a0, b0, c0) = (a, b, c);
        i += 1;
    }
    if low.len() == high.len() {
        let c = step(a0, b0, b0, GAMMA);
        high[i - 1] = c * K as f32;
        low[i - 1] = step(b0, c0, c, DELTA) * INV_K as f32;
    } else {
        low[i - 1] = step(b0, c0, c0, DELTA) * INV_K as f32;
    }
}

/// Streamed 9/7 vertical analysis for planes made of uniform rows.
///
/// Mirrors `wavelet::forward_97_uniform_rows`; the probe compares four f32
/// words per NEON register instead of eight AVX2 words. Returning `false`
/// leaves the plane untouched so the caller falls back to the scalar rows.
pub(super) unsafe fn forward_97_uniform_rows(
    data: &mut [f32],
    width: usize,
    height: usize,
    stride: usize,
    scratch: &mut Vec<f32>,
) -> bool {
    let probe = |row: &[f32]| {
        [1, width / 4, width / 2, 3 * width / 4, width - 1]
            .into_iter()
            .all(|i| row[i].to_bits() == row[0].to_bits())
    };
    let rows = &data[..height * stride];
    if !rows
        .chunks_exact(stride)
        .step_by((height / 4).max(1))
        .any(probe)
    {
        return false;
    }
    let mut constant: Vec<Option<f32>> = rows
        .chunks_exact(stride)
        .map(|row| {
            if !probe(row) {
                return None;
            }
            let word = row[0].to_bits();
            let target = vdupq_n_s32(word as i32);
            let (groups, tail) = row[..width].as_chunks::<4>();
            for group in groups {
                // SAFETY: This group contains four f32 words.
                let value = unsafe { vld1q_s32(group.as_ptr().cast()) };
                if vminvq_u32(vceqq_s32(target, value)) != u32::MAX {
                    return None;
                }
            }
            tail.iter().all(|x| x.to_bits() == word).then_some(row[0])
        })
        .collect();
    if constant.iter().filter(|v| v.is_some()).count() < height.div_ceil(4) {
        return false;
    }
    let mut dirty = vec![false; height];
    for odd in (1..height + 4).step_by(2) {
        for (lag, coeff) in [ALPHA, BETA, GAMMA, DELTA].into_iter().enumerate() {
            let y = odd.wrapping_sub(lag);
            if y >= height {
                continue;
            }
            let above = if y == 0 { 1 } else { y - 1 };
            let below = if y + 1 == height { above } else { y + 1 };
            if let (Some(c), Some(a), Some(b)) = (constant[y], constant[above], constant[below]) {
                constant[y] = Some(c + (a + b) * coeff as f32);
                dirty[y] = true;
                continue;
            }
            // A previous scalar lift deferred filling a uniform row. A mixed
            // neighborhood needs its samples; untouched uniform neighbors remain known.
            for line in [y, above, below] {
                if dirty[line] {
                    data[line * stride..][..width].fill(constant[line].unwrap());
                    dirty[line] = false;
                }
            }
            constant[y] = None;
            super::forward_97_lift_row(data, width, height, stride, y, coeff as f32, true);
        }
    }
    let low = height.div_ceil(2);
    super::permute_transform_rows(
        data,
        width,
        height,
        stride,
        scratch,
        |y| {
            let (source, scale) = super::forward_97_source_row(y, low);
            (source, (scale, constant[source]))
        },
        |dst, src, (scale, uniform)| {
            if let Some(value) = uniform {
                // Symmetric extension keeps both neighbors equal at every edge.
                // Preserve the rounding sequence, including signed zeros.
                let v = value * scale;
                let a = v + (v + v) * ALPHA as f32;
                let b = v + (a + a) * BETA as f32;
                let c = a + (b + b) * GAMMA as f32;
                let d = b + (c + c) * DELTA as f32;
                let (lo, hi) = dst.split_at_mut(width.div_ceil(2));
                lo.fill(d * INV_K as f32);
                hi.fill(c * K as f32);
            } else {
                // SAFETY: The caller detected the vector backend, and both
                // slices have width samples (the transform gates this path on
                // at least 64 columns, and the fused row needs only three).
                unsafe { forward_97_fused_row(src, dst, scale) };
            }
        },
    );
    true
}

#[cfg(all(test, target_arch = "aarch64"))]
mod tests {
    use super::*;

    const ALPHA: f64 = super::super::ALPHA;
    const BETA: f64 = super::super::BETA;
    const GAMMA: f64 = super::super::GAMMA;
    const DELTA: f64 = super::super::DELTA;
    const K: f64 = super::super::K;
    const INV_K: f64 = super::super::INV_K;

    fn pattern(width: usize, height: usize) -> Vec<i32> {
        (0..width * height)
            .map(|i| ((i * 37 + i * i * 11) % 512) as i32 - 256)
            .collect()
    }

    fn check_53<const PREDICT: bool, const INVERSE: bool>(
        samples: &[i32],
        above: &[i32],
        below: &[i32],
        edge: bool,
    ) {
        let mut scalar = samples.to_vec();
        let mut vector = samples.to_vec();
        super::super::lift_53_row::<PREDICT, INVERSE>(&mut scalar, above, below, edge);
        // SAFETY: NEON is part of the AArch64 baseline.
        unsafe { lift_53_row::<PREDICT, INVERSE>(&mut vector, above, below, edge) };
        assert_eq!(vector, scalar, "edge={edge}");
    }

    #[test]
    fn neon_53_lifting_matches_scalar_at_edges_and_partial_vectors() {
        for width in 1usize..=40 {
            let input = pattern(width, 3);
            let (samples, neighbors) = input.split_at(width);
            let (above, below) = neighbors.split_at(width);
            for (below, edge) in [(above, true), (below, false)] {
                check_53::<true, false>(samples, above, below, edge);
                check_53::<false, false>(samples, above, below, edge);
                check_53::<false, true>(samples, above, below, edge);
                check_53::<true, true>(samples, above, below, edge);
            }
            // A neighbor shorter than the current row stops the row at the same place.
            let shorter = &below[..width.saturating_sub(1)];
            check_53::<true, false>(samples, above, shorter, false);
            check_53::<false, false>(samples, above, shorter, false);
            check_53::<false, true>(samples, above, shorter, false);
            check_53::<true, true>(samples, above, shorter, false);
        }
    }

    #[test]
    fn neon_53_fused_row_matches_scalar_row_at_partial_vectors() {
        for width in 2usize..=40 {
            let src = pattern(width, 1);
            let mut expected = vec![0; width];
            super::super::forward_53_row(&src, &mut expected, true);
            let mut actual = vec![0; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            unsafe { forward_53_fused_row(&src, &mut actual) };
            assert_eq!(actual, expected, "width={width}");
        }
    }

    #[test]
    fn neon_53_subbands_match_scalar_at_edges_and_vector_tails() {
        for width in 2usize..=145 {
            let mut input = pattern(width, 1);
            let mut expected = vec![0; width];
            super::super::inverse_53_row(&input, &mut expected, true);
            let mut output = vec![0; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            unsafe { inverse_53_subbands(&mut input, &mut output) };
            assert_eq!(input, expected, "width={width}");
        }
    }

    #[test]
    fn neon_53_horizontal_matches_scalar_for_both_bands() {
        for width in 2usize..=40 {
            let line = pattern(width, 1);
            let mut expected = vec![0; width];
            super::super::inverse_53_row(&line, &mut expected, true);

            let mut wide = vec![0; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            let ok = unsafe { inverse_53_horizontal::<false>(&line, &mut wide, &mut []) };
            assert!(ok);
            assert_eq!(wide, expected, "width={width}");

            let mut narrow = vec![0i16; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            let ok = unsafe { inverse_53_horizontal::<true>(&line, &mut [], &mut narrow) };
            assert!(ok);
            assert_eq!(
                narrow,
                expected.iter().map(|&v| v as i16).collect::<Vec<_>>()
            );
        }
        // A sample outside the signed 13-bit range must reject the narrow row.
        let line = [100_000i32, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut narrow = vec![0i16; line.len()];
        // SAFETY: NEON is part of the AArch64 baseline.
        assert!(!unsafe { inverse_53_horizontal::<true>(&line, &mut [], &mut narrow) });
    }

    #[test]
    fn neon_97_lifting_matches_scalar_with_partial_vectors() {
        let above: Vec<_> = (0..35).map(|index| (index as f32 - 18.0) * 1.25).collect();
        let below: Vec<_> = above.iter().rev().copied().collect();
        for length in 0..=35 {
            let mut scalar = vec![0.625; length];
            let mut vector = scalar.clone();
            super::super::lift_97_row(&mut scalar, &above, &below, -DELTA as f32);
            // SAFETY: NEON is part of the AArch64 baseline.
            unsafe { lift_97_row(&mut vector, &above, &below, -DELTA as f32) };
            assert_eq!(scalar, vector, "length={length}");
        }
    }

    #[test]
    fn neon_97_line_matches_interleaved_scalar_lifting() {
        let gains = [K as f32, 1.625_732_4];
        let steps = [-DELTA as f32, -GAMMA as f32, -BETA as f32, -ALPHA as f32];
        for width in 2usize..=67 {
            let input: Vec<_> = (0..width)
                .map(|i| ((i * 73 + 17) % 251) as f32 - 117.0)
                .collect();
            let (low, high) = input.split_at(width.div_ceil(2));
            let mut expected = vec![0.0; width];
            for (sample, &value) in expected.iter_mut().step_by(2).zip(low) {
                *sample = value * gains[0];
            }
            for (sample, &value) in expected[1..].iter_mut().step_by(2).zip(high) {
                *sample = value * gains[1];
            }
            for (step, coefficient) in steps.into_iter().enumerate() {
                super::super::lift_97_line(&mut expected, step & 1, coefficient);
            }
            let mut actual = input.clone();
            let mut scratch = vec![0.0; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            unsafe { inverse_97_line(&mut actual, &mut scratch, gains, steps) };
            assert_eq!(actual, expected, "width={width}");
        }
    }

    /// The scalar twin of the fused row: de-interleave, lift, re-interleave.
    fn scalar_fused_row(src: &[f32], scale: f32) -> Vec<f32> {
        let line: Vec<f32> = src.iter().map(|&value| value * scale).collect();
        let width = line.len();
        let sn = width.div_ceil(2);
        let mut row = vec![0.0; width];
        {
            let (low, high) = row.split_at_mut(sn);
            let (pairs, tail) = line.as_chunks::<2>();
            for ((low, high), pair) in low.iter_mut().zip(high.iter_mut()).zip(pairs) {
                *low = pair[0];
                *high = pair[1];
            }
            if let [last] = tail {
                low[sn - 1] = *last;
            }
            for (high_step, low_step) in [(ALPHA, BETA), (GAMMA, DELTA)] {
                let count = high.len().min(low.len() - 1);
                for i in 0..count {
                    high[i] += (low[i] + low[i + 1]) * high_step as f32;
                }
                if count != high.len() {
                    high[count] += (low[count] + low[count]) * high_step as f32;
                }
                low[0] += (high[0] + high[0]) * low_step as f32;
                let end = high.len();
                for i in 1..end {
                    low[i] += (high[i - 1] + high[i]) * low_step as f32;
                }
                if end != low.len() {
                    low[end] += (high[end - 1] + high[end - 1]) * low_step as f32;
                }
            }
            for value in low.iter_mut() {
                *value *= INV_K as f32;
            }
            for value in high.iter_mut() {
                *value *= K as f32;
            }
        }
        row
    }

    #[test]
    fn neon_97_fused_row_matches_interleaved_lifting() {
        for width in 3usize..=40 {
            let src: Vec<f32> = (0..width)
                .map(|i| ((i * 73 + 17) % 251) as f32 - 117.0)
                .collect();
            let expected = scalar_fused_row(&src, 0.625);
            let mut actual = vec![0.0; width];
            // SAFETY: NEON is part of the AArch64 baseline.
            unsafe { forward_97_fused_row(&src, &mut actual, 0.625) };
            for (index, (a, b)) in expected.iter().zip(&actual).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "width={width} sample={index}");
            }
        }
    }

    #[test]
    fn neon_97_uniform_rows_match_scalar_analysis() {
        for (width, height) in [(64, 8), (65, 15), (71, 18), (128, 31), (256, 31)] {
            let mut plane = vec![0.0; width * height];
            for (y, row) in plane.chunks_exact_mut(width).enumerate() {
                row.fill([0.0, -0.0, 0.375, -0.875][y % 4]);
            }
            // Some mixed rows pass the probes, including a signed-zero difference and
            // a discrepancy at the last unprobed lane of an odd-width row.
            plane[2] = -0.0;
            plane[width + 3] = 0.0;
            plane[width * (height / 2) + width - 2] = 0.125;
            plane[width * height - 1] = -0.25;
            let mut expected = plane.clone();
            super::super::forward_97_openjph(&mut expected, width, height, 1, false).unwrap();
            // SAFETY: NEON is part of the AArch64 baseline; the plane meets the kernel's limits.
            let used = unsafe {
                forward_97_uniform_rows(&mut plane, width, height, width, &mut Vec::new())
            };
            assert!(used);
            for (index, (a, b)) in expected.iter().zip(plane).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "sample {index} at {width}x{height}"
                );
            }
        }
    }
}
