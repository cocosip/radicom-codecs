//! AArch64 NEON ports of the frame packing kernels in [`super`].
//!
//! Advanced SIMD is part of the AArch64 baseline, so these kernels need neither
//! `#[target_feature]` nor runtime detection: each one is a safe function whose
//! body holds a single `unsafe` block for the stdarch intrinsics, which are
//! `unsafe` on every target. Every kernel is byte-exact with the scalar twin
//! that stays compiled in `frame.rs`: the scalar twins handle the vector tails
//! and remain the `RADICOM_J2K_SIMD=0` fallback. AArch64 is little-endian, so
//! the stored byte order matches the x86 SSE4.1/AVX2 kernels.

use super::Layout;
use crate::geometry::Component;
use std::arch::aarch64::*;

/// Clamps and narrows eight `i32` samples to the declared storage width.
///
/// `signed` selects the saturating narrowing pair (`vqmovn` for signed,
/// `vqmovun` for unsigned), mirroring `_mm_packs_epi32`/`_mm_packus_epi32`.
fn narrow_words(samples: [int32x4_t; 2], signed: bool) -> int16x8_t {
    // SAFETY: Advanced SIMD is part of the AArch64 baseline.
    unsafe {
        let narrow = |values: int32x4_t| {
            if signed {
                vqmovn_s32(values)
            } else {
                vreinterpret_s16_u16(vqmovun_s32(values))
            }
        };
        vcombine_s16(narrow(samples[0]), narrow(samples[1]))
    }
}

/// Packs eight narrowed samples into eight bytes.
fn narrow_bytes(words: int16x8_t, signed: bool) -> uint8x8_t {
    // SAFETY: Advanced SIMD is part of the AArch64 baseline.
    unsafe {
        if signed {
            vreinterpret_u8_s8(vqmovn_s16(words))
        } else {
            vqmovun_s16(words)
        }
    }
}

/// Packs three level-shifted `i32` planes into interleaved 8-bit RGB.
///
/// Mirrors `pack_rgb8_sse41`: complete groups of sixteen pixels per plane, with
/// the caller finishing the remainder. `output` must hold `pixels * 3` bytes.
pub(crate) fn pack_rgb8(
    red: &[i32],
    green: &[i32],
    blue: &[i32],
    output: &mut [u8],
    shift: i32,
    lower: i32,
    upper: i32,
) {
    // SAFETY: Advanced SIMD is part of the AArch64 baseline, and every load and
    // store stays inside the current full chunk of sixteen pixels.
    unsafe {
        let floor = vdupq_n_s32(lower);
        let cap = vdupq_n_s32(upper);
        let offset = vdupq_n_s32(shift);
        let byte_mask = vdupq_n_s32(0xff);
        let narrow = |plane: &[i32], chunk: usize| -> uint8x16_t {
            let base = plane.as_ptr().add(chunk * 16);
            let half = |quarter: usize| -> uint8x8_t {
                let words = [0, 4].map(|lane| {
                    let values = vld1q_s32(base.add(quarter + lane));
                    let samples = vminq_s32(vmaxq_s32(values, floor), cap);
                    // The low byte is the two's-complement sample for signed
                    // pixels, exactly like the SSE4.1 path's `byte_mask`.
                    vqmovn_s32(vandq_s32(vaddq_s32(samples, offset), byte_mask))
                });
                // Masked samples are within [0, 255], so this narrowing is exact.
                vqmovun_s16(vcombine_s16(words[0], words[1]))
            };
            vcombine_u8(half(0), half(8))
        };
        for (chunk, dest) in output.as_chunks_mut::<48>().0.iter_mut().enumerate() {
            let [r, g, b] = [red, green, blue].map(|plane| narrow(plane, chunk));
            vst3q_u8(dest.as_mut_ptr(), uint8x16x3_t(r, g, b));
        }
    }
}

