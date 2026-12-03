//! NEON port of `frame/ht_rgb8.rs`: pack full-precision unsigned HT planes
//! directly to interleaved RGB8.
//!
//! Advanced SIMD is part of the AArch64 baseline, so these kernels need no
//! `#[target_feature]` and no runtime detection: each one is a safe function
//! whose body holds a single `unsafe` block for the stdarch intrinsics, which
//! are `unsafe` on every target. They are byte-exact with the AVX2 originals;
//! AArch64 is little-endian, so the output bytes match.

use crate::htj2k::codestream::{ReconstructedPlanes, ICT_TO_RGB};
use std::arch::aarch64::*;

/// Horizontal 5/3 inverse into `i32`, owned by the wavelet module.
fn horizontal(line: &[i32], output: &mut [i32]) {
    // SAFETY: The caller supplies rows of equal length, as the AVX2 kernel does.
    unsafe { crate::wavelet::inverse_53_horizontal_to(line, output) }
}

/// Horizontal 5/3 inverse into `i16`; `false` when a sample leaves `i16`.
fn horizontal_narrow(line: &[i32], output: &mut [i16]) -> bool {
    // SAFETY: The caller supplies rows of equal length, as the AVX2 kernel does.
    unsafe { crate::wavelet::inverse_53_horizontal_to_i16(line, output) }
}

pub(super) fn pack(
    planes: &ReconstructedPlanes,
    width: usize,
    height: usize,
) -> Result<Vec<u8>, String> {
    let pixels = width * height;
    let [a, b, c] = planes.components.as_slice() else {
        return Err("decoded component count mismatch".into());
    };
    let result = if planes.reversible {
        let samples = [a, b, c].map(|c| c.samples.as_slice());
        if samples.iter().any(|p| p.len() != pixels) {
            return Err("decoded sample count mismatch".into());
        }
        let mut output = Vec::with_capacity(pixels * 3);
        if planes.deferred_last_53 {
            if planes.mct {
                synthesize_and_pack::<true>(samples, width, height, &mut output);
            } else {
                synthesize_and_pack::<false>(samples, width, height, &mut output);
            }
        } else if planes.mct {
            pack_integer::<true>(samples, pixels, &mut output);
        } else {
            pack_integer::<false>(samples, pixels, &mut output);
        }
        output
    } else {
        let [Some(y), Some(cb), Some(cr)] = [a, b, c].map(|c| c.irreversible.as_deref()) else {
            return Err("missing irreversible plane".into());
        };
        let samples = [y, cb, cr];
        if samples.iter().any(|p| p.len() != pixels) {
            return Err("decoded sample count mismatch".into());
        }
        if planes.mct {
            pack_float::<true>(samples, pixels)
        } else {
            pack_float::<false>(samples, pixels)
        }
    };
    Ok(result)
}

pub(crate) fn pack_integer<const MCT: bool>(
    planes: [&[i32]; 3],
    pixels: usize,
    output: &mut Vec<u8>,
) {
    // SAFETY: Advanced SIMD is part of the AArch64 baseline, and the caller
    // requests only complete eight-pixel groups.
    unsafe {
        let floor = vdupq_n_s32(-128);
        let cap = vdupq_n_s32(127);
        let vector = |pos: usize| {
            let [y, cb, cr] = planes.map(|p| {
                let ptr = p.as_ptr().add(pos);
                [vld1q_s32(ptr), vld1q_s32(ptr.add(4))]
            });
            let channels = if MCT {
                // g = y - ((cb + cr) >> 2), then r = cr + g and b = cb + g.
                let g = [0, 1].map(|half| {
                    vsubq_s32(y[half], vshrq_n_s32::<2>(vaddq_s32(cb[half], cr[half])))
                });
                [
                    [vaddq_s32(cr[0], g[0]), vaddq_s32(cr[1], g[1])],
                    g,
                    [vaddq_s32(cb[0], g[0]), vaddq_s32(cb[1], g[1])],
                ]
            } else {
                [y, cb, cr]
            };
            channels.map(|channel| channel.map(|v| vmaxq_s32(floor, vminq_s32(cap, v))))
        };
        let scalar = |pos: usize| {
            let [y, cb, cr] = planes.map(|p| p[pos]);
            if MCT {
                let g = y - ((cb + cr) >> 2);
                [cr + g, g, cb + g]
            } else {
                [y, cb, cr]
            }
        };
        pack_groups(pixels, vector, scalar, output);
    }
}

