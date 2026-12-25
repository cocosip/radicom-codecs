#![allow(clippy::chunks_exact_to_as_chunks, clippy::too_many_arguments)]

use super::bit::{BitReader, BitWriter};
use super::color::JpegColorSpace;
use super::huffman::HuffmanTable;
use super::marker::{check_trailing, Marker, MarkerReader, MarkerWriter};
use super::sequential::FrameExpectation;

#[cfg(target_arch = "aarch64")]
#[path = "lossless_neon.rs"]
mod neon;

/// One built lossless DC Huffman table: symbol counts, symbol values and the
/// derived code table.
type DcTable = (Vec<u8>, Vec<u8>, HuffmanTable);
type ScanTable<'a> = (usize, &'a HuffmanTable, [u32; 1024]);

/// One item of the scan walk: a coded difference (with its component) or a
/// restart boundary.
enum ScanEvent {
    Difference(u8, i32),
    Restart(u8),
}

/// Scan policy imposed by the transfer syntax that owns the codestream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Process 14 (`.57`): predictors 1..=7 and a point transform are allowed.
    Process14,
    /// Process 14, selection value 1 (`.70`): predictor 1, point transform 0.
    Sv1,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LosslessFrame {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) precision: u8,
    pub(crate) components: u8,
    pub(crate) samples: Vec<u16>,
}

