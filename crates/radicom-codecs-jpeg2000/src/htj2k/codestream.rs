//! HTJ2K codestream assembly and parsing (ISO/IEC 15444-15).
//!
//! The tile geometry, wavelet transform and DICOM frame adapter are shared
//! with the classic JPEG 2000 codestream; only the packet headers and
//! code-block coder differ.

use std::sync::OnceLock;

use crate::geometry::{CodeBlock, Component};
use crate::marker::{
    write_cap, write_eoc, write_soc, write_sod, Cod, CodingStyle, MainHeader, QStep, Quantization,
    Siz, SizComp, Sot, COM, EOC, SOD, SOT, TLM,
};
use crate::quantization::{bit_plane_depth, subband_index};
use crate::wavelet;

use super::cleanup::{encode_cleanup, CleanupDecoder, CleanupEncoder};
use super::packet::{decode_ht_packet, encode_ht_packet};
use super::quant::{
    cap_ccap, create_openjph_steps, create_quality_steps, decode_delta, irrev_delta_inv_f32, kmax,
    openjph_reversible_exponents, quantize,
};

const CODE_BLOCK: i32 = 64;
const GUARD_BITS: u8 = 1;
const ICT_R: f32 = 0.299;
const ICT_G: f32 = 0.587;
const ICT_B: f32 = 0.114;
const ICT_CB: f32 = (0.5f64 / (1.0 - ICT_B as f64)) as f32;
const ICT_CR: f32 = (0.5f64 / (1.0 - ICT_R as f64)) as f32;

#[cfg(target_arch = "aarch64")]
#[path = "codestream_neon.rs"]
mod neon;
mod reconstruction;
#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
mod rgb8;
use reconstruction::{BandSample, Block};

/// Encoder settings shared by the codestream and DICOM frame layers.
pub(crate) struct EncodeOptions {
    pub(crate) progression: u8,
    pub(crate) reversible: bool,
    pub(crate) levels: i32,
    pub(crate) mct: bool,
    /// 1..=100 selects an explicit irreversible quality; 0 keeps the default.
    pub(crate) quality: u32,
    pub(crate) insert_tlm: bool,
}

impl EncodeOptions {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !(0..=32).contains(&self.levels) {
            return Err("invalid decomposition level count".into());
        }
        if self.quality > 100 {
            return Err("HTJ2K quality must be between 1 and 100".into());
        }
        if self.progression >= 3 {
            return Err(
                "PCRL and CPRL progression orders are not implemented by the HTJ2K codec".into(),
            );
        }
        Ok(())
    }
}

/// Encodes one HTJ2K tile.
pub(crate) fn encode(
    components: &mut [Component],
    options: &EncodeOptions,
) -> Result<Vec<u8>, String> {
    if components.is_empty() {
        return Err("no components to encode".into());
    }
    options.validate()?;
    let mct = options.mct && components.len() >= 3;
    let planes = if options.reversible {
        if mct {
            forward_rct(components);
        }
        Vec::new()
    } else {
        let precision = components[0].precision;
        // OpenJPH normalises the signed samples to [-0.5, 0.5) in single precision.
        let mul = (1.0f64 / (1u64 << precision) as f64) as f32;
        let mut planes: Vec<Vec<f32>> = components
            .iter_mut()
            .map(|component| {
                let integers = std::mem::take(&mut component.coefficients);
                let plane =
                    crate::scratch::collect(integers.iter().map(|&value| value as f32 * mul));
                crate::scratch::recycle(integers);
                plane
            })
            .collect();
        if mct {
            forward_ict_f32(&mut planes);
        }
        planes
    };
    encode_planes(components, options, planes, &[])
}

/// Encodes interleaved unsigned RGB8 with MCT.
///
/// # Safety
///
/// The caller must have checked `simd_available()`; `rgb8` then selects the
/// AVX2 or NEON transform backend.
pub(crate) unsafe fn encode_rgb8(
    bytes: &[u8],
    width: usize,
    height: usize,
    options: &EncodeOptions,
) -> Result<Vec<u8>, String> {
    options.validate()?;
    let area = crate::geometry::checked_total(width as u64, height as u64, 3)? as usize;
    let (pixels, tail) = bytes.as_chunks::<3>();
    if area == 0 || pixels.len() != area || !tail.is_empty() {
        return Err("component sample count does not match the image size".into());
    }
    debug_assert!(options.mct);
    let component = |index, coefficients| {
        Component::with_coefficients(
            index,
            0,
            0,
            width as i32,
            height as i32,
            options.levels,
            8,
            false,
            coefficients,
        )
    };
    if options.reversible {
        // SAFETY: the caller checked that a vector backend is available.
        let (planes, empty) = unsafe { rgb8::reversible(pixels) };
        let mut components: Vec<_> = planes
            .into_iter()
            .enumerate()
            .map(|(index, plane)| component(index, plane))
            .collect();
        encode_planes(&mut components, options, Vec::new(), &empty)
    } else {
        // SAFETY: the caller checked that a vector backend is available.
        let (planes, empty) = unsafe { rgb8::irreversible(pixels) };
        let mut components: Vec<_> = (0..3).map(|index| component(index, Vec::new())).collect();
        encode_planes(&mut components, options, planes.into(), &empty)
    }
}

pub(crate) fn encode_irreversible_mono(
    component: Component,
    options: &EncodeOptions,
    plane: Vec<f32>,
) -> Result<Vec<u8>, String> {
    debug_assert!(!options.reversible);
    options.validate()?;
    encode_planes(&mut [component], options, vec![plane], &[])
}