fn synthesize_and_pack<const MCT: bool>(
    planes: [&[i32]; 3],
    width: usize,
    height: usize,
    output: &mut Vec<u8>,
) {
    let start = output.len();
    if synthesize_narrow::<MCT>(planes, width, height, output) {
        return;
    }
    output.truncate(start);
    synthesize_last_53(planes, width, height, |rows, count| {
        pack_integer::<MCT>(rows, count, output);
    });
}

fn synthesize_narrow<const MCT: bool>(
    planes: [&[i32]; 3],
    width: usize,
    height: usize,
    output: &mut Vec<u8>,
) -> bool {
    // With signed 13-bit horizontal samples, vertical lifting stays within
    // ±10240, and every intermediate of the inverse RCT stays within ±25600.
    let mut previous = [(); 3].map(|_| vec![0i16; 2 * width]);
    let mut current = [(); 3].map(|_| vec![0i16; 2 * width]);
    for y in (0..height).step_by(2) {
        let start = y * width;
        let has_odd = y + 1 < height;
        for component in 0..3 {
            let (even, below) = current[component].split_at_mut(width);
            let plane = &planes[component][start..];
            if !(horizontal_narrow(&plane[..width], even)
                && (!has_odd || horizontal_narrow(&plane[width..2 * width], below)))
            {
                return false;
            }
            let (above, odd) = previous[component].split_at_mut(width);
            if y == 0 {
                for (even, &below) in even.iter_mut().zip(below.iter()) {
                    *even -= (below + 1) >> 1;
                }
            } else if has_odd {
                for (((even, odd), &above), &below) in
                    even.iter_mut().zip(odd).zip(above.iter()).zip(below.iter())
                {
                    *even -= (*odd + below + 2) >> 2;
                    *odd += (above + *even) >> 1;
                }
            } else {
                for ((even, odd), &above) in even.iter_mut().zip(odd).zip(above.iter()) {
                    *even -= (*odd + 1) >> 1;
                    *odd += (above + *even) >> 1;
                }
            }
        }
        if y != 0 {
            pack_narrow::<MCT>(previous.each_ref().map(Vec::as_slice), 2 * width, output);
        }
        std::mem::swap(&mut current, &mut previous);
    }
    if height.is_multiple_of(2) {
        for component in &mut previous {
            let (even, odd) = component.split_at_mut(width);
            for (odd, &even) in odd.iter_mut().zip(even.iter()) {
                *odd += even;
            }
        }
    }
    pack_narrow::<MCT>(
        previous.each_ref().map(Vec::as_slice),
        (2 - height % 2) * width,
        output,
    );
    true
}

fn pack_narrow<const MCT: bool>(planes: [&[i16]; 3], pixels: usize, output: &mut Vec<u8>) {
    let start = output.len();
    debug_assert!(output.capacity() - start >= pixels * 3);
    let full = pixels / 8 * 8;
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. These eight pixels
    // and their 24 destination bytes are in bounds.
    unsafe {
        let bias = vdup_n_u8(0x80);
        // Signed saturation to i8 then the sign-bit flip is exactly
        // `clamp(-128, 127) + 128`, which `_mm_packs_epi16` plus the xor does.
        let narrow = |words: int16x8_t| veor_u8(vreinterpret_u8_s8(vqmovn_s16(words)), bias);
        for pos in (0..full).step_by(8) {
            let [y, cb, cr] = planes.map(|p| vld1q_s16(p.as_ptr().add(pos)));
            let [r, g, b] = if MCT {
                let g = vsubq_s16(y, vshrq_n_s16::<2>(vaddq_s16(cb, cr)));
                [vaddq_s16(g, cr), g, vaddq_s16(g, cb)]
            } else {
                [y, cb, cr]
            };
            let [r, g, b] = [r, g, b].map(narrow);
            vst3_u8(
                output.as_mut_ptr().add(start + pos * 3),
                uint8x8x3_t(r, g, b),
            );
        }
        // The complete groups initialized this prefix.
        output.set_len(start + full * 3);
    }
    for pos in full..pixels {
        let [y, cb, cr] = planes.map(|p| i32::from(p[pos]));
        let rgb = if MCT {
            let g = y - ((cb + cr) >> 2);
            [g + cr, g, g + cb]
        } else {
            [y, cb, cr]
        };
        output.extend_from_slice(&rgb.map(|v| (v.clamp(-128, 127) + 128) as u8));
    }
}