/// Re-centres 16-bit monochrome samples into irreversible coefficients.
///
/// Mirrors `normalized_mono16`: sixteen pixels per block, the remainder through
/// the caller's scalar `convert`.
pub(crate) fn normalized_mono16(
    pixels: &[[u8; 2]],
    center: i32,
    mask: i32,
    flip: i32,
    scale: f32,
    convert: impl Fn(&[u8; 2]) -> f32,
) -> Vec<f32> {
    let mut out = crate::scratch::with_capacity::<f32>(pixels.len());
    let (blocks, tail) = pixels.as_chunks::<16>();
    let output = out.spare_capacity_mut().as_chunks_mut::<16>().0;
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. Each block holds
    // sixteen initialized samples and sixteen initialized output slots.
    unsafe {
        let center = vdupq_n_s32(center);
        let mask = vreinterpretq_u32_s32(vdupq_n_s32(mask));
        let flip = vreinterpretq_u32_s32(vdupq_n_s32(flip));
        let scale = vdupq_n_f32(scale);
        for (block, output) in blocks.iter().zip(output) {
            let ptr = block.as_ptr().cast::<u16>();
            for half in 0..2 {
                let words = vld1q_u16(ptr.add(half * 8));
                for (quarter, words) in [vget_low_u16(words), vget_high_u16(words)]
                    .into_iter()
                    .enumerate()
                {
                    let values = vmovl_u16(words);
                    let centered = vsubq_s32(
                        vreinterpretq_s32_u32(veorq_u32(vandq_u32(values, mask), flip)),
                        center,
                    );
                    let floats = vmulq_f32(vcvtq_f32_s32(centered), scale);
                    vst1q_f32(
                        output
                            .as_mut_ptr()
                            .add(half * 8 + quarter * 4)
                            .cast::<f32>(),
                        floats,
                    );
                }
            }
        }
        // Every complete block was initialized above.
        out.set_len(blocks.len() * 16);
    }
    out.extend(tail.iter().map(convert));
    out
}

/// Appends one plane of irreversible coefficients as native mono samples.
///
/// Mirrors `append_mono_float`: eight coefficients per group, NaN maps to the
/// centered zero like `_CMP_ORD_Q`, and the remainder goes through the scalar
/// rounding so both paths agree bit for bit.
pub(crate) fn append_mono_float(
    layout: &Layout,
    plane: &[f32],
    precision: u8,
    bytes: &mut Vec<u8>,
) {
    let limit = 1 << (layout.bits_stored - 1);
    let (min, max, shift) = if layout.signed {
        (-limit, limit - 1, 0)
    } else {
        (0, 2 * limit - 1, 1 << (precision - 1))
    };
    let (groups, tail) = plane.as_chunks::<8>();
    let step = usize::from(layout.bits_allocated / 8) * 8;
    let start = bytes.len();
    bytes.reserve(groups.len() * step);
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. Each group holds
    // eight initialized coefficients and initializes its own reserved bytes.
    unsafe {
        let scale = vdupq_n_f32((1u32 << precision) as f32);
        let zero = vdupq_n_f32(0.0);
        let floor = vdupq_n_f32((min - shift) as f32);
        let cap = vdupq_n_f32((max - shift) as f32);
        let offset = vdupq_n_s32(shift);
        let convert = |input: float32x4_t| -> int32x4_t {
            let scaled = vmulq_f32(input, scale);
            // Ordered compare: a NaN coefficient becomes the centered zero.
            let clean = vbslq_f32(vceqq_f32(scaled, scaled), scaled, zero);
            let bounded = vminq_f32(vmaxq_f32(clean, floor), cap);
            // Round to nearest, ties to even, then add the level shift.
            vaddq_s32(vcvtnq_s32_f32(bounded), offset)
        };
        for (index, group) in groups.iter().enumerate() {
            let ptr = group.as_ptr();
            let lanes = [vld1q_f32(ptr), vld1q_f32(ptr.add(4))];
            let words = narrow_words(lanes.map(convert), layout.signed);
            // AArch64 stores the lanes little-endian, like the x86 path.
            let dest = bytes.as_mut_ptr().add(start + index * step);
            if layout.bits_allocated == 8 {
                vst1_u8(dest, narrow_bytes(words, layout.signed));
            } else {
                vst1q_u8(dest, vreinterpretq_u8_s16(words));
            }
        }
        // The vector stores initialized exactly this prefix.
        bytes.set_len(start + groups.len() * step);
    }
    for value in tail {
        let centered = (value * (1u32 << precision) as f32).round_ties_even() as i32;
        let native = (centered.clamp(min - shift, max - shift) + shift) as u16;
        if layout.bits_allocated == 8 {
            bytes.push(native as u8);
        } else {
            bytes.extend_from_slice(&native.to_le_bytes());
        }
    }
}