fn encode_planes(
    components: &mut [Component],
    options: &EncodeOptions,
    irreversible_planes: Vec<Vec<f32>>,
    empty: &[bool],
) -> Result<Vec<u8>, String> {
    let comment = encoder_comment()?;
    let mut irreversible_planes = crate::scratch::Planes(irreversible_planes);
    let levels = options.levels;
    let reversible = options.reversible;
    let progression = options.progression;
    let precision = components[0].precision;
    let mct = u8::from(options.mct && components.len() >= 3);
    let is_empty = |index| empty.get(index) == Some(&true);
    for (index, component) in components.iter_mut().enumerate() {
        if component.levels != levels {
            return Err("components disagree on the decomposition level count".into());
        }
        component.build_code_blocks(CODE_BLOCK, CODE_BLOCK, None)?;
        if is_empty(index) {
            continue;
        }
        if reversible {
            let layout = wavelet::HtWaveletLayout::new(
                component.width as usize,
                component.height as usize,
                levels as u8,
            );
            layout.forward_53(&mut component.coefficients)?;
        } else {
            wavelet::forward_97_openjph(
                &mut irreversible_planes[index],
                component.width as usize,
                component.height as usize,
                levels as u8,
                wavelet::simd_available(),
            )?;
        }
    }

    let (steps, encoded_steps, quant_style, guard_bits) = if reversible {
        // OpenJPH's reversible table: the exponent follows the component
        // precision (plus one bit for the reversible colour transform) and the
        // 5/3 bibo gains; the guard bits follow from the magnitude bound.
        let (exponents, guard_bits) =
            openjph_reversible_exponents(levels as u8, precision, mct != 0);
        let encoded: Vec<u16> = exponents.iter().map(|&e| u16::from(e) << 11).collect();
        let steps: Vec<QStep> = exponents
            .iter()
            .map(|&exponent| QStep {
                exponent,
                mantissa: 0,
            })
            .collect();
        (steps, encoded, 0u8, guard_bits)
    } else {
        let encoded = if options.quality == 0 {
            create_openjph_steps(levels as u8, precision, -1.0)
        } else {
            create_quality_steps(levels as u8, precision, options.quality)
        };
        let steps: Vec<QStep> = encoded
            .iter()
            .map(|&value| QStep {
                exponent: (value >> 11) as u8,
                mantissa: value & 0x07FF,
            })
            .collect();
        (steps, encoded, 2u8, GUARD_BITS)
    };

    let width = components[0].width;
    let height = components[0].height;
    let siz = Siz {
        rsiz: 0x4000,
        xsiz: width as u32,
        ysiz: height as u32,
        xosiz: 0,
        yosiz: 0,
        xtsiz: width as u32,
        ytsiz: height as u32,
        xtosiz: 0,
        ytosiz: 0,
        comps: components
            .iter()
            .map(|component| SizComp {
                ssiz: (component.precision - 1) | if component.signed { 0x80 } else { 0 },
                xrsiz: 1,
                yrsiz: 1,
            })
            .collect(),
    };
    let cod = Cod {
        scod: 0,
        progression,
        layers: 1,
        mct,
        style: CodingStyle {
            decompositions: levels as u8,
            code_block_width: 4,
            code_block_height: 4,
            style: 0x40,
            transform: u8::from(reversible),
            precincts: Vec::new(),
        },
    };
    let quant = Quantization {
        guard_bits,
        style: quant_style,
        steps,
    };
    let cap = cap_ccap(&encoded_steps, levels as u8, reversible, guard_bits);
    let tile_parts = levels as usize + 1;
    let mut output = Vec::new();
    write_soc(&mut output);
    siz.write(&mut output);
    write_cap(&mut output, cap);
    cod.write(&mut output);
    quant.write(&mut output);
    write_com(&mut output, comment);
    // The first Ptlm starts after the marker, Ltlm, Ztlm, Stlm and Ttlm.
    let tlm_lengths = options.insert_tlm.then(|| {
        let first_length = output.len() + 8;
        write_tile_part_lengths(&mut output, &[0; 33][..tile_parts]);
        first_length
    });

    // OpenJPH's `set_tilepart_divisions(resolutions = true)` starts a new tile
    // part at every resolution, so the tile data is collected per resolution.
    let mut coefficients = Vec::new();
    let mut encoder = CleanupEncoder::default();
    for resolution in 0..=levels {
        let start = output.len();
        Sot {
            tile: 0,
            length: 0,
            part: resolution as u8,
            parts: tile_parts as u8,
        }
        .write(&mut output);
        write_sod(&mut output);
        for (component_index, component) in components.iter_mut().enumerate() {
            let precincts = component.precincts_including_empty(resolution);
            let plane_width = component.width as usize;
            for precinct in precincts {
                if is_empty(component_index) {
                    let bands = component
                        .bands_mut(resolution, precinct)
                        .ok_or_else(|| "missing precinct geometry".to_string())?;
                    encode_ht_packet(bands, &mut output);
                    continue;
                }
                if reversible {
                    let layout = wavelet::HtWaveletLayout::new(
                        plane_width,
                        component.height as usize,
                        levels as u8,
                    );
                    let plane = std::mem::take(&mut component.coefficients);
                    let bands = component
                        .bands_mut(resolution, precinct)
                        .ok_or_else(|| "missing precinct geometry".to_string())?;
                    for band in bands.iter_mut() {
                        let index = subband_index(resolution, band.orientation).max(0) as usize;
                        let encoded = encoded_steps.get(index).copied().unwrap_or(0);
                        let subband_bits = bit_plane_depth(encoded, guard_bits);
                        let k_max = subband_bits.max(1);
                        let missing = (k_max - 1).max(0) as u32;
                        let shift = (31 - k_max).clamp(0, 30) as u32;
                        let rows = layout.band_rows(resolution as u8, band.orientation);
                        for block in band.code_blocks.iter_mut() {
                            encode_block(
                                block,
                                &plane,
                                &rows,
                                missing,
                                shift,
                                &mut coefficients,
                                &mut encoder,
                            )?;
                        }
                    }
                    encode_ht_packet(bands, &mut output);
                    component.coefficients = plane;
                } else {
                    let plane = irreversible_planes
                        .get(component_index)
                        .ok_or_else(|| "missing irreversible plane".to_string())?;
                    let bands = component
                        .bands_mut(resolution, precinct)
                        .ok_or_else(|| "missing precinct geometry".to_string())?;
                    for band in bands.iter_mut() {
                        let index = subband_index(resolution, band.orientation).max(0) as usize;
                        let encoded = encoded_steps.get(index).copied().unwrap_or(0);
                        let k_max = kmax(encoded, guard_bits).max(1);
                        let delta_inv = irrev_delta_inv_f32(encoded, band.orientation, k_max);
                        let missing = (k_max - 1).max(0) as u32;
                        for block in band.code_blocks.iter_mut() {
                            encode_block_irreversible(
                                block,
                                plane,
                                plane_width,
                                missing,
                                delta_inv,
                                &mut coefficients,
                                &mut encoder,
                            )?;
                        }
                    }
                    encode_ht_packet(bands, &mut output);
                }
            }
        }
        let length = u32::try_from(output.len() - start)
            .map_err(|_| "HTJ2K tile part exceeds its 32-bit length")?
            .to_be_bytes();
        output[start + 6..start + 10].copy_from_slice(&length);
        if let Some(first_length) = tlm_lengths {
            let offset = first_length + 6 * resolution as usize;
            output[offset..offset + 4].copy_from_slice(&length);
        }
    }
    write_eoc(&mut output);
    Ok(output)
}

fn encoder_comment() -> Result<&'static str, String> {
    const DEFAULT: &str = concat!("radicom-codecs ", env!("CARGO_PKG_VERSION"));
    static COMMENT: OnceLock<Result<String, &str>> = OnceLock::new();
    COMMENT
        .get_or_init(|| match std::env::var("RADICOM_HTJ2K_COM") {
            Ok(text) if text.is_ascii() && text.len() <= usize::from(u16::MAX) - 4 => Ok(text),
            Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
                Err("RADICOM_HTJ2K_COM must contain at most 65531 ASCII bytes")
            }
            Err(std::env::VarError::NotPresent) => Ok(DEFAULT.to_owned()),
        })
        .as_deref()
        .map_err(|&error| error.to_owned())
}

/// Writes the encoder identification in a text COM segment.
fn write_com(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&COM.to_be_bytes());
    out.extend_from_slice(&((text.len() + 4) as u16).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // Rcom: general use (Latin)
    out.extend_from_slice(text.as_bytes());
}

/// Writes OpenJPH's TLM segment: one entry per tile part, each with a 2-byte
/// tile index and a 4-byte tile-part length (`Ztlm = 0`, `Stlm = 0x60`).
fn write_tile_part_lengths(out: &mut Vec<u8>, lengths: &[u32]) {
    out.extend_from_slice(&TLM.to_be_bytes());
    out.extend_from_slice(&((4 + 6 * lengths.len()) as u16).to_be_bytes());
    out.push(0x00);
    out.push(0x60);
    for &length in lengths {
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&length.to_be_bytes());
    }
}