impl LosslessFrame {
    pub(crate) fn new(
        width: usize,
        height: usize,
        precision: u8,
        components: u8,
        samples: Vec<u16>,
    ) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("JPEG dimensions must be non-zero".to_owned());
        }
        if width > u16::MAX as usize || height > u16::MAX as usize {
            return Err("JPEG dimensions exceed 16-bit SOF limits".to_owned());
        }
        if !(2..=16).contains(&precision) {
            return Err(format!(
                "JPEG lossless precision {precision} is outside 2..=16"
            ));
        }
        if !(1..=3).contains(&components) {
            return Err(format!(
                "JPEG component count {components} is outside 1..=3"
            ));
        }
        let expected = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(usize::from(components)))
            .ok_or_else(|| "JPEG sample count overflows usize".to_owned())?;
        if samples.len() != expected {
            return Err(format!(
                "JPEG sample count {} does not match expected {expected}",
                samples.len()
            ));
        }
        let max = (1u32 << precision) - 1;
        if samples.iter().any(|&sample| u32::from(sample) > max) {
            return Err("JPEG sample exceeds the declared precision".to_owned());
        }
        Ok(Self {
            width,
            height,
            precision,
            components,
            samples,
        })
    }

    pub(crate) fn encode_with_colorspace(
        &self,
        predictor: u8,
        point_transform: u8,
        restart_interval: Option<u16>,
        colorspace: JpegColorSpace,
    ) -> Result<Vec<u8>, String> {
        let components = (0..self.components).collect::<Vec<_>>();
        self.encode_scans_with_colorspace(
            predictor,
            point_transform,
            restart_interval,
            std::slice::from_ref(&components),
            colorspace,
        )
    }

    /// Test entry point: synthetic frames use the YCbCr table layout.
    #[cfg(test)]
    pub(crate) fn encode(
        &self,
        predictor: u8,
        point_transform: u8,
        restart_interval: Option<u16>,
    ) -> Result<Vec<u8>, String> {
        self.encode_with_colorspace(
            predictor,
            point_transform,
            restart_interval,
            test_colorspace(self.components),
        )
    }

    /// Test entry point: synthetic frames use the YCbCr table layout.
    #[cfg(test)]
    fn encode_scans(
        &self,
        predictor: u8,
        point_transform: u8,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
    ) -> Result<Vec<u8>, String> {
        self.encode_scans_with_colorspace(
            predictor,
            point_transform,
            restart_interval,
            scans,
            test_colorspace(self.components),
        )
    }

    /// Encode one or more scans. A scan is a list of component indices carried
    /// by that scan; T.81 permits a non-interleaved scan per component.
    fn encode_scans_with_colorspace(
        &self,
        predictor: u8,
        point_transform: u8,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
        colorspace: JpegColorSpace,
    ) -> Result<Vec<u8>, String> {
        validate_predictor(predictor)?;
        validate_point_transform(self.precision, point_transform)?;
        if let Some(interval) = restart_interval {
            if interval == 0 {
                return Err("JPEG restart interval must be non-zero".to_owned());
            }
            // A lossless MCU is one sample, so one MCU row is the image width.
            // libijg-based decoders (DCMTK, fo-dicom) reject a lossless DRI that
            // is not an integer number of MCU rows, so the encoder refuses it.
            if !usize::from(interval).is_multiple_of(self.width) {
                return Err(format!(
                    "JPEG lossless restart interval {interval} must be a multiple of the image width {}",
                    self.width
                ));
            }
        }
        let effective_precision = self.precision - point_transform;
        let initial = 1i32 << (effective_precision - 1);

        // Validate every scan before the frequency pass reads samples through it.
        let mut seen = [false; 3];
        for scan in scans {
            if scan.is_empty() {
                return Err("JPEG lossless scan has no components".to_owned());
            }
            for &component in scan {
                let slot = usize::from(component);
                if slot >= usize::from(self.components) {
                    return Err(format!(
                        "JPEG scan references component {component} outside the frame"
                    ));
                }
                if seen[slot] {
                    return Err(format!("JPEG lossless scan repeats component {component}"));
                }
                seen[slot] = true;
            }
        }

        // libjpeg (`optimize_coding = TRUE`) sizes each DC table from the actual
        // differences before coding them. Components that share a table (all of
        // them for grayscale/RGB, luma vs chroma for YCbCr) share statistics.
        let mut used = [false; 2];
        for scan in scans {
            for &component in scan {
                used[usize::from(colorspace.table_id(usize::from(component)))] = true;
            }
        }
        let mut frequencies = [[0u32; 256]; 2];
        // Above prediction otherwise uses the general scan walker twice.
        let shared_dc_min_samples = if predictor == 2 { 1024 } else { 4096 };
        let shared_dc = matches!(predictor, 1 | 2)
            && point_transform == 0
            && restart_interval.is_none()
            && !used[1]
            && scans.len() == 1
            && scans[0].iter().copied().eq(0..self.components)
            && self.samples.len() >= shared_dc_min_samples;
        let mut reconstructed = if shared_dc || (predictor == 1 && restart_interval.is_none()) {
            Vec::new()
        } else {
            allocate_samples(self.samples.len())?
        };
        for scan in scans {
            if shared_dc {
                self.count_differences(predictor, &mut frequencies[0]);
                continue;
            }
            self.walk_scan(
                scan,
                &mut reconstructed,
                predictor,
                point_transform,
                restart_interval,
                effective_precision,
                initial,
                |event| {
                    if let ScanEvent::Difference(component, difference) = event {
                        let table = usize::from(colorspace.table_id(usize::from(component)));
                        frequencies[table][usize::from(category(difference))] += 1;
                    }
                    Ok(())
                },
            )?;
        }
        let mut tables: [Option<DcTable>; 2] = [None, None];
        for (id, used) in used.iter().enumerate() {
            if !used {
                continue;
            }
            let (counts, values) = HuffmanTable::optimal(&frequencies[id]);
            let table = HuffmanTable::new(&counts, &values)?;
            tables[id] = Some((counts, values, table));
        }

        let mut output = MarkerWriter::default();
        colorspace.write_file_header(&mut output)?;
        output.write_segment(Marker::Sof3, &sof_payload(self, colorspace)?)?;
        let mut sent = [false; 2];
        let mut last_restart_interval = 0u16;
        reconstructed.fill(0);
        for scan in scans {
            // jcmarker.c `write_scan_header`: the scan's DC DHT(s) first, then
            // DRI if the interval changed, then SOS.
            for &component in scan {
                let id = usize::from(colorspace.table_id(usize::from(component)));
                if !sent[id] {
                    let (counts, values, _) = tables[id]
                        .as_ref()
                        .ok_or_else(|| "JPEG lossless Huffman table was not built".to_owned())?;
                    output.write_segment(Marker::Dht, &dht_payload(id as u8, counts, values))?;
                    sent[id] = true;
                }
            }
            if let Some(interval) = restart_interval {
                if interval != last_restart_interval {
                    output.write_segment(Marker::Dri, &interval.to_be_bytes())?;
                    last_restart_interval = interval;
                }
            }
            output.write_segment(
                Marker::Sos,
                &sos_payload(scan, predictor, point_transform, colorspace)?,
            )?;
            let mut entropy = BitWriter::default();
            if shared_dc {
                encode_shared_dc(
                    self,
                    predictor,
                    &tables[0].as_ref().unwrap().2,
                    &mut entropy,
                );
                entropy.flush_to_byte();
                output_bytes(&mut output, entropy.take_bytes());
                continue;
            }
            // With 8-bit left prediction all differences fit in -255..=255.
            // An interleaved RGB or grayscale scan uses a single DC table.
            let cached = if self.precision == 8
                && predictor == 1
                && self.samples.len() >= 4096
                && !used[1]
            {
                tables[0].as_ref().map(|(_, _, table)| {
                    std::array::from_fn::<_, 512, _>(|index| {
                        let difference = index as i32 - 255;
                        let width = category(difference);
                        table.codeword(width).map_or((0, 0), |(code, bits)| {
                            (
                                (u32::from(code) << width) | encode_amplitude(difference, width),
                                bits + width,
                            )
                        })
                    })
                })
            } else {
                None
            };
            self.walk_scan(
                scan,
                &mut reconstructed,
                predictor,
                point_transform,
                restart_interval,
                effective_precision,
                initial,
                |event| match event {
                    ScanEvent::Difference(component, difference) => {
                        if let Some(codes) = &cached {
                            let (value, bits) = codes[(difference + 255) as usize];
                            return entropy.write_bits(value, bits);
                        }
                        let id = usize::from(colorspace.table_id(usize::from(component)));
                        let (_, _, huffman) = tables[id].as_ref().ok_or_else(|| {
                            "JPEG lossless Huffman table was not built".to_owned()
                        })?;
                        let category = category(difference);
                        if category != 0 && category != 16 {
                            let amplitude = encode_amplitude(difference, category);
                            huffman.encode_with_suffix(category, amplitude, category, &mut entropy)
                        } else {
                            huffman.encode(category, &mut entropy)
                        }
                    }
                    ScanEvent::Restart(index) => {
                        entropy.flush_to_byte();
                        output_bytes(&mut output, entropy.take_bytes());
                        output.write_marker(Marker::Restart(index))
                    }
                },
            )?;
            entropy.flush_to_byte();
            output_bytes(&mut output, entropy.take_bytes());
        }
        output.write_marker(Marker::Eoi)?;
        Ok(output.into_bytes())
    }

    fn differences(&self, predictor: u8, mut visit: impl FnMut(&[u16])) {
        let stride = usize::from(self.components);
        let initial = [1u16 << (self.precision - 1); 3];
        let mut previous_row = &initial[..stride];
        let mut scratch = [0; 256];
        for (y, row) in self.samples.chunks_exact(self.width * stride).enumerate() {
            let (values, predictions) = if predictor == 2 && y != 0 {
                (row, previous_row)
            } else {
                for c in 0..stride {
                    scratch[c] = row[c].wrapping_sub(previous_row[c]);
                }
                visit(&scratch[..stride]);
                (&row[stride..], row)
            };
            for (values, predictions) in values.chunks(256).zip(predictions.chunks(256)) {
                let differences = &mut scratch[..values.len()];
                for ((out, &value), &prediction) in
                    differences.iter_mut().zip(values).zip(predictions)
                {
                    *out = value.wrapping_sub(prediction);
                }
                visit(differences);
            }
            previous_row = row;
        }
    }

    fn count_differences(&self, predictor: u8, frequencies: &mut [u32; 256]) {
        // Independent counters keep short repeated categories from serializing the histogram.
        let mut counts = [[0u32; 17]; 4];
        self.differences(predictor, |differences| {
            let (blocks, tail) = differences.as_chunks::<8>();
            for block in blocks {
                if *block == [0; 8] {
                    counts[0][0] += 8;
                } else {
                    for (i, &difference) in block.iter().enumerate() {
                        let category = category(i32::from(difference as i16));
                        counts[i % 4][usize::from(category)] += 1;
                    }
                }
            }
            for &difference in tail {
                counts[0][usize::from(category(i32::from(difference as i16)))] += 1;
            }
        });
        for lane in counts {
            for (frequency, count) in frequencies.iter_mut().zip(lane) {
                *frequency += count;
            }
        }
    }

    /// Walks one scan in coding order, reporting each coded difference and each
    /// restart boundary. Both the frequency pass and the entropy pass use this
    /// walk, so the table can never disagree with the symbols actually coded.
    #[allow(clippy::too_many_arguments)]
    fn walk_scan(
        &self,
        scan: &[u8],
        reconstructed: &mut [u16],
        predictor: u8,
        point_transform: u8,
        restart_interval: Option<u16>,
        effective_precision: u8,
        initial: i32,
        mut visit: impl FnMut(ScanEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        if predictor == 1 && restart_interval.is_none() {
            let stride = usize::from(self.components);
            let row_width = self.width * stride;
            match (stride, scan) {
                (1, [0]) => {
                    return self.walk_interleaved_left::<1>(
                        point_transform,
                        effective_precision,
                        initial,
                        visit,
                    )
                }
                (3, [0, 1, 2]) => {
                    return self.walk_interleaved_left::<3>(
                        point_transform,
                        effective_precision,
                        initial,
                        visit,
                    )
                }
                _ => {}
            }
            let mut previous_first = [initial; 3];
            for row in self.samples.chunks_exact(row_width) {
                let mut left = previous_first;
                for &component in scan {
                    let c = usize::from(component);
                    previous_first[c] = i32::from(row[c] >> point_transform);
                }
                for pixel in row.chunks_exact(stride) {
                    for &component in scan {
                        let c = usize::from(component);
                        let value = i32::from(pixel[c] >> point_transform);
                        let diff = encode_difference(value - left[c], effective_precision);
                        visit(ScanEvent::Difference(component, diff))?;
                        left[c] = value;
                    }
                }
            }
            return Ok(());
        }
        let mut restart_index = 0u8;
        // T.81 G.1.2: the first row of a scan or restart interval uses the
        // one-dimensional predictor (libjpeg's first-row undifferencer), so
        // every interval needs its own first row, not just the first sample.
        let mut interval_start_row = 0usize;
        for pixel in 0..self.width * self.height {
            let x = pixel % self.width;
            let y = pixel / self.width;
            let restart_pixel = restart_interval
                .is_some_and(|interval| pixel != 0 && pixel.is_multiple_of(usize::from(interval)));
            if restart_pixel {
                visit(ScanEvent::Restart(restart_index))?;
                restart_index = (restart_index + 1) & 7;
                interval_start_row = y;
            }
            for &component in scan {
                let index = pixel * usize::from(self.components) + usize::from(component);
                let shifted = i32::from(self.samples[index] >> point_transform);
                let prediction = predict(
                    reconstructed,
                    index,
                    x,
                    self.width,
                    self.components,
                    predictor,
                    initial,
                    y == interval_start_row,
                );
                visit(ScanEvent::Difference(
                    component,
                    encode_difference(shifted - prediction, effective_precision),
                ))?;
                reconstructed[index] = u16::try_from(shifted)
                    .map_err(|_| "JPEG reconstructed sample is outside u16".to_owned())?;
            }
        }
        Ok(())
    }

    /// For column zero, predictor 1 uses the value immediately above.
    /// The remaining columns use the preceding sample of the same component.
    fn walk_interleaved_left<const N: usize>(
        &self,
        transform: u8,
        precision: u8,
        initial: i32,
        mut visit: impl FnMut(ScanEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut above = [initial; N];
        for row in self.samples.chunks_exact(self.width * N) {
            let mut left = above;
            for pixel in row.as_chunks::<N>().0 {
                for c in 0..N {
                    let value = i32::from(pixel[c] >> transform);
                    let difference = encode_difference(value - left[c], precision);
                    visit(ScanEvent::Difference(c as u8, difference))?;
                    left[c] = value;
                }
            }
            for c in 0..N {
                above[c] = i32::from(row[c] >> transform);
            }
        }
        Ok(())
    }
    pub(crate) fn decode(
        data: &[u8],
        selection: Selection,
        expected: Option<&FrameExpectation>,
    ) -> Result<(Self, Option<JpegColorSpace>), String> {
        let mut reader = MarkerReader::new(data);
        expect_marker(&mut reader, Marker::Soi)?;
        let mut tables: [Option<HuffmanTable>; 4] = [None, None, None, None];
        let mut restart_interval = None;
        let mut decoded = [false; 3];
        let mut header = None;
        let mut adobe_untransformed = None;
        let mut samples = Vec::new();
        let mut shifted_samples = Vec::new();
        loop {
            let (marker, payload) = reader.read_segment()?;
            match marker {
                Marker::Sof3 => {
                    if header.is_some() {
                        return Err("JPEG frame has more than one SOF3 segment".to_owned());
                    }
                    let (width, height, precision, components, component_ids) =
                        parse_sof(&payload)?;
                    if !(2..=16).contains(&precision) {
                        return Err(format!(
                            "JPEG lossless precision {precision} is outside 2..=16"
                        ));
                    }
                    if let Some(expected) = expected {
                        if width != expected.width
                            || height != expected.height
                            || precision != expected.precision
                            || components != expected.components
                        {
                            return Err("codestream layout does not match destination".to_owned());
                        }
                    }
                    let count = (width as u64) * (height as u64) * u64::from(components);
                    if count > crate::MAX_DECODED_SAMPLES {
                        return Err(format!(
                            "JPEG SOF3 declares {count} samples, above the {} sample limit",
                            crate::MAX_DECODED_SAMPLES
                        ));
                    }
                    let count = usize::try_from(count)
                        .map_err(|_| "JPEG sample count overflows usize".to_owned())?;
                    samples = allocate_samples(count)?;
                    header = Some((width, height, precision, components, component_ids));
                }
                Marker::Dht => parse_dht(&payload, &mut tables)?,
                // Lossless JPEG carries no quantization table; T.81 fixes no
                // order for the table segments before SOS (libijg writes DQT
                // and DHT ahead of SOF), so a DQT is legal and unused here.
                Marker::Dqt => {}
                Marker::Dri => restart_interval = parse_restart_interval(&payload)?,
                Marker::App(14) if payload.starts_with(b"Adobe") => {
                    let untransformed = payload.get(11) == Some(&0);
                    *adobe_untransformed.get_or_insert(true) &= untransformed;
                }
                Marker::App(_) | Marker::Com => {}
                Marker::Sos => {
                    let Some((width, height, precision, components, component_ids)) = header else {
                        return Err("missing JPEG SOF3".to_owned());
                    };
                    let scan = parse_sos(&payload, precision, components, &component_ids)?;
                    if scan.point_transform != 0 && shifted_samples.is_empty() {
                        shifted_samples = allocate_samples(samples.len())?;
                    }
                    if selection == Selection::Sv1
                        && (scan.predictor != 1 || scan.point_transform != 0)
                    {
                        return Err(format!(
                            "JPEG SV1 scan uses predictor {} and point transform {}; SV1 requires predictor 1 and point transform 0",
                            scan.predictor, scan.point_transform
                        ));
                    }
                    for &(component, _) in &scan.components {
                        if decoded[usize::from(component)] {
                            return Err(format!(
                                "JPEG lossless component {} appears in more than one scan",
                                component_ids[usize::from(component)]
                            ));
                        }
                        decoded[usize::from(component)] = true;
                    }
                    let consumed = decode_scan(
                        data,
                        reader.position(),
                        &scan,
                        &tables,
                        restart_interval,
                        width,
                        height,
                        components,
                        precision,
                        &mut samples,
                        &mut shifted_samples,
                    )?;
                    reader.seek(reader.position() + consumed);
                }
                Marker::Eoi => break,
                other => return Err(format!("unexpected JPEG marker {other:?}")),
            }
        }
        check_trailing(data, reader.position())?;
        let Some((width, height, precision, components, ids)) = header else {
            return Err("missing JPEG SOF3".to_owned());
        };
        if decoded[..usize::from(components)].iter().any(|&seen| !seen) {
            return Err("JPEG lossless stream does not decode every component".to_owned());
        }
        // SOF validation and the scan reconstruction already checked the
        // dimensions, sample count and range of every decoded component.
        let colorspace =
            (adobe_untransformed == Some(true) && &ids == b"RGB").then_some(JpegColorSpace::Rgb);
        Ok((
            Self {
                width,
                height,
                precision,
                components,
                samples,
            },
            colorspace,
        ))
    }
}

fn encode_shared_dc(
    frame: &LosslessFrame,
    predictor: u8,
    table: &HuffmanTable,
    bits: &mut BitWriter,
) {
    let code = |difference: i32| {
        let category = category(difference);
        let Some((prefix, width)) = table.codeword(category) else {
            return (0, 0);
        };
        if matches!(category, 0 | 16) {
            (u32::from(prefix), width)
        } else {
            (
                (u32::from(prefix) << category) | encode_amplitude(difference, category),
                width + category,
            )
        }
    };
    let cache: [_; 512] = std::array::from_fn(|i| code(i as i32 - 256));
    let put = |bits: &mut BitWriter, raw: u16| {
        let difference = i32::from(raw as i16);
        let (value, width) = if (-256..256).contains(&difference) {
            cache[(difference + 256) as usize]
        } else {
            code(difference)
        };
        bits.write_codeword(value, width);
    };
    let (value, width) = cache[256];
    let zeros = if width <= 4 {
        (0..8).fold(0, |word, _| (word << width) | value)
    } else {
        0
    };
    frame.differences(predictor, |differences| {
        let (blocks, tail) = differences.as_chunks::<8>();
        for block in blocks {
            if width <= 4 && *block == [0; 8] {
                bits.write_codeword(zeros, width * 8);
            } else {
                for &raw in block {
                    put(bits, raw);
                }
            }
        }
        for &raw in tail {
            put(bits, raw);
        }
    });
}

/// One lossless scan: the components it carries (as frame component indices plus
/// their DC Huffman table selectors), the predictor and the point transform.
struct Scan {
    components: Vec<(u8, u8)>,
    predictor: u8,
    point_transform: u8,
}

#[allow(clippy::too_many_arguments)]
fn decode_scan(
    data: &[u8],
    start: usize,
    scan: &Scan,
    tables: &[Option<HuffmanTable>; 4],
    restart_interval: Option<u16>,
    width: usize,
    height: usize,
    components: u8,
    precision: u8,
    samples: &mut [u16],
    shifted_samples: &mut [u16],
) -> Result<usize, String> {
    let entropy = data
        .get(start..)
        .ok_or_else(|| "JPEG entropy stream starts outside input".to_owned())?;
    let mut bits = BitReader::new(entropy);
    let effective_precision = precision - scan.point_transform;
    let initial = 1i32 << (effective_precision - 1);
    let stride = usize::from(components);
    let mut restart_index = 0u8;
    let mut next_restart = restart_interval.map_or(usize::MAX, usize::from);
    if matches!(scan.predictor, 1 | 2)
        && scan.point_transform == 0
        && restart_interval.is_none()
        && samples.len() >= 256
        && scan.components.len() == stride
        && scan
            .components
            .iter()
            .enumerate()
            .all(|(slot, &(component, id))| {
                usize::from(component) == slot && id == scan.components[0].1
            })
        && matches!(stride, 1 | 3)
    {
        let id = scan.components[0].1;
        let huffman = tables[usize::from(id)]
            .as_ref()
            .ok_or_else(|| format!("missing JPEG DC Huffman table {id}"))?;
        if stride == 1 {
            if precision == 16 {
                // Sixteen-bit scans have their most common large categories
                // just beyond the 10-bit lookup; an 11-bit prefix covers them.
                decode_shared_dc::<1, 11, 2048>(
                    &mut bits,
                    huffman,
                    samples,
                    width,
                    precision,
                    scan.predictor,
                )?;
            } else if precision == 15 && samples.len() >= 65_536 {
                // Amortize the larger table on long 15-bit scans, where common
                // differences can take more than ten bits including the prefix.
                decode_shared_dc::<1, 12, 4096>(
                    &mut bits,
                    huffman,
                    samples,
                    width,
                    precision,
                    scan.predictor,
                )?;
            } else {
                decode_shared_dc::<1, 10, 1024>(
                    &mut bits,
                    huffman,
                    samples,
                    width,
                    precision,
                    scan.predictor,
                )?;
            }
        } else {
            decode_shared_dc::<3, 10, 1024>(
                &mut bits,
                huffman,
                samples,
                width,
                precision,
                scan.predictor,
            )?;
        }
        bits.align_to_byte();
        return Ok(bits.position());
    }
    let mut scan_tables = Vec::with_capacity(scan.components.len());
    for &(component, table) in &scan.components {
        let huffman = tables[usize::from(table)]
            .as_ref()
            .ok_or_else(|| format!("missing JPEG DC Huffman table {table}"))?;
        scan_tables.push((
            usize::from(component),
            huffman,
            huffman.short_amplitudes::<10, 1024>(),
        ));
    }
    let max = (1i32 << effective_precision) - 1;
    if scan.predictor == 1 && scan.point_transform == 0 && restart_interval.is_none() {
        let decoded = match (components, scan_tables.as_slice()) {
            (1, [first]) => {
                decode_predictor_one(&mut bits, [first], samples, width, effective_precision)?;
                true
            }
            (3, [first, second, third]) => {
                decode_predictor_one(
                    &mut bits,
                    [first, second, third],
                    samples,
                    width,
                    effective_precision,
                )?;
                true
            }
            _ => false,
        };
        if decoded {
            bits.align_to_byte();
            return Ok(bits.position());
        }
    }

    // Each interval gets its own first row: libjpeg restores the first-row
    // undifferencer in process_restart (jddiffct.c), so the one-dimensional
    // predictor covers the whole row after a restart marker.
    let mut interval_start_row = 0usize;
    for y in 0..height {
        for x in 0..width {
            let mcu = y * width + x;
            if mcu == next_restart {
                bits.align_to_byte();
                let marker = bits.take_marker()?.ok_or_else(|| {
                    "expected JPEG restart marker at restart interval boundary".to_owned()
                })?;
                let expected = 0xd0 + restart_index;
                if marker != expected {
                    return Err(format!(
                    "unexpected JPEG restart marker 0xff{marker:02x}, expected 0xff{expected:02x}"
                ));
                }
                restart_index = (restart_index + 1) & 7;
                interval_start_row = y;
                next_restart += usize::from(restart_interval.unwrap());
            }
            for (component, huffman, amplitudes) in &scan_tables {
                let index = mcu * stride + *component;
                let reconstructed = if scan.point_transform == 0 {
                    &*samples
                } else {
                    &*shifted_samples
                };
                let prediction = predict(
                    reconstructed,
                    index,
                    x,
                    width,
                    components,
                    scan.predictor,
                    initial,
                    y == interval_start_row,
                );
                let amplitude =
                    read_difference(&mut bits, huffman, amplitudes, effective_precision)?;
                let shifted = prediction
                    .checked_add(amplitude)
                    .ok_or_else(|| "JPEG lossless reconstruction overflows i32".to_owned())?;
                let shifted = if effective_precision == 16 {
                    shifted & max
                } else {
                    shifted
                };
                if !(0..=max).contains(&shifted) {
                    return Err(format!(
                    "JPEG lossless sample is outside the declared precision at pixel {mcu}, component {component}: prediction={prediction}, amplitude={amplitude}, shifted={shifted}, max={max}"
                ));
                }
                if scan.point_transform != 0 {
                    shifted_samples[index] = shifted as u16;
                }
                samples[index] = u16::try_from(shifted << scan.point_transform)
                    .map_err(|_| "JPEG lossless sample exceeds u16".to_owned())?;
            }
        }
    }
    bits.align_to_byte();
    Ok(bits.position())
}

fn decode_shared_dc<const N: usize, const PREFIX: u8, const ENTRIES: usize>(
    bits: &mut BitReader<'_>,
    huffman: &HuffmanTable,
    samples: &mut [u16],
    width: usize,
    precision: u8,
    predictor: u8,
) -> Result<(), String> {
    let amplitudes = huffman.short_amplitudes::<10, 1024>();
    #[derive(Clone, Copy, Default)]
    struct Pair {
        differences: [u16; 2],
        count: u8,
        bits: u8,
    }
    let long_amplitudes = huffman.short_amplitudes::<PREFIX, ENTRIES>();
    let mut lookup = [Pair::default(); ENTRIES];
    // A prefix can contain two complete difference codes in smooth regions.
    for (prefix, entry) in lookup.iter_mut().enumerate() {
        let first = long_amplitudes[prefix];
        let first_width = first as u8;
        if first_width == 0 || (first >> 8) as u8 > precision + 1 {
            continue;
        }
        entry.differences[0] = (first >> 16) as u16;
        entry.bits = first_width;
        entry.count = 1;
        let second = long_amplitudes[(prefix << first_width) & (ENTRIES - 1)];
        let second_width = second as u8;
        if second_width > 0
            && first_width + second_width <= PREFIX
            && (second >> 8) as u8 <= precision + 1
        {
            entry.differences[1] = (second >> 16) as u16;
            entry.bits += second_width;
            entry.count = 2;
        }
    }
    let max = (1i32 << precision) - 1;
    let mut above = [1i32 << (precision - 1); N];
    let mut previous_row: &[u16] = &[];
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    let vector_mono = N == 1 && predictor == 1 && crate::simd_available();
    for (y, row) in samples.chunks_exact_mut(width * N).enumerate() {
        let mut index = 0;
        while index < row.len() {
            let (mut window, available) = bits.window();
            let mut left = available;
            // Eight Huffman bits and fifteen amplitude bits fit in this window.
            while left >= 24 && index + 1 < row.len() {
                let entry = lookup[(window >> (64 - PREFIX)) as usize];
                let mut consumed = entry.bits;
                if consumed != 0 {
                    row[index..index + 2].copy_from_slice(&entry.differences);
                    index += usize::from(entry.count);
                } else {
                    let code = huffman.short_code((window >> 56) as u8);
                    let category = code as u8;
                    let length = (code >> 8) as u8;
                    if length == 0 || category > precision + 1 || category > 15 {
                        break;
                    }
                    consumed = length + category;
                    let amplitude = (window >> (64 - consumed)) as u32 & ((1 << category) - 1);
                    row[index] = decode_amplitude(amplitude, category) as u16;
                    index += 1;
                }
                window <<= consumed;
                left -= consumed;
            }
            bits.consume_prefix(available - left);
            // Refill leftover bits and keep using the fast loop. The checked
            // reader handles longer codes, the row tail and short windows near
            // markers.
            if index < row.len() && (index + 1 >= row.len() || left == available) {
                row[index] = read_difference(bits, huffman, &amplitudes, precision)? as u16;
                index += 1;
            }
        }
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if vector_mono {
            #[cfg(target_arch = "x86_64")]
            // SAFETY: The feature check above guards the AVX2 row kernel.
            let result = unsafe { reconstruct_left_mono(row, above[0] as u16, max as u16) };
            #[cfg(target_arch = "aarch64")]
            let result = neon::reconstruct_left_mono_neon(row, above[0] as u16, max as u16);
            result.map_err(|index| {
                format!(
                    "JPEG lossless sample is outside the declared precision at pixel {}, component 0",
                    y * width + index
                )
            })?;
            above[0] = i32::from(row[0]);
            continue;
        }
        if predictor == 2 && y != 0 {
            for (sample, &prediction) in row.iter_mut().zip(previous_row) {
                *sample = sample.wrapping_add(prediction);
            }
            if precision < 16 {
                if let Some(index) = row.iter().position(|&value| i32::from(value) > max) {
                    let prediction = previous_row[index];
                    let difference = row[index].wrapping_sub(prediction) as i16;
                    let value = i32::from(prediction) + i32::from(difference);
                    return Err(format!("JPEG lossless sample is outside the declared precision at pixel {}, component {}: prediction={prediction}, amplitude={difference}, shifted={value}, max={max}", y * width + index / N, index % N));
                }
            }
        } else {
            let mut left = above;
            for (x, pixel) in row.as_chunks_mut::<N>().0.iter_mut().enumerate() {
                for c in 0..N {
                    let difference = i32::from(pixel[c] as i16);
                    let value = left[c] + difference;
                    if precision < 16 && !(0..=max).contains(&value) {
                        return Err(format!("JPEG lossless sample is outside the declared precision at pixel {}, component {c}: prediction={}, amplitude={difference}, shifted={value}, max={max}", y * width + x, left[c]));
                    }
                    pixel[c] = value as u16;
                    left[c] = i32::from(pixel[c]);
                }
            }
            for c in 0..N {
                above[c] = i32::from(row[c]);
            }
        }
        previous_row = row;
    }
    Ok(())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn reconstruct_left_mono(row: &mut [u16], mut left: u16, max: u16) -> Result<(), usize> {
    use std::arch::x86_64::*;
    let (blocks, tail) = row.as_chunks_mut::<8>();
    let forbidden = _mm_set1_epi16(!max as i16);
    for (index, block) in blocks.iter_mut().enumerate() {
        // SAFETY: A block contains eight words and the loads/stores are unaligned.
        let mut sum = unsafe { _mm_loadu_si128(block.as_ptr().cast()) };
        sum = _mm_add_epi16(sum, _mm_slli_si128::<2>(sum));
        sum = _mm_add_epi16(sum, _mm_slli_si128::<4>(sum));
        sum = _mm_add_epi16(sum, _mm_slli_si128::<8>(sum));
        sum = _mm_add_epi16(sum, _mm_set1_epi16(left as i16));
        // Below 16 bits, the first invalid prediction either exceeds max or
        // wraps from a negative value into the unused upper part of u16.
        if max != u16::MAX && _mm_testz_si128(sum, forbidden) == 0 {
            let valid = _mm_cmpeq_epi16(_mm_and_si128(sum, forbidden), _mm_setzero_si128());
            let invalid_bytes = !_mm_movemask_epi8(valid) as u16;
            return Err(index * 8 + invalid_bytes.trailing_zeros() as usize / 2);
        }
        // SAFETY: The destination is the same eight-word block loaded above.
        unsafe { _mm_storeu_si128(block.as_mut_ptr().cast(), sum) };
        left = _mm_extract_epi16::<7>(sum) as u16;
    }
    let start = blocks.len() * 8;
    for (index, difference) in tail.iter_mut().enumerate() {
        left = left.wrapping_add(*difference);
        if left > max {
            return Err(start + index);
        }
        *difference = left;
    }
    Ok(())
}

fn decode_predictor_one<const STRIDE: usize>(
    bits: &mut BitReader<'_>,
    tables: [&ScanTable<'_>; STRIDE],
    samples: &mut [u16],
    width: usize,
    precision: u8,
) -> Result<(), String> {
    let max = (1i32 << precision) - 1;
    let mut above = [1i32 << (precision - 1); STRIDE];
    let components = tables.map(|table| table.0);
    for (y, row) in samples.chunks_exact_mut(width * STRIDE).enumerate() {
        let mut left = above;
        for (x, pixel) in row.chunks_exact_mut(STRIDE).enumerate() {
            for (scan_slot, &(_, huffman, ref amplitudes)) in tables.iter().copied().enumerate() {
                let amplitude = if precision == 16 {
                    read_difference_16(bits, huffman, amplitudes)?
                } else {
                    read_difference(bits, huffman, amplitudes, precision)?
                };
                let prediction = left[scan_slot];
                let value = prediction + amplitude;
                let value = if precision == 16 { value & max } else { value };
                if !(0..=max).contains(&value) {
                    let mcu = y * width + x;
                    let component = components[scan_slot];
                    return Err(format!("JPEG lossless sample is outside the declared precision at pixel {mcu}, component {component}: prediction={prediction}, amplitude={amplitude}, shifted={value}, max={max}"));
                }
                left[scan_slot] = value;
                pixel[components[scan_slot]] = value as u16;
            }
        }
        for (slot, &component) in above.iter_mut().zip(&components) {
            *slot = i32::from(row[component]);
        }
    }
    Ok(())
}

#[inline]
fn read_difference_16(
    bits: &mut BitReader<'_>,
    huffman: &HuffmanTable,
    amplitudes: &[u32; 1024],
) -> Result<i32, String> {
    const PREFIX_BITS: u8 = 24;
    if let Some(prefix) = bits.peek_prefix(PREFIX_BITS) {
        let packed = huffman.short_code((prefix >> (PREFIX_BITS - 8)) as u8);
        let width = (packed >> 8) as u8;
        let category = packed as u8;
        if width != 0 && category <= 16 {
            if category == 16 {
                bits.consume_prefix(width);
                return Ok(-32768);
            }
            let total = width + category;
            bits.consume_prefix(total);
            if category == 0 {
                return Ok(0);
            }
            let amplitude = (prefix >> (PREFIX_BITS - total)) as u32 & ((1 << category) - 1);
            return Ok(decode_amplitude(amplitude, category));
        }
    }
    read_difference(bits, huffman, amplitudes, 16)
}

#[inline]
fn read_difference(
    bits: &mut BitReader<'_>,
    huffman: &HuffmanTable,
    amplitudes: &[u32; 1024],
    effective_precision: u8,
) -> Result<i32, String> {
    let packed = bits.peek_prefix(10).map_or(0, |prefix| amplitudes[prefix]);
    let category = if packed != 0 {
        (packed >> 8) as u8
    } else {
        huffman.decode(bits)?
    };
    // A P-bit prediction difference may need P+1 bits when the predictor
    // produces an out-of-range value. Category 16 has no extra bits.
    if category > effective_precision + 1 {
        return Err(format!(
            "JPEG lossless category {category} exceeds effective precision {effective_precision}"
        ));
    }
    Ok(if packed != 0 {
        bits.consume_prefix(packed as u8);
        i32::from((packed >> 16) as i16)
    } else if category == 0 {
        0
    } else if category == 16 {
        -32768
    } else {
        decode_amplitude(bits.read_bits(category)?, category)
    })
}

fn validate_predictor(predictor: u8) -> Result<(), String> {
    if (1..=7).contains(&predictor) {
        Ok(())
    } else {
        Err(format!(
            "JPEG lossless predictor {predictor} is outside 1..=7"
        ))
    }
}

fn validate_point_transform(precision: u8, point_transform: u8) -> Result<(), String> {
    if point_transform < precision {
        Ok(())
    } else {
        Err(format!(
            "JPEG point transform {point_transform} must be less than precision {precision}"
        ))
    }
}

/// Test entry points encode synthetic frames without colour metadata, so they
/// use the table layout libjpeg assigns to YCbCr.
#[cfg(test)]
fn test_colorspace(components: u8) -> JpegColorSpace {
    if components == 1 {
        JpegColorSpace::Grayscale
    } else {
        JpegColorSpace::Ycbcr
    }
}

fn sof_payload(frame: &LosslessFrame, colorspace: JpegColorSpace) -> Result<Vec<u8>, String> {
    let mut payload = Vec::with_capacity(6 + usize::from(frame.components) * 3);
    payload.push(frame.precision);
    payload.extend((frame.height as u16).to_be_bytes());
    payload.extend((frame.width as u16).to_be_bytes());
    payload.push(frame.components);
    for component in 0..usize::from(frame.components) {
        payload.extend([
            colorspace.component_id(component),
            0x11,
            colorspace.table_id(component),
        ]);
    }
    Ok(payload)
}

fn dht_payload(id: u8, counts: &[u8], values: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(1 + counts.len() + values.len());
    // DC table class, identified by the selector libjpeg assigns the components.
    payload.push(id & 0x0f);
    payload.extend(counts);
    payload.extend(values);
    payload
}

fn sos_payload(
    scan: &[u8],
    predictor: u8,
    point_transform: u8,
    colorspace: JpegColorSpace,
) -> Result<Vec<u8>, String> {
    validate_predictor(predictor)?;
    let count =
        u8::try_from(scan.len()).map_err(|_| "JPEG scan has too many components".to_owned())?;
    let mut payload = Vec::with_capacity(2 + scan.len() * 2 + 3);
    payload.push(count);
    for &component in scan {
        let table = colorspace.table_id(usize::from(component));
        // Lossless scans carry the predictor in Ss, so libjpeg's `emit_sos`
        // writes 0 for the table selectors even when the entropy coder uses a
        // per-component DC table. That is self-inconsistent for YCbCr input,
        // and decoders (including libjpeg's own) select the DC table from the
        // SOS selector, so write the table that was actually used.
        payload.extend([colorspace.component_id(usize::from(component)), table << 4]);
    }
    payload.extend([predictor, 0, point_transform]);
    Ok(payload)
}

fn parse_sof(payload: &[u8]) -> Result<(usize, usize, u8, u8, [u8; 3]), String> {
    if payload.len() < 6 {
        return Err("JPEG SOF3 payload is truncated".to_owned());
    }
    let precision = payload[0];
    let height = usize::from(u16::from_be_bytes([payload[1], payload[2]]));
    let width = usize::from(u16::from_be_bytes([payload[3], payload[4]]));
    let components = payload[5];
    if payload.len() != 6 + usize::from(components) * 3 {
        return Err("JPEG SOF3 component payload has an invalid length".to_owned());
    }
    if !(1..=3).contains(&components) || width == 0 || height == 0 {
        return Err("JPEG SOF3 dimensions or component count are invalid".to_owned());
    }
    let mut ids = [0u8; 3];
    for (index, component) in payload[6..].chunks_exact(3).enumerate() {
        if component[1] != 0x11 {
            return Err("JPEG lossless only supports 1x1 component sampling".to_owned());
        }
        // The quantisation-table selector is unused by a lossless process but is
        // still present in SOF3; libjpeg writes 0/1 per colour component.
        if component[2] > 3 {
            return Err("JPEG lossless SOF3 quantization table selector is invalid".to_owned());
        }
        if ids[..index].contains(&component[0]) {
            return Err("JPEG lossless component identifiers must be unique".to_owned());
        }
        ids[index] = component[0];
    }
    Ok((width, height, precision, components, ids))
}

fn parse_dht(payload: &[u8], tables: &mut [Option<HuffmanTable>; 4]) -> Result<(), String> {
    let mut position = 0usize;
    while position < payload.len() {
        let info = payload[position];
        position += 1;
        let class = info >> 4;
        if class > 1 {
            return Err(format!("JPEG Huffman table class {class} is invalid"));
        }
        let id = usize::from(info & 0x0f);
        if id > 3 {
            return Err(format!(
                "JPEG DC Huffman table id {id} is outside the 0..=3 range"
            ));
        }
        let counts = payload
            .get(position..position + 16)
            .ok_or_else(|| "JPEG DHT payload is truncated".to_owned())?;
        position += 16;
        let total = counts
            .iter()
            .map(|&count| usize::from(count))
            .sum::<usize>();
        let values = payload
            .get(position..position + total)
            .ok_or_else(|| "JPEG DHT payload has an invalid symbol count".to_owned())?;
        position += total;
        let table = HuffmanTable::new(counts, values)?;
        // Lossless scans only reference DC tables; an AC table in the DHT
        // segment is legal (T.81 B.2.4.2) and simply unused.
        if class == 0 {
            tables[id] = Some(table);
        }
    }
    if tables.iter().all(Option::is_none) {
        return Err("JPEG lossless stream has no DC Huffman table".to_owned());
    }
    Ok(())
}

fn parse_restart_interval(payload: &[u8]) -> Result<Option<u16>, String> {
    if payload.len() != 2 {
        return Err("JPEG DRI payload must contain two bytes".to_owned());
    }
    let interval = u16::from_be_bytes([payload[0], payload[1]]);
    Ok(if interval == 0 { None } else { Some(interval) })
}

fn parse_sos(
    payload: &[u8],
    precision: u8,
    components: u8,
    component_ids: &[u8; 3],
) -> Result<Scan, String> {
    let count = usize::from(
        *payload
            .first()
            .ok_or_else(|| "JPEG SOS payload is truncated".to_owned())?,
    );
    if count == 0 || count > usize::from(components) {
        return Err("JPEG lossless SOS component count is invalid".to_owned());
    }
    if payload.len() != 1 + count * 2 + 3 {
        return Err("JPEG lossless SOS payload has an invalid length".to_owned());
    }
    let mut scan_components = Vec::with_capacity(count);
    for pair in payload[1..1 + count * 2].chunks_exact(2) {
        let index = component_ids[..usize::from(components)]
            .iter()
            .position(|&id| id == pair[0])
            .ok_or_else(|| format!("JPEG lossless SOS references unknown component {}", pair[0]))?;
        if scan_components
            .iter()
            .any(|&(component, _): &(u8, u8)| usize::from(component) == index)
        {
            return Err("JPEG lossless SOS repeats a component".to_owned());
        }
        let table = pair[1] >> 4;
        if table > 3 {
            return Err(format!(
                "JPEG DC Huffman table selector {table} is outside the 0..=3 range"
            ));
        }
        scan_components.push((index as u8, table));
    }
    let scan = &payload[1 + count * 2..];
    if scan[1] != 0 {
        return Err("JPEG lossless SOS spectral end must be zero".to_owned());
    }
    if scan[2] >> 4 != 0 {
        return Err("JPEG lossless successive approximation is unsupported".to_owned());
    }
    validate_predictor(scan[0])?;
    let point_transform = scan[2] & 0x0f;
    validate_point_transform(precision, point_transform)?;
    Ok(Scan {
        components: scan_components,
        predictor: scan[0],
        point_transform,
    })
}

fn expect_marker(reader: &mut MarkerReader<'_>, expected: Marker) -> Result<(), String> {
    let (actual, payload) = reader.read_segment()?;
    if actual != expected || !payload.is_empty() {
        return Err(format!("expected JPEG marker {expected:?}, got {actual:?}"));
    }
    Ok(())
}

fn output_bytes(writer: &mut MarkerWriter, bytes: Vec<u8>) {
    writer.write_raw(&bytes);
}

fn allocate_samples(length: usize) -> Result<Vec<u16>, String> {
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(length)
        .map_err(|_| "JPEG frame is too large to allocate".to_owned())?;
    samples.resize(length, 0);
    Ok(samples)
}

fn category(value: i32) -> u8 {
    if value == 0 {
        return 0;
    }
    let magnitude = value.unsigned_abs();
    (32 - magnitude.leading_zeros()) as u8
}

fn encode_difference(value: i32, precision: u8) -> i32 {
    if precision == 16 {
        ((value + 32768) & 0xffff) - 32768
    } else {
        value
    }
}

fn encode_amplitude(value: i32, category: u8) -> u32 {
    if value >= 0 {
        value as u32
    } else {
        ((1i32 << category) + value - 1) as u32
    }
}

fn decode_amplitude(value: u32, category: u8) -> i32 {
    let threshold = 1u32 << (category - 1);
    if value < threshold {
        value as i32 + 1 - (1i32 << category)
    } else {
        value as i32
    }
}

fn predict(
    samples: &[u16],
    index: usize,
    x: usize,
    width: usize,
    components: u8,
    predictor: u8,
    initial: i32,
    first_row: bool,
) -> i32 {
    let stride = usize::from(components);
    if first_row {
        return if x == 0 {
            initial
        } else {
            i32::from(samples[index - stride])
        };
    }
    if x == 0 {
        return i32::from(samples[index - width * stride]);
    }
    let left = || i32::from(samples[index - stride]);
    let above = || i32::from(samples[index - width * stride]);
    let upper_left = || i32::from(samples[index - (width + 1) * stride]);
    match predictor {
        1 => left(),
        2 => above(),
        3 => upper_left(),
        4 => left() + above() - upper_left(),
        5 => left() + ((above() - upper_left()) >> 1),
        6 => above() + ((left() - upper_left()) >> 1),
        7 => (left() + above()) >> 1,
        _ => initial,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn vector_left_prediction_preserves_wrapping_and_reports_the_first_invalid_sample() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut differences = [1, 0, 0, 0, 0, 0, 0, 0, 1];
        // SAFETY: AVX2 support was checked above.
        unsafe {
            assert_eq!(
                reconstruct_left_mono(&mut differences, u16::MAX, u16::MAX),
                Ok(())
            );
            assert_eq!(differences, [0, 0, 0, 0, 0, 0, 0, 0, 1]);
            let mut differences = [0, 0, u16::MAX, 1, 0, 0, 0, 0, 0];
            assert_eq!(reconstruct_left_mono(&mut differences, 0, 32767), Err(2));
            let mut differences = [0, 0, 0, 0, 0, 0, 0, 0, 1];
            assert_eq!(
                reconstruct_left_mono(&mut differences, 32767, 32767),
                Err(8)
            );
        }
    }

    /// Process 14 accepts every predictor and point transform, so it is the
    /// widest policy for exercising the marker and entropy layers.
    fn decode_any(data: &[u8]) -> Result<LosslessFrame, String> {
        LosslessFrame::decode(data, Selection::Process14, None).map(|(frame, _)| frame)
    }

    fn sample_frame(precision: u8, components: u8) -> LosslessFrame {
        let width = 5;
        let height = 4;
        let mut samples = Vec::new();
        let mask = (1u32 << precision) - 1;
        for y in 0..height {
            for x in 0..width {
                for component in 0..usize::from(components) {
                    let value = ((x * 37 + y * 53 + component * 71) as u32 * 17) & mask;
                    samples.push(value as u16);
                }
            }
        }
        LosslessFrame::new(width, height, precision, components, samples).unwrap()
    }

    #[test]
    fn palette_lossless_writes_no_app_and_component_id_zero() {
        let frame = sample_frame(8, 1);
        let encoded = frame
            .encode_with_colorspace(1, 0, None, JpegColorSpace::Unknown)
            .unwrap();
        // JCS_UNKNOWN: SOI is followed directly by SOF3.
        assert_eq!(&encoded[..4], &[0xff, 0xd8, 0xff, 0xc3]);
        assert_eq!(encoded[2 + 4 + 6], 0, "SOF component id");
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        assert_eq!(encoded[sos + 4 + 1], 0, "SOS component id");
    }

    #[test]
    fn rgb_lossless_writes_adobe_app14_and_rgb_component_ids() {
        let frame = sample_frame(8, 3);
        let encoded = frame
            .encode_with_colorspace(1, 0, None, JpegColorSpace::Rgb)
            .unwrap();
        assert_eq!(&encoded[..4], &[0xff, 0xd8, 0xff, 0xee]);
        assert_eq!(&encoded[4..6], &[0x00, 0x0e]);
        assert_eq!(&encoded[6..11], b"Adobe");
        assert_eq!(encoded[18..20], [0xff, 0xc3], "SOF3 follows APP14");
        assert_eq!(encoded[18 + 4 + 6], b'R');
        assert_eq!(encoded[18 + 4 + 9], b'G');
        assert_eq!(encoded[18 + 4 + 12], b'B');
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        assert_eq!(&encoded[sos + 4..sos + 10], &[3, b'R', 0, b'G', 0, b'B']);
    }

    #[test]
    fn rgb_detection_requires_matching_adobe_transform_and_component_ids() {
        let frame = sample_frame(8, 3);
        let mut rgb = frame
            .encode_with_colorspace(1, 0, None, JpegColorSpace::Rgb)
            .unwrap();
        let mut ybr = frame
            .encode_with_colorspace(1, 0, None, JpegColorSpace::Ycbcr)
            .unwrap();
        let colorspace = |stream: &[u8]| {
            LosslessFrame::decode(stream, Selection::Process14, None)
                .unwrap()
                .1
        };
        ybr.splice(2..2, rgb[2..18].iter().copied());
        assert_eq!(colorspace(&ybr), None);
        rgb[17] = 1;
        assert_eq!(colorspace(&rgb), None);
        rgb.drain(2..18);
        assert_eq!(colorspace(&rgb), None);
    }

    #[test]
    fn cached_eight_bit_differences_cover_both_extremes_and_restarts() {
        let samples = (0..64 * 64 * 3)
            .map(|i| if (i / 3 + i % 3) % 2 == 0 { 0 } else { 255 })
            .collect();
        let frame = LosslessFrame::new(64, 64, 8, 3, samples).unwrap();
        for interval in [None, Some(128)] {
            let stream = frame
                .encode_with_colorspace(1, 0, interval, JpegColorSpace::Rgb)
                .unwrap();
            assert_eq!(decode_any(&stream).unwrap(), frame);
        }
    }

    #[test]
    fn round_trips_8_bit_predictor_one() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        let decoded = decode_any(&encoded).unwrap();
        assert_eq!(decoded, frame);
    }

    #[test]
    fn round_trips_12_and_16_bit_with_all_predictors() {
        for precision in [12, 16] {
            for predictor in 1..=7 {
                let frame = sample_frame(precision, 1);
                let encoded = frame.encode(predictor, 0, None).unwrap();
                let decoded = decode_any(&encoded).unwrap_or_else(|error| {
                    panic!("precision={precision} predictor={predictor}: {error}")
                });
                assert_eq!(
                    decoded, frame,
                    "precision={precision} predictor={predictor}"
                );
            }
        }
    }

    #[test]
    fn rejects_restart_interval_that_is_not_a_multiple_of_the_width() {
        let frame = sample_frame(8, 1);
        // libijg-based decoders reject a lossless restart interval that is not
        // an integer number of MCU rows; a lossless MCU row is the image width.
        let error = frame.encode(1, 0, Some(3)).unwrap_err();
        assert!(error.contains("multiple of the image width"), "{error}");
        assert!(frame.encode(1, 0, Some(5)).is_ok());
    }

    #[test]
    fn round_trips_interleaved_components_across_restart_markers() {
        let frame = sample_frame(8, 3);
        let encoded = frame.encode(4, 0, Some(5)).unwrap();
        assert!(encoded
            .windows(2)
            .any(|window| (0xd0..=0xd7).contains(&window[1])));
        assert_eq!(decode_any(&encoded).unwrap(), frame);
    }

    /// Hand-computed T.81 G.1.2 fixture: 2x2, 8-bit, predictor 4, DRI=2 (one
    /// MCU row). Samples are 10 20 / 30 40, initial predictor `1<<7` = 128.
    /// Row 0 is the first row of the scan: x0 codes 10-128 = -118, x1 codes
    /// 20-10 = 10. RST0. Row 1 is the first row of the next interval: x0 codes
    /// 30-128 = -98 and x1 codes 40-30 = 10.
    ///
    /// Those differences use categories 7, 4, 7 and 4, so the per-image table
    /// assigns category 4 the 1-bit code `0` and category 7 the 2-bit code
    /// `10`; the entropy bytes follow from that by hand (`10` + `0001001` + `0`
    /// + `1010`, then `10` + `0011101` + `0` + `1010`, each padded with ones).
    ///
    /// The point of the fixture is that the second row does *not* use the 2-D
    /// predictor (which would code x1 as 40-(30+20-10)=0): a decoder that only
    /// restarts the predictor for the first pixel diverges here.
    const P4_DRI2_FIXTURE: &[u8] = &[
        0xff, 0xd8, // SOI
        0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00, // JFIF APP0 (grayscale)
        0xff, 0xc3, 0x00, 0x0b, 0x08, 0x00, 0x02, 0x00, 0x02, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4,
        0x00, 0x15, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x04, 0x07, 0xff, 0xdd, 0x00, 0x04, 0x00, 0x02, 0xff, 0xda, 0x00,
        0x08, 0x01, 0x01, 0x00, 0x04, 0x00, 0x00, 0x84, 0xab, 0xff, 0xd0, 0x8e, 0xab, 0xff, 0xd9,
    ];

    #[test]
    fn restarts_use_the_scan_first_row_for_the_whole_interval() {
        let frame = LosslessFrame::new(2, 2, 8, 1, vec![10, 20, 30, 40]).unwrap();
        // Encoder: the stream must be the reference codestream byte for byte.
        assert_eq!(frame.encode(4, 0, Some(2)).unwrap(), P4_DRI2_FIXTURE);
        // Decoder: the reference codestream must reconstruct the samples.
        assert_eq!(decode_any(P4_DRI2_FIXTURE).unwrap().samples, frame.samples);
    }

    #[test]
    fn accepts_unused_ac_huffman_tables() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(4, 0, None).unwrap();
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        // One AC table (class 1, id 0) with a single code of length 1.
        let dht = [0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00];
        let mut stream = Vec::with_capacity(encoded.len() + dht.len() + 4);
        stream.extend_from_slice(&encoded[..sos]);
        stream.extend_from_slice(&[0xff, 0xc4, 0x00, dht.len() as u8 + 2]);
        stream.extend_from_slice(&dht);
        stream.extend_from_slice(&encoded[sos..]);
        assert_eq!(decode_any(&stream).unwrap(), frame);
    }

    #[test]
    fn rejects_an_oversized_sof3_before_allocating() {
        let mut stream = MarkerWriter::default();
        stream.write_marker(Marker::Soi).unwrap();
        // 65535x65535 single component: 4.29e9 samples, well above 1<<28.
        stream
            .write_segment(Marker::Sof3, &[8, 0xff, 0xff, 0xff, 0xff, 1, 1, 0x11, 0])
            .unwrap();
        stream.write_marker(Marker::Eoi).unwrap();
        let error = decode_any(&stream.into_bytes()).unwrap_err();
        assert!(error.contains("sample limit"), "{error}");
    }

    #[test]
    fn accepts_multiple_dht_segments_and_dc_table_selectors() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        let sos_length = usize::from(u16::from_be_bytes([encoded[sos + 2], encoded[sos + 3]]));
        let entropy = &encoded[sos + 2 + sos_length..encoded.len() - 2];
        // The encoder derives a per-image table, so reuse that exact table and
        // only change its selector id in each added DHT segment.
        let dht = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xc4])
            .unwrap();
        let dht_length = usize::from(u16::from_be_bytes([encoded[dht + 2], encoded[dht + 3]]));
        let dht_payload = &encoded[dht + 4..dht + 2 + dht_length];
        for table in 0..=3u8 {
            let mut stream = MarkerWriter::default();
            stream.write_marker(Marker::Soi).unwrap();
            stream
                .write_segment(
                    Marker::Sof3,
                    &sof_payload(&frame, JpegColorSpace::Grayscale).unwrap(),
                )
                .unwrap();
            for id in 0..=3u8 {
                let mut payload = dht_payload.to_vec();
                payload[0] = id;
                stream.write_segment(Marker::Dht, &payload).unwrap();
            }
            let mut sos_payload = sos_payload(&[0], 1, 0, JpegColorSpace::Grayscale).unwrap();
            sos_payload[2] = table << 4;
            stream.write_segment(Marker::Sos, &sos_payload).unwrap();
            stream.write_raw(entropy);
            stream.write_marker(Marker::Eoi).unwrap();
            assert_eq!(
                decode_any(&stream.into_bytes()).unwrap(),
                frame,
                "table selector {table}"
            );
        }
    }

    #[test]
    fn decodes_non_interleaved_multi_scan_streams() {
        let frame = sample_frame(8, 3);
        let per_component = frame
            .encode_scans(1, 0, None, &[vec![0], vec![1], vec![2]])
            .unwrap();
        assert_eq!(
            decode_any(&per_component).unwrap(),
            frame,
            "one scan per component"
        );
        let mixed = frame
            .encode_scans(1, 0, None, &[vec![0, 1], vec![2]])
            .unwrap();
        assert_eq!(
            decode_any(&mixed).unwrap(),
            frame,
            "interleaved subset scan"
        );
    }

    #[test]
    fn predictor_one_reconstructs_components_in_frame_order() {
        for precision in [8, 16] {
            let frame = sample_frame(precision, 3);
            let stream = frame.encode_scans(1, 0, None, &[vec![2, 0, 1]]).unwrap();
            assert_eq!(decode_any(&stream).unwrap(), frame);
        }
    }

    #[test]
    fn shared_dc_matches_scalar_coding_at_row_and_word_boundaries() {
        // A restart exactly at the end of the image writes only the DRI header.
        for (width, height, precision, components) in [
            (32, 32, 8, 1u8),
            (79, 53, 8, 3),
            (79, 53, 12, 1),
            (79, 53, 16, 1),
        ] {
            let mask = (1u32 << precision) - 1;
            let samples = (0..width * height * usize::from(components))
                .map(|i| match i % 43 {
                    0..=16 => 0,
                    17 => 1 << (precision - 1),
                    18 => mask as u16,
                    _ => ((i as u32 * 739) & mask) as u16,
                })
                .collect();
            let frame = LosslessFrame::new(width, height, precision, components, samples).unwrap();
            let space = if components == 1 {
                JpegColorSpace::Grayscale
            } else {
                JpegColorSpace::Rgb
            };
            for predictor in [1, 2] {
                let optimized = frame
                    .encode_with_colorspace(predictor, 0, None, space)
                    .unwrap();
                let mut scalar = frame
                    .encode_with_colorspace(predictor, 0, Some((width * height) as u16), space)
                    .unwrap();
                let dri = scalar.windows(2).position(|p| p == [0xff, 0xdd]).unwrap();
                scalar.drain(dri..dri + 6);
                assert_eq!(optimized, scalar);
                assert_eq!(decode_any(&optimized).unwrap(), frame);
            }
        }
    }

    #[test]
    fn rejects_repeated_or_missing_components_across_scans() {
        let frame = sample_frame(8, 3);
        let per_component = frame
            .encode_scans(1, 0, None, &[vec![0], vec![1], vec![2]])
            .unwrap();
        let sos: Vec<usize> = per_component
            .windows(2)
            .enumerate()
            .filter(|(_, window)| *window == [0xff, 0xda])
            .map(|(index, _)| index)
            .collect();
        assert_eq!(sos.len(), 3);
        let mut repeated = per_component.clone();
        repeated[sos[1] + 5] = 1;
        let error = decode_any(&repeated).unwrap_err();
        assert!(error.contains("more than one scan"), "{error}");
        let missing = frame.encode_scans(1, 0, None, &[vec![0], vec![1]]).unwrap();
        let error = decode_any(&missing).unwrap_err();
        assert!(error.contains("every component"), "{error}");
    }

    #[test]
    fn rejects_missing_huffman_table_and_invalid_scan() {
        let frame = sample_frame(8, 1);
        let mut encoded = frame.encode(1, 0, None).unwrap();
        let dht = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xc4])
            .unwrap();
        encoded.drain(dht..dht + 2);
        assert!(decode_any(&encoded).is_err());
    }

    #[test]
    fn accepts_table_segments_before_sof3() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        let dht = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xc4])
            .unwrap();
        let dht_length = usize::from(u16::from_be_bytes([encoded[dht + 2], encoded[dht + 3]]));
        let dht_end = dht + 2 + dht_length;
        // T.81 fixes no order for the table segments before SOS; libijg writes
        // DQT and DHT ahead of SOF, so both must be accepted there.
        let mut stream = encoded[..2].to_vec();
        stream.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        stream.extend_from_slice(&[16u8; 64]);
        stream.extend_from_slice(&encoded[dht..dht_end]);
        stream.extend_from_slice(&encoded[2..dht]); // SOF3 after the tables
        stream.extend_from_slice(&encoded[dht_end..]);
        assert_eq!(decode_any(&stream).unwrap(), frame);
    }

    #[test]
    fn skips_app_and_com_segments_before_the_lossless_header() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        let mut with_metadata = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 1, 2, 0xff, 0xfe, 0, 3, 7];
        with_metadata.extend_from_slice(&encoded[2..]);
        assert_eq!(decode_any(&with_metadata).unwrap(), frame);
    }

    #[test]
    fn sv1_selection_rejects_a_point_transform_and_a_foreign_predictor() {
        let frame = sample_frame(8, 1);
        let transformed = frame.encode(1, 4, None).unwrap();
        let predictor_two = frame.encode(2, 0, None).unwrap();
        for stream in [&transformed, &predictor_two] {
            let error = LosslessFrame::decode(stream, Selection::Sv1, None).unwrap_err();
            assert!(error.contains("SV1"), "{error}");
            assert!(LosslessFrame::decode(stream, Selection::Process14, None).is_ok());
        }
    }

    #[test]
    fn rejects_a_sof_that_disagrees_with_the_destination() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        let expected = FrameExpectation {
            width: 5,
            height: 4,
            components: 1,
            precision: 8,
        };
        assert!(LosslessFrame::decode(&encoded, Selection::Process14, Some(&expected)).is_ok());
        // The destination contract is checked against the SOF header, so a
        // hostile frame size is refused before its sample buffer is reserved.
        let hostile = FrameExpectation {
            width: 65535,
            height: 65535,
            components: 1,
            precision: 8,
        };
        let error =
            LosslessFrame::decode(&encoded, Selection::Process14, Some(&hostile)).unwrap_err();
        assert!(error.contains("destination"), "{error}");
    }

    #[test]
    fn round_trips_a_point_transform_without_losing_samples() {
        let mut frame = sample_frame(12, 1);
        for sample in &mut frame.samples {
            *sample &= !3;
        }
        let encoded = frame.encode(1, 2, None).unwrap();
        assert_eq!(decode_any(&encoded).unwrap(), frame);
    }

    #[test]
    fn accepts_zero_based_external_component_identifiers() {
        let frame = sample_frame(8, 3);
        let mut encoded = frame.encode(1, 0, None).unwrap();
        let sof = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xc3])
            .unwrap();
        for (offset, id) in [10usize, 13, 16].into_iter().zip([0u8, 1, 2]) {
            encoded[sof + offset] = id;
        }
        let sos = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xda])
            .unwrap();
        for (offset, id) in [5usize, 7, 9].into_iter().zip([0u8, 1, 2]) {
            encoded[sos + offset] = id;
        }
        assert_eq!(decode_any(&encoded).unwrap(), frame);
    }

    #[test]
    fn accepts_at_most_one_trailing_pad_byte() {
        let frame = sample_frame(8, 1);
        let encoded = frame.encode(1, 0, None).unwrap();
        assert!(encoded.ends_with(&[0xffu8, 0xd9]), "stream must end in EOI");

        // One 0x00 is the DICOM even-length pad and is accepted.
        let mut padded = encoded.clone();
        padded.push(0x00);
        assert_eq!(decode_any(&padded).unwrap(), frame);

        // Two trailing bytes (even zeros) is a spliced/over-padded stream.
        let mut two = encoded.clone();
        two.extend([0x00, 0x00]);
        let error = decode_any(&two).unwrap_err();
        assert!(error.contains("trailing"), "{error}");

        // A single non-zero byte after EOI is garbage.
        let mut garbage = encoded.clone();
        garbage.push(0x01);
        assert!(decode_any(&garbage).is_err());

        // Zero then non-zero is also rejected.
        let mut mixed = encoded.clone();
        mixed.extend([0x00, 0x01]);
        assert!(decode_any(&mixed).is_err());
    }
}