pub(super) fn synthesize_last_53<const N: usize>(
    planes: [&[i32]; N],
    width: usize,
    height: usize,
    mut emit: impl FnMut([&[i32]; N], usize),
) {
    // Only two row pairs are live during vertical synthesis.
    let mut previous = [(); N].map(|_| vec![0; 2 * width]);
    let mut current = [(); N].map(|_| vec![0; 2 * width]);
    for y in (0..height).step_by(2) {
        let start = y * width;
        let has_odd = y + 1 < height;
        for component in 0..N {
            let (even, below) = current[component].split_at_mut(width);
            let plane = &planes[component][start..];
            horizontal(&plane[..width], even);
            if has_odd {
                horizontal(&plane[width..2 * width], below);
            }
            let (above, odd) = previous[component].split_at_mut(width);
            if y == 0 {
                for (even, &below) in even.iter_mut().zip(below.iter()) {
                    *even -= (below + 1) >> 1;
                }
            } else if has_odd {
                for (((even, odd), &above), &below) in
                    even.iter_mut().zip(odd).zip(above.iter()).zip(below.iter())
                {
                    *even -= (*odd + below + 2) >> 2;
                    *odd += (above + *even) >> 1;
                }
            } else {
                for ((even, odd), &above) in even.iter_mut().zip(odd).zip(above.iter()) {
                    *even -= (*odd + 1) >> 1;
                    *odd += (above + *even) >> 1;
                }
            }
        }
        if y != 0 {
            emit(previous.each_ref().map(Vec::as_slice), 2 * width);
        }
        std::mem::swap(&mut current, &mut previous);
    }
    if height.is_multiple_of(2) {
        for component in &mut previous {
            let (even, odd) = component.split_at_mut(width);
            for (odd, &even) in odd.iter_mut().zip(even.iter()) {
                *odd += even;
            }
        }
    }
    emit(
        previous.each_ref().map(Vec::as_slice),
        (2 - height % 2) * width,
    );
}

fn pack_float<const MCT: bool>(planes: [&[f32]; 3], pixels: usize) -> Vec<u8> {
    let [cr_to_r, cr_to_g, cb_to_g, cb_to_b] = ICT_TO_RGB;
    let scalar = |pos: usize| {
        let [y, cb, cr] = planes.map(|p| p[pos]);
        let channels = if MCT {
            [
                y + cr_to_r * cr,
                y - cr_to_g * cr - cb_to_g * cb,
                y + cb_to_b * cb,
            ]
        } else {
            [y, cb, cr]
        };
        channels.map(|v| (v * 256.0).round_ties_even() as i32)
    };
    let mut output = Vec::with_capacity(pixels * 3);
    // SAFETY: Advanced SIMD is part of the AArch64 baseline, and the caller
    // requests only complete eight-pixel groups.
    unsafe {
        let red_from_cr = vdupq_n_f32(cr_to_r);
        let green_from_cr = vdupq_n_f32(cr_to_g);
        let green_from_cb = vdupq_n_f32(cb_to_g);
        let blue_from_cb = vdupq_n_f32(cb_to_b);
        let scale = vdupq_n_f32(256.0);
        let zero = vdupq_n_f32(0.0);
        let floor = vdupq_n_f32(-128.0);
        let cap = vdupq_n_f32(127.0);
        let vector = |pos: usize| {
            let [y, cb, cr] = planes.map(|p| {
                let ptr = p.as_ptr().add(pos);
                [vld1q_f32(ptr), vld1q_f32(ptr.add(4))]
            });
            let channels = if MCT {
                [
                    [0, 1].map(|half| vaddq_f32(y[half], vmulq_f32(red_from_cr, cr[half]))),
                    [0, 1].map(|half| {
                        vsubq_f32(
                            vsubq_f32(y[half], vmulq_f32(green_from_cr, cr[half])),
                            vmulq_f32(green_from_cb, cb[half]),
                        )
                    }),
                    [0, 1].map(|half| vaddq_f32(y[half], vmulq_f32(blue_from_cb, cb[half]))),
                ]
            } else {
                [y, cb, cr]
            };
            channels.map(|channel| {
                channel.map(|v| {
                    let scaled = vmulq_f32(v, scale);
                    // Saturating conversion maps NaN to centered zero.
                    let clean = vbslq_f32(vceqq_f32(scaled, scaled), scaled, zero);
                    let bounded = vminq_f32(vmaxq_f32(clean, floor), cap);
                    vcvtnq_s32_f32(bounded)
                })
            })
        };
        pack_groups(pixels, vector, scalar, &mut output);
    }
    output
}

