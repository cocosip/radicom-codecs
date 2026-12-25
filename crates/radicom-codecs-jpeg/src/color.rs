//! JPEG colour-space policy shared by the sequential and lossless encoders.
//!
//! fo-dicom's native glue passes the input colour space to libjpeg, and
//! `jpeg_set_colorspace`/`jpeg_set_defaults` then decide the component IDs,
//! the JFIF/Adobe APP marker, the quantization-table selectors and the
//! Huffman-table selectors. This module mirrors those decisions byte for byte
//! (`jcparam.c`, `jcmarker.c`).

#![allow(clippy::chunks_exact_to_as_chunks)]

use super::dct::DecodedSample;
use super::marker::{Marker, MarkerWriter};
use radicom::pixel::photometric::PhotometricInterpretation;

/// AArch64 twin of the AVX2 kernels kept inline below. NEON is part of the
/// AArch64 baseline, so the module needs neither feature detection nor
/// `#[target_feature]`.
#[cfg(target_arch = "aarch64")]
#[path = "color_neon.rs"]
mod neon;

/// The `J_COLOR_SPACE` libjpeg ends up using for fo-dicom's encoder input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JpegColorSpace {
    /// `JCS_GRAYSCALE`: JFIF APP0, component ID 1, tables 0.
    Grayscale,
    /// `JCS_UNKNOWN`: no APP marker, component IDs 0.., tables 0. The encoders
    /// reject every photometric interpretation that would reach it.
    Unknown,
    /// `JCS_RGB`: Adobe APP14, component IDs 'R'/'G'/'B', tables 0.
    Rgb,
    /// `JCS_YCbCr`: JFIF APP0, component IDs 1/2/3, luma table 0 and chroma 1.
    Ycbcr,
}

impl JpegColorSpace {
    /// fo-dicom `JpegCodec.getPixelFormat`, which selects what the native
    /// encoder receives.
    ///
    /// TurboJPEG codes a PALETTE COLOR index plane as one grayscale component
    /// (the LUT stays in the dataset), so the reference writes the grayscale
    /// JFIF APP0 and component ID 1 there as well.
    pub(crate) fn from_photometric(photometric: PhotometricInterpretation) -> Self {
        match photometric {
            PhotometricInterpretation::Rgb => Self::Rgb,
            PhotometricInterpretation::Monochrome1
            | PhotometricInterpretation::Monochrome2
            | PhotometricInterpretation::PaletteColor => Self::Grayscale,
            PhotometricInterpretation::YbrFull
            | PhotometricInterpretation::YbrFull422
            | PhotometricInterpretation::YbrPartial422 => Self::Ycbcr,
            // The encoders reject every other photometric interpretation
            // before reaching this point; `JCS_UNKNOWN` is libjpeg's fallback.
            _ => Self::Unknown,
        }
    }

    /// Component identifier written to SOF and SOS (`jpeg_set_colorspace`).
    pub(crate) fn component_id(self, component: usize) -> u8 {
        match self {
            Self::Grayscale => 1,
            Self::Unknown => component as u8,
            Self::Rgb => b"RGB"[component],
            Self::Ycbcr => component as u8 + 1,
        }
    }

    /// Quantization- and Huffman-table selector for a component.
    pub(crate) fn table_id(self, component: usize) -> u8 {
        match self {
            Self::Ycbcr => u8::from(component != 0),
            Self::Grayscale | Self::Unknown | Self::Rgb => 0,
        }
    }

    /// SOI plus the APP marker `jpeg_set_colorspace` selects:
    /// JFIF APP0 for grayscale/YCbCr, Adobe APP14 for RGB, none for unknown.
    pub(crate) fn write_file_header(self, out: &mut MarkerWriter) -> Result<(), String> {
        out.write_marker(Marker::Soi)?;
        match self {
            Self::Grayscale | Self::Ycbcr => out.write_segment(Marker::App(0), &JFIF_APP0)?,
            Self::Rgb => out.write_segment(Marker::App(14), &ADOBE_APP14_RGB)?,
            Self::Unknown => {}
        }
        Ok(())
    }
}

/// JFIF 1.01, no density unit, 1x1 pixel density, no thumbnail.
const JFIF_APP0: [u8; 14] = [
    0x4a, 0x46, 0x49, 0x46, 0x00, // "JFIF\0"
    0x01, 0x01, // version 1.01
    0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
];