/// Appends one plane of decoded integer samples as native mono samples.
///
/// Mirrors `append_mono_integer`: the declared range is enforced, a precision
/// wider than `BitsStored` refuses clipped samples with the same error as the
/// scalar path, and the bytes are little-endian.
pub(crate) fn append_mono_integer(
    layout: &Layout,
    precision: u8,
    samples: &[i32],
    output: &mut Vec<u8>,
) -> Result<(), String> {
    if layout.bits_allocated == 8 && layout.bits_stored == 8 && precision == 8 {
        append_mono_bytes(samples, layout.signed, output);
        return Ok(());
    }
    let center = 1 << (layout.bits_stored - 1);
    let shift = if layout.signed {
        0
    } else {
        1 << (precision - 1)
    };
    let low = if layout.signed { -center } else { -shift };
    let high = low + 2 * center - 1;
    let strict = precision != layout.bits_stored;
    let (groups, tail) = samples.as_chunks::<16>();
    let width = usize::from(layout.bits_allocated / 8);
    let start = output.len();
    output.reserve(samples.len() * width);
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. Each group holds
    // sixteen initialized samples and initializes 16 or 32 reserved bytes.
    let invalid = unsafe {
        let floor = vdupq_n_s32(low);
        let cap = vdupq_n_s32(high);
        let offset = vdupq_n_s32(shift);
        let mut clipped = vdupq_n_s32(0);
        for (index, group) in groups.iter().enumerate() {
            let ptr = group.as_ptr();
            let values = [0, 4, 8, 12].map(|lane| vld1q_s32(ptr.add(lane)));
            let bounded = values.map(|values| vmaxq_s32(floor, vminq_s32(cap, values)));
            if strict {
                for (value, bounded) in values.iter().zip(bounded) {
                    clipped = vorrq_s32(clipped, veorq_s32(*value, bounded));
                }
            }
            let shifted = bounded.map(|bounded| vaddq_s32(bounded, offset));
            let dest = output.as_mut_ptr().add(start + index * 16 * width);
            if width == 1 {
                let packed = vcombine_u8(
                    narrow_bytes(
                        narrow_words([shifted[0], shifted[1]], layout.signed),
                        layout.signed,
                    ),
                    narrow_bytes(
                        narrow_words([shifted[2], shifted[3]], layout.signed),
                        layout.signed,
                    ),
                );
                vst1q_u8(dest, packed);
            } else {
                let first = narrow_words([shifted[0], shifted[1]], layout.signed);
                let second = narrow_words([shifted[2], shifted[3]], layout.signed);
                vst1q_u16(dest.cast(), vreinterpretq_u16_s16(first));
                vst1q_u16(dest.add(16).cast(), vreinterpretq_u16_s16(second));
            }
        }
        // A nonzero lane means at least one sample was clipped.
        vmaxvq_u32(vreinterpretq_u32_s32(clipped)) != 0
    };
    if invalid {
        return Err("codestream samples do not fit the destination Bits Stored".into());
    }
    // SAFETY: The vector stores initialized exactly this prefix.
    unsafe { output.set_len(start + groups.len() * 16 * width) };
    for &sample in tail {
        let bounded = sample.clamp(low, high);
        if strict && bounded != sample {
            return Err("codestream samples do not fit the destination Bits Stored".into());
        }
        let native = ((bounded + shift) as u16).to_le_bytes();
        output.extend_from_slice(&native[..width]);
    }
    Ok(())
}

