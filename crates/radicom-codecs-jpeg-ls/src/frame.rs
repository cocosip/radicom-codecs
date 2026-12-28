#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]
use crate::{
    color,
    marker::{
        parse_header, write_color_transform, write_dri, write_eoi, write_lse, write_sof55,
        write_soi, write_sos, write_sos_ids, FrameHeader,
    },
    preset::Preset,
    scan::{
        append_byte_scan, append_scan, decode_byte_scan, decode_line_scan_planes,
        decode_rgb_byte_lines, decode_scan, decode_word_scan, ScanConfig,
    },
};
use radicom::pixel::codec::JpegLsParams;
use radicom::{
    model::{tag::Tag, vr::Vr},
    pixel::{photometric::PhotometricInterpretation, PixelData, PixelDataRef},
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    pub width: usize,
    pub height: usize,
    pub bits_allocated: u16,
    pub bits_stored: u8,
    pub components: u8,
    pub planar: u16,
    pub signed: bool,
    pub pi: PhotometricInterpretation,
    pub frame_len: usize,
}
impl Layout {
    pub(crate) fn source(d: &PixelDataRef<'_>) -> Result<Self, String> {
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
        if w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
            return Err("dimensions exceed JPEG-LS limit".into());
        }
        if !matches!(ba, 8 | 16) {
            return Err("BitsAllocated must be 8 or 16".into());
        }
        let bits = u8::try_from(bs).map_err(|_| "BitsStored overflow")?;
        if !(2..=16).contains(&bits) || u16::from(bits) > ba {
            return Err("invalid BitsStored".into());
        }
        let components = u8::try_from(comp).map_err(|_| "SamplesPerPixel overflow")?;
        if !(1..=3).contains(&components) || planar > 1 || rep > 1 {
            return Err("unsupported pixel layout".into());
        }
        let pi = pi.ok_or("missing PhotometricInterpretation")?;
        if !color::is_supported(pi, components) {
            return Err("unsupported PhotometricInterpretation".into());
        }
        if rep == 1
            && matches!(
                pi,
                PhotometricInterpretation::YbrFull | PhotometricInterpretation::PaletteColor
            )
        {
            // YBR chroma math is unsigned, and a signed LUT index has no meaning.
            // Signed RGB/MONOCHROME samples travel as their wire bit patterns.
            return Err("signed YBR_FULL and PALETTE COLOR samples are unsupported".into());
        }
        if components == 1 && planar != 0 {
            return Err("monochrome cannot be planar".into());
        }
        let frame_len = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(components as usize))
            .and_then(|n| n.checked_mul((ba / 8) as usize))
            .ok_or("frame length overflow")?;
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
        })
    }
    pub(crate) fn maxval(&self) -> u16 {
        if self.bits_stored == 16 {
            u16::MAX
        } else {
            (1u16 << self.bits_stored) - 1
        }
    }
    pub(crate) fn read(&self, b: &[u8]) -> Result<Vec<u16>, String> {
        if b.len() < self.frame_len {
            return Err("native frame is truncated".into());
        }
        let count = self.width * self.height * self.components as usize;
        let mask = self.maxval();
        let pixels = self.width * self.height;
        let raw = &b[..self.frame_len];
        let mut out: Vec<u16> = if self.planar == 0 {
            if self.bits_allocated == 8 {
                raw.iter().map(|&v| u16::from(v) & mask).collect()
            } else {
                raw.as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&v| u16::from_le_bytes(v) & mask)
                    .collect()
            }
        } else {
            let mut samples = Vec::with_capacity(count);
            for pixel in 0..pixels {
                for component in 0..usize::from(self.components) {
                    let offset = component * pixels + pixel;
                    let value = if self.bits_allocated == 8 {
                        u16::from(raw[offset])
                    } else {
                        u16::from_le_bytes([raw[2 * offset], raw[2 * offset + 1]])
                    };
                    samples.push(value & mask);
                }
            }
            samples
        };
        if self.pi == PhotometricInterpretation::YbrFull {
            color::ybr_to_rgb(&mut out, self.bits_stored)
        }
        Ok(out)
    }
    pub(crate) fn write(&self, s: &[u16]) -> Result<Vec<u8>, String> {
        let count = self.width * self.height * self.components as usize;
        if s.len() != count {
            return Err("decoded sample count mismatch".into());
        }
        let mask = self.maxval();
        let stored = |sample: u16| {
            let value = sample & mask;
            if self.signed {
                let shift = 16 - self.bits_stored;
                (((value << shift) as i16) >> shift) as u16
            } else {
                value
            }
        };
        let mut b = vec![0u8; self.frame_len];
        if self.planar == 0 {
            if self.bits_allocated == 8 {
                for (byte, &sample) in b.iter_mut().zip(s) {
                    *byte = stored(sample) as u8;
                }
            } else {
                for (bytes, &sample) in b.as_chunks_mut::<2>().0.iter_mut().zip(s) {
                    *bytes = stored(sample).to_le_bytes();
                }
            }
        } else {
            let pixels = self.width * self.height;
            for (pixel, components) in s.chunks_exact(usize::from(self.components)).enumerate() {
                for (component, &sample) in components.iter().enumerate() {
                    let offset = component * pixels + pixel;
                    if self.bits_allocated == 8 {
                        b[offset] = stored(sample) as u8;
                    } else {
                        b[2 * offset..2 * offset + 2]
                            .copy_from_slice(&stored(sample).to_le_bytes());
                    }
                }
            }
        }
        Ok(b)
    }
}
pub(crate) fn encode(layout: &Layout, raw: &[u8], p: &JpegLsParams) -> Result<Vec<u8>, String> {
    let near = u16::try_from(p.near_lossless).map_err(|_| "NEAR overflow")?;
    if near > u16::from(u8::MAX) {
        return Err("NEAR must fit the JPEG-LS SOS field".into());
    }
    if near > layout.maxval() / 2 {
        return Err("NEAR exceeds precision".into());
    }
    // Near-lossless on signed samples needs no extra guard: the codec works on
    // the unsigned wire patterns in [0, MAXVAL], so the reconstruction never
    // leaves the container. The signed *interpretation* of a value within NEAR
    // of the signed limit can jump, exactly like CharLS and fo-dicom.Codecs.
    let ilv = resolve_interleave(layout, p.interleave_mode)?;
    let color_transformation =
        u8::try_from(p.color_transformation).map_err(|_| "unknown JPEG-LS color transformation")?;
    if color_transformation > 3 {
        return Err("unknown JPEG-LS color transformation".into());
    }
    if color_transformation != 0 && near > 0 {
        // The inverse is a linear combination of two components, so the
        // reconstructed error can reach 2*NEAR. CharLS only enables the HP
        // transforms for lossless coding.
        return Err("JPEG-LS color transformation requires lossless coding (NEAR=0)".into());
    }
    if color_transformation != 0 && (layout.components != 3 || layout.signed) {
        return Err("color transformation requires three unsigned components".into());
    }
    // CharLS restricts the HP transforms to the 8- and 16-bit containers
    // (`UnsupportedBitDepthForTransform` otherwise), because a transformed
    // sample must still fit MAXVAL.
    if color_transformation != 0 && layout.bits_stored != 8 && layout.bits_stored != 16 {
        return Err("color transformation requires 8 or 16 bits stored".into());
    }
    if p.preset_coding_params != 0 || p.reset_contexts {
        return Err("requested JPEG-LS option is unsupported".into());
    }
    // The HP transforms are a CharLS extension signalled by an APP8 segment, not
    // part of T.87. CharLS itself skips the transform for non-interleaved (ILV=0)
    // scans, so a plane-interleaved stream would carry a transform that no
    // implementation inverts. Refuse to write one instead of emitting bytes only
    // this decoder reads.
    if color_transformation != 0 && ilv == 0 {
        return Err(
            "plane interleaving (interleave_mode 1) cannot carry a JPEG-LS color transformation"
                .into(),
        );
    }
    let use_byte_input = layout.bits_allocated == 8
        && layout.bits_stored == 8
        && layout.planar == 0
        && layout.pi != PhotometricInterpretation::YbrFull
        && layout.frame_len > 64
        && color_transformation == 0
        && (ilv != 0 || layout.components == 1);
    let mut stack_samples = [0u16; 64];
    let mut allocated_samples;
    let samples = if use_byte_input {
        &mut [][..]
    } else if layout.bits_allocated == 8
        && layout.planar == 0
        && layout.pi != PhotometricInterpretation::YbrFull
        && layout.frame_len <= stack_samples.len()
    {
        let raw = raw
            .get(..layout.frame_len)
            .ok_or("native frame is truncated")?;
        let samples = &mut stack_samples[..raw.len()];
        let mask = layout.maxval();
        for (sample, &byte) in samples.iter_mut().zip(raw) {
            *sample = u16::from(byte) & mask;
        }
        samples
    } else {
        allocated_samples = layout.read(raw)?;
        &mut allocated_samples
    };
    if color_transformation != 0 {
        // CharLS applies the transform to the sample container before coding and
        // signals it with an APP8 `mrfx` segment.
        color::forward_transform(samples, color_transformation, layout.bits_stored);
    }
    let preset = Preset::defaults(layout.maxval(), near)?;
    let f = FrameHeader {
        precision: layout.bits_stored,
        height: u16::try_from(layout.height).map_err(|_| "height exceeds JPEG-LS limit")?,
        width: u16::try_from(layout.width).map_err(|_| "width exceeds JPEG-LS limit")?,
        components: layout.components,
    };
    let mut out = Vec::with_capacity(64);
    write_soi(&mut out);
    if color_transformation != 0 {
        // CharLS writes the colour transform before the frame header.
        write_color_transform(&mut out, color_transformation)?;
    }
    write_sof55(&mut out, &f)?;
    // CharLS's C encoder enables `include_pc_parameters_jai` by default, so it
    // emits the LSE segment (resolved values, T.87 C.2.4.1.1) for every image
    // whose precision exceeds 12 bits. Below that the defaults are implied.
    if f.precision > 12 {
        write_lse(&mut out, &preset)?;
    }
    let restart = u32::from(p.restart_interval);
    if restart != 0 {
        write_dri(&mut out, p.restart_interval);
    }
    if ilv == 0 && layout.components > 1 {
        // T.87 B.2: a plane-interleaved scan holds one component, so the image
        // is written as one scan per plane (DICOM PS3.5 8.2.3 component
        // interleaving). Every scan starts with fresh model and neighbours.
        let planes = layout.components as usize;
        for c in 0..planes {
            let plane: Vec<u16> = samples.iter().skip(c).step_by(planes).copied().collect();
            let cfg = ScanConfig {
                width: layout.width,
                height: layout.height,
                components: 1,
                maxval: layout.maxval(),
                near,
                ilv: 0,
                preset,
            };
            write_sos_ids(&mut out, &[(c + 1) as u8], near, 0)?;
            out = append_scan(cfg, &plane, restart, out)?;
        }
    } else {
        let cfg = ScanConfig {
            width: layout.width,
            height: layout.height,
            components: layout.components as usize,
            maxval: layout.maxval(),
            near,
            ilv,
            preset,
        };
        write_sos(&mut out, layout.components, near, ilv)?;
        out = if use_byte_input {
            let raw = raw
                .get(..layout.frame_len)
                .ok_or("native frame is truncated")?;
            append_byte_scan(cfg, raw, restart, out)?
        } else {
            append_scan(cfg, samples, restart, out)?
        };
    }
    write_eoi(&mut out);
    Ok(out)
}