/// Adobe APP14: version 100, no flags, `transform = 0` (RGB).
const ADOBE_APP14_RGB: [u8; 12] = [
    0x41, 0x64, 0x6f, 0x62, 0x65, // "Adobe"
    0x00, 0x64, // version 100
    0x00, 0x00, // flags0
    0x00, 0x00, // flags1
    0x00, // colour transform
];

/// libjpeg's fixed-point RGB -> YCbCr conversion (`jccolor.c`,
/// `rgb_ycc_convert`). The input is converted in place, leaving Y, Cb and Cr in
/// the three interleaved components, exactly as the native encoder sees them.
pub(crate) fn rgb_to_ycc(samples: &mut [u16], precision: u8) {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if crate::simd_available() {
        // SAFETY: the CPU supports the target feature of this loop.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            rgb_to_ycc_avx2(samples, precision);
        }
        #[cfg(target_arch = "aarch64")]
        neon::rgb_to_ycc_neon(samples, precision);
        return;
    }
    convert_rgb(samples, precision);
}

pub(crate) fn rgb8_to_ycc(input: &[u8]) -> Vec<u16> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if crate::simd_available() {
        // SAFETY: The detected feature guards the vector conversion.
        #[cfg(target_arch = "x86_64")]
        {
            return unsafe { rgb8_to_ycc_avx2(input) };
        }
        #[cfg(target_arch = "aarch64")]
        {
            return neon::rgb8_to_ycc_neon(input);
        }
    }
    let mut samples: Vec<_> = input.iter().copied().map(u16::from).collect();
    convert_rgb(&mut samples, 8);
    samples
}