/// True when every scaled magnitude of a code block stays below the first coded
/// bit-plane, so the block carries no cleanup data at all.
#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
fn below_coding_plane(
    plane: &[f32],
    stride: usize,
    width: usize,
    height: usize,
    delta_inv: f32,
    missing: u32,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        // SAFETY: callers enter only after `wavelet::simd_available()`.
        unsafe { below_coding_plane_avx2(plane, stride, width, height, delta_inv, missing) }
    }
    #[cfg(target_arch = "aarch64")]
    {
        neon::below_coding_plane(plane, stride, width, height, delta_inv, missing)
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn below_coding_plane_avx2(
    plane: &[f32],
    stride: usize,
    width: usize,
    height: usize,
    delta_inv: f32,
    missing: u32,
) -> bool {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;
    // A strictly smaller scaled magnitude rounds below the first coded bit,
    // regardless of whether a half-way tie at the boundary rounds up or down.
    let threshold = (1u32 << (30 - missing)) as f32 - 0.5;
    let sign = _mm256_set1_epi32(i32::MIN);
    for y in 0..height {
        let row = &plane[y * stride..][..width];
        let (groups, tail) = row.as_chunks::<8>();
        let mut max = _mm256_setzero_si256();
        for g in groups {
            // SAFETY: Each group holds exactly eight floats.
            let v = unsafe { _mm256_loadu_ps(g.as_ptr()) };
            // Nonnegative IEEE float words sort in integer order. NaN remains
            // above infinity and makes the final ordered comparison fail.
            max = _mm256_max_epi32(max, _mm256_andnot_si256(sign, _mm256_castps_si256(v)));
        }
        let scaled = _mm256_mul_ps(_mm256_castsi256_ps(max), _mm256_set1_ps(delta_inv));
        if _mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LT_OQ>(
            scaled,
            _mm256_set1_ps(threshold),
        )) != 255
            || !tail.iter().all(|&v| v.abs() * delta_inv < threshold)
        {
            return false;
        }
    }
    true
}