fn resolve_interleave(layout: &Layout, requested: u32) -> Result<u8, String> {
    match layout.components {
        1 if requested == 0 => Ok(0),
        1 => Err("monochrome JPEG-LS requires interleave mode None".into()),
        3 => match requested {
            // Mode zero is a storage preference, not a codestream mode: planar
            // data becomes line interleaved and interleaved data stays sample
            // interleaved, which is what every deployed decoder reads. Plane
            // interleaving (ILV=0) is never produced implicitly: CharLS and
            // fo-dicom mis-decode it, so it must be asked for explicitly.
            0 => Ok(if layout.planar == 1 { 1 } else { 2 }),
            // Mode one is plane interleaving: one scan per component, valid for
            // any source storage because the adapter de-interleaves the samples.
            1 => Ok(0),
            2 => Ok(1),
            3 => Ok(2),
            _ => Err("unsupported interleave mode".into()),
        },
        _ => Err("unsupported component count".into()),
    }
}

/// One component plane on its own grid. T.87 A.2.1 derives the plane from the
/// SOF55 sampling factors: `columns = ceil(X*Hi/Hmax)`,
/// `lines = ceil(Y*Vi/Vmax)`.
#[derive(Clone, Copy, Debug)]
struct PlaneGeometry {
    columns: usize,
    lines: usize,
    horizontal: usize,
    vertical: usize,
}

fn plane_geometry(
    frame: &FrameHeader,
    sampling: &[(u8, u8)],
) -> Result<Vec<PlaneGeometry>, String> {
    if sampling.len() != frame.components as usize {
        return Err("SOF55 sampling factors do not match the component count".into());
    }
    let horizontal_max = sampling.iter().map(|factor| factor.0).max().unwrap_or(1) as usize;
    let vertical_max = sampling.iter().map(|factor| factor.1).max().unwrap_or(1) as usize;
    let width = frame.width as usize;
    let height = frame.height as usize;
    Ok(sampling
        .iter()
        .map(|&(hs, vs)| PlaneGeometry {
            columns: (width * hs as usize).div_ceil(horizontal_max),
            lines: (height * vs as usize).div_ceil(vertical_max),
            horizontal: hs as usize,
            vertical: vs as usize,
        })
        .collect())
}

/// Interleaves the component planes into one frame, replicating every plane
/// sample over its block on the full grid (nearest-neighbour upsampling). T.87
/// E.1.1 sub-samples a component by keeping every m-th sample, so the inverse
/// maps frame sample `p` to plane sample `p * factor / factor_max`.
fn assemble_planes(
    layout: &Layout,
    planes: &[Vec<u16>],
    geometry: &[PlaneGeometry],
) -> Result<Vec<u16>, String> {
    let components = planes.len();
    if components != geometry.len() || components != layout.components as usize {
        return Err("decoded planes do not match the layout".into());
    }
    let horizontal_max = geometry.iter().map(|g| g.horizontal).max().unwrap_or(1);
    let vertical_max = geometry.iter().map(|g| g.vertical).max().unwrap_or(1);
    let mut samples = vec![0u16; layout.width * layout.height * components];
    for (index, plane) in planes.iter().enumerate() {
        let plane_geometry = geometry[index];
        if plane.len() != plane_geometry.columns * plane_geometry.lines {
            return Err("decoded plane size does not match the sampling factors".into());
        }
        if plane_geometry.horizontal == horizontal_max && plane_geometry.vertical == vertical_max {
            for (sample, &value) in samples[index..].iter_mut().step_by(components).zip(plane) {
                *sample = value;
            }
            continue;
        }
        for y in 0..layout.height {
            let source_y = y * plane_geometry.vertical / vertical_max;
            for x in 0..layout.width {
                let source_x = x * plane_geometry.horizontal / horizontal_max;
                samples[(y * layout.width + x) * components + index] =
                    plane[source_y * plane_geometry.columns + source_x];
            }
        }
    }
    Ok(samples)
}

pub(crate) fn decode(
    layout: &Layout,
    data: &[u8],
    _p: &JpegLsParams,
    expected_near: Option<u16>,
    source_ybr: bool,
) -> Result<Vec<u8>, String> {
    if source_ybr && layout.signed {
        return Err("signed YBR_FULL samples are unsupported".into());
    }
    // Reject an oversized declared frame before any plane or sample buffer is
    // allocated (design §10).
    crate::checked_sample_count(layout.width, layout.height, layout.components as usize)?;
    let (decoded, color_transformation) = decode_samples(layout, data, expected_near, !source_ybr)?;
    let mut samples = match decoded {
        DecodedSamples::Bytes(bytes) => return Ok(bytes),
        DecodedSamples::Interleaved(samples) => samples,
        DecodedSamples::Planes(planes, geometry) => assemble_planes(layout, &planes, &geometry)?,
    };
    if color_transformation != 0 {
        // Undo the CharLS colour transform before any colour-space conversion.
        color::inverse_transform(&mut samples, color_transformation, layout.bits_stored);
    }
    if source_ybr {
        color::ybr_to_rgb(&mut samples, layout.bits_stored);
    }
    layout.write(&samples)
}

enum DecodedSamples {
    Bytes(Vec<u8>),
    Interleaved(Vec<u16>),
    Planes(Vec<Vec<u16>>, Vec<PlaneGeometry>),
}