/// The pshufb index tables shared with the NEON port: `tbl` zeroes out-of-range
/// indexes exactly like `pshufb` zeroes the 0x80 entries.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
type ShuffleMasks = [[[u8; 16]; 3]; 3];

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const fn rgb_shuffle_masks() -> (ShuffleMasks, ShuffleMasks) {
    let mut unpack = [[[0x80; 16]; 3]; 3];
    let mut pack = [[[0x80; 16]; 3]; 3];
    let mut word = 0;
    while word < 24 {
        let channel = word % 3;
        let lane = word / 3 * 2;
        let register = word / 8;
        let byte = (word % 8) * 2;
        unpack[channel][register][lane] = byte as u8;
        unpack[channel][register][lane + 1] = byte as u8 + 1;
        pack[register][channel][byte] = lane as u8;
        pack[register][channel][byte + 1] = lane as u8 + 1;
        word += 1;
    }
    (unpack, pack)
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
fn shuffle_rgb(
    input: [std::arch::x86_64::__m128i; 3],
    masks: &[[u8; 16]; 3],
) -> std::arch::x86_64::__m128i {
    use std::arch::x86_64::*;
    // SAFETY: Each mask contains exactly 16 bytes.
    unsafe {
        let a = _mm_shuffle_epi8(input[0], _mm_loadu_si128(masks[0].as_ptr().cast()));
        let b = _mm_shuffle_epi8(input[1], _mm_loadu_si128(masks[1].as_ptr().cast()));
        let c = _mm_shuffle_epi8(input[2], _mm_loadu_si128(masks[2].as_ptr().cast()));
        _mm_or_si128(_mm_or_si128(a, b), c)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rgb8_to_ycc_avx2(input: &[u8]) -> Vec<u16> {
    use std::arch::x86_64::*;
    const MASKS: (ShuffleMasks, ShuffleMasks) = rgb_shuffle_masks();
    let mut output = Vec::<u16>::with_capacity(input.len());
    let (chunks, tail) = input.as_chunks::<24>();
    let mul = |a, k| _mm256_mullo_epi32(a, _mm256_set1_epi32(k));
    let add = _mm256_add_epi32;
    let sub = _mm256_sub_epi32;
    let chroma_bias = _mm256_set1_epi32((128 << 16) + 32767);
    for chunk in chunks {
        // SAFETY: The input has 24 readable bytes, and the output has room for
        // 24 words at this offset. Every word is initialized before set_len.
        unsafe {
            let input = std::array::from_fn(|i| {
                _mm_cvtepu8_epi16(_mm_loadl_epi64(chunk.as_ptr().add(i * 8).cast()))
            });
            let [r, g, b] = MASKS
                .0
                .map(|masks| _mm256_cvtepu16_epi32(shuffle_rgb(input, &masks)));
            let y = add(
                add(mul(r, 19595), mul(g, 38470)),
                add(mul(b, 7471), _mm256_set1_epi32(32768)),
            );
            let cb = sub(
                add(mul(b, 32768), chroma_bias),
                add(mul(r, 11059), mul(g, 21709)),
            );
            let cr = sub(
                add(mul(r, 32768), chroma_bias),
                add(mul(g, 27439), mul(b, 5329)),
            );
            let channels = [y, cb, cr].map(|v| {
                let v = _mm256_srai_epi32::<16>(v);
                _mm_packus_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v))
            });
            let start = output.len();
            for (i, masks) in MASKS.1.iter().enumerate() {
                let values = shuffle_rgb(channels, masks);
                _mm_storeu_si128(output.as_mut_ptr().add(start + i * 8).cast(), values);
            }
            output.set_len(start + 24);
        }
    }
    let start = output.len();
    output.extend(tail.iter().copied().map(u16::from));
    convert_rgb(&mut output[start..], 8);
    output
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn rgb_to_ycc_avx2(samples: &mut [u16], precision: u8) {
    convert_rgb(samples, precision);
}

#[inline(always)]
fn convert_rgb(samples: &mut [u16], precision: u8) {
    let mask = (1 << precision) - 1;
    // jccolor.c rounds chroma half down so saturated primaries fit in range.
    let chroma_bias = (1i32 << (precision + 15)) + 32767;
    for [red, green, blue] in samples.as_chunks_mut::<3>().0 {
        let r = i32::from(*red & mask);
        let g = i32::from(*green & mask);
        let b = i32::from(*blue & mask);
        *red = ((19595 * r + 38470 * g + 7471 * b + 32768) >> 16) as u16;
        *green = ((32768 * b - 11059 * r - 21709 * g + chroma_bias) >> 16) as u16;
        *blue = ((32768 * r - 27439 * g - 5329 * b + chroma_bias) >> 16) as u16;
    }
}

pub(crate) fn ybr_to_rgb<T: DecodedSample + Into<u16>>(samples: &mut [T], precision: u8) {
    let max = (1 << precision) - 1;
    let center = 1 << (precision - 1);
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if crate::simd_available() {
        // SAFETY: the detected feature enables the eight-pixel lane kernel.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            ybr_to_rgb_avx2(samples, center, max);
        }
        #[cfg(target_arch = "aarch64")]
        neon::ybr_to_rgb_neon(samples, center, max);
        return;
    }
    ybr_to_rgb_scalar(samples, center, max);
}

/// The scalar reference of the colour conversion, also used for vector tails.
fn ybr_to_rgb_scalar<T: DecodedSample + Into<u16>>(samples: &mut [T], center: i32, max: i32) {
    for pixel in samples.as_chunks_mut::<3>().0 {
        let rgb = rgb_pixel(
            pixel[0].into(),
            pixel[1].into(),
            pixel[2].into(),
            center,
            max,
        );
        for (sample, value) in pixel.iter_mut().zip(rgb) {
            *sample = T::from_word(value);
        }
    }
}

#[inline]
fn rgb_pixel(y: u16, cb: u16, cr: u16, center: i32, max: i32) -> [u16; 3] {
    let luma = i32::from(y);
    let cb = i32::from(cb) - center;
    let cr = i32::from(cr) - center;
    // The fixed-point coefficients and rounding match libjpeg's jdcolor.c.
    [
        (luma + ((91881 * cr + 32768) >> 16)).clamp(0, max) as u16,
        (luma + ((32768 - 22554 * cb - 46802 * cr) >> 16)).clamp(0, max) as u16,
        (luma + ((116130 * cb + 32768) >> 16)).clamp(0, max) as u16,
    ]
}

pub(crate) fn ybr422_to_rgb<T: DecodedSample + Into<u16>>(
    samples: &mut [T],
    width: usize,
    precision: u8,
) {
    let max = (1 << precision) - 1;
    let center = 1 << (precision - 1);
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if crate::simd_available() {
        // SAFETY: The detected feature enables the eight-pixel row kernel.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            ybr422_to_rgb_avx2(samples, width, center, max);
        }
        #[cfg(target_arch = "aarch64")]
        neon::ybr422_to_rgb_neon(samples, width, center, max);
        return;
    }
    for row in samples.chunks_exact_mut(width * 3) {
        convert_422_tail(row, None, center, max);
    }
}