fn pack_groups(
    pixels: usize,
    vector: impl Fn(usize) -> [[int32x4_t; 2]; 3],
    scalar: impl Fn(usize) -> [i32; 3],
    output: &mut Vec<u8>,
) {
    let start = output.len();
    debug_assert!(output.capacity() - start >= pixels * 3);
    let full = pixels / 8 * 8;
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. Each full group
    // initializes 24 disjoint bytes inside the allocation.
    unsafe {
        let bias = vdupq_n_s32(128);
        for pos in (0..full).step_by(8) {
            // Adding 128 puts every clamped channel into [0, 255], so both
            // narrows are exact.
            let narrow = |channel: [int32x4_t; 2]| {
                vqmovun_s16(vcombine_s16(
                    vqmovn_s32(vaddq_s32(channel[0], bias)),
                    vqmovn_s32(vaddq_s32(channel[1], bias)),
                ))
            };
            let [r, g, b] = vector(pos).map(narrow);
            vst3_u8(
                output.as_mut_ptr().add(start + pos * 3),
                uint8x8x3_t(r, g, b),
            );
        }
        // The complete groups initialized this prefix.
        output.set_len(start + full * 3);
    }
    for pos in full..pixels {
        output.extend_from_slice(&scalar(pos).map(|v| (v.clamp(-128, 127) + 128) as u8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_rgb_synthesis_matches_wide_and_restarts_on_out_of_range_rows() {
        if !crate::wavelet::simd_available() {
            return;
        }

        fn check<const MCT: bool>(width: usize, height: usize, outlier: Option<usize>) {
            let pixels = width * height;
            let mut planes: [Vec<i32>; 3] = std::array::from_fn(|channel| {
                (0..pixels)
                    .map(|i| ((i * 53 + channel * 29) % 409) as i32 - 204)
                    .collect()
            });
            if let Some(column) = outlier {
                planes[1][(height - 1) * width + column] = 100_000;
            }
            let samples = planes.each_ref().map(Vec::as_slice);
            let mut wide = Vec::with_capacity(pixels * 3);
            let mut actual = Vec::with_capacity(pixels * 3);
            synthesize_last_53(samples, width, height, |rows, count| {
                pack_integer::<MCT>(rows, count, &mut wide);
            });
            let mut narrow = Vec::with_capacity(pixels * 3);
            assert_eq!(
                synthesize_narrow::<MCT>(samples, width, height, &mut narrow),
                outlier.is_none(),
            );
            if outlier.is_some() {
                assert!(!narrow.is_empty());
            }
            synthesize_and_pack::<MCT>(samples, width, height, &mut actual);
            assert_eq!(actual, wide);
        }

        for (width, height) in [(16, 4), (18, 5), (19, 4), (33, 5)] {
            check::<false>(width, height, None);
            check::<true>(width, height, None);
        }
        for column in [2, 16] {
            check::<false>(33, 5, Some(column));
            check::<true>(33, 5, Some(column));
        }
    }
}
