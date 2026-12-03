//! DICOM pixel-data adapter for the JPEG 2000 codecs.
#![allow(clippy::needless_range_loop)]

use radicom::{
    model::{tag::Tag, vr::Vr},
    pixel::{photometric::PhotometricInterpretation, PixelData, PixelDataRef},
};

use crate::codestream;
use crate::geometry::Component;
use crate::htj2k::codestream as ht_codestream;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[path = "frame/ht_rgb8.rs"]
pub(crate) mod ht_rgb8;

/// NEON ports of the frame packing kernels. AArch64 has Advanced SIMD in its
/// baseline, so these need no `#[target_feature]` and no runtime detection.
#[cfg(target_arch = "aarch64")]
#[path = "frame_neon.rs"]
mod frame_neon;

#[cfg(target_arch = "aarch64")]
#[path = "frame/ht_rgb8_neon.rs"]
pub(crate) mod ht_rgb8;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) bits_allocated: u16,
    pub(crate) bits_stored: u8,
    pub(crate) components: u8,
    pub(crate) planar: u16,
    pub(crate) signed: bool,
    pub(crate) pi: PhotometricInterpretation,
    pub(crate) frame_len: usize,
    pub(crate) ybr422: bool,
}

impl Layout {
    /// Decoded three-component output is always full-range RGB; the codestream
    /// may have used RCT/ICT internally, but the adapter exposes RGB samples.
    ///
    /// 4:2:2 destinations size frames at two bytes per pixel, so the frame
    /// length is recomputed for the three full-resolution components.
    pub(crate) fn rgb_output(&self) -> Result<Self, String> {
        let mut layout = *self;
        if layout.components == 3 {
            layout.pi = PhotometricInterpretation::Rgb;
            layout.ybr422 = false;
            layout.frame_len = layout
                .width
                .checked_mul(layout.height)
                .and_then(|n| n.checked_mul(3))
                .and_then(|n| n.checked_mul((layout.bits_allocated / 8) as usize))
                .ok_or("frame length overflow")?;
        }
        Ok(layout)
    }

    pub(crate) fn source(d: &PixelDataRef<'_>, lossless_syntax: bool) -> Result<Self, String> {
        let layout = Self::values(
            d.width(),
            d.height(),
            d.bits_allocated().map_err(|e| e.to_string())?,
            d.bits_stored(),
            d.samples_per_pixel(),
            d.planar_configuration(),
            d.pixel_representation(),
            d.photometric_interpretation(),
        )?;
        if layout.signed
            && !matches!(
                layout.pi,
                PhotometricInterpretation::Monochrome1 | PhotometricInterpretation::Monochrome2
            )
        {
            return Err("JPEG 2000 color and palette encodings require unsigned pixels".into());
        }
        if layout.pi == PhotometricInterpretation::PaletteColor && !lossless_syntax {
            return Err("PALETTE COLOR requires a lossless-only JPEG 2000 transfer syntax".into());
        }
        Ok(layout)
    }

    pub(crate) fn destination(d: &PixelData<'_>) -> Result<Self, String> {
        Self::values(
            d.width(),
            d.height(),
            d.bits_allocated().map_err(|e| e.to_string())?,
            d.bits_stored(),
            d.samples_per_pixel(),
            d.planar_configuration(),
            d.pixel_representation(),
            d.photometric_interpretation(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn values(
        w: u32,
        h: u32,
        ba: u16,
        bs: u16,
        comp: u16,
        planar: u16,
        rep: u16,
        pi: Option<PhotometricInterpretation>,
    ) -> Result<Self, String> {
        let width = usize::try_from(w).map_err(|_| "width overflow")?;
        let height = usize::try_from(h).map_err(|_| "height overflow")?;
        if width == 0 || height == 0 {
            return Err("dimensions must be non-zero".into());
        }
        if !matches!(ba, 8 | 16) {
            return Err("BitsAllocated must be 8 or 16".into());
        }
        let bits = u8::try_from(bs).map_err(|_| "BitsStored overflow")?;
        if !(1..=16).contains(&bits) || u16::from(bits) > ba {
            return Err("invalid BitsStored".into());
        }
        let components = u8::try_from(comp).map_err(|_| "SamplesPerPixel overflow")?;
        if !(1..=3).contains(&components) || planar > 1 || rep > 1 {
            return Err("unsupported pixel layout".into());
        }
        let pi = pi.ok_or("missing PhotometricInterpretation")?;
        if !is_supported(pi, components) {
            return Err("unsupported PhotometricInterpretation".into());
        }
        let ybr422 = pi == PhotometricInterpretation::YbrFull422;
        if ybr422 && (ba != 8 || width % 2 != 0) {
            return Err("YBR_FULL_422 requires 8-bit samples and an even width".into());
        }
        if ybr422 && planar != 0 {
            return Err("YBR_FULL_422 must be interleaved".into());
        }
        if rep == 1
            && matches!(
                pi,
                PhotometricInterpretation::YbrFull | PhotometricInterpretation::YbrFull422
            )
        {
            return Err("signed YBR samples are unsupported".into());
        }
        if components == 1 && planar != 0 {
            return Err("monochrome cannot be planar".into());
        }
        let frame_len = if ybr422 {
            width
                .checked_mul(height)
                .and_then(|n| n.checked_mul(2))
                .ok_or("frame length overflow")?
        } else {
            width
                .checked_mul(height)
                .and_then(|n| n.checked_mul(components as usize))
                .and_then(|n| n.checked_mul((ba / 8) as usize))
                .ok_or("frame length overflow")?
        };
        Ok(Self {
            width,
            height,
            bits_allocated: ba,
            bits_stored: bits,
            components,
            planar,
            signed: rep == 1,
            pi,
            frame_len,
            ybr422,
        })
    }

    fn sample(&self, bytes: &[u8], index: usize) -> i32 {
        let offset = index * (self.bits_allocated / 8) as usize;
        let raw = if self.bits_allocated == 8 {
            u32::from(bytes[offset])
        } else {
            u32::from(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]))
        };
        let mask = if self.bits_stored == 16 {
            0xFFFF
        } else {
            (1u32 << self.bits_stored) - 1
        };
        let value = raw & mask;
        if self.signed {
            let sign = 1u32 << (self.bits_stored - 1);
            ((value ^ sign) as i32) - sign as i32
        } else {
            value as i32
        }
    }

    /// Reads a native frame into component planes, level shifted for unsigned
    /// samples and converted to RGB when the source is YBR.
    pub(crate) fn read(&self, bytes: &[u8]) -> Result<Vec<Vec<i32>>, String> {
        let bytes = bytes
            .get(..self.frame_len)
            .ok_or("native frame is truncated")?;
        if self.pi == PhotometricInterpretation::Rgb
            && self.components == 3
            && self.planar == 0
            && !self.signed
            && self.bits_allocated == 8
            && self.bits_stored == 8
        {
            let pixels = bytes.as_chunks::<3>().0;
            return Ok((0..3)
                .map(|channel| {
                    crate::scratch::collect(pixels.iter().map(|p| i32::from(p[channel]) - 128))
                })
                .collect());
        }
        if self.components == 1 {
            let center = 1i32 << (self.bits_stored - 1);
            let mask = 2 * center - 1;
            let flip = if self.signed { center } else { 0 };
            let sample = |raw: i32| ((raw & mask) ^ flip) - center;
            let plane = if self.bits_allocated == 8 {
                crate::scratch::collect(bytes.iter().map(|&v| sample(i32::from(v))))
            } else {
                crate::scratch::collect(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&v| sample(i32::from(u16::from_le_bytes(v)))),
                )
            };
            return Ok(vec![plane]);
        }
        let pixels = self.width * self.height;
        let mut planes: Vec<Vec<i32>> = (0..self.components)
            .map(|_| crate::scratch::zeroed(pixels))
            .collect();
        if self.ybr422 {
            for pair in 0..pixels / 2 {
                let base = pair * 4;
                let y0 = i32::from(bytes[base]);
                let y1 = i32::from(bytes[base + 1]);
                let cb = i32::from(bytes[base + 2]);
                let cr = i32::from(bytes[base + 3]);
                let (r0, g0, b0) = ybr_to_rgb(y0, cb, cr, self.bits_stored);
                let (r1, g1, b1) = ybr_to_rgb(y1, cb, cr, self.bits_stored);
                planes[0][pair * 2] = r0;
                planes[1][pair * 2] = g0;
                planes[2][pair * 2] = b0;
                planes[0][pair * 2 + 1] = r1;
                planes[1][pair * 2 + 1] = g1;
                planes[2][pair * 2 + 1] = b1;
            }
        } else {
            for (component, plane) in planes.iter_mut().enumerate() {
                for pixel in 0..pixels {
                    let index = if self.planar == 1 {
                        component * pixels + pixel
                    } else {
                        pixel * self.components as usize + component
                    };
                    plane[pixel] = self.sample(bytes, index);
                }
            }
            if self.pi == PhotometricInterpretation::YbrFull {
                for pixel in 0..pixels {
                    let (r, g, b) = ybr_to_rgb(
                        planes[0][pixel],
                        planes[1][pixel],
                        planes[2][pixel],
                        self.bits_stored,
                    );
                    planes[0][pixel] = r;
                    planes[1][pixel] = g;
                    planes[2][pixel] = b;
                }
            }
        }
        if !self.signed {
            let shift = 1i32 << (self.bits_stored - 1);
            for plane in &mut planes {
                for value in plane.iter_mut() {
                    *value -= shift;
                }
            }
        }
        Ok(planes)
    }