#[cfg(target_arch = "x86_64")]
type ShuffleMasks256 = [[[u8; 32]; 3]; 3];

#[cfg(target_arch = "x86_64")]
fn widen_shuffle_masks(masks: ShuffleMasks) -> ShuffleMasks256 {
    std::array::from_fn(|channel| {
        std::array::from_fn(|register| {
            let source = &masks[channel][register];
            let mut wide = [0u8; 32];
            wide[..16].copy_from_slice(source);
            wide[16..].copy_from_slice(source);
            wide
        })
    })
}

/// Byte-output 4:2:2 conversion with architecture-specific SIMD kernels.
#[inline]
pub(crate) fn ybr422_to_rgb_bytes(samples: &mut [u8], width: usize) {
    #[cfg(target_arch = "x86_64")]
    if crate::simd_available() {
        // SAFETY: The detected feature enables the 16-pixel pair kernel.
        unsafe {
            ybr422_to_rgb_bytes_avx2(samples, width);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    {
        neon::ybr422_to_rgb_bytes_neon(samples, width);
    }
    #[cfg(not(target_arch = "aarch64"))]
    ybr422_to_rgb(samples, width, 8);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn ybr422_to_rgb_bytes_avx2(samples: &mut [u8], width: usize) {
    use std::arch::x86_64::*;
    let row_len = width * 3;
    if row_len < 3 {
        return;
    }
    let (unpack, pack) = rgb_shuffle_masks();
    let unpack = widen_shuffle_masks(unpack);
    let pack = widen_shuffle_masks(pack);
    let join = |low: __m128i, high: __m128i| {
        _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(low), high)
    };
    let boundary_left = |row0: u16, row1: u16| {
        join(
            _mm_cvtsi32_si128(i32::from(row0)),
            _mm_cvtsi32_si128(i32::from(row1)),
        )
    };
    let boundary_right = |row0: u16, row1: u16| {
        join(
            _mm_slli_si128::<14>(_mm_cvtsi32_si128(i32::from(row0))),
            _mm_slli_si128::<14>(_mm_cvtsi32_si128(i32::from(row1))),
        )
    };
    let interpolate = |values: __m256i, left: __m256i, right: __m256i| {
        let previous = _mm256_or_si256(_mm256_slli_si256::<2>(values), left);
        let next = _mm256_or_si256(_mm256_srli_si256::<2>(values), right);
        let adjacent = _mm256_blend_epi16::<0xaa>(previous, next);
        let bias = _mm256_set1_epi32(0x0002_0001);
        let three_times = _mm256_add_epi16(values, _mm256_slli_epi16::<1>(values));
        _mm256_srli_epi16::<2>(_mm256_add_epi16(
            _mm256_add_epi16(three_times, adjacent),
            bias,
        ))
    };
    let chunks = row_len / 24;
    let rows = samples.len() / row_len;
    let pairs = rows / 2;
    for pair in 0..pairs {
        let base = pair * 2 * row_len;
        let (first, rest) = samples[base..].split_at_mut(row_len);
        let second = &mut rest[..row_len];
        let first_ptr = first.as_mut_ptr();
        let second_ptr = second.as_mut_ptr();
        let mut previous0 = (u16::from(first[1]), u16::from(first[2]));
        let mut previous1 = (u16::from(second[1]), u16::from(second[2]));
        let mut offset = 0usize;
        for _ in 0..chunks {
            let next = if offset + 24 < row_len {
                offset + 24
            } else {
                offset + 18
            };
            let next_cb0 = u16::from(first[next + 1]);
            let next_cr0 = u16::from(first[next + 2]);
            let next_cb1 = u16::from(second[next + 1]);
            let next_cr1 = u16::from(second[next + 2]);
            let last0 = (u16::from(first[offset + 19]), u16::from(first[offset + 20]));
            let last1 = (
                u16::from(second[offset + 19]),
                u16::from(second[offset + 20]),
            );
            // SAFETY: Each row has a full 24-byte chunk at `offset`.
            unsafe {
                let block0 = first_ptr.add(offset);
                let block1 = second_ptr.add(offset);
                let zero = _mm_setzero_si128();
                let input: [__m256i; 3] = std::array::from_fn(|i| {
                    let low = _mm_unpacklo_epi8(_mm_loadl_epi64(block0.add(i * 8).cast()), zero);
                    let high = _mm_unpacklo_epi8(_mm_loadl_epi64(block1.add(i * 8).cast()), zero);
                    join(low, high)
                });
                let y = shuffle_rgb_256(input, &unpack[0]);
                let cb = interpolate(
                    shuffle_rgb_256(input, &unpack[1]),
                    boundary_left(previous0.0, previous1.0),
                    boundary_right(next_cb0, next_cb1),
                );
                let cr = interpolate(
                    shuffle_rgb_256(input, &unpack[2]),
                    boundary_left(previous0.1, previous1.1),
                    boundary_right(next_cr0, next_cr1),
                );
                let channels = ybr_to_rgb_lanes_256(y, cb, cr, 128, 255);
                for (i, masks) in pack.iter().enumerate() {
                    let pixels = shuffle_rgb_256(channels, masks);
                    let low = _mm256_castsi256_si128(pixels);
                    let high = _mm256_extracti128_si256::<1>(pixels);
                    _mm_storel_epi64(block0.add(i * 8).cast(), _mm_packus_epi16(low, low));
                    _mm_storel_epi64(block1.add(i * 8).cast(), _mm_packus_epi16(high, high));
                }
            }
            previous0 = last0;
            previous1 = last1;
            offset += 24;
        }
        convert_422_tail(&mut first[offset..], Some(previous0), 128, 255);
        convert_422_tail(&mut second[offset..], Some(previous1), 128, 255);
    }
    let paired_end = pairs * 2 * row_len;
    if paired_end < samples.len() {
        ybr422_to_rgb(&mut samples[paired_end..], width, 8);
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn shuffle_rgb_256(
    input: [std::arch::x86_64::__m256i; 3],
    masks: &[[u8; 32]; 3],
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;
    // SAFETY: Each mask contains exactly 32 bytes.
    unsafe {
        let a = _mm256_shuffle_epi8(input[0], _mm256_loadu_si256(masks[0].as_ptr().cast()));
        let b = _mm256_shuffle_epi8(input[1], _mm256_loadu_si256(masks[1].as_ptr().cast()));
        let c = _mm256_shuffle_epi8(input[2], _mm256_loadu_si256(masks[2].as_ptr().cast()));
        _mm256_or_si256(_mm256_or_si256(a, b), c)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn ybr_to_rgb_lanes_256(
    y: std::arch::x86_64::__m256i,
    cb: std::arch::x86_64::__m256i,
    cr: std::arch::x86_64::__m256i,
    center: i32,
    max: i32,
) -> [std::arch::x86_64::__m256i; 3] {
    use std::arch::x86_64::*;
    let center_vec = _mm256_set1_epi16(center as i16);
    let max_vec = _mm256_set1_epi16(max as i16);
    let add = _mm256_add_epi16;
    let sub = _mm256_sub_epi16;
    let cb = sub(cb, center_vec);
    let cr = sub(cr, center_vec);
    let red_factor = _mm256_set1_epi16((91881i32 - 65536) as i16);
    let red_round = _mm256_srli_epi16::<15>(_mm256_mullo_epi16(cr, red_factor));
    let red = add(cr, add(_mm256_mulhi_epi16(cr, red_factor), red_round));
    let blue = add(
        _mm256_slli_epi16::<1>(cb),
        _mm256_mulhrs_epi16(cb, _mm256_set1_epi16(((116130i32 - 2 * 65536) / 2) as i16)),
    );
    let green_factors = _mm256_setr_epi16(
        -22554, 18734, -22554, 18734, -22554, 18734, -22554, 18734, -22554, 18734, -22554, 18734,
        -22554, 18734, -22554, 18734,
    );
    let green_half = |pairs| {
        _mm256_srai_epi32::<16>(_mm256_add_epi32(
            _mm256_madd_epi16(pairs, green_factors),
            _mm256_set1_epi32(32768),
        ))
    };
    let green = sub(
        _mm256_packs_epi32(
            green_half(_mm256_unpacklo_epi16(cb, cr)),
            green_half(_mm256_unpackhi_epi16(cb, cr)),
        ),
        cr,
    );
    [red, green, blue].map(|delta| {
        _mm256_max_epi16(
            _mm256_min_epi16(add(y, delta), max_vec),
            _mm256_setzero_si256(),
        )
    })
}

fn convert_422_tail<T: DecodedSample + Into<u16>>(
    row: &mut [T],
    mut previous: Option<(u16, u16)>,
    center: i32,
    max: i32,
) {
    let interpolate = |here: u16, neighbor: u16, bias: u32| {
        ((3 * u32::from(here) + u32::from(neighbor) + bias) >> 2) as u16
    };
    let mut pixels = row.as_chunks_mut::<3>().0.chunks_mut(2).peekable();
    while let Some(pair) = pixels.next() {
        let [y, cb, cr] = pair[0].map(Into::into);
        let (left_cb, left_cr) = previous.unwrap_or((cb, cr));
        let (right_cb, right_cr) = pixels
            .peek()
            .map_or((cb, cr), |next| (next[0][1].into(), next[0][2].into()));
        pair[0] = rgb_pixel(
            y,
            interpolate(cb, left_cb, 1),
            interpolate(cr, left_cr, 1),
            center,
            max,
        )
        .map(T::from_word);
        if let Some(odd) = pair.get_mut(1) {
            *odd = rgb_pixel(
                odd[0].into(),
                interpolate(cb, right_cb, 2),
                interpolate(cr, right_cr, 2),
                center,
                max,
            )
            .map(T::from_word);
        }
        previous = Some((cb, cr));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn ybr422_to_rgb_avx2<T: DecodedSample + Into<u16>>(
    samples: &mut [T],
    width: usize,
    center: i32,
    max: i32,
) {
    use std::arch::x86_64::*;
    const MASKS: (ShuffleMasks, ShuffleMasks) = rgb_shuffle_masks();
    let interpolate = |values, left: u16, right: u16| {
        let prev = _mm_or_si128(
            _mm_slli_si128::<2>(values),
            _mm_cvtsi32_si128(i32::from(left)),
        );
        let next = _mm_or_si128(
            _mm_srli_si128::<2>(values),
            _mm_slli_si128::<14>(_mm_cvtsi32_si128(i32::from(right))),
        );
        let adjacent = _mm_blend_epi16::<0xaa>(prev, next);
        let bias = _mm_set1_epi32(0x0002_0001);
        let three_times = _mm_add_epi16(values, _mm_slli_epi16::<1>(values));
        _mm_srli_epi16::<2>(_mm_add_epi16(_mm_add_epi16(three_times, adjacent), bias))
    };
    let convert = |y, cb, cr| unsafe { ybr_to_rgb_lanes(y, cb, cr, center, max) };
    for row in samples.chunks_exact_mut(width * 3) {
        let mut previous = (row[1].into(), row[2].into());
        let mut offset = 0;
        while offset + 24 <= row.len() {
            let next = if offset + 24 < row.len() {
                offset + 24
            } else {
                offset + 18
            };
            let cb_next = row[next + 1].into();
            let cr_next = row[next + 2].into();
            let last = (row[offset + 19].into(), row[offset + 20].into());
            // SAFETY: The loop bounds leave room for three unaligned registers.
            unsafe {
                let block = row.as_mut_ptr().add(offset);
                let input = std::array::from_fn(|i| T::load_row(block.add(i * 8)));
                let y = shuffle_rgb(input, &MASKS.0[0]);
                let cb = interpolate(shuffle_rgb(input, &MASKS.0[1]), previous.0, cb_next);
                let cr = interpolate(shuffle_rgb(input, &MASKS.0[2]), previous.1, cr_next);
                let channels = convert(y, cb, cr);
                for (i, masks) in MASKS.1.iter().enumerate() {
                    T::store_row(block.add(i * 8), shuffle_rgb(channels, masks));
                }
            }
            previous = last;
            offset += 24;
        }
        convert_422_tail(&mut row[offset..], Some(previous), center, max);
    }
}

/// Eight YCbCr pixels in 16-bit lanes to eight RGB pixels, the fixed-point
/// arithmetic of `rgb_pixel` widened to a whole register.
///
/// # Safety
/// The caller must have detected AVX2.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "avx2")]
unsafe fn ybr_to_rgb_lanes(
    y: std::arch::x86_64::__m128i,
    cb: std::arch::x86_64::__m128i,
    cr: std::arch::x86_64::__m128i,
    center: i32,
    max: i32,
) -> [std::arch::x86_64::__m128i; 3] {
    use std::arch::x86_64::*;
    let center_vec = _mm_set1_epi16(center as i16);
    let max_vec = _mm_set1_epi16(max as i16);
    let add = _mm_add_epi16;
    let sub = _mm_sub_epi16;
    let cb = sub(cb, center_vec);
    let cr = sub(cr, center_vec);
    // Separate whole multiples of 65536 so the fixed-point products can use
    // signed 16-bit coefficients.
    let red_factor = _mm_set1_epi16((91881i32 - 65536) as i16);
    let red_round = _mm_srli_epi16::<15>(_mm_mullo_epi16(cr, red_factor));
    let red = add(cr, add(_mm_mulhi_epi16(cr, red_factor), red_round));
    let blue = add(
        _mm_slli_epi16::<1>(cb),
        _mm_mulhrs_epi16(cb, _mm_set1_epi16(((116130i32 - 2 * 65536) / 2) as i16)),
    );
    let green_factors = _mm_setr_epi16(-22554, 18734, -22554, 18734, -22554, 18734, -22554, 18734);
    let green_half = |pairs| {
        _mm_srai_epi32::<16>(_mm_add_epi32(
            _mm_madd_epi16(pairs, green_factors),
            _mm_set1_epi32(32768),
        ))
    };
    let green = sub(
        _mm_packs_epi32(
            green_half(_mm_unpacklo_epi16(cb, cr)),
            green_half(_mm_unpackhi_epi16(cb, cr)),
        ),
        cr,
    );
    [red, green, blue]
        .map(|delta| _mm_max_epi16(_mm_min_epi16(add(y, delta), max_vec), _mm_setzero_si128()))
}

/// 4:4:4 YCbCr -> RGB: the same lane kernel as the 4:2:2 path without the
/// chroma interpolation, so no upsampling work is done.
///
/// # Safety
/// The caller must have detected AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn ybr_to_rgb_avx2<T: DecodedSample + Into<u16>>(samples: &mut [T], center: i32, max: i32) {
    const MASKS: (ShuffleMasks, ShuffleMasks) = rgb_shuffle_masks();
    let mut offset = 0;
    while offset + 24 <= samples.len() {
        // SAFETY: the loop bounds leave room for three whole registers.
        unsafe {
            let block = samples.as_mut_ptr().add(offset);
            let input = std::array::from_fn(|i| T::load_row(block.add(i * 8)));
            let y = shuffle_rgb(input, &MASKS.0[0]);
            let cb = shuffle_rgb(input, &MASKS.0[1]);
            let cr = shuffle_rgb(input, &MASKS.0[2]);
            let channels = ybr_to_rgb_lanes(y, cb, cr, center, max);
            for (i, masks) in MASKS.1.iter().enumerate() {
                T::store_row(block.add(i * 8), shuffle_rgb(channels, masks));
            }
        }
        offset += 24;
    }
    ybr_to_rgb_scalar(&mut samples[offset..], center, max);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ybr422_conversion_matches_the_scalar_filter_at_row_boundaries() {
        for width in 5..35 {
            for precision in [8, 12] {
                let max = (1 << precision) - 1;
                let center = 1 << (precision - 1);
                let mut actual: Vec<u16> = (0..width * 3 * 2)
                    .map(|i| {
                        let x = (i / 3) % width;
                        let index = if i % 3 == 0 { i } else { i - 3 * (x % 2) };
                        ((index * 379 + (index / 7) * 11) & max as usize) as u16
                    })
                    .collect();
                let mut expected = actual.clone();
                for row in expected.chunks_exact_mut(width * 3) {
                    convert_422_tail(row, None, center, max);
                }
                if precision == 8 {
                    let mut bytes: Vec<_> = actual.iter().map(|&value| value as u8).collect();
                    ybr422_to_rgb(&mut bytes, width, precision);
                    assert!(bytes
                        .iter()
                        .copied()
                        .map(u16::from)
                        .eq(expected.iter().copied()));
                }
                ybr422_to_rgb(&mut actual, width, precision);
                assert_eq!(actual, expected, "{width} columns at {precision} bits");
            }
        }
    }

    #[test]
    fn ybr422_byte_pair_kernel_matches_generic_conversion() {
        for width in [5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 95, 96, 97, 128, 129] {
            for rows in [1, 2, 3, 4, 5] {
                let mut actual: Vec<u8> = (0..width * rows * 3)
                    .map(|i| {
                        let x = (i / 3) % width;
                        let index = if i % 3 == 0 { i } else { i - 3 * (x % 2) };
                        ((index * 379 + (index / 7) * 11) & 255) as u8
                    })
                    .collect();
                let mut expected = actual.clone();
                ybr422_to_rgb(&mut expected, width, 8);
                ybr422_to_rgb_bytes(&mut actual, width);
                assert_eq!(actual, expected, "width={width} rows={rows}");
            }
        }
    }

    #[test]
    fn packed_rgb_conversion_matches_scalar_with_partial_vectors() {
        let mut input = Vec::new();
        for tail in 0..8 {
            input.extend((0..(16 + tail) * 3).map(|i| (i * 157 + i / 7 * 43) as u8));
            let mut expected: Vec<_> = input.iter().copied().map(u16::from).collect();
            convert_rgb(&mut expected, 8);
            assert_eq!(rgb8_to_ycc(&input), expected, "tail of {tail} pixels");
            input.clear();
        }
    }

    #[test]
    fn colour_space_component_and_table_ids_follow_libjpeg() {
        assert_eq!(JpegColorSpace::Grayscale.component_id(0), 1);
        assert_eq!(JpegColorSpace::Unknown.component_id(0), 0);
        assert_eq!(
            [
                JpegColorSpace::Rgb.component_id(0),
                JpegColorSpace::Rgb.component_id(1),
                JpegColorSpace::Rgb.component_id(2)
            ],
            *b"RGB"
        );
        assert_eq!(
            [
                JpegColorSpace::Ycbcr.component_id(0),
                JpegColorSpace::Ycbcr.component_id(1),
                JpegColorSpace::Ycbcr.component_id(2)
            ],
            [1, 2, 3]
        );
        assert_eq!(JpegColorSpace::Ycbcr.table_id(0), 0);
        assert_eq!(JpegColorSpace::Ycbcr.table_id(1), 1);
        assert_eq!(JpegColorSpace::Ycbcr.table_id(2), 1);
        assert_eq!(JpegColorSpace::Grayscale.table_id(0), 0);
    }

    #[test]
    fn writes_the_exact_jfif_and_adobe_prefixes() {
        let mut natural = MarkerWriter::default();
        JpegColorSpace::Grayscale
            .write_file_header(&mut natural)
            .unwrap();
        let mut expected = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
        expected.extend(JFIF_APP0);
        assert_eq!(natural.into_bytes(), expected);

        let mut rgb = MarkerWriter::default();
        JpegColorSpace::Rgb.write_file_header(&mut rgb).unwrap();
        let mut expected = vec![0xff, 0xd8, 0xff, 0xee, 0x00, 0x0e];
        expected.extend(ADOBE_APP14_RGB);
        assert_eq!(rgb.into_bytes(), expected);

        let mut unknown = MarkerWriter::default();
        JpegColorSpace::Unknown
            .write_file_header(&mut unknown)
            .unwrap();
        assert_eq!(unknown.into_bytes(), vec![0xff, 0xd8]);
    }

    #[test]
    fn rgb_to_ycc_matches_the_fixed_point_reference() {
        // Hand-checked against jccolor.c's table values for the primaries and
        // two mixed colours.
        let mut samples = vec![
            0u16, 0, 0, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255, 17, 200, 240,
        ];
        rgb_to_ycc(&mut samples, 8);
        assert_eq!(
            &samples[..],
            &[
                0, 128, 128, // black
                255, 128, 128, // white
                76, 85, 255, // red
                150, 44, 21, // green
                29, 255, 107, // blue
                150, 179, 33, // mixed
            ]
        );
    }

    /// The vector paths of the 4:4:4 conversion must reproduce the scalar twin
    /// bit for bit, including every tail length the eight-pixel kernel leaves.
    #[test]
    fn ybr_to_rgb_matches_the_scalar_kernel_on_every_tail() {
        // Sequential JPEG decodes 8- and 12-bit precision only; wider samples
        // do not fit the 16-bit lane coefficients.
        for precision in [8u8, 12] {
            let max = (1 << precision) - 1;
            let center = 1 << (precision - 1);
            for pixels in 1..30 {
                let mut samples: Vec<u16> = (0..pixels * 3)
                    .map(|i| ((i * 4051 + (i / 5) * 379) & max as usize) as u16)
                    .collect();
                let mut expected = samples.clone();
                ybr_to_rgb_scalar(&mut expected, center, max);
                ybr_to_rgb(&mut samples, precision);
                assert_eq!(samples, expected, "precision={precision} pixels={pixels}");
            }
        }
    }
}