fn encode_block_irreversible(
    block: &mut CodeBlock,
    plane: &[f32],
    plane_width: usize,
    missing: u32,
    delta_inv: f32,
    coefficients: &mut Vec<i32>,
    encoder: &mut CleanupEncoder,
) -> Result<(), String> {
    let width = block.width.max(0) as usize;
    let height = block.height.max(0) as usize;
    block.total_passes = 0;
    block.zero_bitplanes = 0;
    block.data.clear();
    if width == 0 || height == 0 {
        return Ok(());
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    if width >= 16 && missing <= 30 && wavelet::simd_available() {
        let start = block.y0 as usize * plane_width + block.x0 as usize;
        // A strictly smaller scaled magnitude rounds below the first coded bit,
        // so the block emits no cleanup segment. The code block lies within the
        // plane.
        if below_coding_plane(
            &plane[start..],
            plane_width,
            width,
            height,
            delta_inv,
            missing,
        ) {
            return Ok(());
        }
        // The quantizing cleanup coder is vectorized on every kernel
        // architecture, and `missing == 30` leaves nothing to quantize, so the
        // block stays empty there.
        if missing < 30 {
            if let Some(data) = super::cleanup::encode_quantized_plane(
                encoder,
                &plane[start..],
                width,
                height,
                plane_width,
                delta_inv,
                missing,
            ) {
                block.data = data;
                block.total_passes = 1;
                block.zero_bitplanes = missing as u8;
            }
        }
        return Ok(());
    }
    coefficients.resize(width * height, 0);
    for (y, row) in coefficients.chunks_exact_mut(width).enumerate() {
        let start = (block.y0 as usize + y) * plane_width + block.x0 as usize;
        quantize(&plane[start..start + width], row, delta_inv);
    }
    if irreversible_block_is_empty(coefficients, missing) {
        return Ok(());
    }
    block.data = encode_cleanup(encoder, coefficients, width, height, missing)?;
    block.total_passes = 1;
    block.zero_bitplanes = missing.min(255) as u8;
    Ok(())
}
/// OpenJPH's zero-block test is `max_val < 1 << (31 - K_max)`, where `max_val`
/// is the OR of the magnitudes: any coefficient below the first coded bit-plane
/// is effectively zero, so such blocks are omitted from the packet instead of
/// being emitted as an all-zero cleanup segment.
fn irreversible_block_is_empty(coefficients: &[i32], missing: u32) -> bool {
    let zero_limit = 1u32.checked_shl(30 - missing).unwrap_or(u32::MAX);
    coefficients
        .iter()
        .all(|&value| ((value & 0x7FFF_FFFF) as u32) < zero_limit)
}
fn encode_block(
    block: &mut CodeBlock,
    plane: &[i32],
    rows: &wavelet::HtBandRows,
    missing: u32,
    shift: u32,
    coefficients: &mut Vec<i32>,
    encoder: &mut CleanupEncoder,
) -> Result<(), String> {
    let width = block.width.max(0) as usize;
    let height = block.height.max(0) as usize;
    block.total_passes = 0;
    block.zero_bitplanes = 0;
    block.data.clear();
    if width == 0 || height == 0 {
        return Ok(());
    }
    let (start, stride) = rows.block(block.x0 as usize, block.y0 as usize);

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    if width >= 16 && missing < 30 && wavelet::simd_available() {
        if plane[start..]
            .chunks(stride)
            .take(height)
            .all(|row| row[..width].iter().fold(0, |bits, &value| bits | value) == 0)
        {
            return Ok(());
        }
        if let Some(data) = super::cleanup::encode_reversible_plane(
            encoder,
            &plane[start..],
            width,
            height,
            stride,
            shift,
            missing,
        )? {
            block.data = data;
            block.total_passes = 1;
            block.zero_bitplanes = missing.min(255) as u8;
        }
        return Ok(());
    }
    coefficients.resize(width * height, 0);
    let mut any = false;
    for (y, row) in coefficients.chunks_exact_mut(width).enumerate() {
        let start = start + y * stride;
        for (&value, out) in plane[start..start + width].iter().zip(row) {
            any |= value != 0;
            let magnitude = value.unsigned_abs() << shift;
            *out = (magnitude | (value as u32 & 0x8000_0000)) as i32;
        }
    }
    if !any {
        return Ok(());
    }
    block.data = encode_cleanup(encoder, coefficients, width, height, missing)?;
    block.total_passes = 1;
    block.zero_bitplanes = missing.min(255) as u8;
    Ok(())
}

/// Decodes one HTJ2K codestream into integer component samples.
#[cfg(test)]
pub(crate) fn decode(
    data: &[u8],
    expected_progression: Option<u8>,
) -> Result<Vec<Component>, String> {
    Ok(decode_planes(data, expected_progression, false, None)?.into_samples())
}

pub(crate) struct ReconstructedPlanes {
    pub(crate) components: Vec<Component>,
    pub(crate) mct: bool,
    pub(crate) reversible: bool,
    pub(crate) deferred_last_53: bool,
}

pub(crate) fn decode_planes(
    data: &[u8],
    expected_progression: Option<u8>,
    defer_packing: bool,
    destination: Option<(&crate::frame::Layout, &mut Vec<Vec<u8>>)>,
) -> Result<ReconstructedPlanes, String> {
    let (header, mut offset) = MainHeader::parse(data)?;
    if header.cod.style.style & 0x40 == 0 {
        return Err("codestream is not HTJ2K (COD style 0x40 is missing)".into());
    }
    if header.cod.style.style & 0xB7 != 0 {
        return Err("unsupported HTJ2K code-block style bits".into());
    }
    // The HT cleanup coder ignores the per-component style; validate every COC
    // override the same way as COD so a component without the HT bit (or with an
    // unsupported style bit) is rejected instead of silently mis-decoded.
    for index in 0..header.siz.comps.len() {
        let style = header.coding_style(index);
        if style.style & 0x40 == 0 {
            return Err("HTJ2K codestream has a component without the HT code-block style".into());
        }
        if style.style & 0xB7 != 0 {
            return Err("unsupported HTJ2K code-block style bits".into());
        }
        if style.transform != header.cod.style.transform {
            return Err("HTJ2K per-component transform differs from COD".into());
        }
    }
    if header.cod.scod & 1 != 0
        || header
            .cocs
            .iter()
            .any(|coc| !coc.style.precincts.is_empty())
    {
        return Err("HTJ2K codestreams with explicit precincts are not supported".into());
    }
    if header.cod.progression >= 3 {
        return Err(
            "PCRL and CPRL progression orders are not implemented by the HTJ2K codec".into(),
        );
    }
    if header.cod.layers != 1 {
        // Multi-layer HTJ2K needs SigProp/MagRef refinement passes, which
        // OpenJPH also rejects (`0x00030053`); no reference encoder emits them.
        return Err(format!(
            "HTJ2K quality layers are limited to 1, this codestream has {}",
            header.cod.layers
        ));
    }
    if let Some(expected) = expected_progression {
        if header.cod.progression != expected {
            return Err(format!(
                "HTJ2K codestream progression is {} but {} is required",
                header.cod.progression, expected
            ));
        }
    }
    let reversible = header.cod.style.transform == 1;
    if header.cod.mct > 1 {
        return Err("unsupported multiple component transform value".into());
    }
    if header.cod.mct != 0 && header.siz.comps.len() < 3 {
        return Err("multiple component transform requires at least three components".into());
    }
    if header
        .siz
        .comps
        .iter()
        .any(|comp| comp.xrsiz != 1 || comp.yrsiz != 1)
    {
        return Err("subsampled HTJ2K components are not supported".into());
    }
    if header.siz.xosiz != 0 || header.siz.yosiz != 0 {
        return Err("HTJ2K image offsets are not supported".into());
    }
    let width = u64::from(header.siz.xsiz) - u64::from(header.siz.xosiz);
    let height = u64::from(header.siz.ysiz) - u64::from(header.siz.yosiz);
    if width > i32::MAX as u64 || height > i32::MAX as u64 {
        return Err("HTJ2K image dimensions exceed the supported range".into());
    }
    if header.siz.xtsiz < header.siz.xsiz || header.siz.ytsiz < header.siz.ysiz {
        return Err("multi-tile HTJ2K codestreams are not supported".into());
    }
    let area = crate::geometry::checked_total(width, height, header.siz.comps.len())? as usize;
    let levels = i32::from(header.cod.style.decompositions);
    let (code_block_width, code_block_height) = header.cod.style.code_block_size()?;
    // A single implicit precinct supplies all three detail bands together.
    // Keep the low-pass plane compact when the full plane exceeds the cache.
    // The direct-stripe reconstruction is still x86-only: it needs
    // `reconstruction::Stripes` and the frame stripe writers, so AArch64 keeps
    // the whole plane and lets the caller pack from `components`.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let striped_rgb = reversible
        && header.siz.comps.len() == 3
        && header
            .siz
            .comps
            .iter()
            .all(|c| c.precision() == 8 && !c.signed())
        && destination
            .as_ref()
            .is_some_and(|(layout, _)| layout.components == 3);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let striped = destination.is_some()
        && ((header.siz.comps.len() == 1 && header.cod.mct == 0) || striped_rgb)
        && (1..=16).contains(&levels)
        && (64..=32768).contains(&width)
        && height <= 32768
        && height > 2 * u64::from(code_block_height)
        && area >= 256 * 1024
        && wavelet::simd_available();
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    let striped = {
        // `area` has already bounded the total sample count above.
        let _ = (destination, area);
        false
    };
    let (plane_width, plane_height, plane_levels) = if striped {
        (width.div_ceil(2), height.div_ceil(2), levels - 1)
    } else {
        (width, height, levels)
    };
    let plane_area = (plane_width * plane_height) as usize;
    let mut components = Vec::with_capacity(header.siz.comps.len());
    for (index, comp) in header.siz.comps.iter().enumerate() {
        if comp.xrsiz != 1 || comp.yrsiz != 1 {
            return Err("subsampled HTJ2K components are not supported".into());
        }
        let mut component = Component::with_coefficients(
            index,
            0,
            0,
            width as i32,
            height as i32,
            levels,
            comp.precision(),
            comp.signed(),
            if reversible {
                crate::scratch::zeroed(plane_area)
            } else {
                Vec::new()
            },
        );
        component.build_code_blocks(code_block_width as i32, code_block_height as i32, None)?;
        components.push(component);
    }

    let mut tile_parts = Vec::new();
    loop {
        if offset + 2 > data.len() {
            return Err("truncated HTJ2K codestream before SOT".into());
        }
        let marker = u16::from_be_bytes([data[offset], data[offset + 1]]);
        if marker == EOC {
            break;
        }
        if marker != SOT {
            return Err(format!(
                "unexpected marker 0x{marker:04X} before HTJ2K tile data"
            ));
        }
        let sot_start = offset;
        if offset + 12 > data.len() {
            return Err("truncated HTJ2K SOT segment".into());
        }
        let sot = Sot::parse(&data[offset + 4..offset + 12])?;
        if sot.tile != 0 {
            return Err("only tile 0 is supported".into());
        }
        if sot.length != 0 && sot.length < 14 {
            return Err("tile-part length is shorter than its SOT and SOD segments".into());
        }
        offset += 12;
        if offset + 2 > data.len() {
            return Err("truncated HTJ2K tile-part before SOD".into());
        }
        if u16::from_be_bytes([data[offset], data[offset + 1]]) != SOD {
            return Err("missing SOD marker".into());
        }
        offset += 2;
        let end = if sot.length != 0 {
            sot_start
                .checked_add(sot.length as usize)
                .ok_or_else(|| "tile-part length overflow".to_string())?
        } else {
            // Psot=0 means "the tile-part runs to EOC", so it can only be the
            // last tile-part of the codestream.
            let position = find_next_tile_marker(data, offset)?;
            if u16::from_be_bytes([data[position], data[position + 1]]) != EOC {
                return Err("a zero-length HTJ2K tile-part must be the last one".into());
            }
            position
        };
        if end > data.len() || end < offset {
            return Err("tile-part extends past the codestream".into());
        }
        tile_parts.push(&data[offset..end]);
        offset = end;
    }
    // Older fo-dicom HTJ2K files can contain unused buffer capacity after EOC.
    // The marker loop requires EOC at a validated tile-part boundary.
    if tile_parts.is_empty() {
        return Err("codestream has no tile-part".into());
    }

    let synthesis = wavelet::HtWaveletLayout::new(
        plane_width as usize,
        plane_height as usize,
        plane_levels as u8,
    );
    // Declared before the stripes that may borrow from it, so it outlives them.
    let joined = std::cell::OnceCell::new();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let mut destination = destination;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let mut rgb_channels = Vec::new();
    let mut parts = tile_parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .peekable();
    let mut tile_data = parts.next().unwrap_or_default();
    let mut cleanup = CleanupDecoder::default();
    for resolution in 0..=levels {
        for component in components.iter_mut() {
            let precincts = component.precincts_including_empty(resolution);
            for precinct in precincts {
                if tile_data.is_empty() {
                    tile_data = parts.next().unwrap_or_default();
                }
                let bands = component.bands(resolution, precinct);
                let (consumed, decoded) = match decode_ht_packet(tile_data, bands) {
                    // Preserve decoding of older streams that split a packet across
                    // tile parts. Ordinary packets borrow their payload directly.
                    Err(_) if parts.peek().is_some() => {
                        tile_data = joined.get_or_init(|| {
                            std::iter::once(tile_data)
                                .chain(parts.by_ref())
                                .collect::<Vec<_>>()
                                .concat()
                        });
                        decode_ht_packet(tile_data, bands)?
                    }
                    result => result?,
                };
                tile_data = &tile_data[consumed..];
                let quant = header.quantization(component.index);
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                if striped && resolution == levels {
                    let (layout, bytes) = destination
                        .as_mut()
                        .ok_or("missing HTJ2K stripe destination")?;
                    if striped_rgb {
                        if component.width as usize != layout.width
                            || component.height as usize != layout.height
                        {
                            return Err("codestream layout does not match destination".into());
                        }
                    } else {
                        crate::frame::validate_components(std::slice::from_ref(component), layout)?;
                    }
                    if reversible {
                        let mut low = std::mem::take(&mut component.coefficients);
                        synthesis.inverse_53(&mut low, false)?;
                        let stripes = reconstruction::Stripes::new(
                            component,
                            decoded,
                            quant,
                            low,
                            code_block_height as usize,
                            layout,
                        );
                        if striped_rgb {
                            rgb_channels.push(stripes);
                        } else {
                            stripes.write_mono(layout, component.precision, &mut cleanup, bytes)?;
                        }
                    } else {
                        let mut low = component
                            .irreversible
                            .take()
                            .ok_or("missing irreversible plane")?;
                        synthesis.inverse_97(&mut low)?;
                        reconstruction::Stripes::new(
                            component,
                            decoded,
                            quant,
                            low,
                            code_block_height as usize,
                            layout,
                        )
                        .write_mono(
                            layout,
                            component.precision,
                            &mut cleanup,
                            bytes,
                        )?;
                    }
                    continue;
                }
                let mut decoded = decoded.into_iter().peekable();
                if reversible {
                    let mut plane = std::mem::take(&mut component.coefficients);
                    for band in component.bands(resolution, precinct) {
                        let index = subband_index(resolution, band.orientation).max(0) as usize;
                        let step = quant.step(index).unwrap_or(QStep {
                            exponent: 0,
                            mantissa: 0,
                        });
                        let encoded = (u16::from(step.exponent) << 11) | (step.mantissa & 0x07FF);
                        let shift = i32::scale(encoded, quant.guard_bits, band.orientation);
                        let rows = synthesis.band_rows(resolution as u8, band.orientation);
                        for block in &band.code_blocks {
                            let item = match decoded.next_if(|item| item.index == block.index) {
                                Some(item) => item,
                                None => continue,
                            };
                            let (start, stride) = rows.block(block.x0 as usize, block.y0 as usize);
                            Block::new(block, item, shift).decode(
                                &mut plane[start..],
                                stride,
                                &mut cleanup,
                            )?;
                        }
                    }
                    component.coefficients = plane;
                } else {
                    let mut plane = component
                        .irreversible
                        .take()
                        .unwrap_or_else(|| crate::scratch::zeroed(plane_area));
                    for band in component.bands(resolution, precinct) {
                        let index = subband_index(resolution, band.orientation).max(0) as usize;
                        let step = quant.step(index).unwrap_or(QStep {
                            exponent: 0,
                            mantissa: 0,
                        });
                        let encoded = (u16::from(step.exponent) << 11) | (step.mantissa & 0x07FF);
                        let delta = f32::scale(encoded, quant.guard_bits, band.orientation);
                        let rows = synthesis.band_rows(resolution as u8, band.orientation);
                        for block in &band.code_blocks {
                            let item = match decoded.next_if(|item| item.index == block.index) {
                                Some(item) => item,
                                None => continue,
                            };
                            let (start, stride) = rows.block(block.x0 as usize, block.y0 as usize);
                            Block::new(block, item, delta).decode(
                                &mut plane[start..],
                                stride,
                                &mut cleanup,
                            )?;
                        }
                    }
                    component.irreversible = Some(plane);
                }
            }
        }
    }
    if !tile_data.is_empty() || parts.next().is_some() {
        return Err("HTJ2K tile data has trailing bytes".into());
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if striped && striped_rgb {
        let (layout, bytes) = destination.ok_or("missing HTJ2K stripe destination")?;
        crate::frame::validate_components(&components, layout)?;
        let mut rgb = Vec::new();
        reconstruction::write_rgb(
            rgb_channels
                .try_into()
                .map_err(|_| "missing HTJ2K RGB stripe")?,
            layout,
            &mut cleanup,
            header.cod.mct != 0,
            &mut rgb,
        )?;
        bytes.push(rgb);
    }

    let deferred_last_53 = defer_packing
        && reversible
        && synthesis.can_defer_last_53()
        && match components.len() {
            1 => header.cod.mct == 0,
            3 => components.iter().all(|c| c.precision == 8 && !c.signed),
            _ => false,
        };
    for component in components.iter_mut() {
        if striped {
            continue;
        } else if reversible {
            synthesis.inverse_53(&mut component.coefficients, deferred_last_53)?;
            component.samples = std::mem::take(&mut component.coefficients);
        } else {
            let plane = component
                .irreversible
                .as_mut()
                .ok_or_else(|| "missing irreversible plane".to_string())?;
            synthesis.inverse_97(plane)?;
        }
    }
    Ok(ReconstructedPlanes {
        components,
        mct: header.cod.mct != 0,
        reversible,
        deferred_last_53,
    })
}

impl ReconstructedPlanes {
    pub(crate) fn into_samples(mut self) -> Vec<Component> {
        debug_assert!(!self.deferred_last_53);
        if self.mct {
            if self.reversible {
                crate::codestream::inverse_rct(&mut self.components);
            } else {
                inverse_ict(&mut self.components);
            }
        }
        for component in &mut self.components {
            if let Some(plane) = &component.irreversible {
                let scale = (1u32 << component.precision) as f32;
                component.samples.resize(plane.len(), 0);
                super::quant::scale_and_round::<false>(plane, &mut component.samples, scale);
            }
        }
        self.components
    }
}

fn find_next_tile_marker(data: &[u8], start: usize) -> Result<usize, String> {
    let mut position = start;
    while position + 1 < data.len() {
        if data[position] == 0xFF {
            let marker = u16::from_be_bytes([data[position], data[position + 1]]);
            if marker == SOT || marker == EOC {
                return Ok(position);
            }
        }
        position += 1;
    }
    Err("unterminated tile-part".into())
}

/// OpenJPH's irreversible colour transform, in single precision with the same
/// constants and evaluation order as `gen_ict_forward`.
fn forward_ict_f32(planes: &mut [Vec<f32>]) {
    let (red, rest) = planes.split_at_mut(1);
    let (green, blue) = rest.split_at_mut(1);
    for ((r, g), b) in red[0]
        .iter_mut()
        .zip(green[0].iter_mut())
        .zip(blue[0].iter_mut())
    {
        [*r, *g, *b] = ict_sample(*r, *g, *b);
    }
}

fn ict_sample(r: f32, g: f32, b: f32) -> [f32; 3] {
    let y = ICT_R * r + ICT_G * g + ICT_B * b;
    [y, ICT_CB * (b - y), ICT_CR * (r - y)]
}

fn forward_rct(components: &mut [Component]) {
    let [red, green, blue, ..] = components else {
        return;
    };
    for ((r, g), b) in red
        .coefficients
        .iter_mut()
        .zip(&mut green.coefficients)
        .zip(&mut blue.coefficients)
    {
        (*r, *g, *b) = ((*r + 2 * *g + *b) >> 2, *b - *g, *r - *g);
    }
}

pub(crate) const ICT_TO_RGB: [f32; 4] = {
    const KR: f64 = 0.299f32 as f64;
    const KG: f64 = 0.587f32 as f64;
    const KB: f64 = 0.114f32 as f64;
    [
        (2.0 * (1.0 - KR)) as f32,
        (2.0 * KR * (1.0 - KR) / KG) as f32,
        (2.0 * KB * (1.0 - KB) / KG) as f32,
        (2.0 * (1.0 - KB)) as f32,
    ]
};

fn inverse_ict(components: &mut [Component]) {
    let [cr_to_r, cr_to_g, cb_to_g, cb_to_b] = ICT_TO_RGB;
    let [y, cb, cr, ..] = components else { return };
    if let (Some(y), Some(cb), Some(cr)) = (
        &mut y.irreversible,
        &mut cb.irreversible,
        &mut cr.irreversible,
    ) {
        for ((y, cb), cr) in y.iter_mut().zip(cb).zip(cr) {
            let r = *y + cr_to_r * *cr;
            let g = *y - cr_to_g * *cr - cb_to_g * *cb;
            let b = *y + cb_to_b * *cb;
            (*y, *cb, *cr) = (r, g, b);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::codestream::build_components;

    fn options(components: &[Component], reversible: bool) -> EncodeOptions {
        EncodeOptions {
            progression: 0,
            reversible,
            levels: components[0].levels,
            mct: components.len() >= 3,
            quality: 0,
            insert_tlm: false,
        }
    }

    #[test]
    fn htj2k_comment_configuration() {
        const EXPECTED: &str = "RADICOM_TEST_EXPECTED_HTJ2K_COM";
        if let Ok(expected) = std::env::var(EXPECTED) {
            let mut components = build_components(vec![vec![0; 64]], 8, 8, 8, false, 1).unwrap();
            let opts = options(&components, true);
            let encoded = encode(&mut components, &opts).unwrap();

            let mut segment = vec![0xff, 0x64];
            segment.extend_from_slice(&((expected.len() + 4) as u16).to_be_bytes());
            segment.extend_from_slice(&[0, 1]);
            segment.extend_from_slice(expected.as_bytes());
            assert!(encoded
                .windows(segment.len())
                .any(|window| window == segment));
            return;
        }

        for override_text in [None, Some("OpenJPH Ver 0.32.0.")] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "htj2k::codestream::tests::htj2k_comment_configuration",
                ])
                .env(
                    EXPECTED,
                    override_text.unwrap_or(concat!("radicom-codecs ", env!("CARGO_PKG_VERSION"))),
                )
                .env_remove("RADICOM_HTJ2K_COM");
            if let Some(text) = override_text {
                child.env("RADICOM_HTJ2K_COM", text);
            }
            let output = child.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}"
            );
        }
    }

    #[test]
    fn interleaved_subbands_match_packed_transforms() {
        for (width, height, levels) in [
            (1, 19, 5),
            (31, 21, 4),
            (32, 1, 5),
            (32, 2, 16),
            (33, 3, 0),
            (49, 4, 1),
            (64, 7, 2),
            (65, 25, 4),
            (99, 97, 6),
            (65, 3, 17),
        ] {
            let layout = wavelet::HtWaveletLayout::new(width, height, levels);
            let area = width * height;
            let packed: Vec<i32> = (0..area)
                .map(|i| ((i * 197 + i * 19 % 43) % 4096) as i32 - 2048)
                .collect();
            let mut interleaved = vec![0; area];
            let mut visited = vec![false; area];
            for resolution in 0..=levels {
                let bands = crate::geometry::subband_geometries(
                    width as i32,
                    height as i32,
                    0,
                    0,
                    i32::from(levels),
                    i32::from(resolution),
                );
                for band in bands {
                    if band.width == 0 || band.height == 0 {
                        continue;
                    }
                    let (x, y) = (band.offset_x as usize, band.offset_y as usize);
                    let rows = layout.band_rows(resolution, band.orientation);
                    let (start, stride) = rows.block(x, y);
                    for dy in 0..band.height as usize {
                        for dx in 0..band.width as usize {
                            let destination = start + dy * stride + dx;
                            assert!(!visited[destination]);
                            visited[destination] = true;
                            interleaved[destination] = packed[(y + dy) * width + x + dx];
                        }
                    }
                }
            }
            assert!(visited.into_iter().all(|v| v));
            let mut a: Vec<f32> = packed.iter().map(|&x| x as f32 / 8192.0).collect();
            let mut b: Vec<f32> = interleaved.iter().map(|&x| x as f32 / 8192.0).collect();
            wavelet::inverse_97_openjph(&mut a, width, height, levels).unwrap();
            layout.inverse_97(&mut b).unwrap();
            for (&v, w) in a.iter().zip(b) {
                assert_eq!(
                    v.to_bits(),
                    w.to_bits(),
                    "9/7 at {width}x{height}, {levels} levels"
                );
            }
            let mut a = packed;
            wavelet::inverse_53(&mut a, width, height, levels, 0, 0, false).unwrap();
            let mut analyzed = a.clone();
            layout.forward_53(&mut analyzed).unwrap();
            assert_eq!(
                analyzed, interleaved,
                "forward 5/3 at {width}x{height}, {levels} levels"
            );
            layout.inverse_53(&mut interleaved, false).unwrap();
            assert_eq!(a, interleaved, "5/3 at {width}x{height}, {levels} levels");
        }
    }

    #[test]
    fn deep_single_row_subband_strides_fit_the_plane() {
        // A deep LL resolution can have one row even when width * 2^levels
        // would exceed u32. The stride passed to cleanup must fit on 32-bit hosts.
        let layout = wavelet::HtWaveletLayout::new(1 << 25, 2, 16);
        let (start, stride) = layout.band_rows(0, 0).block(0, 0);
        assert_eq!(start, 0);
        assert!(stride <= 1 << 26);
    }

    #[test]
    fn reversible_codestream_round_trips() {
        let mut components =
            build_components(vec![vec![1, 2, 3, 4, 5, 6, 7, 8, 9]], 3, 3, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let decoded = decode(&encoded, None).unwrap();
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].samples, vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn split_tile_part_payload_preserves_packet_bytes() {
        let samples: Vec<_> = (0..64).map(|i| i - 32).collect();
        let mut components = build_components(vec![samples.clone()], 8, 8, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let (_, start) = MainHeader::parse(&encoded).unwrap();
        let payload = &encoded[start + 14..encoded.len() - 2];
        for split in 0..=payload.len() {
            let mut stream = encoded[..start].to_vec();
            for (part, bytes) in [&payload[..split], &payload[split..]]
                .into_iter()
                .enumerate()
            {
                Sot {
                    tile: 0,
                    length: 14 + bytes.len() as u32,
                    part: part as u8,
                    parts: 2,
                }
                .write(&mut stream);
                write_sod(&mut stream);
                stream.extend_from_slice(bytes);
            }
            write_eoc(&mut stream);
            assert_eq!(decode(&stream, None).unwrap()[0].samples, samples);
        }
    }

    #[test]
    fn multi_code_block_and_color_round_trip() {
        let width = 128usize;
        let height = 128usize;
        let mut planes = Vec::new();
        for c in 0..3usize {
            let mut plane = vec![0i32; width * height];
            for y in 0..height {
                for x in 0..width {
                    let value = ((x * (c + 1) + y * 3 + c * 17) % 256) as i32;
                    plane[y * width + x] = value - 128;
                }
            }
            planes.push(plane);
        }
        let mut components =
            build_components(planes.clone(), width as i32, height as i32, 8, false, 5).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let decoded = decode(&encoded, None).unwrap();
        assert_eq!(decoded.len(), 3);
        for (component, plane) in decoded.iter().zip(planes.iter()) {
            assert_eq!(&component.samples, plane);
        }
    }

    #[test]
    fn irreversible_codestream_round_trips_within_tolerance() {
        let width = 64usize;
        let height = 64usize;
        let mut plane = vec![0i32; width * height];
        for y in 0..height {
            for x in 0..width {
                plane[y * width + x] = (((x * 3 + y * 5) % 256) as i32) - 128;
            }
        }
        let mut components = build_components(
            vec![plane.clone()],
            width as i32,
            height as i32,
            8,
            false,
            5,
        )
        .unwrap();
        let opts = options(&components, false);
        let encoded = encode(&mut components, &opts).unwrap();
        let decoded = decode(&encoded, None).unwrap();
        let actual = &decoded[0].samples;
        assert_eq!(actual.len(), plane.len());
        let total: i64 = plane
            .iter()
            .zip(actual)
            .map(|(a, b)| i64::from((a - b).abs()))
            .sum();
        let mean = total as f64 / plane.len() as f64;
        assert!(mean < 2.0, "mean absolute error {mean}");
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn unquantized_block_rejection_preserves_ties_and_nonfinite_values() {
        if !wavelet::simd_available() {
            return;
        }
        let (width, height, stride) = (17, 2, 23);
        for missing in [0, 22, 29, 30] {
            let cutoff = (1u32 << (30 - missing)) as f32 - 0.5;
            for sign in [-1.0, 1.0] {
                for (value, skipped) in [
                    (0.0, true),
                    (cutoff.next_down(), true),
                    (cutoff, false),
                    (cutoff.next_up(), false),
                    (f32::INFINITY, false),
                    (f32::NAN, false),
                ] {
                    for x in [0, 8, 16] {
                        let mut plane = vec![f32::NAN; stride * height];
                        for row in plane.chunks_exact_mut(stride) {
                            row[..width].fill(-0.0);
                        }
                        plane[stride + x] = sign * value * 0.5;
                        let rejected =
                            below_coding_plane(&plane, stride, width, height, 2.0, missing);
                        assert_eq!(rejected, skipped, "value {value}, x {x}, missing {missing}");
                        if rejected {
                            let mut quantized = vec![0; width];
                            quantize(&plane[stride..stride + width], &mut quantized, 2.0);
                            assert!(irreversible_block_is_empty(&quantized, missing));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn irreversible_blocks_below_the_coding_bit_plane_are_skipped() {
        // missing_msbs = K_max - 1 = 16 puts the first coded bit-plane at 14.
        let missing = 16;
        assert!(irreversible_block_is_empty(&[0, (1 << 14) - 1], missing));
        assert!(!irreversible_block_is_empty(&[0, 1 << 14], missing));
        // The sign bit must not count towards the magnitude.
        assert!(irreversible_block_is_empty(
            &[0x8000_0000u32 as i32 | ((1 << 14) - 1)],
            missing
        ));
    }

    #[test]
    fn tlm_marker_lists_one_tile_part_per_resolution() {
        let mut components = build_components(vec![vec![7i32; 64]], 8, 8, 8, false, 1).unwrap();
        let opts = EncodeOptions {
            insert_tlm: true,
            ..options(&components, true)
        };
        let encoded = encode(&mut components, &opts).unwrap();
        let position = encoded
            .windows(2)
            .position(|pair| pair == [0xFF, 0x55])
            .expect("TLM marker");
        let entries = 2; // levels + 1
        assert_eq!(
            &encoded[position + 2..position + 6],
            &[0x00, (4 + 6 * entries) as u8, 0x00, 0x60]
        );
        for part in 0..entries {
            let entry = position + 6 + 6 * part;
            assert_eq!(&encoded[entry..entry + 2], &[0x00, 0x00]);
        }
        let sot = encoded
            .windows(2)
            .position(|pair| pair == [0xFF, 0x90])
            .expect("SOT marker");
        let target = u32::from_be_bytes([
            encoded[position + 8],
            encoded[position + 9],
            encoded[position + 10],
            encoded[position + 11],
        ]);
        let length = u32::from_be_bytes([
            encoded[sot + 6],
            encoded[sot + 7],
            encoded[sot + 8],
            encoded[sot + 9],
        ]);
        assert_eq!(target, length);
        assert_eq!(encoded[sot + 11], entries as u8);
        assert_eq!(decode(&encoded, None).unwrap()[0].samples, vec![7i32; 64]);
    }

    #[test]
    fn multi_layer_codestreams_are_rejected() {
        let mut components = build_components(vec![vec![3i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let mut encoded = encode(&mut components, &opts).unwrap();
        let cod = encoded
            .windows(2)
            .position(|pair| pair == [0xFF, 0x52])
            .expect("COD marker");
        encoded[cod + 7] = 2;
        let message = decode(&encoded, None).unwrap_err();
        assert!(message.contains("quality layers"), "{message}");
    }

    #[test]
    fn quality_level_changes_the_lossy_error() {
        let width = 32usize;
        let height = 32usize;
        let mut plane = vec![0i32; width * height];
        for y in 0..height {
            for x in 0..width {
                plane[y * width + x] = (((x * 7 + y * 13) % 256) as i32) - 128;
            }
        }
        let error_for = |quality: u32| {
            let mut components = build_components(
                vec![plane.clone()],
                width as i32,
                height as i32,
                8,
                false,
                3,
            )
            .unwrap();
            let opts = EncodeOptions {
                quality,
                ..options(&components, false)
            };
            let encoded = encode(&mut components, &opts).unwrap();
            let decoded = decode(&encoded, None).unwrap();
            let total: i64 = plane
                .iter()
                .zip(&decoded[0].samples)
                .map(|(a, b)| i64::from((a - b).abs()))
                .sum();
            total as f64 / plane.len() as f64
        };
        let coarse = error_for(20);
        let fine = error_for(95);
        assert!(coarse > fine, "coarse {coarse} fine {fine}");
        assert!(fine < 2.0, "fine quality error {fine}");
    }

    fn cod_position(stream: &[u8]) -> usize {
        stream
            .windows(2)
            .position(|pair| pair == [0xFF, 0x52])
            .expect("COD marker")
    }

    fn cap_ccap_of(stream: &[u8]) -> u16 {
        let cap = stream
            .windows(2)
            .position(|pair| pair == [0xFF, 0x50])
            .expect("CAP marker");
        u16::from_be_bytes([stream[cap + 8], stream[cap + 9]])
    }

    #[test]
    fn cap_ccap_follows_precision_and_transform() {
        // Ccap is the OpenJPH magnitude bound, so it needs the full default
        // decomposition count to reach the reference bucket.
        let mut eight = build_components(vec![vec![0i32; 16]], 4, 4, 8, false, 5).unwrap();
        let opts = options(&eight, true);
        let encoded = encode(&mut eight, &opts).unwrap();
        assert_eq!(cap_ccap_of(&encoded), 0x0002);

        let sixteen_bit: Vec<i32> = (0..16).map(|i| i * 1000 - 8000).collect();
        let mut sixteen = build_components(vec![sixteen_bit.clone()], 4, 4, 16, false, 5).unwrap();
        let opts = options(&sixteen, true);
        let encoded = encode(&mut sixteen, &opts).unwrap();
        assert_eq!(cap_ccap_of(&encoded), 0x000A);

        let mut lossy = build_components(vec![sixteen_bit], 4, 4, 16, false, 5).unwrap();
        let opts = options(&lossy, false);
        let encoded = encode(&mut lossy, &opts).unwrap();
        assert_eq!(cap_ccap_of(&encoded), 0x002A);
    }

    #[test]
    fn pcrl_and_cprl_are_rejected() {
        let mut components = build_components(vec![vec![0i32; 16]], 4, 4, 8, false, 0).unwrap();
        for progression in [3u8, 4] {
            let opts = EncodeOptions {
                progression,
                ..options(&components, true)
            };
            let error = encode(&mut components, &opts).unwrap_err();
            assert!(error.contains("PCRL"), "{error}");
        }

        let mut components = build_components(vec![vec![0i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let mut encoded = encode(&mut components, &opts).unwrap();
        let cod = cod_position(&encoded);
        encoded[cod + 5] = 3;
        let error = decode(&encoded, None).unwrap_err();
        assert!(error.contains("PCRL"), "{error}");
    }

    #[test]
    fn multi_precinct_codestreams_are_rejected() {
        let mut components = build_components(vec![vec![0i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let (header, offset) = MainHeader::parse(&encoded).unwrap();
        let mut cod = header.cod;
        cod.scod |= 1;
        cod.style.precincts = vec![(0, 0)];
        let mut rebuilt = Vec::new();
        write_soc(&mut rebuilt);
        header.siz.write(&mut rebuilt);
        cod.write(&mut rebuilt);
        header.qcd.write(&mut rebuilt);
        rebuilt.extend_from_slice(&encoded[offset..]);
        let error = decode(&rebuilt, None).unwrap_err();
        assert!(error.contains("precinct"), "{error}");
    }

    #[test]
    fn unsupported_code_block_style_bits_are_rejected() {
        let mut components = build_components(vec![vec![0i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let (header, offset) = MainHeader::parse(&encoded).unwrap();
        let mut cod = header.cod;
        cod.style.style |= 0x80;
        let mut rebuilt = Vec::new();
        write_soc(&mut rebuilt);
        header.siz.write(&mut rebuilt);
        cod.write(&mut rebuilt);
        header.qcd.write(&mut rebuilt);
        rebuilt.extend_from_slice(&encoded[offset..]);
        let error = decode(&rebuilt, None).unwrap_err();
        assert!(error.contains("unsupported HTJ2K"), "{error}");
    }

    #[test]
    fn trailing_bytes_after_eoc_are_tolerated() {
        // fo-dicom/OpenJPH appends stale pooled-buffer bytes after EOC, so a
        // decoder must ignore everything after a present EOC to read real files.
        let mut components = build_components(vec![vec![3i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let expected = decode(&encoded, None).unwrap();
        for extra in [vec![0x00u8], vec![0x7F], vec![0x00, 0x00, 0xFF, 0x4F]] {
            let mut padded = encoded.clone();
            padded.extend_from_slice(&extra);
            assert_eq!(
                decode(&padded, None).unwrap()[0].samples,
                expected[0].samples,
                "bytes after EOC must be ignored"
            );
        }
    }

    #[test]
    fn trailing_tile_data_is_rejected() {
        let mut components = build_components(vec![vec![1i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let mut encoded = encode(&mut components, &opts).unwrap();
        let sot = encoded
            .windows(2)
            .rposition(|pair| pair == [0xFF, 0x90])
            .expect("SOT marker");
        let psot = u32::from_be_bytes([
            encoded[sot + 6],
            encoded[sot + 7],
            encoded[sot + 8],
            encoded[sot + 9],
        ]);
        encoded[sot + 6..sot + 10].copy_from_slice(&(psot + 1).to_be_bytes());
        encoded.insert(encoded.len() - 2, 0xAA);
        let error = decode(&encoded, None).unwrap_err();
        assert!(error.contains("tile data"), "{error}");
    }

    #[test]
    fn multi_tile_codestreams_are_rejected() {
        let mut components = build_components(vec![vec![5i32; 64]], 8, 8, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let mut encoded = encode(&mut components, &opts).unwrap();
        let siz = encoded
            .windows(2)
            .position(|pair| pair == [0xFF, 0x51])
            .expect("SIZ marker");
        let xsiz = u32::from_be_bytes([
            encoded[siz + 6],
            encoded[siz + 7],
            encoded[siz + 8],
            encoded[siz + 9],
        ]);
        let xtsiz_at = siz + 4 + 18;
        encoded[xtsiz_at..xtsiz_at + 4].copy_from_slice(&(xsiz - 1).to_be_bytes());
        let error = decode(&encoded, None).unwrap_err();
        assert!(error.contains("multi-tile"), "{error}");
    }

    #[test]
    fn coc_without_ht_bit_is_rejected() {
        let mut components = build_components(vec![vec![7i32; 16]], 4, 4, 8, false, 0).unwrap();
        let opts = options(&components, true);
        let encoded = encode(&mut components, &opts).unwrap();
        let (header, _) = MainHeader::parse(&encoded).unwrap();
        let style = &header.cod.style;
        let mut payload = vec![0u8, 0u8]; // component index 0, Scoc 0
        payload.extend_from_slice(&[
            style.decompositions,
            style.code_block_width,
            style.code_block_height,
            0x00, // same size/levels but no HT bit
            style.transform,
        ]);
        let mut coc = Vec::new();
        coc.extend_from_slice(&0xFF53u16.to_be_bytes());
        coc.extend_from_slice(&((2 + payload.len()) as u16).to_be_bytes());
        coc.extend_from_slice(&payload);
        let siz_len = u16::from_be_bytes([encoded[4], encoded[5]]) as usize;
        let siz_end = 4 + siz_len;
        let mut rebuilt = encoded[..siz_end].to_vec();
        rebuilt.extend_from_slice(&coc);
        rebuilt.extend_from_slice(&encoded[siz_end..]);
        let error = decode(&rebuilt, None).unwrap_err();
        assert!(error.contains("HT code-block style"), "{error}");
    }
}