fn decode_samples(
    layout: &Layout,
    data: &[u8],
    expected_near: Option<u16>,
    allow_direct_output: bool,
) -> Result<(DecodedSamples, u8), String> {
    let h = parse_header(data)?;
    if h.frame.width as usize != layout.width
        || h.frame.height as usize != layout.height
        || h.frame.components != layout.components
        || h.frame.precision != layout.bits_stored
    {
        return Err("codestream layout does not match destination".into());
    }
    let first = &h.scans[0];
    if first.scan.point_transform != 0 {
        return Err("unsupported JPEG-LS scan parameters".into());
    }
    if expected_near.is_some_and(|near| first.scan.near != near) {
        return Err("decode NEAR parameter does not match codestream".into());
    }
    if first.scan.ilv > 2 || first.scan.ilv != 0 && layout.components == 1 {
        return Err("invalid JPEG-LS interleave mode".into());
    }
    let sampling = h.sampling();
    let uniform = sampling.iter().all(|factor| *factor == sampling[0]);
    if uniform && (first.scan.ilv == 2 || layout.components == 1) {
        let cfg = ScanConfig {
            width: layout.width,
            height: layout.height,
            components: usize::from(layout.components),
            maxval: first.preset.maxval,
            near: first.scan.near,
            ilv: first.scan.ilv,
            preset: first.preset,
        };
        let scan = &data[first.start..first.end];
        let samples = layout.width * layout.height * usize::from(layout.components);
        if allow_direct_output && layout.planar == 0 && h.color_transformation == 0 {
            // Full-width byte samples already contain the native bit pattern.
            if layout.bits_allocated == 8 && layout.bits_stored == 8 && layout.frame_len == samples
            {
                let bytes = decode_byte_scan(cfg, scan, first.restart_interval)?;
                return Ok((DecodedSamples::Bytes(bytes), 0));
            }
            // Unsigned words need no sign extension. Full-width signed words
            // already carry the native bit pattern.
            if layout.bits_allocated == 16
                && (!layout.signed || layout.bits_stored == 16)
                && layout.frame_len == samples * 2
            {
                let bytes = decode_word_scan(cfg, scan, first.restart_interval)?;
                return Ok((DecodedSamples::Bytes(bytes), 0));
            }
        }
        let samples = decode_scan(cfg, scan, first.restart_interval)?;
        return Ok((DecodedSamples::Interleaved(samples), h.color_transformation));
    }
    let geometry = plane_geometry(&h.frame, sampling)?;
    let entry = &h.scans[0];
    let planes: Vec<Vec<u16>> = if first.scan.ilv == 0 && layout.components > 1 {
        // Plane interleaving: one scan per component, each with its own model
        // and neighbourhood state initialized at the scan start, decoded on the
        // component plane grid derived from the sampling factors. The SOS id
        // decides which plane a scan fills, not the scan order.
        let mut planes = vec![Vec::new(); layout.components as usize];
        for entry in h.scans.iter() {
            let plane_grid = geometry[entry.component];
            let cfg = ScanConfig {
                width: plane_grid.columns,
                height: plane_grid.lines,
                components: 1,
                maxval: entry.preset.maxval,
                near: first.scan.near,
                ilv: 0,
                preset: entry.preset,
            };
            planes[entry.component] =
                decode_scan(cfg, &data[entry.start..entry.end], entry.restart_interval)?;
        }
        planes
    } else if first.scan.ilv == 1 && layout.components > 1 {
        // Line interleaving: one MCU holds Vi lines of each component, so a
        // sub-sampled frame decodes straight into the component planes.
        let cfg = ScanConfig {
            width: layout.width,
            height: layout.height,
            components: layout.components as usize,
            maxval: entry.preset.maxval,
            near: first.scan.near,
            ilv: 1,
            preset: entry.preset,
        };
        if uniform
            && sampling[0].1 == 1
            && allow_direct_output
            && h.color_transformation == 0
            && layout.planar == 0
            && layout.components == 3
            && layout.bits_allocated == 8
            && layout.bits_stored == 8
        {
            // Full-width samples already hold their native byte representation.
            let bytes =
                decode_rgb_byte_lines(cfg, &data[entry.start..entry.end], entry.restart_interval)?;
            return Ok((DecodedSamples::Bytes(bytes), 0));
        }
        let planes: Vec<(usize, usize, usize)> = geometry
            .iter()
            .map(|plane| (plane.columns, plane.lines, plane.vertical))
            .collect();
        decode_line_scan_planes(
            cfg,
            &planes,
            &data[entry.start..entry.end],
            entry.restart_interval,
        )?
    } else {
        let cfg = ScanConfig {
            width: layout.width,
            height: layout.height,
            components: layout.components as usize,
            maxval: entry.preset.maxval,
            near: first.scan.near,
            ilv: first.scan.ilv,
            preset: entry.preset,
        };
        let samples = decode_scan(cfg, &data[entry.start..entry.end], entry.restart_interval)?;
        // On a narrow frame, unequal sampling factors can still round up to equal
        // plane dimensions. Map their sample positions using the original factors.
        (0..usize::from(layout.components))
            .map(|index| {
                samples
                    .iter()
                    .skip(index)
                    .step_by(usize::from(layout.components))
                    .copied()
                    .collect()
            })
            .collect()
    };
    Ok((
        DecodedSamples::Planes(planes, geometry),
        h.color_transformation,
    ))
}
pub(crate) fn update_color_metadata(dst: &mut PixelData<'_>, layout: &Layout) {
    if layout.components == 3 {
        dst.dataset_mut()
            .insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, "RGB");
        dst.dataset_mut()
            .insert_value(Tag::PLANAR_CONFIGURATION, 0u16);
    }
}

