//! Pack full-precision unsigned HT planes directly to interleaved RGB8.
use crate::htj2k::codestream::{ReconstructedPlanes, ICT_TO_RGB};
#[cfg(target_arch = "x86")]
use std::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[target_feature(enable = "avx2")]
pub(super) unsafe fn pack(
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
        // SAFETY: This function requires AVX2 and all three lengths match.
        unsafe {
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
        // SAFETY: This function requires AVX2 and all three lengths match.
        unsafe {
            if planes.mct {
                pack_float::<true>(samples, pixels)
            } else {
                pack_float::<false>(samples, pixels)
            }
        }
    };
    Ok(result)
}

#[target_feature(enable = "avx2")]
pub(crate) unsafe fn pack_integer<const MCT: bool>(
    planes: [&[i32]; 3],
    pixels: usize,
    output: &mut Vec<u8>,
) {
    let vector = |pos: usize| {
        // SAFETY: The caller requests only complete eight-pixel groups.
        let [y, cb, cr] = planes.map(|p| unsafe { _mm256_loadu_si256(p.as_ptr().add(pos).cast()) });
        let channels = if MCT {
            let g = _mm256_sub_epi32(y, _mm256_srai_epi32::<2>(_mm256_add_epi32(cb, cr)));
            [_mm256_add_epi32(cr, g), g, _mm256_add_epi32(cb, g)]
        } else {
            [y, cb, cr]
        };
        channels.map(|v| {
            _mm256_min_epi32(
                _mm256_set1_epi32(127),
                _mm256_max_epi32(v, _mm256_set1_epi32(-128)),
            )
        })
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
    // SAFETY: AVX2 is available and the checked frame size is pixels * 3.
    unsafe { pack_groups(pixels, vector, scalar, output) }
}

#[target_feature(enable = "avx2")]
unsafe fn synthesize_and_pack<const MCT: bool>(
    planes: [&[i32]; 3],
    width: usize,
    height: usize,
    output: &mut Vec<u8>,
) {
    // SAFETY: The caller checked AVX2 and the three plane lengths.
    unsafe {
        let start = output.len();
        if synthesize_narrow::<MCT>(planes, width, height, output) {
            return;
        }
        output.truncate(start);
        synthesize_last_53(planes, width, height, |rows, count| {
            pack_integer::<MCT>(rows, count, output);
        });
    }
}

#[target_feature(enable = "avx2")]
unsafe fn synthesize_narrow<const MCT: bool>(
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
            // SAFETY: The deferred transform supplies full-size rows and requires AVX2.
            if !unsafe {
                crate::wavelet::inverse_53_horizontal_to_i16(&plane[..width], even)
                    && (!has_odd
                        || crate::wavelet::inverse_53_horizontal_to_i16(
                            &plane[width..2 * width],
                            below,
                        ))
            } {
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
            // SAFETY: Two rows are ready and the checked output allocation fits the frame.
            unsafe {
                pack_narrow::<MCT>(previous.each_ref().map(Vec::as_slice), 2 * width, output);
            }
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
    // SAFETY: The final one or two rows fit the checked output allocation.
    unsafe {
        pack_narrow::<MCT>(
            previous.each_ref().map(Vec::as_slice),
            (2 - height % 2) * width,
            output,
        );
    }
    true
}

#[target_feature(enable = "avx2")]
unsafe fn pack_narrow<const MCT: bool>(planes: [&[i16]; 3], pixels: usize, output: &mut Vec<u8>) {
    let start = output.len();
    debug_assert!(output.capacity() - start >= pixels * 3);
    let full = pixels / 8 * 8;
    // Pack eight RGB triplets from the R/G and B vectors into 16 and 8 bytes.
    let rg_head = _mm_setr_epi8(0, 8, -1, 1, 9, -1, 2, 10, -1, 3, 11, -1, 4, 12, -1, 5);
    let b_head = _mm_setr_epi8(-1, -1, 0, -1, -1, 1, -1, -1, 2, -1, -1, 3, -1, -1, 4, -1);
    let rg_tail = _mm_setr_epi8(13, -1, 6, 14, -1, 7, 15, -1, -1, -1, -1, -1, -1, -1, -1, -1);
    let b_tail = _mm_setr_epi8(-1, 5, -1, -1, 6, -1, -1, 7, -1, -1, -1, -1, -1, -1, -1, -1);
    let bias = _mm_set1_epi8(i8::MIN);
    for pos in (0..full).step_by(8) {
        // SAFETY: These eight pixels and their 24 destination bytes are in bounds.
        unsafe {
            let [y, cb, cr] = planes.map(|p| _mm_loadu_si128(p.as_ptr().add(pos).cast()));
            let [r, g, b] = if MCT {
                let g = _mm_sub_epi16(y, _mm_srai_epi16::<2>(_mm_add_epi16(cb, cr)));
                [_mm_add_epi16(g, cr), g, _mm_add_epi16(g, cb)]
            } else {
                [y, cb, cr]
            };
            let rg = _mm_xor_si128(_mm_packs_epi16(r, g), bias);
            let b = _mm_xor_si128(_mm_packs_epi16(b, b), bias);
            let head = _mm_or_si128(_mm_shuffle_epi8(rg, rg_head), _mm_shuffle_epi8(b, b_head));
            let tail = _mm_or_si128(_mm_shuffle_epi8(rg, rg_tail), _mm_shuffle_epi8(b, b_tail));
            let dest = output.as_mut_ptr().add(start + pos * 3);
            _mm_storeu_si128(dest.cast(), head);
            _mm_storel_epi64(dest.add(16).cast(), tail);
        }
    }
    // SAFETY: The complete groups initialized this prefix.
    unsafe { output.set_len(start + full * 3) };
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

#[target_feature(enable = "avx2")]
pub(super) unsafe fn synthesize_last_53<const N: usize>(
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
            // SAFETY: The deferred transform supplies full-size rows and requires AVX2.
            unsafe {
                crate::wavelet::inverse_53_horizontal_to(&plane[..width], even);
                if has_odd {
                    crate::wavelet::inverse_53_horizontal_to(&plane[width..2 * width], below);
                }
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

#[target_feature(enable = "avx2")]
unsafe fn pack_float<const MCT: bool>(planes: [&[f32]; 3], pixels: usize) -> Vec<u8> {
    let [cr_to_r, cr_to_g, cb_to_g, cb_to_b] = ICT_TO_RGB;
    let vector = |pos: usize| {
        // SAFETY: The caller requests only complete eight-pixel groups.
        let [y, cb, cr] = planes.map(|p| unsafe { _mm256_loadu_ps(p.as_ptr().add(pos)) });
        let channels = if MCT {
            let r = _mm256_add_ps(y, _mm256_mul_ps(_mm256_set1_ps(cr_to_r), cr));
            let g = _mm256_sub_ps(
                _mm256_sub_ps(y, _mm256_mul_ps(_mm256_set1_ps(cr_to_g), cr)),
                _mm256_mul_ps(_mm256_set1_ps(cb_to_g), cb),
            );
            let b = _mm256_add_ps(y, _mm256_mul_ps(_mm256_set1_ps(cb_to_b), cb));
            [r, g, b]
        } else {
            [y, cb, cr]
        };
        channels.map(|v| {
            let scaled = _mm256_mul_ps(v, _mm256_set1_ps(256.0));
            // Saturating float-to-integer conversion maps NaN to centered zero.
            let clean = _mm256_and_ps(scaled, _mm256_cmp_ps::<_CMP_ORD_Q>(scaled, scaled));
            let bounded = _mm256_min_ps(
                _mm256_set1_ps(127.0),
                _mm256_max_ps(clean, _mm256_set1_ps(-128.0)),
            );
            _mm256_cvttps_epi32(_mm256_round_ps::<
                { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
            >(bounded))
        })
    };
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
    // SAFETY: AVX2 is available and the checked frame size is pixels * 3.
    let mut output = Vec::with_capacity(pixels * 3);
    unsafe { pack_groups(pixels, vector, scalar, &mut output) };
    output
}

#[target_feature(enable = "avx2")]
unsafe fn pack_groups(
    pixels: usize,
    vector: impl Fn(usize) -> [__m256i; 3],
    scalar: impl Fn(usize) -> [i32; 3],
    output: &mut Vec<u8>,
) {
    let start = output.len();
    debug_assert!(output.capacity() - start >= pixels * 3);
    let shuffle = _mm256_broadcastsi128_si256(_mm_setr_epi8(
        0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1,
    ));
    let full = pixels / 8 * 8;
    for pos in (0..full).step_by(8) {
        let [r, g, b] = vector(pos).map(|v| _mm256_add_epi32(v, _mm256_set1_epi32(128)));
        let rgbx = _mm256_or_si256(
            r,
            _mm256_or_si256(_mm256_slli_epi32::<8>(g), _mm256_slli_epi32::<16>(b)),
        );
        // Each 128-bit lane contains four packed RGB pixels followed by four zero bytes.
        let rgb = _mm256_shuffle_epi8(rgbx, shuffle);
        let low = _mm256_castsi256_si128(rgb);
        let high = _mm256_extracti128_si256::<1>(rgb);
        // SAFETY: Each full group initializes 24 disjoint bytes inside the allocation.
        unsafe {
            let dest = output.as_mut_ptr().add(start + pos * 3);
            _mm_storeu_si128(dest.cast(), _mm_or_si128(low, _mm_slli_si128::<12>(high)));
            _mm_storel_epi64(dest.add(16).cast(), _mm_srli_si128::<4>(high));
        }
    }
    // SAFETY: The complete groups initialized this prefix.
    unsafe { output.set_len(start + full * 3) };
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
            // SAFETY: The test checks AVX2 and supplies three complete planes and output space.
            unsafe {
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
            }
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