/// Appends centered 8-bit mono samples, flipping the sign bit for unsigned
/// pixels. Mirrors `append_mono_bytes`: 32 samples per group.
pub(crate) fn append_mono_bytes(samples: &[i32], signed: bool, output: &mut Vec<u8>) {
    let sign = if signed { 0i8 } else { i8::MIN };
    let (groups, tail) = samples.as_chunks::<32>();
    let start = output.len();
    output.reserve(samples.len());
    // SAFETY: Advanced SIMD is part of the AArch64 baseline. Each group holds
    // 32 initialized samples and initializes 32 reserved bytes.
    unsafe {
        let bias = vdupq_n_u8(sign as u8);
        for (index, group) in groups.iter().enumerate() {
            let ptr = group.as_ptr();
            let words: [int16x8_t; 4] = std::array::from_fn(|quarter| {
                let values = [
                    vld1q_s32(ptr.add(quarter * 8)),
                    vld1q_s32(ptr.add(quarter * 8 + 4)),
                ];
                // Two saturating narrows clamp i32 -> i16 -> i8, exactly like
                // `_mm256_packs_epi32` followed by `_mm256_packs_epi16`.
                vcombine_s16(vqmovn_s32(values[0]), vqmovn_s32(values[1]))
            });
            let pack = |first: int16x8_t, second: int16x8_t| {
                veorq_u8(
                    vcombine_u8(
                        vreinterpret_u8_s8(vqmovn_s16(first)),
                        vreinterpret_u8_s8(vqmovn_s16(second)),
                    ),
                    bias,
                )
            };
            let dest = output.as_mut_ptr().add(start + index * 32);
            vst1q_u8(dest, pack(words[0], words[1]));
            vst1q_u8(dest.add(16), pack(words[2], words[3]));
        }
        // The vector stores initialized exactly this prefix.
        output.set_len(start + groups.len() * 32);
    }
    output.extend(
        tail.iter()
            .map(|&value| (value.clamp(-128, 127) as i8 ^ sign) as u8),
    );
}

/// Packs one mono integer component, checking its geometry first.
pub(crate) fn pack_mono_integer(layout: &Layout, component: &Component) -> Result<Vec<u8>, String> {
    if component.samples.len() != layout.width * layout.height {
        return Err("decoded sample count mismatch".into());
    }
    let mut output = Vec::with_capacity(layout.frame_len);
    append_mono_integer(layout, component.precision, &component.samples, &mut output)?;
    Ok(output)
}

/// Packs one mono irreversible component, converting it to native samples.
pub(crate) fn pack_mono_float(layout: &Layout, plane: &[f32], precision: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(layout.frame_len);
    append_mono_float(layout, plane, precision, &mut bytes);
    bytes
}