    /// Packs decoded component planes (level shifted) into a native frame.
    pub(crate) fn write(&self, planes: &[Vec<i32>]) -> Result<Vec<u8>, String> {
        if planes.len() != self.components as usize {
            return Err("decoded component count mismatch".into());
        }
        let pixels = self.width * self.height;
        if planes.iter().any(|plane| plane.len() != pixels) {
            return Err("decoded sample count mismatch".into());
        }
        let maxval = if self.bits_stored == 16 {
            i32::from(u16::MAX)
        } else {
            (1i32 << self.bits_stored) - 1
        };
        let shift = if self.signed {
            0
        } else {
            1i32 << (self.bits_stored - 1)
        };
        let min = if self.signed {
            -(1i32 << (self.bits_stored - 1))
        } else {
            0
        };
        let max = if self.signed {
            (1i32 << (self.bits_stored - 1)) - 1
        } else {
            maxval
        };
        let mut bytes = vec![0u8; self.frame_len];
        if self.ybr422 {
            if planes.len() != 3 {
                return Err("YBR_FULL_422 requires three components".into());
            }
            for pair in 0..pixels / 2 {
                let base = pair * 4;
                let r0 = (planes[0][pair * 2] + shift).clamp(0, maxval);
                let g0 = (planes[1][pair * 2] + shift).clamp(0, maxval);
                let b0 = (planes[2][pair * 2] + shift).clamp(0, maxval);
                let r1 = (planes[0][pair * 2 + 1] + shift).clamp(0, maxval);
                let g1 = (planes[1][pair * 2 + 1] + shift).clamp(0, maxval);
                let b1 = (planes[2][pair * 2 + 1] + shift).clamp(0, maxval);
                let (y0, cb0, cr0) = rgb_to_ybr(r0, g0, b0, self.bits_stored);
                let (y1, cb1, cr1) = rgb_to_ybr(r1, g1, b1, self.bits_stored);
                bytes[base] = y0 as u8;
                bytes[base + 1] = y1 as u8;
                bytes[base + 2] = ((cb0 + cb1) / 2) as u8;
                bytes[base + 3] = ((cr0 + cr1) / 2) as u8;
            }
            return Ok(bytes);
        }
        let lower = min - shift;
        let upper = max - shift;
        let native_sample = |sample: i32| (sample.clamp(lower, upper) + shift) as u16;
        if self.planar != 1 {
            if let [red, green, blue] = planes {
                if self.bits_allocated == 8 {
                    let prefix = 0;
                    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                    let prefix = if pixels >= 16 && std::arch::is_x86_feature_detected!("sse4.1") {
                        // SAFETY: SSE4.1 is available and each chunk has 16 samples per plane.
                        unsafe {
                            pack_rgb8_sse41(red, green, blue, &mut bytes, shift, lower, upper)
                        };
                        pixels / 16 * 16
                    } else {
                        prefix
                    };
                    #[cfg(target_arch = "aarch64")]
                    let prefix = if pixels >= 16 {
                        frame_neon::pack_rgb8(red, green, blue, &mut bytes, shift, lower, upper);
                        pixels / 16 * 16
                    } else {
                        prefix
                    };
                    for (output, ((&r, &g), &b)) in
                        bytes[prefix * 3..].as_chunks_mut::<3>().0.iter_mut().zip(
                            red[prefix..]
                                .iter()
                                .zip(&green[prefix..])
                                .zip(&blue[prefix..]),
                        )
                    {
                        *output = [
                            native_sample(r) as u8,
                            native_sample(g) as u8,
                            native_sample(b) as u8,
                        ];
                    }
                } else {
                    for (output, ((&r, &g), &b)) in bytes
                        .as_chunks_mut::<6>()
                        .0
                        .iter_mut()
                        .zip(red.iter().zip(green).zip(blue))
                    {
                        let [r0, r1] = native_sample(r).to_le_bytes();
                        let [g0, g1] = native_sample(g).to_le_bytes();
                        let [b0, b1] = native_sample(b).to_le_bytes();
                        *output = [r0, r1, g0, g1, b0, b1];
                    }
                }
                return Ok(bytes);
            }
        }
        if self.bits_allocated == 8 {
            for (output, plane) in bytes.chunks_exact_mut(pixels).zip(planes) {
                for (output, &sample) in output.iter_mut().zip(plane) {
                    *output = native_sample(sample) as u8;
                }
            }
        } else {
            for (output, plane) in bytes.chunks_exact_mut(2 * pixels).zip(planes) {
                for (output, &sample) in output.as_chunks_mut::<2>().0.iter_mut().zip(plane) {
                    *output = native_sample(sample).to_le_bytes();
                }
            }
        }
        Ok(bytes)
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse4.1")]
unsafe fn pack_rgb8_sse41(
    red: &[i32],
    green: &[i32],
    blue: &[i32],
    output: &mut [u8],
    shift: i32,
    lower: i32,
    upper: i32,
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    const MASKS: [[[u8; 16]; 3]; 3] = {
        let mut masks = [[[0x80; 16]; 3]; 3];
        let mut i = 0;
        while i < 48 {
            masks[i / 16][i % 3][i % 16] = (i / 3) as u8;
            i += 1;
        }
        masks
    };
    let cap = _mm_set1_epi32(upper);
    let floor = _mm_set1_epi32(lower);
    let offset = _mm_set1_epi32(shift);
    let byte_mask = _mm_set1_epi32(0xff);
    // SAFETY: All reads and writes stay inside the current full chunk, and use unaligned operations.
    unsafe {
        let masks = MASKS.map(|group| group.map(|mask| _mm_loadu_si128(mask.as_ptr().cast())));
        for (chunk, dest) in output.as_chunks_mut::<48>().0.iter_mut().enumerate() {
            let lanes = [red, green, blue].map(|plane| {
                let ptr = plane.as_ptr().add(chunk * 16);
                let words = [0, 4, 8, 12].map(|index| {
                    let values = _mm_loadu_si128(ptr.add(index).cast());
                    let samples = _mm_min_epi32(_mm_max_epi32(values, floor), cap);
                    _mm_and_si128(_mm_add_epi32(samples, offset), byte_mask)
                });
                _mm_packus_epi16(
                    _mm_packus_epi32(words[0], words[1]),
                    _mm_packus_epi32(words[2], words[3]),
                )
            });
            for (dest, [r, g, b]) in dest.as_chunks_mut::<16>().0.iter_mut().zip(masks) {
                let rg = _mm_or_si128(_mm_shuffle_epi8(lanes[0], r), _mm_shuffle_epi8(lanes[1], g));
                _mm_storeu_si128(
                    dest.as_mut_ptr().cast(),
                    _mm_or_si128(rg, _mm_shuffle_epi8(lanes[2], b)),
                );
            }
        }
    }
}

fn is_supported(pi: PhotometricInterpretation, components: u8) -> bool {
    match components {
        1 => matches!(
            pi,
            PhotometricInterpretation::Monochrome1
                | PhotometricInterpretation::Monochrome2
                | PhotometricInterpretation::PaletteColor
        ),
        3 => matches!(
            pi,
            PhotometricInterpretation::Rgb
                | PhotometricInterpretation::YbrFull
                | PhotometricInterpretation::YbrFull422
                | PhotometricInterpretation::YbrRct
                | PhotometricInterpretation::YbrIct
        ),
        _ => false,
    }
}

fn ybr_to_rgb(y: i32, cb: i32, cr: i32, bits: u8) -> (i32, i32, i32) {
    let max = (1i32 << bits) - 1;
    let center = 1i32 << (bits - 1);
    let y = f64::from(y);
    let cb = f64::from(cb - center);
    let cr = f64::from(cr - center);
    let clamp = |value: f64| value.round().clamp(0.0, f64::from(max)) as i32;
    (
        clamp(y + 1.4020 * cr),
        clamp(y - 0.3441 * cb - 0.7141 * cr),
        clamp(y + 1.7720 * cb),
    )
}

fn rgb_to_ybr(r: i32, g: i32, b: i32, bits: u8) -> (i32, i32, i32) {
    let max = f64::from((1i32 << bits) - 1);
    let center = f64::from(1i32 << (bits - 1));
    let r = f64::from(r);
    let g = f64::from(g);
    let b = f64::from(b);
    let clamp = |value: f64| value.round().clamp(0.0, max) as i32;
    (
        clamp(0.2990 * r + 0.5870 * g + 0.1140 * b),
        clamp(-0.1687 * r - 0.3313 * g + 0.5000 * b + center),
        clamp(0.5000 * r - 0.4187 * g - 0.0813 * b + center),
    )
}

pub(crate) fn encode(
    layout: &Layout,
    raw: &[u8],
    reversible: bool,
    mct: bool,
    rates: &[f64],
) -> Result<Vec<u8>, String> {
    if matches!(
        layout.pi,
        PhotometricInterpretation::YbrRct | PhotometricInterpretation::YbrIct
    ) {
        return Err("native source cannot use YBR_RCT or YBR_ICT".into());
    }
    let planes = layout.read(raw)?;
    let mut components = codestream::build_components(
        planes,
        layout.width as i32,
        layout.height as i32,
        layout.bits_stored,
        layout.signed,
        codestream::DEFAULT_LEVELS,
    )?;
    codestream::encode_with_precincts(&mut components, reversible, None, mct, rates)
}

pub(crate) fn encode_ht(
    layout: &Layout,
    raw: &[u8],
    options: &ht_codestream::EncodeOptions,
) -> Result<Vec<u8>, String> {
    if matches!(
        layout.pi,
        PhotometricInterpretation::YbrRct | PhotometricInterpretation::YbrIct
    ) {
        return Err("native source cannot use YBR_RCT or YBR_ICT".into());
    }
    // The fused RGB8 encoder wraps the `rgb8` transform kernels, which have an
    // AVX2 and a NEON backend, so this fast path is available on both.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    if options.mct
        && layout.pi == PhotometricInterpretation::Rgb
        && layout.components == 3
        && layout.planar == 0
        && !layout.signed
        && layout.bits_allocated == 8
        && layout.bits_stored == 8
        && crate::wavelet::simd_available()
    {
        let bytes = raw
            .get(..layout.frame_len)
            .ok_or("native frame is truncated")?;
        // SAFETY: `simd_available()` was checked in the condition above.
        return unsafe { ht_codestream::encode_rgb8(bytes, layout.width, layout.height, options) };
    }
    if layout.components == 1 && layout.bits_allocated == 16 && !options.reversible {
        let bytes = raw
            .get(..layout.frame_len)
            .ok_or("native frame is truncated")?;
        let area =
            crate::geometry::checked_area(layout.width as u64, layout.height as u64)? as usize;
        let pixels = bytes.as_chunks::<2>().0;
        if pixels.len() != area {
            return Err("component sample count does not match the image size".into());
        }
        let center = 1i32 << (layout.bits_stored - 1);
        let mask = 2 * center - 1;
        let flip = if layout.signed { center } else { 0 };
        let scale = 1.0 / (2 * center) as f32;
        let convert = |&bytes: &[u8; 2]| {
            let raw = i32::from(u16::from_le_bytes(bytes));
            (((raw & mask) ^ flip) - center) as f32 * scale
        };
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        let plane = if crate::wavelet::simd_available() {
            // SAFETY: AVX2 availability was checked above.
            unsafe { normalized_mono16(pixels, center, mask, flip, scale, convert) }
        } else {
            pixels.iter().map(convert).collect()
        };
        #[cfg(target_arch = "aarch64")]
        let plane = if crate::wavelet::simd_available() {
            frame_neon::normalized_mono16(pixels, center, mask, flip, scale, convert)
        } else {
            pixels.iter().map(convert).collect()
        };
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        let plane = pixels.iter().map(convert).collect();
        let component = Component::with_coefficients(
            0,
            0,
            0,
            layout.width as i32,
            layout.height as i32,
            options.levels,
            layout.bits_stored,
            layout.signed,
            Vec::new(),
        );
        return ht_codestream::encode_irreversible_mono(component, options, plane);
    }
    let precision = layout.bits_stored;
    let planes = layout.read(raw)?;
    let mut components = codestream::build_components(
        planes,
        layout.width as i32,
        layout.height as i32,
        precision,
        layout.signed,
        options.levels,
    )?;
    ht_codestream::encode(&mut components, options)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn normalized_mono16(
    pixels: &[[u8; 2]],
    center: i32,
    mask: i32,
    flip: i32,
    scale: f32,
    convert: impl Fn(&[u8; 2]) -> f32,
) -> Vec<f32> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    let mut out = crate::scratch::with_capacity::<f32>(pixels.len());
    let (blocks, tail) = pixels.as_chunks::<16>();
    let output = out.spare_capacity_mut().as_chunks_mut::<16>().0;
    let center = _mm256_set1_epi32(center);
    let mask = _mm256_set1_epi32(mask);
    let flip = _mm256_set1_epi32(flip);
    let scale = _mm256_set1_ps(scale);
    for (block, output) in blocks.iter().zip(output) {
        // SAFETY: The input and output blocks each hold sixteen pixels.
        let input = unsafe { _mm256_loadu_si256(block.as_ptr().cast()) };
        let low = _mm256_castsi256_si128(input);
        let high = _mm256_extracti128_si256::<1>(input);
        for (offset, input) in [(0, low), (8, high)] {
            let values = _mm256_cvtepu16_epi32(input);
            let centered = _mm256_sub_epi32(
                _mm256_xor_si256(_mm256_and_si256(values, mask), flip),
                center,
            );
            let floats = _mm256_mul_ps(_mm256_cvtepi32_ps(centered), scale);
            // SAFETY: The offsets select the two halves of the output block.
            unsafe { _mm256_storeu_ps(output.as_mut_ptr().add(offset).cast(), floats) };
        }
    }
    // SAFETY: Each complete block was initialized above.
    unsafe { out.set_len(blocks.len() * 16) };
    out.extend(tail.iter().map(convert));
    out
}

/// Re-centres samples when a codestream carries a wider precision than the
/// destination's `BitsStored`. fo-dicom's OpenJPH encoder writes `BitsAllocated`
/// into SIZ, so a 12-bit dataset arrives in a 16-bit codestream. Lossless
/// codestreams refuse values that do not fit the stored precision; lossy
/// reconstruction overshoot is clamped instead, because ringing is expected.
fn align_precision(components: &mut [Component], layout: &Layout) -> Result<(), String> {
    let lossy = components
        .iter()
        .any(|component| component.irreversible.is_some());
    let limit = 1i32 << (i32::from(layout.bits_stored) - 1);
    let clamp = |value: i32| value.clamp(-limit, limit - 1);
    // Each component may carry its own precision (SIZ stores per-component
    // precision), so realign every plane against its own precision instead of
    // assuming the first component's value applies to all.
    for component in components.iter_mut() {
        let precision = component.precision;
        if precision == layout.bits_stored {
            continue;
        }
        if layout.signed {
            // Signed codestream samples are not level shifted, so a wider
            // codestream precision is only a container width: no re-centring
            // needed, just a range check.
            for sample in &mut component.samples {
                if *sample < -limit || *sample >= limit {
                    if lossy {
                        *sample = clamp(*sample);
                    } else {
                        return Err(
                            "codestream samples do not fit the destination Bits Stored".into()
                        );
                    }
                }
            }
        } else {
            let shift = (1i32 << (i32::from(precision) - 1)) - limit;
            for sample in &mut component.samples {
                let value = *sample + shift;
                if value < -limit || value >= limit {
                    if lossy {
                        *sample = clamp(value);
                        continue;
                    }
                    return Err("codestream samples do not fit the destination Bits Stored".into());
                }
                *sample = value;
            }
        }
    }
    Ok(())
}

/// Validates that the decoded component set matches the destination layout.
/// Every component (not just the first) must agree, because SIZ carries
/// per-component precision/signedness and a mismatch would otherwise decode
/// into corrupted or clamped samples.
pub(crate) fn validate_components(components: &[Component], layout: &Layout) -> Result<(), String> {
    if components.len() != layout.components as usize {
        return Err("codestream component count does not match destination".into());
    }
    for component in components {
        if component.width as usize != layout.width
            || component.height as usize != layout.height
            || component.precision < layout.bits_stored
            || u16::from(component.precision) > layout.bits_allocated
            || component.signed != layout.signed
        {
            return Err("codestream layout does not match destination".into());
        }
    }
    Ok(())
}

#[cfg(test)]
fn decode_ht(
    layout: &Layout,
    data: &[u8],
    expected_progression: Option<u8>,
    source_ybr_full: bool,
) -> Result<Vec<u8>, String> {
    let frame = decode_ht_buffer(layout, data, expected_progression, source_ybr_full)?;
    frame
        .data()
        .map(|data| data.into_owned())
        .map_err(|e| e.to_string())
}

pub(crate) fn decode_ht_buffer(
    layout: &Layout,
    data: &[u8],
    expected_progression: Option<u8>,
    source_ybr_full: bool,
) -> Result<radicom::model::buffer::SharedBuffer, String> {
    use radicom::model::buffer::{CompositeBuffer, MemoryBuffer, SharedBuffer};
    use std::sync::Arc;
    let pixels = layout.width * layout.height;
    let packed_rgb8 = matches!(layout.pi, PhotometricInterpretation::Rgb)
        && layout.bits_allocated == 8
        && layout.bits_stored == 8
        && layout.components == 3
        && !layout.signed
        && layout.planar == 0
        && !layout.ybr422
        && pixels >= 8
        && pixels.checked_mul(3) == Some(layout.frame_len)
        && crate::wavelet::simd_available();
    let packed_mono = layout.components == 1 && crate::wavelet::simd_available();
    let mut parts = Vec::new();
    let planes = ht_codestream::decode_planes(
        data,
        expected_progression,
        (packed_rgb8 || packed_mono) && !source_ybr_full,
        ((packed_mono || packed_rgb8) && !source_ybr_full).then_some((layout, &mut parts)),
    )?;
    let convert_ybr = source_ybr_full && !planes.mct;
    validate_components(&planes.components, layout)?;
    let buffer = |bytes: Vec<u8>| -> SharedBuffer { Arc::new(MemoryBuffer::from(bytes)) };
    match parts.len() {
        0 => Ok(buffer(pack_ht_frame(
            layout,
            planes,
            convert_ybr,
            packed_rgb8,
        )?)),
        1 => Ok(buffer(parts.pop().unwrap())),
        _ => Ok(Arc::new(CompositeBuffer::new(
            parts.into_iter().map(buffer).collect(),
        ))),
    }
}

fn pack_ht_frame(
    layout: &Layout,
    planes: ht_codestream::ReconstructedPlanes,
    convert_ybr: bool,
    packed_rgb8: bool,
) -> Result<Vec<u8>, String> {
    let pixels = layout.width * layout.height;
    if !convert_ybr && !planes.mct {
        if let [component] = planes.components.as_slice() {
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if component.irreversible.is_none() && crate::wavelet::simd_available() {
                if planes.deferred_last_53 {
                    if component.samples.len() != pixels {
                        return Err("decoded sample count mismatch".into());
                    }
                    let mut output = Vec::with_capacity(layout.frame_len);
                    let mut result = Ok(());
                    // SAFETY: AVX2 and the complete component plane were checked.
                    unsafe {
                        ht_rgb8::synthesize_last_53(
                            [component.samples.as_slice()],
                            layout.width,
                            layout.height,
                            |[row], count| {
                                if result.is_ok() {
                                    result = append_mono_integer(
                                        layout,
                                        component.precision,
                                        &row[..count],
                                        &mut output,
                                    );
                                }
                            },
                        );
                    }
                    return result.map(|()| output);
                }
                // SAFETY: AVX2 is available and the component matches the validated layout.
                return unsafe { pack_mono_integer(layout, component) };
            }
            #[cfg(target_arch = "aarch64")]
            if component.irreversible.is_none() && crate::wavelet::simd_available() {
                return frame_neon::pack_mono(layout, component, pixels, planes.deferred_last_53);
            }
            if let Some(coefficients) = component.irreversible.as_deref() {
                let pixels = layout.width * layout.height;
                if coefficients.len() != pixels {
                    return Err("decoded sample count mismatch".into());
                }
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if crate::wavelet::simd_available() {
                    // SAFETY: AVX2 was detected, and layout and plane geometry agree.
                    return Ok(unsafe {
                        pack_mono_float_avx2(layout, coefficients, component.precision)
                    });
                }
                #[cfg(target_arch = "aarch64")]
                if crate::wavelet::simd_available() {
                    return Ok(frame_neon::pack_mono_float(
                        layout,
                        coefficients,
                        component.precision,
                    ));
                }
            }
        }
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if packed_rgb8 && !convert_ybr {
        // SAFETY: AVX2 was detected. Component geometry and precision match the layout.
        return unsafe { ht_rgb8::pack(&planes, layout.width, layout.height) };
    }
    #[cfg(target_arch = "aarch64")]
    if packed_rgb8 && !convert_ybr {
        return ht_rgb8::pack(&planes, layout.width, layout.height);
    }
    pack_validated(layout, planes.into_samples(), convert_ybr)
}

/// Convert the unshifted OpenJPH reconstruction directly to native samples.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn pack_mono_float_avx2(layout: &Layout, plane: &[f32], precision: u8) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(layout.frame_len);
    unsafe { append_mono_float(layout, plane, precision, &mut bytes) };
    bytes
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn append_mono_float(
    layout: &Layout,
    plane: &[f32],
    precision: u8,
    bytes: &mut Vec<u8>,
) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    let limit = 1 << (layout.bits_stored - 1);
    let (min, max, shift) = if layout.signed {
        (-limit, limit - 1, 0)
    } else {
        (0, 2 * limit - 1, 1 << (precision - 1))
    };
    let scale = (1u32 << precision) as f32;
    let vector = |group: &[f32; 8]| {
        // SAFETY: The input contains eight initialized coefficients.
        let input = unsafe { _mm256_loadu_ps(group.as_ptr()) };
        let scaled = _mm256_mul_ps(input, _mm256_set1_ps(scale));
        let clean = _mm256_and_ps(scaled, _mm256_cmp_ps::<_CMP_ORD_Q>(scaled, scaled));
        let bounded = _mm256_min_ps(
            _mm256_max_ps(clean, _mm256_set1_ps((min - shift) as f32)),
            _mm256_set1_ps((max - shift) as f32),
        );
        let rounded = _mm256_round_ps::<{ _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC }>(bounded);
        let samples = _mm256_add_epi32(_mm256_cvttps_epi32(rounded), _mm256_set1_epi32(shift));
        let lo = _mm256_castsi256_si128(samples);
        let hi = _mm256_extracti128_si256::<1>(samples);
        if layout.signed {
            _mm_packs_epi32(lo, hi)
        } else {
            _mm_packus_epi32(lo, hi)
        }
    };
    let (groups, tail) = plane.as_chunks::<8>();
    if layout.bits_allocated == 8 {
        for group in groups {
            let words = vector(group);
            let packed = if layout.signed {
                _mm_packs_epi16(words, words)
            } else {
                _mm_packus_epi16(words, words)
            };
            // SAFETY: All lanes are initialized. The low eight hold the samples.
            let lanes = unsafe { std::mem::transmute::<__m128i, [u8; 16]>(packed) };
            bytes.extend_from_slice(&lanes[..8]);
        }
    } else {
        for group in groups {
            let words = vector(group);
            // SAFETY: Each lane consists of two native little-endian bytes on x86.
            bytes.extend_from_slice(&unsafe { std::mem::transmute::<__m128i, [u8; 16]>(words) });
        }
    }
    for value in tail {
        let centered = (value * scale).round_ties_even() as i32;
        let native = (centered.clamp(min - shift, max - shift) + shift) as u16;
        if layout.bits_allocated == 8 {
            bytes.push(native as u8);
        } else {
            bytes.extend_from_slice(&native.to_le_bytes());
        }
    }
}

pub(crate) fn decode(
    layout: &Layout,
    data: &[u8],
    source_ybr_full: bool,
) -> Result<Vec<u8>, String> {
    let (components, mct) = codestream::decode_with_mct(data)?;
    pack_decoded(layout, components, source_ybr_full && !mct)
}

fn pack_decoded(
    layout: &Layout,
    components: Vec<Component>,
    convert_ybr: bool,
) -> Result<Vec<u8>, String> {
    validate_components(&components, layout)?;
    pack_validated(layout, components, convert_ybr)
}

fn pack_validated(
    layout: &Layout,
    mut components: Vec<Component>,
    convert_ybr: bool,
) -> Result<Vec<u8>, String> {
    align_precision(&mut components, layout)?;
    let mut planes: Vec<Vec<i32>> = components
        .iter_mut()
        .map(|component| std::mem::take(&mut component.samples))
        .collect();
    if convert_ybr {
        let [y, cb, cr] = planes.as_mut_slice() else {
            return Err("YBR_FULL requires three components".into());
        };
        let center = 1 << (layout.bits_stored - 1);
        let unshift = |value: i32| value.clamp(-center, center - 1) + center;
        for ((y, cb), cr) in y.iter_mut().zip(cb).zip(cr) {
            let (r, g, b) = ybr_to_rgb(unshift(*y), unshift(*cb), unshift(*cr), layout.bits_stored);
            (*y, *cb, *cr) = (r - center, g - center, b - center);
        }
    }
    let bytes = layout.write(&planes);
    planes.into_iter().for_each(crate::scratch::recycle);
    bytes
}

/// Sets the encoded dataset's colour metadata. `mct_label` is the photometric
/// interpretation an applied multiple component transform requires
/// (`YBR_RCT`/`YBR_ICT`); without one the codec writes RGB when the caller
/// asked for it or when the source was converted from YBR to RGB.
pub(crate) fn update_color_metadata(
    dst: &mut PixelData<'_>,
    layout: &Layout,
    mct_label: Option<&str>,
    update_photometric: bool,
) {
    if layout.components != 3 {
        return;
    }
    let converted_from_ybr = matches!(
        layout.pi,
        PhotometricInterpretation::YbrFull | PhotometricInterpretation::YbrFull422
    );
    if let Some(label) = mct_label {
        dst.dataset_mut()
            .insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, label);
    } else if update_photometric || converted_from_ybr {
        dst.dataset_mut()
            .insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, "RGB");
    }
    dst.dataset_mut()
        .insert_value(Tag::PLANAR_CONFIGURATION, 0u16);
}