pub(crate) fn update_decoded_color_metadata(dst: &mut PixelData<'_>, layout: &Layout) {
    if layout.components == 3 {
        dst.dataset_mut()
            .insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, "RGB");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::encode_scan;

    fn mono8() -> Layout {
        Layout {
            width: 1,
            height: 1,
            bits_allocated: 8,
            bits_stored: 8,
            components: 1,
            planar: 0,
            signed: false,
            pi: PhotometricInterpretation::Monochrome2,
            frame_len: 1,
        }
    }

    #[test]
    fn lossless_decode_rejects_a_near_lossless_codestream() {
        let encoded = encode(
            &mono8(),
            &[7],
            &JpegLsParams {
                near_lossless: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(decode(&mono8(), &encoded, &JpegLsParams::default(), Some(0), false).is_err());
    }

    #[test]
    fn sample_interleaving_preserves_sampling_positions_on_a_narrow_frame() {
        let layout = Layout {
            width: 2,
            components: 3,
            pi: PhotometricInterpretation::Rgb,
            frame_len: 6,
            ..mono8()
        };
        let params = JpegLsParams::default();
        let mut stream = encode(&layout, &[1, 2, 3, 4, 5, 6], &params).unwrap();
        // All components have two columns, but green's 3/4 sampling maps
        // both output pixels to its first sample.
        for (index, factors) in [0x41, 0x31, 0x41].into_iter().enumerate() {
            stream[13 + 3 * index] = factors;
        }
        assert_eq!(
            decode(&layout, &stream, &params, Some(0), false).unwrap(),
            [1, 2, 3, 4, 2, 6]
        );
    }

    #[test]
    fn uniform_vertical_sampling_keeps_multiple_lines_per_mcu() {
        let layout = rgb_layout(1, 2, 8, 8);
        let params = JpegLsParams::default();
        let mut stream = Vec::new();
        write_soi(&mut stream);
        write_sof55(
            &mut stream,
            &FrameHeader {
                precision: 8,
                width: 1,
                height: 2,
                components: 3,
            },
        )
        .unwrap();
        for component in 0..3 {
            stream[13 + 3 * component] = 0x12;
        }
        write_dri(&mut stream, 1);
        write_sos(&mut stream, 3, 0, 1).unwrap();
        // One MCU contains six one-sample runs, two for each component.
        stream.push(0xfc);
        write_eoi(&mut stream);
        assert_eq!(
            decode(&layout, &stream, &params, Some(0), false).unwrap(),
            [0; 6]
        );
    }

    #[test]
    fn signed_ybr_full_is_rejected_at_layout_validation() {
        assert!(Layout::values(
            1,
            1,
            8,
            8,
            3,
            0,
            1,
            Some(PhotometricInterpretation::YbrFull),
        )
        .is_err());
        // An RGB-labelled destination must not smuggle signed samples into the
        // YBR_FULL decode conversion, whose chroma math is unsigned.
        let mut layout = mono8();
        layout.components = 3;
        layout.pi = PhotometricInterpretation::Rgb;
        layout.signed = true;
        layout.frame_len = 3;
        let encoded = encode(&layout, &[1, 2, 3], &JpegLsParams::default()).unwrap();
        assert!(decode(&layout, &encoded, &JpegLsParams::default(), Some(0), true).is_err());
        assert!(decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).is_ok());
    }

    #[test]
    fn resolves_interleave_from_storage_and_explicit_modes() {
        let mut layout = mono8();
        assert_eq!(resolve_interleave(&layout, 0).unwrap(), 0);
        assert!(resolve_interleave(&layout, 3).is_err());

        layout.components = 3;
        layout.planar = 0;
        // Mode zero follows DICOM storage: interleaved data stays sample
        // interleaved, which every deployed decoder reads.
        assert_eq!(resolve_interleave(&layout, 0).unwrap(), 2);
        assert_eq!(resolve_interleave(&layout, 2).unwrap(), 1);
        assert_eq!(resolve_interleave(&layout, 3).unwrap(), 2);
        // Mode one is plane interleaving and needs no planar storage.
        assert_eq!(resolve_interleave(&layout, 1).unwrap(), 0);

        layout.planar = 1;
        assert_eq!(resolve_interleave(&layout, 0).unwrap(), 1);
        assert_eq!(resolve_interleave(&layout, 1).unwrap(), 0);
        assert_eq!(resolve_interleave(&layout, 2).unwrap(), 1);
    }

    #[test]
    fn signed_subword_output_is_sign_extended() {
        let mut layout = mono8();
        layout.width = 4;
        layout.bits_allocated = 16;
        layout.bits_stored = 12;
        layout.signed = true;
        layout.frame_len = 8;
        let native = [0x00, 0xf8, 0xff, 0xff, 0x00, 0x00, 0xff, 0x07];
        let encoded = encode(&layout, &native, &JpegLsParams::default()).unwrap();
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            native
        );
    }

    #[test]
    fn signed_encoding_preserves_the_unsigned_wire_bit_pattern() {
        let mut layout = mono8();
        layout.width = 4;
        layout.frame_len = 4;
        let raw = [128, 255, 0, 127];
        let unsigned = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        layout.signed = true;
        assert_eq!(
            encode(&layout, &raw, &JpegLsParams::default()).unwrap(),
            unsigned
        );
    }

    #[test]
    fn signed_near_lossless_encodes_extreme_samples() {
        // Signed data travels as unsigned wire patterns, so NEAR quantizes in
        // [0, MAXVAL] and no sample needs headroom around the signed limits.
        let mut layout = mono8();
        layout.signed = true;
        let params = JpegLsParams {
            near_lossless: 3,
            ..Default::default()
        };
        for raw in [0u8, 1, 124, 125, 126, 127, 128, 129, 130, 131, 255] {
            assert!(encode(&layout, &[raw], &params).is_ok(), "sample={raw}");
        }
    }

    #[test]
    fn precisions_above_twelve_bits_write_the_charls_lse_segment() {
        // CharLS's C encoder enables `include_pc_parameters_jai` by default and
        // writes the resolved preset parameters whenever precision > 12. The
        // reference bytes are the ones fo-dicom.Codecs emits for 1.dcm.
        let mut layout = mono8();
        layout.width = 8;
        layout.bits_allocated = 16;
        layout.bits_stored = 16;
        layout.signed = true;
        layout.frame_len = 16;
        let raw: Vec<u8> = (0..8u16)
            .flat_map(|value| (value * 1000).to_le_bytes())
            .collect();
        for (near, thresholds) in [
            (0u32, [0x00u8, 0x12, 0x00, 0x43, 0x01, 0x14]),
            // NEAR=3 (the fo-dicom `.81` default) raises all three thresholds.
            (3, [0x00, 0x1b, 0x00, 0x52, 0x01, 0x29]),
        ] {
            let encoded = encode(
                &layout,
                &raw,
                &JpegLsParams {
                    near_lossless: near,
                    ..Default::default()
                },
            )
            .unwrap();
            // SOI (2) + SOF55 (2 + 2 length + 6 payload + 3 per component) = 15.
            let lse = &encoded[15..30];
            let mut expected = vec![0xff, 0xf8, 0x00, 0x0d, 0x01, 0xff, 0xff];
            expected.extend(thresholds);
            expected.extend([0x00, 0x40]);
            assert_eq!(lse, expected.as_slice(), "NEAR={near}");
            // CharLS does not enable even destination sizing, so the codestream
            // ends exactly at EOI.
            assert_eq!(&encoded[encoded.len() - 2..], [0xff, 0xd9], "NEAR={near}");
        }
    }

    #[test]
    fn twelve_bit_precision_omits_the_lse_segment_like_charls() {
        let mut layout = mono8();
        layout.width = 4;
        layout.bits_allocated = 16;
        layout.bits_stored = 12;
        layout.frame_len = 8;
        let encoded = encode(&layout, &[0u8; 8], &JpegLsParams::default()).unwrap();
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        assert!(
            !encoded[..sos]
                .windows(2)
                .any(|window| window == [0xff, 0xf8]),
            "12-bit images use the implied T.87 defaults"
        );
    }

    #[test]
    fn near_lossless_palette_color_round_trips() {
        // The LUT index plane is coded like any one-sample image. NEAR can
        // quantize the indices, which matches fo-dicom.Codecs/CharLS.
        let mut layout = mono8();
        layout.pi = PhotometricInterpretation::PaletteColor;
        let params = JpegLsParams {
            near_lossless: 3,
            ..Default::default()
        };
        let codestream = encode(&layout, &[7], &params).unwrap();
        let decoded = decode(&layout, &codestream, &params, None, false).unwrap();
        assert!(decoded[0].abs_diff(7) <= 3, "decoded {}", decoded[0]);
        assert_eq!(
            decode(
                &layout,
                &encode(&layout, &[7], &JpegLsParams::default()).unwrap(),
                &JpegLsParams::default(),
                Some(0),
                false
            )
            .unwrap(),
            [7]
        );
    }

    #[test]
    fn near_lossless_rejects_the_hp_color_transformation() {
        // The inverse transform is a linear combination of two components, so
        // NEAR could double; CharLS only enables HP1..3 when NEAR == 0.
        let layout = rgb_layout(2, 2, 8, 8);
        let raw = layout.write(&[7u16; 12]).unwrap();
        for transform in 1..=3u32 {
            let error = encode(
                &layout,
                &raw,
                &JpegLsParams {
                    color_transformation: transform,
                    near_lossless: 2,
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(error.contains("NEAR"), "HP{transform}: {error}");
            assert!(
                encode(
                    &layout,
                    &raw,
                    &JpegLsParams {
                        color_transformation: transform,
                        ..Default::default()
                    }
                )
                .is_ok(),
                "HP{transform} must stay available for lossless coding"
            );
        }
    }

    #[test]
    fn signed_rgb_is_accepted_but_signed_palette_and_ybr_are_rejected() {
        // Signed RGB travels as its two's-complement bit patterns, like the
        // native reference codec. A signed LUT index and signed YBR chroma math
        // have no meaning, so those stay rejected.
        assert!(Layout::values(1, 1, 8, 8, 3, 0, 1, Some(PhotometricInterpretation::Rgb)).is_ok());
        for (pi, components) in [
            (PhotometricInterpretation::PaletteColor, 1u16),
            (PhotometricInterpretation::YbrFull, 3),
        ] {
            let error = Layout::values(1, 1, 8, 8, components, 0, 1, Some(pi)).unwrap_err();
            assert!(error.contains("signed"), "{pi:?}: {error}");
            assert!(
                Layout::values(1, 1, 8, 8, components, 0, 0, Some(pi)).is_ok(),
                "{pi:?}"
            );
        }
    }

    #[test]
    fn rejects_dimensions_that_cannot_be_signaled_before_encoding() {
        assert!(Layout::values(
            65536,
            1,
            8,
            8,
            1,
            0,
            0,
            Some(PhotometricInterpretation::Monochrome2)
        )
        .is_err());
    }

    #[test]
    fn malformed_codestream_mutations_never_panic() {
        let layout = mono8();
        let original = encode(&layout, &[7], &JpegLsParams::default()).unwrap();
        for end in 0..original.len() {
            assert!(decode(
                &layout,
                &original[..end],
                &JpegLsParams::default(),
                None,
                false
            )
            .is_err());
        }
        for index in 0..original.len() {
            for value in 0..=255 {
                let mut bytes = original.clone();
                bytes[index] = value;
                let result = std::panic::catch_unwind(|| {
                    decode(&layout, &bytes, &JpegLsParams::default(), None, false)
                });
                assert!(result.is_ok(), "index={index} value={value}");
            }
        }
    }

    #[test]
    fn decode_stops_at_eoi_and_ignores_fragment_trailing_bytes() {
        // fo-dicom sizes fragments by ArrayPool bucket, so stale non-zero bytes
        // follow EOI; a decoder must stop at EOI and still require it.
        let mut layout = mono8();
        layout.width = 4;
        layout.frame_len = 4;
        let raw = [3u8, 91, 200, 17];
        let encoded = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        let mut padded = encoded.clone();
        padded.extend((0..64u8).map(|i| i | 1));
        assert_eq!(
            decode(&layout, &padded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
        let truncated = &encoded[..encoded.len() - 2];
        assert!(
            decode(&layout, truncated, &JpegLsParams::default(), Some(0), false)
                .unwrap_err()
                .contains("missing EOI")
        );
    }

    #[test]
    fn tolerates_zero_padding_before_eoi() {
        let mut layout = mono8();
        layout.width = 4;
        layout.height = 1;
        layout.frame_len = 4;
        let raw = [3u8, 91, 200, 17];
        let encoded = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        let eoi = encoded.len() - 2;
        let mut padded = encoded[..eoi].to_vec();
        padded.extend([0, 0xff, 0xd9]);
        assert_eq!(
            decode(&layout, &padded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
        // Only zero padding is tolerated; another entropy byte is an error.
        let mut bad = encoded[..eoi].to_vec();
        bad.extend([1, 0xff, 0xd9]);
        assert!(decode(&layout, &bad, &JpegLsParams::default(), Some(0), false).is_err());
    }

    #[test]
    fn rejects_a_scan_point_transform_but_ignores_the_ah_nibble() {
        let layout = mono8();
        let encoded = encode(&layout, &[7], &JpegLsParams::default()).unwrap();
        // SOS payload: Ns, component id, mapping, NEAR, ILV, Ah|Al.
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        let point = sos + 4 + 5;
        let mut substituted = encoded.clone();
        substituted[point] = 1; // Al = 1
        assert!(
            decode(&layout, &substituted, &JpegLsParams::default(), None, false)
                .unwrap_err()
                .contains("unsupported JPEG-LS scan parameters")
        );
        // T.87 C.2.3 ignores Ah; only Al matters.
        substituted[point] = 0xf0;
        assert!(decode(&layout, &substituted, &JpegLsParams::default(), None, false).is_ok());
    }

    #[test]
    fn rejects_a_declared_frame_above_the_sample_limit() {
        // `65535 x 65535 x 3` is 12.8 GiB of samples from a 40-byte
        // codestream; the guard must fire before any plane is allocated.
        let layout = rgb_layout(65535, 65535, 8, 8);
        let frame = FrameHeader {
            precision: 8,
            width: 65535,
            height: 65535,
            components: 3,
        };
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(&mut encoded, &frame).unwrap();
        write_sos(&mut encoded, 3, 0, 2).unwrap();
        write_eoi(&mut encoded);
        let error = decode(&layout, &encoded, &JpegLsParams::default(), None, false).unwrap_err();
        assert!(error.contains("sample limit"), "{error}");
    }

    #[test]
    fn mutations_of_multiscan_and_restart_streams_never_panic() {
        let mut layout = rgb_layout(2, 2, 8, 8);
        layout.frame_len = 12;
        let raw: Vec<u8> = (0..12).map(|i| (i * 23 + 3) as u8).collect();
        let streams = [1u32, 2].map(|mode| {
            encode(
                &layout,
                &raw,
                &JpegLsParams {
                    interleave_mode: mode,
                    restart_interval: 1,
                    ..Default::default()
                },
            )
            .unwrap()
        });
        for stream in streams {
            for end in 0..stream.len() {
                let result = std::panic::catch_unwind(|| {
                    decode(
                        &layout,
                        &stream[..end],
                        &JpegLsParams::default(),
                        None,
                        false,
                    )
                });
                assert!(result.is_ok(), "truncation at {end}");
            }
            for index in 0..stream.len() {
                for value in [0x00, 0x01, 0x7f, 0x80, 0xff] {
                    let mut bytes = stream.clone();
                    bytes[index] = value;
                    let result = std::panic::catch_unwind(|| {
                        decode(&layout, &bytes, &JpegLsParams::default(), None, false)
                    });
                    assert!(result.is_ok(), "index={index} value={value}");
                }
            }
        }
    }

    #[test]
    fn decodes_a_scan_split_by_restart_markers() {
        use crate::{marker::write_dri, scan::encode_restart_scan};
        let mut layout = mono8();
        layout.width = 5;
        layout.height = 2;
        layout.frame_len = 10;
        let raw = [7u8, 9, 200, 3, 255, 0, 128, 64, 33, 250];
        let cfg = ScanConfig {
            width: 5,
            height: 2,
            components: 1,
            maxval: 255,
            near: 0,
            ilv: 0,
            preset: Preset::defaults(255, 0).unwrap(),
        };
        let samples: Vec<u16> = raw.iter().map(|v| u16::from(*v)).collect();
        let entropy = encode_restart_scan(cfg, &samples, 1).unwrap();
        assert!(
            entropy.windows(2).any(|w| w == [0xff, 0xd0]),
            "one image line is one MCU, so interval 1 writes RST0"
        );
        let frame = FrameHeader {
            precision: 8,
            width: 5,
            height: 2,
            components: 1,
        };
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(&mut encoded, &frame).unwrap();
        write_dri(&mut encoded, 1);
        write_sos(&mut encoded, 1, 0, 0).unwrap();
        encoded.extend(&entropy);
        write_eoi(&mut encoded);
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );

        // Without DRI the same restart markers are illegal.
        let mut no_dri = Vec::new();
        write_soi(&mut no_dri);
        write_sof55(&mut no_dri, &frame).unwrap();
        write_sos(&mut no_dri, 1, 0, 0).unwrap();
        no_dri.extend(&entropy);
        write_eoi(&mut no_dri);
        assert!(decode(&layout, &no_dri, &JpegLsParams::default(), Some(0), false).is_err());
    }

    #[test]
    fn a_dri_between_scans_applies_to_the_following_scan() {
        use crate::{
            marker::{write_dri, write_sof55, write_soi, write_sos_ids},
            scan::{encode_restart_scan, encode_scan},
        };
        let layout = rgb_layout(2, 2, 8, 8);
        let raw = [10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let preset = Preset::defaults(255, 0).unwrap();
        let cfg = ScanConfig {
            width: 2,
            height: 2,
            components: 1,
            maxval: 255,
            near: 0,
            ilv: 0,
            preset,
        };
        let plane = |component: usize| -> Vec<u16> {
            (0..12)
                .step_by(3)
                .map(|index| u16::from(raw[index + component]))
                .collect()
        };
        let first = encode_scan(cfg, &plane(0)).unwrap();
        // The middle plane has two lines (one MCU each), so interval 1
        // inserts one restart marker; the DRI also applies to the last scan.
        let second = encode_restart_scan(cfg, &plane(1), 1).unwrap();
        let third = encode_restart_scan(cfg, &plane(2), 1).unwrap();
        let frame = FrameHeader {
            precision: 8,
            width: 2,
            height: 2,
            components: 3,
        };
        let stream = |with_dri: bool| {
            let mut encoded = Vec::new();
            write_soi(&mut encoded);
            write_sof55(&mut encoded, &frame).unwrap();
            write_sos_ids(&mut encoded, &[1], 0, 0).unwrap();
            encoded.extend(&first);
            if with_dri {
                write_dri(&mut encoded, 1);
            }
            write_sos_ids(&mut encoded, &[2], 0, 0).unwrap();
            encoded.extend(&second);
            write_sos_ids(&mut encoded, &[3], 0, 0).unwrap();
            encoded.extend(&third);
            write_eoi(&mut encoded);
            encoded
        };
        assert_eq!(
            decode(
                &layout,
                &stream(true),
                &JpegLsParams::default(),
                None,
                false
            )
            .unwrap(),
            raw
        );
        // Without the DRI the restart marker in the second scan is illegal,
        // which proves the between-scan DRI reached that scan.
        assert!(decode(
            &layout,
            &stream(false),
            &JpegLsParams::default(),
            None,
            false
        )
        .is_err());
    }

    #[test]
    fn an_lse_between_scans_applies_to_the_following_scans() {
        use crate::{
            marker::{write_eoi, write_sof55, write_soi, write_sos_ids},
            scan::encode_scan,
        };
        let layout = rgb_layout(2, 2, 8, 8);
        let raw = [3u8, 7, 1, 12, 4, 9, 0, 15, 6, 2, 11, 13];
        let plane = |component: usize| -> Vec<u16> {
            (0..12)
                .step_by(3)
                .map(|index| u16::from(raw[index + component]))
                .collect()
        };
        let cfg = |preset: Preset| ScanConfig {
            width: 2,
            height: 2,
            components: 1,
            maxval: preset.maxval,
            near: 0,
            ilv: 0,
            preset,
        };
        let defaults = Preset::defaults(255, 0).unwrap();
        // MAXVAL 15 changes the Golomb parameters, so a decoder that ignores
        // the LSE cannot decode the last two scans.
        let custom = Preset::defaults(15, 0).unwrap();
        let frame = FrameHeader {
            precision: 8,
            width: 2,
            height: 2,
            components: 3,
        };
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(&mut encoded, &frame).unwrap();
        write_sos_ids(&mut encoded, &[1], 0, 0).unwrap();
        encoded.extend(&encode_scan(cfg(defaults), &plane(0)).unwrap());
        // LSE id 1: MAXVAL 15; zero fields select the T.87 defaults for it.
        let lse = [0xff, 0xf8, 0x00, 0x0d, 1, 0, 15, 0, 0, 0, 0, 0, 0, 0, 0];
        encoded.extend(lse);
        write_sos_ids(&mut encoded, &[2], 0, 0).unwrap();
        encoded.extend(&encode_scan(cfg(custom), &plane(1)).unwrap());
        write_sos_ids(&mut encoded, &[3], 0, 0).unwrap();
        encoded.extend(&encode_scan(cfg(custom), &plane(2)).unwrap());
        write_eoi(&mut encoded);
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), None, false).unwrap(),
            raw
        );
        // Without the LSE the scans no longer decode to the original samples:
        // the between-scan LSE reached the last two scans.
        let mut without = encoded.clone();
        let at = without
            .windows(2)
            .position(|window| window == [0xff, 0xf8])
            .unwrap();
        without.drain(at..at + lse.len());
        assert!(
            decode(&layout, &without, &JpegLsParams::default(), None, false)
                .map_or(true, |samples| samples != raw)
        );
    }

    #[test]
    fn plane_interleaved_rgb_round_trips_and_differs_from_interleaved_streams() {
        let mut layout = mono8();
        layout.components = 3;
        layout.width = 4;
        layout.height = 3;
        layout.frame_len = 36;
        layout.pi = PhotometricInterpretation::Rgb;
        let raw: Vec<u8> = (0..36).map(|i| (i * 31 + 5) as u8).collect();
        let params = |mode| JpegLsParams {
            interleave_mode: mode,
            ..Default::default()
        };
        let plane = encode(&layout, &raw, &params(1)).unwrap();
        let line = encode(&layout, &raw, &params(2)).unwrap();
        let sample = encode(&layout, &raw, &params(3)).unwrap();
        // T.87 B.2: ILV=0 carries one component per scan; ILV=1/2 use one scan.
        assert_eq!(sos_count(&plane), 3);
        assert_eq!(sos_count(&line), 1);
        assert_eq!(sos_count(&sample), 1);
        assert_ne!(plane, line);
        assert_ne!(plane, sample);
        for encoded in [&plane, &line, &sample] {
            assert_eq!(
                decode(&layout, encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
                raw
            );
        }
    }

    #[test]
    fn default_mode_derives_interleaving_from_the_source_storage() {
        let mut layout = mono8();
        layout.components = 3;
        layout.width = 4;
        layout.height = 3;
        layout.frame_len = 36;
        layout.pi = PhotometricInterpretation::Rgb;
        let params = |mode| JpegLsParams {
            interleave_mode: mode,
            ..Default::default()
        };
        let raw: Vec<u8> = (0..36).map(|i| (i * 13 + 3) as u8).collect();
        // Interleaved storage derives to sample interleaving, which is what
        // deployed decoders read; the default never emits plane interleaving.
        assert_eq!(
            encode(&layout, &raw, &params(0)).unwrap(),
            encode(&layout, &raw, &params(3)).unwrap()
        );
        // Planar storage derives to line interleaving.
        layout.planar = 1;
        assert_eq!(
            encode(&layout, &raw, &params(0)).unwrap(),
            encode(&layout, &raw, &params(2)).unwrap()
        );
        // Mode one unlocks plane interleaving for planar storage as well.
        let plane = encode(&layout, &raw, &params(1)).unwrap();
        assert_eq!(sos_count(&plane), 3);
        assert_eq!(
            decode(&layout, &plane, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
    }

    #[test]
    fn plane_interleaved_scans_support_restart_intervals() {
        use crate::{
            marker::{write_dri, write_sos_ids},
            scan::{encode_restart_scan, ScanConfig},
        };
        let mut layout = mono8();
        layout.components = 3;
        layout.width = 4;
        layout.height = 2;
        layout.frame_len = 24;
        layout.pi = PhotometricInterpretation::Rgb;
        let raw: Vec<u8> = (0..24).map(|i| (i * 23 + 7) as u8).collect();
        let samples: Vec<u16> = raw.iter().map(|v| u16::from(*v)).collect();
        let frame = FrameHeader {
            precision: 8,
            width: 4,
            height: 2,
            components: 3,
        };
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(&mut encoded, &frame).unwrap();
        write_dri(&mut encoded, 1);
        for c in 0..3usize {
            let plane: Vec<u16> = samples.iter().skip(c).step_by(3).copied().collect();
            let cfg = ScanConfig {
                width: 4,
                height: 2,
                components: 1,
                maxval: 255,
                near: 0,
                ilv: 0,
                preset: Preset::defaults(255, 0).unwrap(),
            };
            write_sos_ids(&mut encoded, &[(c + 1) as u8], 0, 0).unwrap();
            // Interval 1 over 2 rows: every plane is split into two segments.
            encoded.extend(encode_restart_scan(cfg, &plane, 1).unwrap());
        }
        write_eoi(&mut encoded);
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
    }

    #[test]
    fn plane_interleaved_scans_may_come_in_any_component_order() {
        use crate::{
            marker::write_sos_ids,
            scan::{encode_scan, ScanConfig},
        };
        let mut layout = mono8();
        layout.components = 3;
        layout.width = 3;
        layout.height = 2;
        layout.frame_len = 18;
        layout.pi = PhotometricInterpretation::Rgb;
        let raw: Vec<u8> = (0..18).map(|i| (i * 29 + 11) as u8).collect();
        let samples: Vec<u16> = raw.iter().map(|v| u16::from(*v)).collect();
        let frame = FrameHeader {
            precision: 8,
            width: 3,
            height: 2,
            components: 3,
        };
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(&mut encoded, &frame).unwrap();
        // Scans arrive as components 3, 1, 2; the SOS id decides where each
        // plane lands, not the scan position.
        for c in [2usize, 0, 1] {
            let plane: Vec<u16> = samples.iter().skip(c).step_by(3).copied().collect();
            let cfg = ScanConfig {
                width: 3,
                height: 2,
                components: 1,
                maxval: 255,
                near: 0,
                ilv: 0,
                preset: Preset::defaults(255, 0).unwrap(),
            };
            write_sos_ids(&mut encoded, &[(c + 1) as u8], 0, 0).unwrap();
            encoded.extend(encode_scan(cfg, &plane).unwrap());
        }
        write_eoi(&mut encoded);
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
    }

    #[test]
    fn decodes_the_official_plane_interleaved_conformance_stream() {
        // T.87 encoder conformance stream T8C0E0.JLS: 256x256 RGB, ILV=0, three
        // plane-interleaved scans of TEST8.PPM. The fixture lives in the ignored
        // interop tree, so the test reports and skips when it is absent.
        let dir = std::path::Path::new("../../.interop/tmp-t87/img");
        let Ok(jls) = std::fs::read(dir.join("T8C0E0.JLS")) else {
            eprintln!("skipping: {} not present", dir.display());
            return;
        };
        let Ok(ppm) = std::fs::read(dir.join("TEST8.PPM")) else {
            eprintln!("skipping: {} not present", dir.display());
            return;
        };
        let mut layout = mono8();
        layout.width = 256;
        layout.height = 256;
        layout.components = 3;
        layout.planar = 0;
        layout.pi = PhotometricInterpretation::Rgb;
        layout.frame_len = 256 * 256 * 3;
        let expected = &ppm[ppm.len() - layout.frame_len..];
        assert_eq!(sos_count(&jls), 3, "the fixture is a three-scan image");
        let decoded = decode(&layout, &jls, &JpegLsParams::default(), Some(0), false).unwrap();
        assert_eq!(decoded.len(), layout.frame_len);
        assert_eq!(decoded, expected, "T8C0E0 must decode to TEST8.PPM");
    }

    fn sos_count(codestream: &[u8]) -> usize {
        codestream
            .windows(2)
            .filter(|w| w[0] == 0xff && w[1] == 0xda)
            .count()
    }

    /// Header token reader for the PGM fixtures of T.87 Annex E.
    fn pgm_token<'a>(data: &'a [u8], index: &mut usize) -> &'a [u8] {
        while *index < data.len() && data[*index] <= b' ' {
            *index += 1;
        }
        let start = *index;
        while *index < data.len() && data[*index] > b' ' {
            *index += 1;
        }
        &data[start..*index]
    }

    fn read_pgm(path: &std::path::Path) -> Option<(usize, usize, Vec<u16>)> {
        let data = std::fs::read(path).ok()?;
        let mut index = 0usize;
        if pgm_token(&data, &mut index) != b"P5" {
            return None;
        }
        let width: usize = std::str::from_utf8(pgm_token(&data, &mut index))
            .ok()?
            .parse()
            .ok()?;
        let height: usize = std::str::from_utf8(pgm_token(&data, &mut index))
            .ok()?
            .parse()
            .ok()?;
        let maxval: u16 = std::str::from_utf8(pgm_token(&data, &mut index))
            .ok()?
            .parse()
            .ok()?;
        if maxval > 255 {
            return None;
        }
        // Exactly one whitespace byte separates the header from the payload.
        let payload = data.get(index + 1..)?;
        let samples = payload.iter().map(|value| u16::from(*value)).collect();
        Some((width, height, samples))
    }

    fn subsampled_layout() -> Layout {
        let mut layout = mono8();
        layout.width = 256;
        layout.height = 256;
        layout.components = 3;
        layout.pi = PhotometricInterpretation::Rgb;
        layout.frame_len = 256 * 256 * 3;
        layout
    }

    #[test]
    fn decodes_the_subsampled_conformance_stream() {
        // T.87 E.1.2 test 7: T8SSE0.JLS is a lossless line-interleaved scan of
        // TEST8 whose components are sub-sampled: red 256x256 (H2V4), green
        // 256x64 (H2V1) and blue 128x128 (H1V2).
        let dir = std::path::Path::new("../../.interop/tmp-t87/img");
        let (Ok(jls), Some(red), Some(green), Some(blue)) = (
            std::fs::read(dir.join("T8SSE0.JLS")),
            read_pgm(&dir.join("TEST8R.PGM")),
            read_pgm(&dir.join("TEST8GR4.PGM")),
            read_pgm(&dir.join("TEST8BS2.PGM")),
        ) else {
            eprintln!(
                "skipping: sub-sampled fixtures are not present in {}",
                dir.display()
            );
            return;
        };
        let layout = subsampled_layout();
        let (decoded, transform) = decode_samples(&layout, &jls, Some(0), false).unwrap();
        assert_eq!(transform, 0);
        let DecodedSamples::Planes(planes, geometry) = decoded else {
            panic!("expected sub-sampled planes")
        };
        assert_eq!(planes.len(), 3);
        assert_eq!((geometry[0].columns, geometry[0].lines), (256, 256));
        assert_eq!((geometry[1].columns, geometry[1].lines), (256, 64));
        assert_eq!((geometry[2].columns, geometry[2].lines), (128, 128));
        for (plane, (width, height, samples)) in planes.iter().zip([&red, &green, &blue]) {
            assert_eq!(*width * *height, plane.len());
            assert_eq!(plane.as_slice(), samples.as_slice(), "plane mismatch");
        }

        // The frame is normalized to three samples per pixel on the full grid
        // by nearest-neighbour replication of each plane.
        let decoded = decode(&layout, &jls, &JpegLsParams::default(), Some(0), false).unwrap();
        assert_eq!(decoded.len(), layout.frame_len);
        let horizontal_max = geometry.iter().map(|grid| grid.horizontal).max().unwrap();
        let vertical_max = geometry.iter().map(|grid| grid.vertical).max().unwrap();
        let mut expected = vec![0u8; layout.frame_len];
        for (index, (plane, grid)) in planes.iter().zip(&geometry).enumerate() {
            for y in 0..layout.height {
                let source_y = y * grid.vertical / vertical_max;
                for x in 0..layout.width {
                    let source_x = x * grid.horizontal / horizontal_max;
                    expected[(y * layout.width + x) * 3 + index] =
                        plane[source_y * grid.columns + source_x] as u8;
                }
            }
        }
        assert_eq!(decoded, expected);
    }

    #[test]
    fn near_lossless_subsampled_stream_stays_within_the_near_bound() {
        // T.87 E.1.2 test 8: the same frame with NEAR=3.
        let dir = std::path::Path::new("../../.interop/tmp-t87/img");
        let (Ok(jls), Some(red), Some(green), Some(blue)) = (
            std::fs::read(dir.join("T8SSE3.JLS")),
            read_pgm(&dir.join("TEST8R.PGM")),
            read_pgm(&dir.join("TEST8GR4.PGM")),
            read_pgm(&dir.join("TEST8BS2.PGM")),
        ) else {
            eprintln!(
                "skipping: sub-sampled fixtures are not present in {}",
                dir.display()
            );
            return;
        };
        let layout = subsampled_layout();
        let (decoded, _) = decode_samples(&layout, &jls, Some(3), false).unwrap();
        let DecodedSamples::Planes(planes, _) = decoded else {
            panic!("expected sub-sampled planes")
        };
        let mut worst = 0u16;
        for (plane, (_, _, samples)) in planes.iter().zip([&red, &green, &blue]) {
            for (reconstructed, source) in plane.iter().zip(samples) {
                worst = worst.max(reconstructed.abs_diff(*source));
            }
        }
        assert!(worst <= 3, "worst near-lossless error {worst} exceeds NEAR");
    }

    #[test]
    fn subsampled_restart_intervals_count_line_interleaved_mcus() {
        // T.87 B.4: a line-interleaved MCU holds V1 lines of C1, then V2 of C2
        // and V3 of C3, so this image has 256/4 = 64 MCUs. With interval 64 the
        // scan holds one segment (no markers needed); interval 63 would need
        // two and must be rejected, which also proves the count is not the
        // 256 line count of the unsampled layout.
        let dir = std::path::Path::new("../../.interop/tmp-t87/img");
        let Ok(jls) = std::fs::read(dir.join("T8SSE0.JLS")) else {
            eprintln!(
                "skipping: sub-sampled fixtures are not present in {}",
                dir.display()
            );
            return;
        };
        let layout = subsampled_layout();
        let sos = jls
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        let with_dri = |interval: u16| {
            let mut codestream = jls[..sos].to_vec();
            write_dri(&mut codestream, interval);
            codestream.extend(&jls[sos..]);
            codestream
        };
        assert!(decode(
            &layout,
            &with_dri(64),
            &JpegLsParams::default(),
            Some(0),
            false
        )
        .is_ok());
        // A DRI larger than the MCU count still means one segment.
        assert!(decode(
            &layout,
            &with_dri(128),
            &JpegLsParams::default(),
            Some(0),
            false
        )
        .is_ok());
        for interval in [32u16, 63] {
            let error = decode(
                &layout,
                &with_dri(interval),
                &JpegLsParams::default(),
                Some(0),
                false,
            )
            .unwrap_err();
            assert!(error.contains("restart marker count"), "{error}");
        }
    }

    /// Three-component RGB layout with the given allocation.
    fn rgb_layout(width: usize, height: usize, bits_allocated: u16, bits_stored: u8) -> Layout {
        let mut layout = mono8();
        layout.width = width;
        layout.height = height;
        layout.components = 3;
        layout.bits_allocated = bits_allocated;
        layout.bits_stored = bits_stored;
        layout.pi = PhotometricInterpretation::Rgb;
        layout.frame_len = width * height * 3 * usize::from(bits_allocated / 8);
        layout
    }

    /// Appends a colour-transform APP8 segment to a codestream, right after SOI.
    fn with_color_transform(codestream: &[u8], transform: u8) -> Vec<u8> {
        let mut tagged = codestream[..2].to_vec();
        write_color_transform(&mut tagged, transform).unwrap();
        tagged.extend(&codestream[2..]);
        tagged
    }

    #[test]
    fn color_transformations_round_trip_in_every_layout() {
        for (bits_allocated, bits_stored) in [(8u16, 8u8), (16, 16)] {
            let layout = rgb_layout(5, 3, bits_allocated, bits_stored);
            let maxval = (1u32 << bits_stored) - 1;
            let samples: Vec<u16> = (0..layout.width * layout.height * 3)
                .map(|i| ((i as u32 * 977 + 13) % (maxval + 1)) as u16)
                .collect();
            let raw = layout.write(&samples).unwrap();
            for transform in 1..=3u32 {
                for interleave_mode in [0u32, 2, 3] {
                    let params = JpegLsParams {
                        color_transformation: transform,
                        interleave_mode,
                        ..Default::default()
                    };
                    let encoded = encode(&layout, &raw, &params).unwrap();
                    assert_eq!(
                        parse_header(&encoded).unwrap().color_transformation,
                        transform as u8
                    );
                    assert_eq!(
                        decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false)
                            .unwrap(),
                        raw,
                        "HP{transform} {bits_stored}bit ilv{interleave_mode}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_color_transformations_that_charls_cannot_code() {
        // CharLS reports `UnsupportedBitDepthForTransform` for 12-bit samples,
        // because a transformed value no longer fits MAXVAL.
        let layout = rgb_layout(2, 2, 16, 12);
        let raw = layout.write(&[1u16; 12]).unwrap();
        assert!(encode(
            &layout,
            &raw,
            &JpegLsParams {
                color_transformation: 1,
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("8 or 16 bits stored"));
    }

    #[test]
    fn writes_the_color_transform_segment_with_its_id() {
        let layout = rgb_layout(2, 2, 8, 8);
        let samples: Vec<u16> = (0..12).map(|i| (i * 19) as u16).collect();
        let raw = layout.write(&samples).unwrap();
        for transform in 1..=3u32 {
            let encoded = encode(
                &layout,
                &raw,
                &JpegLsParams {
                    color_transformation: transform,
                    ..Default::default()
                },
            )
            .unwrap();
            // SOI, then APP8 "mrfx" with the transform id, then SOF55.
            assert_eq!(
                &encoded[2..11],
                &[
                    0xff,
                    0xe8,
                    0x00,
                    0x07,
                    b'm',
                    b'r',
                    b'f',
                    b'x',
                    transform as u8
                ]
            );
            assert_eq!(&encoded[11..13], &[0xff, 0xf7]);
        }
        let plain = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        assert!(!plain.windows(4).any(|window| window == b"mrfx"));
    }

    #[test]
    fn applies_the_inverse_color_transform_of_a_foreign_segment() {
        // The stream holds plain RGB samples; adding an `mrfx` segment must make
        // the decoder undo a transform that the encoder never applied, so the
        // expected output follows the CharLS inverse formulas directly.
        let layout = rgb_layout(3, 2, 8, 8);
        let samples: Vec<u16> = (0..18).map(|i| (i * 11) % 256).collect();
        let raw = layout.write(&samples).unwrap();
        let plain = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        assert_eq!(
            decode(&layout, &plain, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
        for transform in 1..=3u8 {
            let mut expected = samples.clone();
            for pixel in expected.chunks_mut(3) {
                let (v1, v2, v3) = (
                    i32::from(pixel[0]),
                    i32::from(pixel[1]),
                    i32::from(pixel[2]),
                );
                let (r, g, b) = match transform {
                    // R = v1+v2-128, G = v2, B = v3+v2-128
                    1 => (v1 + v2 - 128, v2, v3 + v2 - 128),
                    // R = v1+v2-128, G = v2, B = v3+((R+G)>>1)-128
                    2 => {
                        let r = (v1 + v2 - 128).rem_euclid(256);
                        (r, v2, v3 + ((r + v2) >> 1) - 128)
                    }
                    // G = v1-((v3+v2)>>2)+64, R = v3+G-128, B = v2+G-128
                    _ => {
                        let g = v1 - ((v3 + v2) >> 2) + 64;
                        (v3 + g - 128, g, v2 + g - 128)
                    }
                };
                pixel[0] = r.rem_euclid(256) as u16;
                pixel[1] = g.rem_euclid(256) as u16;
                pixel[2] = b.rem_euclid(256) as u16;
            }
            assert_eq!(
                decode(
                    &layout,
                    &with_color_transform(&plain, transform),
                    &JpegLsParams::default(),
                    Some(0),
                    false
                )
                .unwrap(),
                layout.write(&expected).unwrap(),
                "HP{transform} inverse"
            );
        }
    }

    #[test]
    fn rejects_unknown_and_misplaced_color_transformations() {
        let layout = rgb_layout(2, 2, 8, 8);
        let raw = layout
            .write(&(0..12).map(|i| (i * 7) as u16).collect::<Vec<_>>())
            .unwrap();
        let plain = encode(&layout, &raw, &JpegLsParams::default()).unwrap();
        let mut bad = plain[..2].to_vec();
        bad.extend([0xff, 0xe8, 0x00, 0x07, b'm', b'r', b'f', b'x', 4]);
        bad.extend(&plain[2..]);
        assert!(
            decode(&layout, &bad, &JpegLsParams::default(), Some(0), false)
                .unwrap_err()
                .contains("unknown JPEG-LS color transformation")
        );

        // A transform needs three components on both paths.
        assert!(encode(
            &mono8(),
            &[7],
            &JpegLsParams {
                color_transformation: 1,
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("three unsigned components"));
        let mono = encode(
            &mono8(),
            &[7],
            &JpegLsParams {
                near_lossless: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(decode(
            &mono8(),
            &with_color_transform(&mono, 2),
            &JpegLsParams::default(),
            Some(0),
            false
        )
        .unwrap_err()
        .contains("three components"));

        // Out-of-range request values are rejected before coding.
        assert!(encode(
            &layout,
            &raw,
            &JpegLsParams {
                color_transformation: 9,
                ..Default::default()
            }
        )
        .is_err());
    }

    #[test]
    fn color_transformation_combines_with_restarts() {
        let layout = rgb_layout(6, 4, 8, 8);
        let samples: Vec<u16> = (0..layout.width * layout.height * 3)
            .map(|i| (i * 13 % 256) as u16)
            .collect();
        let raw = layout.write(&samples).unwrap();
        let params = JpegLsParams {
            color_transformation: 2,
            interleave_mode: 3,
            restart_interval: 2,
            ..Default::default()
        };
        let encoded = encode(&layout, &raw, &params).unwrap();
        assert!(encoded.windows(2).any(|window| window == [0xff, 0xd0]));
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            raw
        );
    }

    #[test]
    fn rejects_color_transformations_on_plane_interleaved_scans() {
        // CharLS skips HP transforms for non-interleaved scans, so a plane
        // interleaved stream with a transform has no implementation that
        // inverts it; the encoder refuses to write one.
        let layout = rgb_layout(6, 4, 8, 8);
        let raw = layout
            .write(&vec![7u16; layout.width * layout.height * 3])
            .unwrap();
        for (interleave_mode, transformation) in [(1u32, 1u32), (1, 2), (1, 3)] {
            let params = JpegLsParams {
                color_transformation: transformation,
                interleave_mode,
                ..Default::default()
            };
            let error = encode(&layout, &raw, &params).unwrap_err();
            assert!(
                error.contains("cannot carry a JPEG-LS color transformation"),
                "unexpected error: {error}"
            );
        }
        // Line and sample interleaving still accept the transform.
        for interleave_mode in [2u32, 3] {
            let params = JpegLsParams {
                color_transformation: 1,
                interleave_mode,
                ..Default::default()
            };
            let encoded = encode(&layout, &raw, &params).unwrap();
            assert_eq!(
                decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
                raw
            );
        }
    }

    #[test]
    fn decodes_lse_with_reduced_maxval_and_custom_reset() {
        let mut layout = mono8();
        layout.width = 32;
        layout.height = 3;
        layout.frame_len = 96;
        let preset = Preset::new(100, 3, 7, 21, 8).unwrap();
        let values = (0..96)
            .map(|i| if i % 5 < 3 { 0 } else { i % 101 })
            .collect::<Vec<u16>>();
        let entropy = encode_scan(
            ScanConfig {
                width: 32,
                height: 3,
                components: 1,
                maxval: 100,
                near: 0,
                ilv: 0,
                preset,
            },
            &values,
        )
        .unwrap();
        let mut encoded = Vec::new();
        write_soi(&mut encoded);
        write_sof55(
            &mut encoded,
            &FrameHeader {
                precision: 8,
                width: 32,
                height: 3,
                components: 1,
            },
        )
        .unwrap();
        encoded.extend([0xff, 0xf8, 0, 13, 1, 0, 100, 0, 3, 0, 7, 0, 21, 0, 8]);
        write_sos(&mut encoded, 1, 0, 0).unwrap();
        encoded.extend(entropy);
        write_eoi(&mut encoded);
        assert_eq!(
            decode(&layout, &encoded, &JpegLsParams::default(), Some(0), false).unwrap(),
            values.iter().map(|v| *v as u8).collect::<Vec<_>>()
        );
    }

    #[test]
    fn deterministic_layout_matrix_preserves_samples_and_near_bound() {
        for bits in 2..=16 {
            let maxval = ((1u32 << bits) - 1) as u16;
            for near in [0, 1, 3.min(maxval / 2), 255.min(maxval / 2)] {
                for (width, height) in [(1, 1), (1, 17), (17, 1), (13, 9)] {
                    for (components, planar, ilv) in [(1, 0, 0), (3, 0, 2), (3, 0, 3), (3, 1, 0)] {
                        let layout = Layout {
                            width,
                            height,
                            bits_allocated: if bits <= 8 { 8 } else { 16 },
                            bits_stored: bits,
                            components,
                            planar,
                            signed: false,
                            pi: if components == 1 {
                                PhotometricInterpretation::Monochrome2
                            } else {
                                PhotometricInterpretation::Rgb
                            },
                            frame_len: width
                                * height
                                * components as usize
                                * if bits <= 8 { 1 } else { 2 },
                        };
                        let values = (0..width * height * components as usize)
                            .map(|i| match i % 7 {
                                0..=2 => 0,
                                3 => maxval,
                                _ => ((i * 7919 + i * i * 17) & usize::from(maxval)) as u16,
                            })
                            .collect::<Vec<_>>();
                        let raw = layout.write(&values).unwrap();
                        let params = JpegLsParams {
                            near_lossless: u32::from(near),
                            interleave_mode: ilv,
                            ..Default::default()
                        };
                        let encoded = encode(&layout, &raw, &params).unwrap();
                        let decoded = decode(&layout, &encoded, &params, None, false).unwrap();
                        let actual = layout.read(&decoded).unwrap();
                        assert!(values.iter().zip(&actual).all(|(a, b)| a.abs_diff(*b) <= near),
                            "bits={bits}, near={near}, {width}x{height}, components={components}, planar={planar}, ilv={ilv}");
                    }
                }
            }
        }
    }
}