/// Deferred 5/3 synthesis straight into native mono samples.
///
/// Mirrors the AVX2 mono branch of `pack_ht_frame`: `pixels` is the checked
/// plane area, and a sample outside the declared range aborts the stripes.
pub(crate) fn pack_mono(
    layout: &Layout,
    component: &Component,
    pixels: usize,
    deferred_last_53: bool,
) -> Result<Vec<u8>, String> {
    if component.samples.len() != pixels {
        return Err("decoded sample count mismatch".into());
    }
    if !deferred_last_53 {
        return pack_mono_integer(layout, component);
    }
    let mut output = Vec::with_capacity(layout.frame_len);
    let mut result = Ok(());
    super::ht_rgb8::synthesize_last_53(
        [component.samples.as_slice()],
        layout.width,
        layout.height,
        |[row], count| {
            if result.is_ok() {
                result =
                    append_mono_integer(layout, component.precision, &row[..count], &mut output);
            }
        },
    );
    result.map(|()| output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use radicom::pixel::photometric::PhotometricInterpretation;

    /// Scalar twin of [`append_mono_integer`], written from the documented
    /// contract rather than from the kernel so the comparison is independent.
    fn scalar_append_integer(
        layout: &Layout,
        precision: u8,
        samples: &[i32],
    ) -> Result<Vec<u8>, String> {
        let center = 1 << (layout.bits_stored - 1);
        let shift = if layout.signed {
            0
        } else {
            1 << (precision - 1)
        };
        let low = if layout.signed { -center } else { -shift };
        let high = low + 2 * center - 1;
        let strict = precision != layout.bits_stored;
        let width = usize::from(layout.bits_allocated / 8);
        let mut output = Vec::with_capacity(samples.len() * width);
        for &sample in samples {
            let bounded = sample.clamp(low, high);
            if strict && bounded != sample {
                return Err("codestream samples do not fit the destination Bits Stored".into());
            }
            let native = ((bounded + shift) as u16).to_le_bytes();
            output.extend_from_slice(&native[..width]);
        }
        Ok(output)
    }

    /// Scalar twin of [`append_mono_float`].
    fn scalar_pack_float(layout: &Layout, plane: &[f32], precision: u8) -> Vec<u8> {
        let limit = 1 << (layout.bits_stored - 1);
        let (min, max, shift) = if layout.signed {
            (-limit, limit - 1, 0)
        } else {
            (0, 2 * limit - 1, 1 << (precision - 1))
        };
        let scale = (1u32 << precision) as f32;
        let width = usize::from(layout.bits_allocated / 8);
        let mut output = Vec::with_capacity(plane.len() * width);
        for &value in plane {
            let centered = (value * scale).round_ties_even() as i32;
            let native = (centered.clamp(min - shift, max - shift) + shift) as u16;
            output.extend_from_slice(&native.to_le_bytes()[..width]);
        }
        output
    }

    fn layout(width: usize, allocated: u16, stored: u8, signed: bool) -> Layout {
        Layout {
            width,
            height: 1,
            bits_allocated: allocated,
            bits_stored: stored,
            components: 1,
            planar: 0,
            signed,
            pi: PhotometricInterpretation::Monochrome2,
            frame_len: width * usize::from(allocated / 8),
            ybr422: false,
        }
    }

    /// Small deterministic generator: no crates and identical on every host.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        fn sample(&mut self, low: i32, high: i32) -> i32 {
            let span = (high - low + 1) as u32;
            low + (self.next() % span) as i32
        }
    }

    #[test]
    fn neon_append_mono_integer_matches_scalar_for_every_tail_length() {
        let mut rng = Lcg(0x5eed_1234);
        for length in 0..=70usize {
            for (allocated, stored, precision) in [
                (8, 8, 8),
                (8, 5, 8),
                (16, 12, 16),
                (16, 16, 16),
                (16, 9, 16),
            ] {
                for signed in [false, true] {
                    let layout = layout(length, allocated, stored, signed);
                    let center = 1 << (stored - 1);
                    let low = if signed {
                        -center
                    } else {
                        -(1 << (precision - 1))
                    };
                    let high = low + 2 * center - 1;
                    let mut samples: Vec<i32> =
                        (0..length).map(|_| rng.sample(low - 2, high + 2)).collect();
                    // Straddle the vector/vector and vector/tail boundaries.
                    for index in [0, 15, 16, 31, 32, 63, 64] {
                        if index < samples.len() {
                            samples[index] = if index % 2 == 0 { low - 1 } else { high + 1 };
                        }
                    }
                    let mut actual = Vec::new();
                    let actual = append_mono_integer(&layout, precision, &samples, &mut actual)
                        .map(|()| actual);
                    assert_eq!(
                        actual,
                        scalar_append_integer(&layout, precision, &samples),
                        "length={length}, allocated={allocated}, stored={stored}, \
                         precision={precision}, signed={signed}"
                    );
                }
            }
        }
    }

    #[test]
    fn neon_append_mono_integer_reports_clipped_samples_like_the_scalar_path() {
        let mut rng = Lcg(0xc11f_0001);
        for length in [0, 1, 7, 8, 15, 16, 17, 32, 47, 70] {
            for (allocated, stored, precision) in [(8, 5, 8), (16, 12, 16), (16, 9, 16)] {
                for signed in [false, true] {
                    let layout = layout(length, allocated, stored, signed);
                    let center = 1 << (stored - 1);
                    let low = if signed {
                        -center
                    } else {
                        -(1 << (precision - 1))
                    };
                    let high = low + 2 * center - 1;
                    for outlier in [low - 1, high + 1] {
                        let mut samples: Vec<i32> =
                            (0..length).map(|_| rng.sample(low, high)).collect();
                        if let Some(sample) = samples.last_mut() {
                            *sample = outlier;
                        }
                        let mut actual = Vec::new();
                        let actual = append_mono_integer(&layout, precision, &samples, &mut actual)
                            .map(|()| actual);
                        assert_eq!(
                            actual,
                            scalar_append_integer(&layout, precision, &samples),
                            "length={length}, outlier={outlier}, precision={precision}, \
                             signed={signed}"
                        );
                        if length > 0 {
                            assert!(actual.is_err());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn neon_pack_mono_integer_checks_the_plane_area() {
        let layout = layout(17, 16, 16, false);
        let component = Component::new(0, 0, 0, 17, 1, 0, 16, false).unwrap();
        assert!(pack_mono_integer(&layout, &component).is_err());
        let mut component = component;
        component.samples = (0..17).map(|i| i * 3771 - 30000).collect();
        assert_eq!(
            pack_mono_integer(&layout, &component).unwrap(),
            scalar_append_integer(&layout, 16, &component.samples).unwrap()
        );
    }

    #[test]
    fn neon_mono_float_packing_matches_scalar_for_every_tail_length() {
        let mut rng = Lcg(0xf10a_7002);
        let edge = [
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            -128.5,
            -0.5,
            0.5,
            127.5,
            -128.0,
            127.0,
        ];
        for length in 0..=70usize {
            for (allocated, stored, precision) in [(8, 8, 8), (8, 5, 8), (16, 12, 16), (16, 16, 16)]
            {
                for signed in [false, true] {
                    let layout = layout(length, allocated, stored, signed);
                    let scale = (1u32 << precision) as f32;
                    let plane: Vec<f32> = (0..length)
                        .map(|index| {
                            if index % 5 == 3 {
                                edge[index % edge.len()] / scale
                            } else {
                                // Sweep the clamp boundaries plus interior noise.
                                let noise = (rng.next() % 2048) as f32 - 1024.0;
                                (noise / 64.0).round_ties_even() / scale
                            }
                        })
                        .collect();
                    assert_eq!(
                        pack_mono_float(&layout, &plane, precision),
                        scalar_pack_float(&layout, &plane, precision),
                        "length={length}, allocated={allocated}, stored={stored}, \
                         precision={precision}, signed={signed}"
                    );
                }
            }
        }
    }

    #[test]
    fn neon_rgb8_packing_matches_scalar_for_every_tail_length() {
        let mut rng = Lcg(0x9b1d_0003);
        for length in 0..=70usize {
            for signed in [false, true] {
                for stored in [5u8, 7, 8] {
                    let layout = Layout {
                        width: length,
                        height: 1,
                        bits_allocated: 8,
                        bits_stored: stored,
                        components: 3,
                        planar: 0,
                        signed,
                        pi: PhotometricInterpretation::Rgb,
                        frame_len: length * 3,
                        ybr422: false,
                    };
                    // `Layout::write` receives level-shifted samples, so the
                    // plane space is [-limit, limit - 1] for both signednesses;
                    // only the unsigned output adds the shift back.
                    let limit = 1 << (stored - 1);
                    let low = -limit;
                    let high = limit - 1;
                    let planes: Vec<Vec<i32>> = (0..3)
                        .map(|_| {
                            (0..length)
                                .map(|index| match index % 11 {
                                    3 => i32::MAX,
                                    7 => i32::MIN,
                                    _ => rng.sample(low - 3, high + 3),
                                })
                                .collect()
                        })
                        .collect();
                    let shift = if signed { 0 } else { limit };
                    let expected: Vec<u8> = (0..length)
                        .flat_map(|column| {
                            planes
                                .iter()
                                .map(move |plane| (plane[column].clamp(low, high) + shift) as u8)
                        })
                        .collect();
                    assert_eq!(
                        layout.write(&planes).unwrap(),
                        expected,
                        "length={length}, stored={stored}, signed={signed}"
                    );
                }
            }
        }
    }

    #[test]
    fn neon_normalized_mono16_matches_the_scalar_conversion() {
        let mut rng = Lcg(0x16b1_0004);
        for length in [0, 1, 15, 16, 17, 31, 32, 33, 70] {
            for (stored, signed) in [(16u8, false), (12, false), (16, true), (9, true)] {
                let center = 1i32 << (stored - 1);
                let mask = 2 * center - 1;
                let flip = if signed { center } else { 0 };
                let scale = 1.0 / (2 * center) as f32;
                let convert = |&bytes: &[u8; 2]| {
                    let raw = i32::from(u16::from_le_bytes(bytes));
                    (((raw & mask) ^ flip) - center) as f32 * scale
                };
                let pixels: Vec<[u8; 2]> = (0..length)
                    .map(|_| (rng.next() as u16).to_le_bytes())
                    .collect();
                let actual = normalized_mono16(&pixels, center, mask, flip, scale, convert);
                let expected: Vec<f32> = pixels.iter().map(convert).collect();
                assert_eq!(
                    actual.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    expected.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "length={length}, stored={stored}, signed={signed}"
                );
            }
        }
    }
}