pub(crate) fn update_decoded_color_metadata(dst: &mut PixelData<'_>, layout: &Layout) {
    if layout.components == 3 {
        let photometric = if layout.ybr422 { "YBR_FULL_422" } else { "RGB" };
        dst.dataset_mut()
            .insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, photometric);
        dst.dataset_mut()
            .insert_value(Tag::PLANAR_CONFIGURATION, layout.planar);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn pack_mono_integer(layout: &Layout, component: &Component) -> Result<Vec<u8>, String> {
    if component.samples.len() != layout.width * layout.height {
        return Err("decoded sample count mismatch".into());
    }
    let mut output = Vec::with_capacity(layout.frame_len);
    unsafe { append_mono_integer(layout, component.precision, &component.samples, &mut output)? };
    Ok(output)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub(crate) unsafe fn append_mono_integer(
    layout: &Layout,
    precision: u8,
    samples: &[i32],
    output: &mut Vec<u8>,
) -> Result<(), String> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    if layout.bits_allocated == 8 && layout.bits_stored == 8 && precision == 8 {
        unsafe { append_mono_bytes(samples, layout.signed, output) };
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
    let mut invalid = _mm256_setzero_si256();
    let (groups, tail) = samples.as_chunks::<16>();
    let bytes = usize::from(layout.bits_allocated / 8);
    let start = output.len();
    output.reserve(samples.len() * bytes);
    let lower = _mm256_set1_epi32(low);
    let upper = _mm256_set1_epi32(high);
    let shift_vec = _mm256_set1_epi32(shift);
    for (i, group) in groups.iter().enumerate() {
        // Each group contains two complete AVX2 loads.
        let a = unsafe { _mm256_loadu_si256(group.as_ptr().cast()) };
        let b = unsafe { _mm256_loadu_si256(group.as_ptr().add(8).cast()) };
        let bounded_a = _mm256_max_epi32(lower, _mm256_min_epi32(upper, a));
        let bounded_b = _mm256_max_epi32(lower, _mm256_min_epi32(upper, b));
        if strict {
            invalid = _mm256_or_si256(
                invalid,
                _mm256_or_si256(
                    _mm256_xor_si256(a, bounded_a),
                    _mm256_xor_si256(b, bounded_b),
                ),
            );
        }
        let a = _mm256_add_epi32(bounded_a, shift_vec);
        let b = _mm256_add_epi32(bounded_b, shift_vec);
        let lanes = if layout.signed {
            _mm256_packs_epi32(a, b)
        } else {
            _mm256_packus_epi32(a, b)
        };
        let words = _mm256_permute4x64_epi64::<0xd8>(lanes);
        // Each group initializes 16 or 32 bytes inside the output allocation.
        let dest = unsafe { output.as_mut_ptr().add(start + i * 16 * bytes) };
        if bytes == 1 {
            let a = _mm256_castsi256_si128(words);
            let b = _mm256_extracti128_si256::<1>(words);
            let packed = if layout.signed {
                _mm_packs_epi16(a, b)
            } else {
                _mm_packus_epi16(a, b)
            };
            unsafe { _mm_storeu_si128(dest.cast(), packed) };
        } else {
            unsafe { _mm256_storeu_si256(dest.cast(), words) };
        }
    }
    if _mm256_testz_si256(invalid, invalid) == 0 {
        return Err("codestream samples do not fit the destination Bits Stored".into());
    }
    // All complete groups were initialized by the vector stores.
    unsafe { output.set_len(start + groups.len() * 16 * bytes) };
    for &sample in tail {
        let bounded = sample.clamp(low, high);
        if strict && bounded != sample {
            return Err("codestream samples do not fit the destination Bits Stored".into());
        }
        let native = ((bounded + shift) as u16).to_le_bytes();
        output.extend_from_slice(&native[..bytes]);
    }
    Ok(())
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn append_mono_bytes(samples: &[i32], signed: bool, output: &mut Vec<u8>) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    // Signed saturation clamps centered samples to [-128, 127]. For unsigned
    // pixels, flipping the sign bit then adds the level shift.
    let sign = if signed { 0 } else { i8::MIN };
    let shift = _mm256_set1_epi8(sign);
    let order = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    let (groups, tail) = samples.as_chunks::<32>();
    let start = output.len();
    output.reserve(samples.len());
    for (i, group) in groups.iter().enumerate() {
        // SAFETY: A group supplies four complete loads and initializes 32 output bytes.
        unsafe {
            let input = group.as_ptr();
            let a = _mm256_packs_epi32(
                _mm256_loadu_si256(input.cast()),
                _mm256_loadu_si256(input.add(8).cast()),
            );
            let b = _mm256_packs_epi32(
                _mm256_loadu_si256(input.add(16).cast()),
                _mm256_loadu_si256(input.add(24).cast()),
            );
            let bytes = _mm256_packs_epi16(a, b);
            let ordered = _mm256_permutevar8x32_epi32(bytes, order);
            _mm256_storeu_si256(
                output.as_mut_ptr().add(start + i * 32).cast(),
                _mm256_xor_si256(ordered, shift),
            );
        }
    }
    // SAFETY: The vector stores initialized every byte in this prefix.
    unsafe { output.set_len(start + groups.len() * 32) };
    output.extend(
        tail.iter()
            .map(|&v| (v.clamp(-128, 127) as i8 ^ sign) as u8),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dispatch the integer mono packer to the vector backend of this target,
    /// so the shared loops below exercise the NEON path on AArch64 and the
    /// AVX2 path on x86.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn simd_pack_mono_integer(layout: &Layout, component: &Component) -> Result<Vec<u8>, String> {
        // SAFETY: Every caller checks `simd_available()` first.
        unsafe { pack_mono_integer(layout, component) }
    }

    #[cfg(target_arch = "aarch64")]
    fn simd_pack_mono_integer(layout: &Layout, component: &Component) -> Result<Vec<u8>, String> {
        frame_neon::pack_mono_integer(layout, component)
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn simd_pack_mono_float(layout: &Layout, plane: &[f32], precision: u8) -> Vec<u8> {
        // SAFETY: Every caller checks `simd_available()` first.
        unsafe { pack_mono_float_avx2(layout, plane, precision) }
    }

    #[cfg(target_arch = "aarch64")]
    fn simd_pack_mono_float(layout: &Layout, plane: &[f32], precision: u8) -> Vec<u8> {
        frame_neon::pack_mono_float(layout, plane, precision)
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn simd_pack_rgb8(
        planes: &ht_codestream::ReconstructedPlanes,
        width: usize,
        height: usize,
    ) -> Result<Vec<u8>, String> {
        // SAFETY: Every caller checks `simd_available()` first.
        unsafe { ht_rgb8::pack(planes, width, height) }
    }

    #[cfg(target_arch = "aarch64")]
    fn simd_pack_rgb8(
        planes: &ht_codestream::ReconstructedPlanes,
        width: usize,
        height: usize,
    ) -> Result<Vec<u8>, String> {
        ht_rgb8::pack(planes, width, height)
    }

    fn mono8() -> Layout {
        Layout {
            width: 4,
            height: 2,
            bits_allocated: 8,
            bits_stored: 8,
            components: 1,
            planar: 0,
            signed: false,
            pi: PhotometricInterpretation::Monochrome2,
            frame_len: 8,
            ybr422: false,
        }
    }

    #[test]
    fn reads_and_writes_level_shifted_samples() {
        let layout = mono8();
        let raw: Vec<u8> = (0..8).map(|i| (i * 31) as u8).collect();
        let planes = layout.read(&raw).unwrap();
        assert_eq!(planes[0][0], -128);
        let bytes = layout.write(&planes).unwrap();
        assert_eq!(bytes, raw);
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn ht_mono_integer_packing_matches_native_samples_and_range_errors() {
        if !crate::wavelet::simd_available() {
            return;
        }
        for (allocated, stored, precision) in [(8, 8, 8), (8, 5, 8), (16, 12, 16), (16, 16, 16)] {
            for signed in [false, true] {
                for width in [15, 16, 31, 32, 33, 67] {
                    let layout = Layout {
                        width,
                        height: 1,
                        bits_allocated: allocated,
                        bits_stored: stored,
                        signed,
                        frame_len: width * usize::from(allocated / 8),
                        ..mono8()
                    };
                    let center = 1i32 << (stored - 1);
                    let low = if signed {
                        -center
                    } else {
                        -(1i32 << (precision - 1))
                    };
                    let high = low + 2 * center - 1;
                    let samples = [low, low + 1, low + center, high - 1, high];
                    for invalid in [None, Some((0, low - 1)), Some((width - 1, high + 1))] {
                        let mut component =
                            Component::new(0, 0, 0, width as i32, 1, 0, precision, signed).unwrap();
                        component.samples =
                            (0..width).map(|x| samples[x % samples.len()]).collect();
                        if let Some((index, sample)) = invalid {
                            component.samples[index] = sample;
                        }
                        let actual = simd_pack_mono_integer(&layout, &component);
                        let expected = pack_decoded(&layout, vec![component], false);
                        assert_eq!(actual, expected);
                    }
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn ht_mono_float_packing_matches_native_samples() {
        if !crate::wavelet::simd_available() {
            return;
        }
        for (allocated, stored, precision) in [(8, 8, 8), (8, 5, 8), (16, 12, 16), (16, 16, 16)] {
            for signed in [false, true] {
                let shift = if signed { 0 } else { 1 << (precision - 1) };
                let min = if signed { -(1 << (stored - 1)) } else { 0 };
                let max = min + (1 << stored) - 1;
                let scale = (1u32 << precision) as f32;
                let values = [
                    f32::INFINITY,
                    -1.5,
                    -0.5,
                    0.5,
                    1.5,
                    f32::NAN,
                    f32::NEG_INFINITY,
                    (min - shift) as f32 - 0.5,
                    (max - shift) as f32 + 0.5,
                    (min - shift) as f32 + 1.5,
                    (max - shift) as f32 - 1.5,
                ];
                // Rotate through the scalar tail as well as both halves of a SIMD group.
                for offset in 0..values.len() {
                    let plane: Vec<_> = (0..19)
                        .map(|i| values[(offset + i) % values.len()] / scale)
                        .collect();
                    let layout = Layout {
                        width: plane.len(),
                        height: 1,
                        signed,
                        bits_stored: stored,
                        bits_allocated: allocated,
                        frame_len: plane.len() * usize::from(allocated / 8),
                        ..mono8()
                    };
                    let expected: Vec<_> = plane
                        .iter()
                        .flat_map(|&v| {
                            let sample = ((v * scale).round_ties_even() as i32)
                                .clamp(min - shift, max - shift)
                                + shift;
                            (sample as u16)
                                .to_le_bytes()
                                .into_iter()
                                .take(usize::from(allocated / 8))
                        })
                        .collect();
                    assert_eq!(simd_pack_mono_float(&layout, &plane, precision), expected);
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn direct_ht_rgb8_matches_component_packing_for_both_transforms_and_tails() {
        if !crate::wavelet::simd_available() {
            return;
        }
        let integer_pixels = [
            [i32::MIN, 0, 0],
            [i32::MAX, 0, 0],
            [-129, -3, 4],
            [128, 1, -1],
            [17, -94, 51],
            [-19, 111, -65],
            [0, -128, 127],
            [127, 13, 7],
        ];
        let float_samples = [
            -128.5,
            -127.5,
            -2.5,
            -1.5,
            -0.5,
            0.5,
            1.5,
            2.5,
            125.5,
            126.5,
            127.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        for width in [8, 9, 15, 16, 23, 31] {
            let layout = Layout {
                width,
                height: 1,
                components: 3,
                frame_len: width * 3,
                pi: PhotometricInterpretation::Rgb,
                ..mono8()
            };
            for reversible in [true, false] {
                for mct in [true, false] {
                    let mut components = Vec::new();
                    for channel in 0..3 {
                        let mut c =
                            Component::new(channel, 0, 0, width as i32, 1, 0, 8, false).unwrap();
                        if reversible {
                            c.samples =
                                (0..width).map(|i| integer_pixels[i % 8][channel]).collect();
                        } else {
                            c.irreversible = Some(
                                (0..width)
                                    .map(|i| {
                                        float_samples[(i + 3 * channel) % float_samples.len()]
                                            / 256.0
                                    })
                                    .collect(),
                            );
                        }
                        components.push(c);
                    }
                    let planes = ht_codestream::ReconstructedPlanes {
                        components,
                        reversible,
                        mct,
                        deferred_last_53: false,
                    };
                    let actual = simd_pack_rgb8(&planes, width, 1).unwrap();
                    let expected = pack_decoded(&layout, planes.into_samples(), false).unwrap();
                    assert_eq!(
                        actual, expected,
                        "width={width}, reversible={reversible}, mct={mct}"
                    );
                }
            }
        }
    }

    /// `write` receives level-shifted samples, so the plane space is
    /// `[-limit, limit - 1]` for both signednesses and only the unsigned output
    /// adds the shift back. This sweep stays arch-neutral on purpose: the vector
    /// backends pack whole groups of sixteen pixels and the tail here covers
    /// every remainder, so both the SSE4.1 and the NEON kernels share the check.
    #[test]
    fn rgb8_packing_matches_the_level_shifted_range_at_every_tail_length() {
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
                    let limit = 1i32 << (stored - 1);
                    let low = -limit;
                    let high = limit - 1;
                    let span = 4 * limit as usize + 5;
                    // Sweep below, inside, and above the centred range, plus the
                    // `i32` extremes where the clamp is the only bound.
                    let sample = |channel: usize, index: usize| match index % 13 {
                        3 => i32::MAX,
                        7 => i32::MIN,
                        _ => ((index * 37 + channel * 101) % span) as i32 - 2 * limit - 2,
                    };
                    let planes: Vec<Vec<i32>> = (0..3)
                        .map(|channel| (0..length).map(|index| sample(channel, index)).collect())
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

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn ht_mono_stripes_match_full_plane_at_internal_and_bottom_edges() {
        if !crate::wavelet::simd_available() {
            return;
        }
        for (width, height) in [(512, 512), (513, 513)] {
            let layout = Layout {
                width,
                height,
                frame_len: width * height,
                ..mono8()
            };
            let raw: Vec<_> = (0..layout.frame_len)
                .map(|i| (i * 13 + (i / width) * 17 + i / 11) as u8)
                .collect();
            for reversible in [true, false] {
                let options = ht_codestream::EncodeOptions {
                    progression: 2,
                    reversible,
                    levels: 3,
                    mct: false,
                    quality: 0,
                    insert_tlm: true,
                };
                let encoded = encode_ht(&layout, &raw, &options).unwrap();
                let full = ht_codestream::decode(&encoded, Some(2)).unwrap();
                let expected = pack_decoded(&layout, full, false).unwrap();
                let actual = decode_ht(&layout, &encoded, Some(2), false).unwrap();
                assert!(
                    actual == expected,
                    "{width}x{height}, reversible={reversible}"
                );
                if reversible {
                    assert!(actual == raw);
                }
            }
        }
    }

    #[test]
    fn ht_8_bit_buffered_inverse_preserves_both_vertical_edges() {
        for (width, height) in [(32, 2), (33, 3), (47, 6), (48, 7)] {
            for (components, pi, mct) in [
                (1, PhotometricInterpretation::Monochrome2, false),
                (3, PhotometricInterpretation::Rgb, false),
                (3, PhotometricInterpretation::Rgb, true),
            ] {
                let layout = Layout {
                    width,
                    height,
                    components,
                    frame_len: width * height * usize::from(components),
                    pi,
                    ..mono8()
                };
                let raw: Vec<_> = (0..layout.frame_len)
                    .map(|i| (71 * i + 13 * (i / width)) as u8)
                    .collect();
                for levels in [1, 3] {
                    let options = ht_codestream::EncodeOptions {
                        progression: 2,
                        reversible: true,
                        levels,
                        mct,
                        quality: 0,
                        insert_tlm: true,
                    };
                    let encoded = encode_ht(&layout, &raw, &options).unwrap();
                    let decoded = decode_ht(&layout, &encoded, Some(2), false).unwrap();
                    assert_eq!(
                        decoded, raw,
                        "{width}x{height}, components={components}, levels={levels}, mct={mct}"
                    );
                }
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn ht_rgb_stripes_reconstruct_chroma_at_the_last_row() {
        let width = 513;
        let height = 513;
        let layout = Layout {
            width,
            height,
            frame_len: 3 * width * height,
            components: 3,
            pi: PhotometricInterpretation::Rgb,
            ..mono8()
        };
        let raw: Vec<_> = (0..layout.frame_len)
            .map(|i| (i * 11 + i / (3 * width) + i % 17) as u8)
            .collect();
        for mct in [false, true] {
            let options = ht_codestream::EncodeOptions {
                progression: 2,
                reversible: true,
                levels: 3,
                mct,
                quality: 0,
                insert_tlm: true,
            };
            let stream = encode_ht(&layout, &raw, &options).unwrap();
            let decoded = decode_ht(&layout, &stream, Some(2), false).unwrap();
            assert!(decoded == raw, "mct={mct}");
        }
    }

    #[test]
    fn ht_rgb8_matches_planar_encoder_and_checks_truncation() {
        let layout = Layout {
            width: 11,
            height: 3,
            components: 3,
            frame_len: 99,
            pi: PhotometricInterpretation::Rgb,
            ..mono8()
        };
        let mut tail_color = vec![128; layout.frame_len];
        tail_color[98] = 255;
        for raw in [
            vec![128; layout.frame_len],
            tail_color,
            (0..layout.frame_len).map(|i| (i * 71) as u8).collect(),
        ] {
            for reversible in [true, false] {
                let options = ht_codestream::EncodeOptions {
                    progression: 2,
                    reversible,
                    levels: 2,
                    mct: true,
                    quality: 0,
                    insert_tlm: true,
                };
                let mut components = codestream::build_components(
                    layout.read(&raw).unwrap(),
                    11,
                    3,
                    8,
                    false,
                    options.levels,
                )
                .unwrap();
                let expected = ht_codestream::encode(&mut components, &options).unwrap();
                assert_eq!(encode_ht(&layout, &raw, &options).unwrap(), expected);
                assert!(encode_ht(&layout, &raw[..98], &options).is_err());
            }
        }
    }

    #[test]
    fn ht_mono16_irreversible_input_matches_planar_encoder() {
        let options = ht_codestream::EncodeOptions {
            progression: 2,
            reversible: false,
            levels: 2,
            mct: false,
            quality: 0,
            insert_tlm: true,
        };
        for bits in [1, 12, 14, 16] {
            for signed in [false, true] {
                let layout = Layout::values(
                    19,
                    7,
                    16,
                    bits,
                    1,
                    0,
                    u16::from(signed),
                    Some(PhotometricInterpretation::Monochrome2),
                )
                .unwrap();
                let raw: Vec<_> = (0..133u16)
                    .flat_map(|i| {
                        let value = match i % 7 {
                            0 => 0,
                            1 => u16::MAX,
                            2 => 1 << (bits - 1),
                            3 => (1 << (bits - 1)) - 1,
                            _ => i.wrapping_mul(37401),
                        };
                        value.to_le_bytes()
                    })
                    .collect();
                let mut components = codestream::build_components(
                    layout.read(&raw).unwrap(),
                    19,
                    7,
                    bits as u8,
                    signed,
                    options.levels,
                )
                .unwrap();
                let expected = ht_codestream::encode(&mut components, &options).unwrap();
                assert_eq!(encode_ht(&layout, &raw, &options).unwrap(), expected);
                assert!(encode_ht(&layout, &raw[..raw.len() - 1], &options).is_err());
            }
        }
    }

    #[test]
    fn interleaved_rgb_preserves_clamped_samples_across_vector_boundaries() {
        for signed in [false, true] {
            for bits_stored in [7, 8] {
                let layout = Layout {
                    width: 33,
                    height: 1,
                    components: 3,
                    frame_len: 99,
                    bits_stored,
                    signed,
                    pi: PhotometricInterpretation::Rgb,
                    ..mono8()
                };
                let planes: Vec<Vec<i32>> = (0..3)
                    .map(|channel| {
                        let mut samples: Vec<_> = (0..33)
                            .map(|col| (col - 16) * (channel + 5) + channel)
                            .collect();
                        samples[3 + channel as usize] = i32::MAX;
                        samples[17 + channel as usize] = i32::MIN;
                        samples
                    })
                    .collect();
                let limit = 1 << (bits_stored - 1);
                let shift = if signed { 0 } else { limit };
                let expected: Vec<_> = (0..33)
                    .flat_map(|col| {
                        planes
                            .iter()
                            .map(move |plane| (plane[col].clamp(-limit, limit - 1) + shift) as u8)
                    })
                    .collect();
                assert_eq!(layout.write(&planes).unwrap(), expected);
            }
        }
    }

    #[test]
    fn ybr_full_converts_to_rgb() {
        let layout = Layout {
            width: 1,
            height: 1,
            components: 3,
            frame_len: 3,
            pi: PhotometricInterpretation::YbrFull,
            ..mono8()
        };
        let raw = [128u8, 128, 128];
        let planes = layout.read(&raw).unwrap();
        for plane in &planes {
            assert_eq!(plane[0], 0);
        }
    }

    #[test]
    fn native_ybr_422_shares_chroma_after_both_luma_samples() {
        let layout = Layout {
            width: 2,
            height: 1,
            components: 3,
            frame_len: 4,
            pi: PhotometricInterpretation::YbrFull422,
            ybr422: true,
            ..mono8()
        };
        let raw = [10, 200, 128, 128];
        let planes = layout.read(&raw).unwrap();
        assert_eq!(planes, vec![vec![-118, 72]; 3]);
        assert_eq!(layout.write(&planes).unwrap(), raw);
    }

    #[test]
    fn ht_siz_uses_stored_precision_and_signedness() {
        for signed in [false, true] {
            let layout = Layout {
                signed,
                ..narrow_layout()
            };
            let options = ht_codestream::EncodeOptions {
                progression: 2,
                reversible: true,
                levels: 2,
                mct: false,
                quality: 0,
                insert_tlm: true,
            };
            let stream = encode_ht(&layout, &vec![0; layout.frame_len], &options).unwrap();
            let header = crate::marker::MainHeader::parse(&stream).unwrap().0;
            assert_eq!(header.siz.comps[0].ssiz, if signed { 0x8b } else { 0x0b });
        }
    }

    fn full_width_codestream(values: &[i32]) -> Vec<u8> {
        let width = 32;
        let height = 8;
        let centered: Vec<i32> = values.iter().map(|value| value - 32768).collect();
        let mut components =
            crate::codestream::build_components(vec![centered], width, height, 16, false, 2)
                .unwrap();
        crate::codestream::encode_with_mct(&mut components, true, false).unwrap()
    }

    fn narrow_layout() -> Layout {
        Layout {
            width: 32,
            height: 8,
            bits_allocated: 16,
            bits_stored: 12,
            components: 1,
            planar: 0,
            signed: false,
            pi: PhotometricInterpretation::Monochrome2,
            frame_len: 32 * 8 * 2,
            ybr422: false,
        }
    }

    #[test]
    fn decodes_a_full_width_codestream_into_a_narrower_destination() {
        // fo-dicom's OpenJPH encoder writes BitsAllocated (16) as the SIZ
        // precision, so a 12-bit dataset arrives in a 16-bit codestream; the
        // samples must be re-centred on the destination's level shift.
        let values: Vec<i32> = (0..(32 * 8)).map(|i| (i * 37) % 4096).collect();
        let bytes = decode(&narrow_layout(), &full_width_codestream(&values), false).unwrap();
        for (index, value) in values.iter().enumerate() {
            let stored = i32::from(u16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]));
            assert_eq!(stored, *value, "sample {index}");
        }
    }

    #[test]
    fn rejects_a_full_width_codestream_whose_samples_do_not_fit() {
        let values: Vec<i32> = (0..(32 * 8)).map(|i| 4095 + (i % 900)).collect();
        let error = decode(&narrow_layout(), &full_width_codestream(&values), false).unwrap_err();
        assert!(error.contains("do not fit"), "{error}");
    }

    #[test]
    fn signed_full_width_codestream_decodes_into_a_narrower_destination() {
        let values: Vec<i32> = (0..(32 * 8)).map(|i| (i * 53) % 4096 - 2048).collect();
        let mut components =
            crate::codestream::build_components(vec![values.clone()], 32, 8, 16, true, 2).unwrap();
        let stream = crate::codestream::encode_with_mct(&mut components, true, false).unwrap();
        let layout = Layout {
            signed: true,
            ..narrow_layout()
        };
        let bytes = decode(&layout, &stream, false).unwrap();
        for (index, value) in values.iter().enumerate() {
            let stored = i16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
            assert_eq!(i32::from(stored), *value, "sample {index}");
        }
    }

    #[test]
    fn signed_ht_full_width_codestream_decodes_into_a_narrower_destination() {
        let values: Vec<i32> = (0..(32 * 8)).map(|i| (i * 53) % 4096 - 2048).collect();
        let mut components =
            crate::codestream::build_components(vec![values.clone()], 32, 8, 16, true, 2).unwrap();
        let options = ht_codestream::EncodeOptions {
            progression: 0,
            reversible: true,
            levels: 2,
            mct: false,
            quality: 0,
            insert_tlm: false,
        };
        let stream = ht_codestream::encode(&mut components, &options).unwrap();
        let layout = Layout {
            signed: true,
            ..narrow_layout()
        };
        let bytes = decode_ht(&layout, &stream, None, false).unwrap();
        for (index, value) in values.iter().enumerate() {
            let stored = i16::from_le_bytes([bytes[index * 2], bytes[index * 2 + 1]]);
            assert_eq!(i32::from(stored), *value, "sample {index}");
        }
    }

    #[test]
    fn lossless_ht_rgb_reconstructs_the_last_wavelet_rows_and_pixel_tails() {
        for (width, height) in [(32, 2), (33, 3), (35, 6), (37, 7), (39, 65)] {
            let layout = Layout {
                width,
                height,
                components: 3,
                frame_len: width * height * 3,
                pi: PhotometricInterpretation::Rgb,
                ..mono8()
            };
            let pixels: Vec<_> = (0..layout.frame_len)
                .map(|i| (i * 137 + i / 3 * 19 + i / width * 11) as u8)
                .collect();
            for mct in [false, true] {
                for levels in [0, 1, 3] {
                    let mut components = crate::codestream::build_components(
                        layout.read(&pixels).unwrap(),
                        width as i32,
                        height as i32,
                        8,
                        false,
                        levels,
                    )
                    .unwrap();
                    let options = ht_codestream::EncodeOptions {
                        progression: 2,
                        reversible: true,
                        levels,
                        mct,
                        quality: 0,
                        insert_tlm: true,
                    };
                    let stream = ht_codestream::encode(&mut components, &options).unwrap();
                    let bytes = decode_ht(&layout, &stream, Some(2), false).unwrap();
                    assert_eq!(
                        bytes, pixels,
                        "{width}x{height}, levels={levels}, mct={mct}"
                    );
                }
            }
        }
    }

    #[test]
    fn lossy_overshoot_is_clamped_but_lossless_refuses_it() {
        let mut components = vec![Component::new(0, 0, 0, 2, 1, 0, 16, false).unwrap()];
        components[0].samples = vec![40000, -40000];
        components[0].irreversible = Some(vec![0.0; 2]);
        let mut layout = narrow_layout();
        layout.width = 2;
        layout.height = 1;
        layout.frame_len = 4;
        align_precision(&mut components, &layout).unwrap();
        assert_eq!(components[0].samples, vec![2047, -2048]);

        components[0].irreversible = None;
        components[0].samples = vec![40000, -40000];
        assert!(align_precision(&mut components, &layout).is_err());
    }

    #[test]
    fn every_component_layout_is_validated() {
        let mut layout = narrow_layout();
        layout.components = 2;
        let good = vec![
            Component::new(0, 0, 0, 32, 8, 0, 12, false).unwrap(),
            Component::new(1, 0, 0, 32, 8, 0, 12, false).unwrap(),
        ];
        assert!(validate_components(&good, &layout).is_ok());

        let mut signed_mismatch = good.clone();
        signed_mismatch[1].signed = true;
        assert!(validate_components(&signed_mismatch, &layout).is_err());

        let mut low_precision = good.clone();
        low_precision[1].precision = 8; // below BitsStored (12)
        assert!(validate_components(&low_precision, &layout).is_err());
    }

    #[test]
    fn align_precision_uses_each_component_precision() {
        let mut layout = narrow_layout();
        layout.components = 2;
        layout.width = 2;
        layout.height = 1;
        layout.frame_len = 4;
        let mut components = vec![
            Component::new(0, 0, 0, 2, 1, 0, 12, false).unwrap(), // == BitsStored
            Component::new(1, 0, 0, 2, 1, 0, 16, false).unwrap(), // wider container
        ];
        components[0].samples = vec![0, 100];
        components[1].samples = vec![-30720, -30719];
        align_precision(&mut components, &layout).unwrap();
        assert_eq!(components[0].samples, vec![0, 100]);
        assert_eq!(components[1].samples, vec![0, 1]);
    }
}
