#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::needless_range_loop,
    clippy::type_complexity
)]

use super::bit::{BitReader, BitWriter};
use super::color::JpegColorSpace;
use super::dct::{
    inverse, inverse_dc, scaled_table, BlockOutput, DecodedSample, ForwardQuantizer, CHROMA_Q,
    LUMA_Q, MAX_QUANTIZATION, ZIGZAG,
};
use super::huffman::{HuffmanEncoder, HuffmanTable};
use super::marker::{check_trailing, Marker, MarkerReader, MarkerWriter};
use std::sync::LazyLock;

#[cfg(target_arch = "aarch64")]
#[path = "sequential_neon.rs"]
mod neon;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SequentialFrame {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) precision: u8,
    pub(crate) components: u8,
    pub(crate) samples: Vec<u16>,
    /// Per-component (horizontal, vertical) sampling factors; `[(1, 1); 3]` is
    /// 4:4:4. Decoded frames carry whatever the codestream declared, encoded
    /// frames only ever use 4:4:4 or the 4:2:2 `[(2, 1), (1, 1), (1, 1)]`.
    pub(crate) sampling: [(u8, u8); 3],
}

// JPEG T.81 Annex K default Huffman tables, ordered by component then DC/AC.
const ANNEX_K_HUFFMAN: [(&[u8; 16], &[u8]); 4] = [
    (
        &[0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    ),
    (
        &[0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d],
        &[
            0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51,
            0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1,
            0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18,
            0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
            0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57,
            0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
            0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92,
            0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
            0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
            0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8,
            0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
            0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
        ],
    ),
    (
        &[0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    ),
    (
        &[0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
        &[
            0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07,
            0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09,
            0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25,
            0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38,
            0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
            0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74,
            0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
            0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
            0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
            0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6,
            0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
            0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
        ],
    ),
];

static STANDARD_SPECS: LazyLock<[Spec; 4]> = LazyLock::new(|| {
    ANNEX_K_HUFFMAN.map(|(counts, values)| {
        Spec::new(counts.to_vec(), values.to_vec()).expect("valid Annex K Huffman table")
    })
});

struct Spec {
    counts: Vec<u8>,
    values: Vec<u8>,
    table: HuffmanEncoder,
}

impl Spec {
    fn new(counts: Vec<u8>, values: Vec<u8>) -> Result<Self, String> {
        let table = HuffmanEncoder::new(&counts, &values)?;
        Ok(Self {
            counts,
            values,
            table,
        })
    }

    /// Per-image table from the scan statistics, as libjpeg's
    /// `optimize_coding` does (T.81 Annex K.2).
    fn optimal(frequencies: &[u32; 256]) -> Result<Self, String> {
        let (counts, values) = HuffmanTable::optimal(frequencies);
        Self::new(counts, values)
    }
}

fn quant_tables(quality: u32, extended: bool) -> [[u16; 64]; 2] {
    let max_qval = if extended { MAX_QUANTIZATION } else { 255 };
    // The extended processes mirror libjpeg's force_baseline = FALSE (what
    // fo-dicom's IJG path uses), so entries may exceed 255.
    [
        scaled_table(&LUMA_Q, quality, max_qval),
        scaled_table(&CHROMA_Q, quality, max_qval),
    ]
}

/// One step of the block walk shared by the statistics and the entropy passes.
enum ScanStep<'a> {
    Block {
        slot: usize,
        diff: i32,
        block: &'a [i32; 64],
        nonzero: u64,
    },
    Restart(u8),
}

// One optimized-Huffman statistics pass yields all the information needed to
// write the scan after its code lengths are known.
#[derive(Clone, Copy)]
struct EntropyToken {
    suffix: u16,
    symbol: u8,
    table: u8, // DC/AC pairs for luma and chroma, or restart marker 4.
}

/// How one component of a scan is pooled into block samples: the source step in
/// each direction, the component itself, and libjpeg's input smoothing factor.
#[derive(Clone, Copy)]
struct Pooling {
    step_x: usize,
    step_y: usize,
    component: usize,
    smoothing: u32,
}
impl SequentialFrame {
    pub(crate) fn convert_to_rgb(&mut self) {
        if self.sampling == [(2, 1), (1, 1), (1, 1)] && self.width.div_ceil(2) > 2 {
            super::color::ybr422_to_rgb(&mut self.samples, self.width, self.precision);
        } else {
            fancy_upsample(
                &mut self.samples,
                self.width,
                self.height,
                self.precision,
                self.components,
                &self.sampling,
            );
            super::color::ybr_to_rgb(&mut self.samples, self.precision);
        }
    }

    pub(crate) fn new(
        width: usize,
        height: usize,
        precision: u8,
        components: u8,
        samples: Vec<u16>,
    ) -> Result<Self, String> {
        if width == 0
            || height == 0
            || !(1..=3).contains(&components)
            || !matches!(precision, 8 | 12)
        {
            return Err("unsupported JPEG sequential dimensions, components, or precision".into());
        }
        let count = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(usize::from(components)))
            .ok_or("JPEG sample count overflows usize")?;
        if samples.len() != count || samples.iter().any(|&v| u32::from(v) >= (1u32 << precision)) {
            return Err("JPEG sample exceeds precision".into());
        }
        Ok(Self {
            width,
            height,
            precision,
            components,
            samples,
            sampling: [(1, 1); 3],
        })
    }

    /// Encode with libjpeg's input smoothing_factor (`0..=100`). It only shapes
    /// the encoder input; DICOM has no decode-side field for it.
    #[cfg(test)]
    pub(crate) fn encode_with_colorspace(
        &self,
        quality: u32,
        extended: bool,
        sampling_half: bool,
        smoothing: u32,
        restart_interval: Option<u16>,
        colorspace: JpegColorSpace,
    ) -> Result<Vec<u8>, String> {
        self.encode_frame(
            quality,
            extended,
            sampling_half,
            smoothing,
            restart_interval,
            colorspace,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_frame(
        &self,
        quality: u32,
        extended: bool,
        sampling_half: bool,
        smoothing: u32,
        restart_interval: Option<u16>,
        colorspace: JpegColorSpace,
        optimize_huffman: bool,
    ) -> Result<Vec<u8>, String> {
        let components = (0..self.components).collect::<Vec<_>>();
        self.encode_scans_colors(
            quality,
            extended,
            sampling_half,
            smoothing,
            restart_interval,
            std::slice::from_ref(&components),
            colorspace,
            optimize_huffman,
        )
    }

    /// Test entry point: synthetic frames use the YCbCr table layout.
    #[cfg(test)]
    pub(crate) fn encode_with_smoothing(
        &self,
        quality: u32,
        extended: bool,
        sampling_half: bool,
        smoothing: u32,
        restart_interval: Option<u16>,
    ) -> Result<Vec<u8>, String> {
        self.encode_with_colorspace(
            quality,
            extended,
            sampling_half,
            smoothing,
            restart_interval,
            test_colorspace(self.components),
        )
    }

    /// Encode one or more scans. A scan is a list of component indices carried
    /// by that scan; T.81 permits a non-interleaved scan per component. This is
    /// a test entry point for multi-scan streams over synthetic three-component
    /// frames, so it uses the YCbCr table layout.
    #[cfg(test)]
    fn encode_scans(
        &self,
        quality: u32,
        extended: bool,
        sampling_half: bool,
        smoothing: u32,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
    ) -> Result<Vec<u8>, String> {
        self.encode_scans_colors(
            quality,
            extended,
            sampling_half,
            smoothing,
            restart_interval,
            scans,
            test_colorspace(self.components),
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_scans_colors(
        &self,
        quality: u32,
        extended: bool,
        sampling_half: bool,
        smoothing: u32,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
        colorspace: JpegColorSpace,
        optimize_huffman: bool,
    ) -> Result<Vec<u8>, String> {
        if sampling_half && self.components != 3 {
            return Err("JPEG 4:2:2 sampling requires three components".into());
        }
        // DICOM only allows 4:4:4 and 4:2:2 for 8-bit lossy JPEG. Re-encoding a
        // frame that another layout decoded would silently resample it, so the
        // wider T.81 layouts stay decode-only.
        if self.sampling != [(1, 1); 3] && self.sampling != [(2, 1), (1, 1), (1, 1)] {
            return Err(format!(
                "JPEG encoder supports 4:4:4 (1x1) and 4:2:2 (2x1) sampling only; {:?} is decode-only",
                &self.sampling[..usize::from(self.components)]
            ));
        }
        let sampling = if sampling_half {
            [(2, 1), (1, 1), (1, 1)]
        } else {
            [(1, 1); 3]
        };
        self.encode_scans_with_colors(
            quality,
            extended,
            &sampling,
            smoothing,
            restart_interval,
            scans,
            colorspace,
            optimize_huffman,
        )
    }

    /// Encode with an explicit sampling matrix. The public encoder only writes
    /// 4:4:4 and 4:2:2; the wider support exists so tests can build the 4:2:0
    /// and other T.81 layouts that this decoder accepts.
    #[cfg(test)]
    fn encode_scans_with(
        &self,
        quality: u32,
        extended: bool,
        sampling: &[(u8, u8); 3],
        smoothing: u32,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
    ) -> Result<Vec<u8>, String> {
        self.encode_scans_with_colors(
            quality,
            extended,
            sampling,
            smoothing,
            restart_interval,
            scans,
            test_colorspace(self.components),
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_scans_with_colors(
        &self,
        quality: u32,
        extended: bool,
        sampling: &[(u8, u8); 3],
        smoothing: u32,
        restart_interval: Option<u16>,
        scans: &[Vec<u8>],
        colorspace: JpegColorSpace,
        optimize_huffman: bool,
    ) -> Result<Vec<u8>, String> {
        if quality > 100 {
            return Err("JPEG quality must be 0..=100".into());
        }
        if smoothing > 100 {
            return Err("JPEG smoothing_factor must be 0..=100".into());
        }
        let (hmax, vmax) = max_sampling(sampling, self.components);
        for c in 0..usize::from(self.components) {
            let (h, v) = sampling[c];
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(format!("JPEG sampling factor {h}x{v} must be 1..=4"));
            }
            if hmax % h != 0 || vmax % v != 0 {
                return Err(format!(
                    "JPEG sampling factor {h}x{v} does not divide the frame maximum {hmax}x{vmax}"
                ));
            }
        }
        let restart_interval = restart_interval.filter(|&interval| interval != 0);
        let mut seen = [false; 3];
        for scan in scans {
            if scan.is_empty() {
                return Err("JPEG scan has no components".to_owned());
            }
            for &component in scan {
                let slot = usize::from(component);
                if slot >= usize::from(self.components) {
                    return Err(format!(
                        "JPEG scan references component {component} outside the frame"
                    ));
                }
                if seen[slot] {
                    return Err(format!("JPEG scan repeats component {component}"));
                }
                seen[slot] = true;
            }
        }
        let q = quant_tables(quality.max(1), extended);
        let table_count = usize::from(colorspace.table_id(usize::from(self.components) - 1)) + 1;
        let luma = ForwardQuantizer::new(&q[0], self.precision);
        let chroma = (table_count == 2).then(|| ForwardQuantizer::new(&q[1], self.precision));
        let quantizers = [&luma, chroma.as_ref().unwrap_or(&luma)];
        let mut dc_frequencies = [[0u32; 256]; 2];
        let mut ac_frequencies = [[0u32; 256]; 2];
        // Each component can end with up to four blocks of MCU padding.
        // Limit the extra working set and use the original two passes on large frames.
        let cache_capacity = (self.width.div_ceil(8) + 4)
            * (self.height.div_ceil(8) + 4)
            * usize::from(self.components);
        let mut tokens = Vec::new();
        let mut scan_ends = Vec::new();
        // Each block emits at most 64 symbols and one restart marker.
        let cache_tokens = optimize_huffman
            && cache_capacity <= (64 << 20) / (65 * size_of::<EntropyToken>())
            && tokens.try_reserve_exact(cache_capacity * 65).is_ok();
        for scan in scans.iter().filter(|_| optimize_huffman) {
            self.walk_scan(
                &quantizers,
                sampling,
                smoothing,
                scan,
                restart_interval,
                colorspace,
                |step| {
                    match step {
                        ScanStep::Block {
                            slot,
                            diff,
                            block,
                            nonzero,
                        } => {
                            let size = category(diff);
                            dc_frequencies[slot][usize::from(size)] += 1;
                            if cache_tokens {
                                tokens.push(EntropyToken {
                                    suffix: amplitude(diff, size) as u16,
                                    symbol: size,
                                    table: 2 * slot as u8,
                                });
                            }
                            for_each_ac(block, nonzero, |symbol, suffix, _| {
                                ac_frequencies[slot][usize::from(symbol)] += 1;
                                if cache_tokens {
                                    tokens.push(EntropyToken {
                                        suffix: suffix as u16,
                                        symbol,
                                        table: 2 * slot as u8 + 1,
                                    });
                                }
                                Ok(())
                            })?;
                        }
                        ScanStep::Restart(index) if cache_tokens => tokens.push(EntropyToken {
                            suffix: 0,
                            symbol: index,
                            table: 4,
                        }),
                        ScanStep::Restart(_) => {}
                    }
                    Ok(())
                },
            )?;
            scan_ends.push(tokens.len());
        }
        let mut optimal_tables;
        let tables: &[Spec] = if optimize_huffman {
            optimal_tables = Vec::with_capacity(2 * table_count);
            for slot in 0..table_count {
                optimal_tables.push(Spec::optimal(&dc_frequencies[slot])?);
                optimal_tables.push(Spec::optimal(&ac_frequencies[slot])?);
            }
            &optimal_tables
        } else {
            &STANDARD_SPECS[..2 * table_count]
        };
        let mut out = MarkerWriter::default();
        colorspace.write_file_header(&mut out)?;
        // jcmarker.c `write_frame_header`: one DQT per quantization table
        // referenced by a component, in component order, duplicates suppressed.
        let mut written_quant = [false; 2];
        for component in 0..usize::from(self.components) {
            let id = usize::from(colorspace.table_id(component));
            if !written_quant[id] {
                out.write_segment(Marker::Dqt, &dqt_payload(id as u8, &q[id]))?;
                written_quant[id] = true;
            }
        }
        // libjpeg emits SOF0 for 8-bit data and SOF1 otherwise, independently of
        // the DICOM process the caller asked for.
        let sof = if self.precision == 8 {
            Marker::Sof0
        } else {
            Marker::Sof1
        };
        out.write_segment(sof, &sof_payload(self, sampling, colorspace))?;
        // jcmarker.c `write_scan_header`: DHT(s) for the scan's tables, then DRI
        // if the interval changed, then SOS.
        let mut sent_dc = [false; 2];
        let mut sent_ac = [false; 2];
        let mut last_restart_interval = 0u16;
        let mut scan_start = 0;
        for (index, scan) in scans.iter().enumerate() {
            let scan_end = scan_ends.get(index).copied().unwrap_or(0);
            for &component in scan {
                let id = usize::from(colorspace.table_id(usize::from(component)));
                if !sent_dc[id] {
                    out.write_segment(Marker::Dht, &dht_payload(id as u8, false, &tables[2 * id]))?;
                    sent_dc[id] = true;
                }
                if !sent_ac[id] {
                    out.write_segment(
                        Marker::Dht,
                        &dht_payload(id as u8, true, &tables[2 * id + 1]),
                    )?;
                    sent_ac[id] = true;
                }
            }
            if let Some(interval) = restart_interval {
                if interval != last_restart_interval {
                    out.write_segment(Marker::Dri, &interval.to_be_bytes())?;
                    last_restart_interval = interval;
                }
            }
            out.write_segment(Marker::Sos, &sos_payload(scan, colorspace))?;
            if cache_tokens {
                let mut bits = BitWriter::default();
                for token in &tokens[scan_start..scan_end] {
                    if token.table == 4 {
                        bits.flush_to_byte();
                        out.write_raw(&bits.take_bytes());
                        out.write_marker(Marker::Restart(token.symbol))?;
                    } else {
                        let size = if token.table & 1 == 0 {
                            token.symbol
                        } else {
                            token.symbol & 15
                        };
                        tables[usize::from(token.table)].table.encode_with_suffix(
                            token.symbol,
                            u32::from(token.suffix),
                            size,
                            &mut bits,
                        )?;
                    }
                }
                out.write_raw(&bits.finish()?);
            } else {
                self.write_scan(
                    &mut out,
                    tables,
                    sampling,
                    smoothing,
                    scan,
                    restart_interval,
                    &quantizers,
                    colorspace,
                )?;
            }
            scan_start = scan_end;
        }
        out.write_marker(Marker::Eoi)?;
        Ok(out.into_bytes())
    }

    /// Walks one scan's blocks in coding order, yielding the quantized block and
    /// its DC difference. The statistics pass and the entropy pass both use it,
    /// so they always agree on the symbol sequence.
    #[allow(clippy::too_many_arguments)]
    fn walk_scan(
        &self,
        quantizers: &[&ForwardQuantizer; 2],
        sampling: &[(u8, u8); 3],
        smoothing: u32,
        components: &[u8],
        restart_interval: Option<u16>,
        colorspace: JpegColorSpace,
        mut visit: impl FnMut(ScanStep<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let interleaved = components.len() > 1;
        let (hmax, vmax) = max_sampling(sampling, self.components);
        let (mcu_w, mcu_h) = scan_grid(
            self.width,
            self.height,
            (hmax, vmax),
            interleaved,
            sampling[usize::from(components[0])],
        );
        let empty = Pooling {
            step_x: 0,
            step_y: 0,
            component: 0,
            smoothing: 0,
        };
        let mut geometry = [(0, 0, empty, 0, 0, 0); 3];
        let geometry = &mut geometry[..components.len()];
        for (entry, &component) in geometry.iter_mut().zip(components) {
            let component = usize::from(component);
            let (h, v) = sampling[component];
            let (blocks_x, blocks_y) = if interleaved {
                (usize::from(h), usize::from(v))
            } else {
                (1, 1)
            };
            let pooling = Pooling {
                step_x: usize::from(hmax / h),
                step_y: usize::from(vmax / v),
                component,
                smoothing,
            };
            let table = usize::from(colorspace.table_id(component));
            let visible_x = self.width.div_ceil(8 * pooling.step_x);
            let visible_y = self.height.div_ceil(8 * pooling.step_y);
            *entry = (blocks_x, blocks_y, pooling, table, visible_x, visible_y);
        }
        let mut previous_dc = [0i32; 3];
        let mut mcu = 0usize;
        let mut restart_index = 0u8;
        for my in 0..mcu_h {
            for mx in 0..mcu_w {
                if let Some(interval) = restart_interval {
                    if mcu != 0 && mcu.is_multiple_of(usize::from(interval)) {
                        visit(ScanStep::Restart(restart_index))?;
                        restart_index = (restart_index + 1) & 7;
                        previous_dc = [0i32; 3];
                    }
                }
                mcu += 1;
                for &(blocks_x, blocks_y, pooling, table, visible_x, visible_y) in geometry.iter() {
                    let c = pooling.component;
                    for local_y in 0..blocks_y {
                        for local_x in 0..blocks_x {
                            let block_x = mx * blocks_x + local_x;
                            let block_y = my * blocks_y + local_y;
                            if block_x >= visible_x || block_y >= visible_y {
                                // A full padding block repeats the previous DC and emits EOB.
                                visit(ScanStep::Block {
                                    slot: table,
                                    diff: 0,
                                    block: &[0; 64],
                                    nonzero: 0,
                                })?;
                                continue;
                            }
                            let mut block = [0i32; 64];
                            self.load_block(pooling, block_x, block_y, &mut block);
                            let (quant, nonzero) = if block.iter().all(|&sample| sample == block[0])
                            {
                                // A constant block has only one DCT coefficient, 64 * sample.
                                let mut quantized = [0; 64];
                                quantized[0] = quantizers[table].quantize_one(0, 64 * block[0]);
                                (quantized, 0)
                            } else {
                                quantizers[table].transform(&block, self.precision)
                            };
                            let dc = quant[0];
                            let diff = dc - previous_dc[c];
                            previous_dc[c] = dc;
                            visit(ScanStep::Block {
                                slot: table,
                                diff,
                                block: &quant,
                                nonzero,
                            })?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_scan(
        &self,
        out: &mut MarkerWriter,
        tables: &[Spec],
        sampling: &[(u8, u8); 3],
        smoothing: u32,
        components: &[u8],
        restart_interval: Option<u16>,
        quantizers: &[&ForwardQuantizer; 2],
        colorspace: JpegColorSpace,
    ) -> Result<(), String> {
        let mut bits = BitWriter::default();
        self.walk_scan(
            quantizers,
            sampling,
            smoothing,
            components,
            restart_interval,
            colorspace,
            |step| match step {
                ScanStep::Restart(index) => {
                    bits.flush_to_byte();
                    out.write_raw(&bits.take_bytes());
                    out.write_marker(Marker::Restart(index))
                }
                ScanStep::Block {
                    slot,
                    diff,
                    block,
                    nonzero,
                } => {
                    write_value(&mut bits, &tables[2 * slot].table, diff)?;
                    for_each_ac(block, nonzero, |symbol, value, size| {
                        tables[2 * slot + 1]
                            .table
                            .encode_with_suffix(symbol, value, size, &mut bits)
                    })
                }
            },
        )?;
        out.write_raw(&bits.finish()?);
        Ok(())
    }

    fn load_block(&self, pooling: Pooling, block_x: usize, block_y: usize, block: &mut [i32; 64]) {
        let offset = 1 << (self.precision - 1);
        let left = block_x * 8;
        let top = block_y * 8;
        if pooling.step_x == 2
            && pooling.step_y == 1
            && self.components == 3
            && (left + 8) * 2 <= self.width
            && top + 8 <= self.height
        {
            for (y, row) in block.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                let start = ((top + y) * self.width + left * 2) * 3;
                let source = &self.samples[start..start + 48];
                let component = pooling.component;
                for (x, (dest, pair)) in row.iter_mut().zip(source.as_chunks::<6>().0).enumerate() {
                    let sum = i32::from(pair[component]) + i32::from(pair[component + 3]);
                    *dest = ((sum + (x & 1) as i32) >> 1) - offset;
                }
            }
            return;
        }
        if pooling.smoothing == 0
            && pooling.step_x == 1
            && pooling.step_y == 1
            && left + 8 <= self.width
            && top + 8 <= self.height
        {
            let stride = usize::from(self.components);
            for (y, row) in block.chunks_exact_mut(8).enumerate() {
                let start = ((top + y) * self.width + left) * stride;
                let source = &self.samples[start..start + 8 * stride];
                for (x, sample) in row.iter_mut().enumerate() {
                    *sample = i32::from(source[x * stride + pooling.component]) - offset;
                }
            }
            return;
        }
        for y in 0..8 {
            for x in 0..8 {
                let sample_x = left + x;
                let sample_y = top + y;
                let value = if pooling.smoothing == 0 {
                    self.cell_sample(pooling, sample_x, sample_y)
                } else {
                    self.smooth_sample(pooling, sample_x, sample_y)
                };
                block[y * 8 + x] = value as i32 - offset;
            }
        }
    }

    /// Average a source cell after replicating the right and bottom edges.
    fn cell_sample(&self, pooling: Pooling, u: usize, v: usize) -> u32 {
        let mut sum = 0u32;
        for dy in 0..pooling.step_y {
            let row = (v * pooling.step_y + dy).min(self.height - 1);
            for dx in 0..pooling.step_x {
                let column = (u * pooling.step_x + dx).min(self.width - 1);
                sum += self.pixel(pooling.component, column, row);
            }
        }
        match (pooling.step_x, pooling.step_y) {
            // jcsample.c alternates the rounding bias along each output row.
            (2, 1) => (sum + (u & 1) as u32) >> 1,
            (2, 2) => (sum + 1 + (u & 1) as u32) >> 2,
            (x, y) => {
                let count = (x * y) as u32;
                (sum + count / 2) / count
            }
        }
    }

    /// One source sample with libjpeg's edge replication (`expand_right_edge`).
    fn pixel(&self, component: usize, x: usize, y: usize) -> u32 {
        let stride = usize::from(self.components);
        let column = x.min(self.width - 1);
        let row = y.min(self.height - 1);
        u32::from(self.samples[(row * self.width + column) * stride + component])
    }

    /// libjpeg's input smoothing (jcsample.c in libjpeg-turbo). Only full-size
    /// (1x1) and 2x2 components are smoothed: `h2v1_downsample` and
    /// `int_downsample` ignore the factor (`_jinit_downsampler` clears
    /// `smoothok` and traces `JTRC_SMOOTH_NOTIMPL`), and this libjpeg-turbo has
    /// no `h2v1_smooth_downsample`.
    fn smooth_sample(&self, pooling: Pooling, u: usize, v: usize) -> u32 {
        match (pooling.step_x, pooling.step_y) {
            (1, 1) => self.fullsize_smooth_sample(pooling, u, v),
            (2, 2) => self.h2v2_smooth_sample(pooling, u, v),
            _ => self.cell_sample(pooling, u, v),
        }
    }

    /// `fullsize_smooth_downsample` (jcsample.c:396-456): the eight neighbours
    /// contribute `SF` each and the sample itself `1-8*SF`, scaled by 2^16.
    fn fullsize_smooth_sample(&self, pooling: Pooling, u: usize, v: usize) -> u32 {
        debug_assert!(pooling.smoothing <= 100);
        let memberscale = 65536 - pooling.smoothing * 512;
        let neighscale = pooling.smoothing * 64;
        let colsum = |x: usize| {
            self.pixel(pooling.component, x, v.saturating_sub(1))
                + self.pixel(pooling.component, x, v + 1)
                + self.pixel(pooling.component, x, v)
        };
        let membersum = self.pixel(pooling.component, u, v);
        let lastcolsum = colsum(u.saturating_sub(1));
        let colsum_here = colsum(u);
        let nextcolsum = colsum(u + 1);
        let neighsum = lastcolsum + (colsum_here - membersum) + nextcolsum;
        ((u64::from(membersum) * u64::from(memberscale)
            + u64::from(neighsum) * u64::from(neighscale)
            + 32768)
            >> 16) as u32
    }

    /// `h2v2_smooth_downsample` (jcsample.c:307-389): each of the four samples
    /// behind the 2x2 downsample contributes `(1-5*SF)/4`, edge neighbours
    /// `SF/2` and corner neighbours `SF/4`, scaled by 2^16.
    fn h2v2_smooth_sample(&self, pooling: Pooling, u: usize, v: usize) -> u32 {
        debug_assert!(pooling.smoothing <= 100);
        let memberscale = 16384 - pooling.smoothing * 80;
        let neighscale = pooling.smoothing * 16;
        let x0 = 2 * u;
        let x1 = 2 * u + 1;
        let y0 = 2 * v;
        let y1 = 2 * v + 1;
        let membersum = self.pixel(pooling.component, x0, y0)
            + self.pixel(pooling.component, x1, y0)
            + self.pixel(pooling.component, x0, y1)
            + self.pixel(pooling.component, x1, y1);
        let above = y0.saturating_sub(1);
        let below = y1 + 1;
        let xm = x0.saturating_sub(1);
        let xp = 2 * u + 2;
        let mut neighsum = self.pixel(pooling.component, x0, above)
            + self.pixel(pooling.component, x1, above)
            + self.pixel(pooling.component, x0, below)
            + self.pixel(pooling.component, x1, below)
            + self.pixel(pooling.component, xm, y0)
            + self.pixel(pooling.component, xp, y0)
            + self.pixel(pooling.component, xm, y1)
            + self.pixel(pooling.component, xp, y1);
        neighsum *= 2;
        neighsum += self.pixel(pooling.component, xm, above)
            + self.pixel(pooling.component, xp, above)
            + self.pixel(pooling.component, xm, below)
            + self.pixel(pooling.component, xp, below);
        ((u64::from(membersum) * u64::from(memberscale)
            + u64::from(neighsum) * u64::from(neighscale)
            + 32768)
            >> 16) as u32
    }

    /// Decode one codestream. `expected` is the destination contract: it is
    /// checked against the SOF header before the frame buffer is allocated, so a
    /// hostile SOF cannot request a huge allocation. `baseline` is the process
    /// owned by the transfer syntax: `true` is Process 1 (`.50`, SOF0/8-bit/
    /// Pq=0), `false` is Process 2/4 (`.51`, SOF1).
    pub(crate) fn decode_expected(
        data: &[u8],
        expected: Option<&FrameExpectation>,
        baseline: bool,
    ) -> Result<Self, String> {
        let (header, samples) = Self::decode_samples(data, expected, baseline)?;
        Ok(Self {
            width: header.width,
            height: header.height,
            precision: header.precision,
            components: header.components,
            samples,
            sampling: header.sampling,
        })
    }

    pub(crate) fn decode_bytes(
        data: &[u8],
        expected: &FrameExpectation,
        baseline: bool,
        bytes_per_sample: usize,
    ) -> Result<Vec<u8>, String> {
        match bytes_per_sample {
            1 if expected.precision == 8 => {
                Self::decode_samples(data, Some(expected), baseline).map(|(_, samples)| samples)
            }
            2 => Self::decode_samples::<[u8; 2]>(data, Some(expected), baseline)
                .map(|(_, samples)| samples.into_flattened()),
            _ => Err("JPEG sample precision does not fit the output layout".into()),
        }
    }

    pub(crate) fn decode_rgb8(
        data: &[u8],
        expected: &FrameExpectation,
        baseline: bool,
    ) -> Result<Vec<u8>, String> {
        if expected.precision != 8 || expected.components != 3 {
            return Err("JPEG RGB byte output requires three eight-bit components".into());
        }
        let (header, mut samples) = Self::decode_samples::<u8>(data, Some(expected), baseline)?;
        if header.sampling == [(2, 1), (1, 1), (1, 1)] && header.width.div_ceil(2) > 2 {
            super::color::ybr422_to_rgb(&mut samples, header.width, 8);
            return Ok(samples);
        }
        let mut frame = Self {
            width: header.width,
            height: header.height,
            precision: header.precision,
            components: header.components,
            samples: samples.into_iter().map(u16::from).collect(),
            sampling: header.sampling,
        };
        frame.convert_to_rgb();
        Ok(frame
            .samples
            .into_iter()
            .map(|sample| sample as u8)
            .collect())
    }

    fn decode_samples<T: DecodedSample>(
        data: &[u8],
        expected: Option<&FrameExpectation>,
        baseline: bool,
    ) -> Result<(FrameHeader, Vec<T>), String> {
        let mut r = MarkerReader::new(data);
        expect(&mut r, Marker::Soi)?;
        let mut q = [[0u16; 64]; 4];
        let mut dcs: [Option<HuffmanTable>; 4] = [None, None, None, None];
        let mut acs: [Option<HuffmanTable>; 4] = [None, None, None, None];
        let mut restart_interval = None;
        let mut header = None;
        let mut samples = Vec::new();
        let mut decoded = [false; 3];
        loop {
            let (marker, payload) = r.read_segment()?;
            match marker {
                Marker::Dqt => parse_dqt(&payload, &mut q, baseline)?,
                Marker::Dht => parse_dht(&payload, &mut dcs, &mut acs)?,
                Marker::Dri => restart_interval = parse_dri(&payload)?,
                Marker::Sof0 | Marker::Sof1 => {
                    if header.is_some() {
                        return Err("JPEG frame has more than one SOF segment".to_owned());
                    }
                    let frame = parse_sof(&payload, marker, baseline)?;
                    if let Some(expected) = expected {
                        if frame.width != expected.width
                            || frame.height != expected.height
                            || frame.components != expected.components
                            || frame.precision != expected.precision
                        {
                            return Err("codestream layout does not match destination".into());
                        }
                    }
                    let count =
                        (frame.width as u64) * (frame.height as u64) * u64::from(frame.components);
                    if count > crate::MAX_DECODED_SAMPLES {
                        return Err(format!(
                            "JPEG SOF declares {count} samples, above the {} sample limit",
                            crate::MAX_DECODED_SAMPLES
                        ));
                    }
                    let count = usize::try_from(count)
                        .map_err(|_| "JPEG output size overflows usize".to_owned())?;
                    samples = allocate_samples(count)?;
                    header = Some(frame);
                }
                Marker::Sos => {
                    let frame = header.as_ref().ok_or("missing JPEG SOF")?;
                    let selectors =
                        parse_sos(&payload, &frame.ids[..usize::from(frame.components)])?;
                    let mut scan = Vec::with_capacity(selectors.len());
                    for &(component, dc_selector, ac_selector) in &selectors {
                        let slot = usize::from(component);
                        if decoded[slot] {
                            return Err(format!(
                                "JPEG component {} appears in more than one scan",
                                frame.ids[slot]
                            ));
                        }
                        let qid = frame.qids[slot];
                        if q[usize::from(qid)].contains(&0) {
                            return Err(format!(
                                "missing JPEG quantization table {qid} for component {component}"
                            ));
                        }
                        if dc_selector > 3 || ac_selector > 3 {
                            return Err("unsupported JPEG Huffman table selector".into());
                        }
                        let dc = dcs[usize::from(dc_selector)].as_ref().ok_or_else(|| {
                            format!("missing JPEG DC Huffman table {dc_selector}")
                        })?;
                        let ac = acs[usize::from(ac_selector)].as_ref().ok_or_else(|| {
                            format!("missing JPEG AC Huffman table {ac_selector}")
                        })?;
                        scan.push((component, dc, ac));
                    }
                    for &(component, _, _) in &selectors {
                        decoded[usize::from(component)] = true;
                    }
                    let start = r.position();
                    let consumed = decode_scan(
                        data,
                        start,
                        &scan,
                        frame,
                        &q,
                        restart_interval,
                        &mut samples,
                    )?;
                    r.seek(start + consumed);
                }
                Marker::Eoi => break,
                Marker::App(_) | Marker::Com => {}
                other => return Err(format!("unexpected JPEG marker {other:?}")),
            }
        }
        check_trailing(data, r.position())?;
        let header = header.ok_or("missing JPEG SOF")?;
        if decoded[..usize::from(header.components)]
            .iter()
            .any(|&seen| !seen)
        {
            return Err("JPEG stream does not decode every component".to_owned());
        }
        // SOF defines the allocation and decode_scan clamps every written sample.
        Ok((header, samples))
    }

    /// Decode without a destination contract; the marker and entropy tests use
    /// this to exercise the codestream layers on their own. The process is
    /// inferred from the SOF marker so the strict SOF/precision/Pq rules still
    /// apply to crafted test streams.
    #[cfg(test)]
    pub(crate) fn decode(data: &[u8]) -> Result<Self, String> {
        Self::decode_expected(data, None, baseline_from_sof(data)?)
    }
}

/// Test-only helper: report whether the codestream's SOF is baseline (SOF0).
#[cfg(test)]
fn baseline_from_sof(data: &[u8]) -> Result<bool, String> {
    let mut reader = MarkerReader::new(data);
    let (first, _) = reader.read_segment()?;
    if first != Marker::Soi {
        return Err("expected SOI".to_owned());
    }
    loop {
        let (marker, _) = reader.read_segment()?;
        match marker {
            Marker::Sof0 => return Ok(true),
            Marker::Sof1 => return Ok(false),
            Marker::Sos | Marker::Eoi => return Err("no SOF before SOS/EOI".to_owned()),
            _ => {}
        }
    }
}

/// Destination contract the SOF header must satisfy before a frame buffer is
/// allocated. A crafted SOF may declare up to 65535x65535, so allocation waits
/// until the layout is known to fit the caller's destination.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameExpectation {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) components: u8,
    pub(crate) precision: u8,
}

/// Frame geometry shared by every scan of a sequential JPEG codestream.
#[derive(Debug)]
struct FrameHeader {
    width: usize,
    height: usize,
    precision: u8,
    components: u8,
    sampling: [(u8, u8); 3],
    qids: [u8; 3],
    ids: [u8; 3],
    /// T.81 Table F.1: baseline DC differences use categories 0..=11, the
    /// extended processes allow 0..=15.
    max_dc_category: u8,
}

/// Frame-level (horizontal, vertical) sampling maxima; T.81 A.2.3 normalizes
/// every component plane against them.
fn max_sampling(sampling: &[(u8, u8); 3], components: u8) -> (u8, u8) {
    let mut hmax = 1;
    let mut vmax = 1;
    for &(h, v) in &sampling[..usize::from(components)] {
        hmax = hmax.max(h);
        vmax = vmax.max(v);
    }
    (hmax, vmax)
}

/// T.81 A.2.3/B.2.3 MCU grid. An interleaved scan is laid out on the frame MCU
/// grid; a non-interleaved scan covers exactly one component plane.
fn scan_grid(
    width: usize,
    height: usize,
    (hmax, vmax): (u8, u8),
    interleaved: bool,
    (h, v): (u8, u8),
) -> (usize, usize) {
    let (hmax, vmax) = (usize::from(hmax), usize::from(vmax));
    if interleaved {
        (width.div_ceil(8 * hmax), height.div_ceil(8 * vmax))
    } else {
        let (h, v) = (usize::from(h), usize::from(v));
        (
            (width * h).div_ceil(hmax).div_ceil(8),
            (height * v).div_ceil(vmax).div_ceil(8),
        )
    }
}

/// Chroma (and any other subsampled component) upsampling for a decoded frame.
///
/// The sequential decoder replicates every component sample over its pixel
/// rectangle, so the samples at whole multiples of the sampling ratio are the
/// true plane samples. Rebuild each plane and run libjpeg-turbo's
/// `h2v1_fancy_upsample`, `h1v2_fancy_upsample` or `h2v2_fancy_upsample`
/// triangle filters (jdsample.c) so a converted RGB frame matches the reference
/// decoder. libjpeg rounds even output positions with a bias one higher than odd
/// positions so rounding ties alternate instead of biasing every sample
/// upwards. Ratios libjpeg does not filter — and 2:1 planes with two or fewer
/// samples — keep the plain replication, which is libjpeg's `int_upsample`.
pub(crate) fn fancy_upsample(
    samples: &mut [u16],
    width: usize,
    height: usize,
    precision: u8,
    components: u8,
    sampling: &[(u8, u8); 3],
) {
    if width == 0 || height == 0 {
        return;
    }
    let (hmax, vmax) = max_sampling(sampling, components);
    let stride = usize::from(components);
    let max = (1u32 << precision) - 1;
    let mut plane = Vec::new();
    let mut colsum = Vec::new();
    for c in 0..usize::from(components) {
        let (h, v) = sampling[c];
        let hx = usize::from(hmax / h);
        let vy = usize::from(vmax / v);
        if hx == 1 && vy == 1 {
            continue;
        }
        let plane_w = (width * usize::from(h)).div_ceil(usize::from(hmax));
        let plane_h = (height * usize::from(v)).div_ceil(usize::from(vmax));
        plane.clear();
        plane.resize(plane_w * plane_h, 0);
        for py in 0..plane_h {
            let y = (py * vy).min(height - 1);
            for px in 0..plane_w {
                let x = (px * hx).min(width - 1);
                plane[py * plane_w + px] = samples[(y * width + x) * stride + c];
            }
        }
        match (hx, vy) {
            (2, 1) if plane_w > 2 => {
                for py in 0..plane_h {
                    for x in 0..width {
                        let u = x / 2;
                        let neighbor = if x % 2 == 0 {
                            u.saturating_sub(1)
                        } else {
                            (u + 1).min(plane_w - 1)
                        };
                        let bias = if x % 2 == 0 { 1 } else { 2 };
                        let value = (3 * u32::from(plane[py * plane_w + u])
                            + u32::from(plane[py * plane_w + neighbor])
                            + bias)
                            >> 2;
                        samples[(py * width + x) * stride + c] = value.min(max) as u16;
                    }
                }
            }
            (1, 2) => {
                for py in 0..plane_h {
                    let above = py.saturating_sub(1);
                    let below = (py + 1).min(plane_h - 1);
                    for x in 0..width {
                        let near = u32::from(plane[py * plane_w + x]);
                        let even = (3 * near + u32::from(plane[above * plane_w + x]) + 1) >> 2;
                        let odd = (3 * near + u32::from(plane[below * plane_w + x]) + 2) >> 2;
                        samples[(2 * py * width + x) * stride + c] = even.min(max) as u16;
                        if 2 * py + 1 < height {
                            samples[((2 * py + 1) * width + x) * stride + c] = odd.min(max) as u16;
                        }
                    }
                }
            }
            (2, 2) if plane_w > 2 => {
                colsum.clear();
                colsum.resize(plane_w, 0);
                for py in 0..plane_h {
                    let above = py.saturating_sub(1);
                    let below = (py + 1).min(plane_h - 1);
                    for vbit in 0..2 {
                        let y = 2 * py + vbit;
                        if y >= height {
                            break;
                        }
                        let far = if vbit == 0 { above } else { below };
                        for u in 0..plane_w {
                            colsum[u] = 3 * u32::from(plane[py * plane_w + u])
                                + u32::from(plane[far * plane_w + u]);
                        }
                        for x in 0..width {
                            let u = x / 2;
                            let neighbor = if x % 2 == 0 {
                                u.saturating_sub(1)
                            } else {
                                (u + 1).min(plane_w - 1)
                            };
                            let bias = if x % 2 == 0 { 8 } else { 7 };
                            let value = (3 * colsum[u] + colsum[neighbor] + bias) >> 4;
                            samples[(y * width + x) * stride + c] = value.min(max) as u16;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

// A short AC code and its amplitude are often contained in one ten-bit prefix.
// Entries pack the signed coefficient, zero run and total consumed width.
fn ac_prefixes(table: &HuffmanTable) -> [u32; 1024] {
    let mut prefixes = [0; 1024];
    let eob = table.codeword(0);
    for symbol in 0..=255u8 {
        let Some((code, length)) = table.codeword(symbol) else {
            continue;
        };
        let size = symbol & 15;
        let width = length + size;
        if width > 10 || (size == 0 && symbol != 0) {
            continue;
        }
        for amplitude in 0..(1 << size) {
            let value = if size == 0 {
                0
            } else {
                decode_amplitude(amplitude, size)
            };
            let prefix = ((usize::from(code) << size) | amplitude as usize) << (10 - width);
            let packed = ((value as u32) << 16) | (u32::from(symbol >> 4) << 8) | u32::from(width);
            let range = &mut prefixes[prefix..prefix + (1 << (10 - width))];
            range.fill(packed);
            if value != 0 {
                if let Some((end_code, end_len)) = eob {
                    if width + end_len <= 10 {
                        let free = 10 - width - end_len;
                        let first = usize::from(end_code) << free;
                        range[first..first + (1 << free)]
                            .fill((packed + u32::from(end_len)) | 0x8000);
                    }
                }
            }
        }
    }
    prefixes
}

struct BlockPrefixes {
    dc: [u32; 1024],
    ac: [u32; 1024],
}

impl BlockPrefixes {
    fn new(dc: &HuffmanTable, ac: &HuffmanTable, max_category: u8) -> Self {
        let mut prefixes = dc.short_amplitudes::<10, 1024>();
        let eob = ac.codeword(0);
        for (i, entry) in prefixes.iter_mut().enumerate() {
            let used = *entry as u8;
            if (*entry >> 8) as u8 > max_category {
                *entry = 0;
            } else if used != 0 {
                // Consume an entire DC-only block if EOB also fits the prefix.
                if let Some((code, len)) = eob {
                    let total = used + len;
                    if total <= 10 && ((i >> (10 - total)) & ((1 << len) - 1)) == usize::from(code)
                    {
                        *entry = (*entry & 0xffff_0000) | 0x8000 | u32::from(total);
                    }
                }
            }
        }
        Self {
            dc: prefixes,
            ac: ac_prefixes(ac),
        }
    }
}

/// Decode one scan and return how many entropy bytes it consumed.
fn decode_scan<T: DecodedSample>(
    data: &[u8],
    start: usize,
    scan: &[(u8, &HuffmanTable, &HuffmanTable)],
    frame: &FrameHeader,
    q: &[[u16; 64]; 4],
    restart_interval: Option<u16>,
    samples: &mut [T],
) -> Result<usize, String> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("bmi2") {
        // SAFETY: both target features are available on this CPU.
        return unsafe { decode_scan_x86(data, start, scan, frame, q, restart_interval, samples) };
    }
    // NEON is baseline on AArch64, so its SIMD interleave is always selected.
    // BMI2 has no AArch64 counterpart, so the entropy decode stays scalar and
    // the const parameter only picks the interleave kernel.
    decode_scan_inner::<{ cfg!(target_arch = "aarch64") }, T>(
        data,
        start,
        scan,
        frame,
        q,
        restart_interval,
        samples,
    )
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,bmi2")]
unsafe fn decode_scan_x86<T: DecodedSample>(
    data: &[u8],
    start: usize,
    scan: &[(u8, &HuffmanTable, &HuffmanTable)],
    frame: &FrameHeader,
    q: &[[u16; 64]; 4],
    restart_interval: Option<u16>,
    samples: &mut [T],
) -> Result<usize, String> {
    decode_scan_inner::<true, T>(data, start, scan, frame, q, restart_interval, samples)
}

#[inline(always)]
fn decode_scan_inner<const SIMD: bool, T: DecodedSample>(
    data: &[u8],
    start: usize,
    scan: &[(u8, &HuffmanTable, &HuffmanTable)],
    frame: &FrameHeader,
    q: &[[u16; 64]; 4],
    restart_interval: Option<u16>,
    samples: &mut [T],
) -> Result<usize, String> {
    let entropy = data.get(start..).ok_or("invalid JPEG entropy offset")?;
    let mut bits = BitReader::new(entropy);
    let width = frame.width;
    let height = frame.height;
    let stride = usize::from(frame.components);
    let offset = 1i32 << (frame.precision - 1);
    let max = (1i32 << frame.precision) - 1;
    let interleaved = scan.len() > 1;
    let (hmax, vmax) = max_sampling(&frame.sampling, frame.components);
    let mut geometry = [(0, 0, 0, 0); 3];
    for &(component, _, _) in scan {
        let c = usize::from(component);
        let (h, v) = frame.sampling[c];
        let (blocks_x, blocks_y) = if interleaved {
            (usize::from(h), usize::from(v))
        } else {
            (1, 1)
        };
        geometry[c] = (
            blocks_x,
            blocks_y,
            usize::from(hmax / h),
            usize::from(vmax / v),
        );
    }
    let (mcu_w, mcu_h) = scan_grid(
        width,
        height,
        (hmax, vmax),
        interleaved,
        frame.sampling[usize::from(scan[0].0)],
    );
    let mut ac_lookup: [Option<BlockPrefixes>; 3] = [None, None, None];
    let mut ac_slots = [0; 3];
    if mcu_w * mcu_h >= 64 {
        for (index, &(component, dc, table)) in scan.iter().enumerate() {
            let slot = scan[..index]
                .iter()
                .position(|previous| {
                    std::ptr::eq(previous.1, dc) && std::ptr::eq(previous.2, table)
                })
                .unwrap_or(index);
            if slot == index {
                ac_lookup[slot] = Some(BlockPrefixes::new(dc, table, frame.max_dc_category));
            }
            ac_slots[usize::from(component)] = slot;
        }
    }
    let is_444 = frame.sampling == [(1, 1); 3];
    let is_422 = stride == 3 && frame.sampling == [(2, 1), (1, 1), (1, 1)];
    let mcu_width = if is_422 { 16 } else { 8 };
    // An MCU whose components all repeat their previous DC and
    // immediately emit EOB can be recognized from its exact Huffman prefix.
    let repeat = if scan.len() == stride && (is_444 || is_422) {
        scan.iter().try_fold(
            (0usize, 0u8),
            |(mut word, mut len), &(component, dc, ac)| {
                for _ in 0..geometry[usize::from(component)].0 {
                    for table in [dc, ac] {
                        let (code, n) = table.codeword(0)?;
                        len += n;
                        if len > 32 {
                            return None;
                        }
                        word = (word << n) | usize::from(code);
                    }
                }
                Some((word, len))
            },
        )
    } else {
        None
    };
    let mut prev = [0i64; 3];
    let repeat = repeat.map(|(word, length)| {
        let count = 32 / length;
        let group = (1..count).fold(word, |value, _| (value << length) | word);
        (word, length, group, count)
    });
    let mut mcu = 0usize;
    let mut restart_index = 0u8;
    for my in 0..mcu_h {
        let mut next_x = 0;
        while next_x < mcu_w {
            let mx = next_x;
            next_x += 1;
            if let Some(interval) = restart_interval {
                if mcu != 0 && mcu.is_multiple_of(usize::from(interval)) {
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
                    prev = [0i64; 3];
                }
            }
            mcu += 1;
            if let Some((word, len, group, group_count)) = repeat {
                if (mx + 1) * mcu_width <= width
                    && (my + 1) * 8 <= height
                    && bits.peek_prefix(len) == Some(word)
                {
                    bits.consume_prefix(len);
                    let mut available = width / mcu_width - next_x;
                    if let Some(interval) = restart_interval {
                        available = available
                            .min(usize::from(interval) - 1 - (mcu - 1) % usize::from(interval));
                    }
                    let mut extra = 0;
                    while available - extra >= usize::from(group_count)
                        && bits.peek_prefix(len * group_count) == Some(group)
                    {
                        bits.consume_prefix(len * group_count);
                        extra += usize::from(group_count);
                    }
                    while extra < available && bits.peek_prefix(len) == Some(word) {
                        bits.consume_prefix(len);
                        extra += 1;
                    }
                    next_x += extra;
                    mcu += extra;
                    let mut pixel = [T::default(); 3];
                    for c in 0..stride {
                        // A previous DC value already passed the dequantization check.
                        let coefficient =
                            (prev[c] * i64::from(q[usize::from(frame.qids[c])][0])) as i32;
                        pixel[c] = T::from_word(
                            inverse_dc(coefficient).saturating_add(offset).clamp(0, max) as u16,
                        );
                    }
                    if stride == 1 {
                        for y in my * 8..my * 8 + 8 {
                            let start = y * width + mx * mcu_width;
                            samples[start..start + (extra + 1) * mcu_width].fill(pixel[0]);
                        }
                    } else {
                        let row: [T; 24] = std::array::from_fn(|i| pixel[i % 3]);
                        for y in my * 8..my * 8 + 8 {
                            let start = (y * width + mx * mcu_width) * 3;
                            for block in samples[start..start + (extra + 1) * mcu_width * 3]
                                .chunks_exact_mut(24)
                            {
                                block.copy_from_slice(&row);
                            }
                        }
                    }
                    continue;
                }
            }
            if stride == 1 && (mx + 1) * 8 <= width && (my + 1) * 8 <= height {
                let (_, dc, ac) = scan[0];
                let start = my * 8 * width + mx * 8;
                decode_block(
                    &mut bits,
                    dc,
                    ac,
                    ac_lookup[ac_slots[0]].as_ref(),
                    &q[usize::from(frame.qids[0])],
                    &mut prev[0],
                    frame,
                    BlockOutput::new(&mut samples[start..], width),
                )?;
                continue;
            }
            if scan.len() == 3
                && (is_444 || is_422)
                && (mx + 1) * mcu_width <= width
                && (my + 1) * 8 <= height
            {
                let mut blocks = [[0u16; 64]; 4];
                for &(component, dc_table, ac_table) in scan {
                    let c = usize::from(component);
                    let first = if c == 0 { 0 } else { c + 1 };
                    for output in &mut blocks[first..first + geometry[c].0] {
                        decode_block(
                            &mut bits,
                            dc_table,
                            ac_table,
                            ac_lookup[ac_slots[c]].as_ref(),
                            &q[usize::from(frame.qids[c])],
                            &mut prev[c],
                            frame,
                            BlockOutput::new(output, 8),
                        )?;
                    }
                }
                let stride = 3 * width;
                let start = my * 8 * stride + mx * mcu_width * 3;
                let output = &mut samples[start..start + 7 * stride + mcu_width * 3];
                #[cfg(target_arch = "x86_64")]
                if SIMD {
                    // SAFETY: The AVX2 scan entry point already checked CPU
                    // support, and the output has eight writable MCU rows.
                    unsafe {
                        if is_422 {
                            interleave_mcu_avx2::<0, T>(
                                [&blocks[0], &blocks[2], &blocks[3]],
                                output,
                                stride,
                            );
                            interleave_mcu_avx2::<1, T>(
                                [&blocks[1], &blocks[2], &blocks[3]],
                                &mut output[24..],
                                stride,
                            );
                        } else {
                            interleave_mcu_avx2::<2, T>(
                                [&blocks[0], &blocks[2], &blocks[3]],
                                output,
                                stride,
                            );
                        }
                    }
                    continue;
                }
                #[cfg(target_arch = "aarch64")]
                if SIMD {
                    // SAFETY: NEON is part of the AArch64 baseline, and the
                    // output has eight writable MCU rows.
                    unsafe {
                        if is_422 {
                            neon::interleave_mcu_neon::<0, T>(
                                [&blocks[0], &blocks[2], &blocks[3]],
                                output,
                                stride,
                            );
                            neon::interleave_mcu_neon::<1, T>(
                                [&blocks[1], &blocks[2], &blocks[3]],
                                &mut output[24..],
                                stride,
                            );
                        } else {
                            neon::interleave_mcu_neon::<2, T>(
                                [&blocks[0], &blocks[2], &blocks[3]],
                                output,
                                stride,
                            );
                        }
                    }
                    continue;
                }
                if is_422 {
                    interleave_mcu_scalar::<0, T>(
                        [&blocks[0], &blocks[2], &blocks[3]],
                        &mut *output,
                        stride,
                    );
                    interleave_mcu_scalar::<1, T>(
                        [&blocks[1], &blocks[2], &blocks[3]],
                        &mut output[24..],
                        stride,
                    );
                } else {
                    interleave_mcu_scalar::<2, T>(
                        [&blocks[0], &blocks[2], &blocks[3]],
                        &mut *output,
                        stride,
                    );
                }
                continue;
            }
            for &(component, dc_table, ac_table) in scan {
                let c = usize::from(component);
                let qtable = &q[usize::from(frame.qids[c])];
                let (blocks_x, blocks_y, step_x, step_y) = geometry[c];
                for local_y in 0..blocks_y {
                    for local_x in 0..blocks_x {
                        let block_x = mx * blocks_x + local_x;
                        let block_y = my * blocks_y + local_y;
                        let mut block = [0u16; 64];
                        decode_block(
                            &mut bits,
                            dc_table,
                            ac_table,
                            ac_lookup[ac_slots[c]].as_ref(),
                            qtable,
                            &mut prev[c],
                            frame,
                            BlockOutput::new(&mut block, 8),
                        )?;
                        let left = block_x * 8;
                        let top = block_y * 8;
                        let full = step_y == 1 && (left + 8) * step_x <= width && top + 8 <= height;
                        if full && stride == 3 && step_x == 2 {
                            for (dy, row) in block.as_chunks::<8>().0.iter().enumerate() {
                                let start = ((top + dy) * width + 2 * left) * 3;
                                let pairs = samples[start..start + 48].as_chunks_mut::<6>().0;
                                for (pair, &value) in pairs.iter_mut().zip(row) {
                                    let value = T::from_word(value);
                                    pair[c] = value;
                                    pair[c + 3] = value;
                                }
                            }
                            continue;
                        }
                        if full && step_x == 1 {
                            for (dy, row) in block.chunks_exact(8).enumerate() {
                                let start = ((top + dy) * width + left) * stride;
                                let target = &mut samples[start..start + 8 * stride];
                                if stride == 1 {
                                    for (pixel, &value) in target.iter_mut().zip(row) {
                                        *pixel = T::from_word(value);
                                    }
                                } else {
                                    for (pixel, &value) in target.chunks_exact_mut(3).zip(row) {
                                        pixel[c] = T::from_word(value);
                                    }
                                }
                            }
                            continue;
                        }
                        // The transform covers a padded MCU. Only its visible
                        // samples belong to the output component plane.
                        for yy in 0..8 {
                            for xx in 0..8 {
                                let px = (block_x * 8 + xx) * step_x;
                                let py = (block_y * 8 + yy) * step_y;
                                let value = T::from_word(block[yy * 8 + xx]);
                                for y in py..(py + step_y).min(height) {
                                    for x in px..(px + step_x).min(width) {
                                        samples[(y * width + x) * stride + c] = value;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    bits.align_to_byte();
    Ok(bits.position())
}

/// Scalar twin of `interleave_mcu_avx2` and `interleave_mcu_neon`: writes the
/// eight pixels of one MCU row segment. `CHROMA_HALF` selects which half of a
/// 4:2:2 MCU row is written (0 = first, 1 = second) and is ignored for 4:4:4
/// (`2`), where the planes already carry one chroma sample per pixel.
#[inline]
fn interleave_mcu_scalar<const CHROMA_HALF: u8, T: DecodedSample>(
    planes: [&[u16; 64]; 3],
    output: &mut [T],
    stride: usize,
) {
    for dy in 0..8 {
        let start = dy * stride;
        for (dx, pixel) in output[start..start + 24]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .enumerate()
        {
            let luma = dy * 8 + dx;
            let chroma = dy * 8
                + match CHROMA_HALF {
                    0 => dx / 2,
                    1 => 4 + dx / 2,
                    _ => dx,
                };
            *pixel = [planes[0][luma], planes[1][chroma], planes[2][chroma]].map(T::from_word);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn interleave_mcu_avx2<const CHROMA_HALF: u8, T: DecodedSample>(
    planes: [&[u16; 64]; 3],
    output: &mut [T],
    stride: usize,
) {
    use std::arch::x86_64::*;

    const MASKS: [[[u8; 32]; 3]; 3] = {
        let mut masks = [[[0x80; 32]; 3]; 3];
        let mut word = 0;
        while word < 24 {
            let component = word % 3;
            let sample = word / 3;
            let vector = word / 8;
            let byte = 2 * (word % 8);
            masks[vector][component][byte] = 2 * sample as u8;
            masks[vector][component][byte + 1] = 2 * sample as u8 + 1;
            masks[vector][component][byte + 16] = 2 * sample as u8;
            masks[vector][component][byte + 17] = 2 * sample as u8 + 1;
            word += 1;
        }
        masks
    };
    // Two rows fit in the independent 128-bit shuffle lanes. Every load covers
    // 16 plane samples and every store covers eight samples of a validated row.
    unsafe {
        for y in (0..8).step_by(2) {
            let y0 = _mm256_loadu_si256(planes[0].as_ptr().add(8 * y).cast());
            let chroma = |plane: &[u16; 64]| {
                let values = _mm256_loadu_si256(plane.as_ptr().add(8 * y).cast());
                match CHROMA_HALF {
                    0 => _mm256_unpacklo_epi16(values, values),
                    1 => _mm256_unpackhi_epi16(values, values),
                    _ => values,
                }
            };
            let cb = chroma(planes[1]);
            let cr = chroma(planes[2]);
            for (vector, masks) in MASKS.iter().enumerate() {
                let a = _mm256_shuffle_epi8(y0, _mm256_loadu_si256(masks[0].as_ptr().cast()));
                let b = _mm256_shuffle_epi8(cb, _mm256_loadu_si256(masks[1].as_ptr().cast()));
                let c = _mm256_shuffle_epi8(cr, _mm256_loadu_si256(masks[2].as_ptr().cast()));
                let pixels = _mm256_or_si256(_mm256_or_si256(a, b), c);
                let dest = output.as_mut_ptr().add(y * stride + 8 * vector);
                T::store_row(dest, _mm256_castsi256_si128(pixels));
                T::store_row(dest.add(stride), _mm256_extracti128_si256::<1>(pixels));
            }
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn decode_block<T: DecodedSample>(
    bits: &mut BitReader<'_>,
    dc_table: &HuffmanTable,
    ac_table: &HuffmanTable,
    lookup: Option<&BlockPrefixes>,
    qtable: &[u16; 64],
    previous: &mut i64,
    frame: &FrameHeader,
    mut output: BlockOutput<'_, T>,
) -> Result<(), String> {
    let mut coeff = [0i32; 64];
    let prefix = lookup
        .and_then(|p| bits.peek_prefix(10).map(|i| p.dc[i]))
        .unwrap_or(0);
    let dc = if prefix as u8 == 0 {
        read_value(bits, dc_table, frame.max_dc_category)?
    } else {
        bits.consume_prefix(prefix as u8);
        (prefix as i32) >> 16
    };
    *previous = (*previous)
        .checked_add(i64::from(dc))
        .ok_or_else(|| "JPEG DC predictor overflows i64".to_owned())?;
    let quant_dc = i32::try_from(*previous)
        .map_err(|_| "JPEG DC coefficient is outside the i32 range".to_owned())?;
    coeff[0] = quant_dc
        .checked_mul(i32::from(qtable[0]))
        .ok_or_else(|| "JPEG dequantized coefficient is outside the i32 range".to_owned())?;
    if prefix & 0x8000 != 0 {
        output.fill_dc(coeff[0], frame.precision);
        return Ok(());
    }
    let mut k = 1;
    while k < 64 {
        if let Some(prefix) = lookup.and_then(|p| bits.peek_prefix(10).map(|i| p.ac[i])) {
            let length = prefix as u8;
            let run = ((prefix >> 8) & 15) as usize;
            let ends_block = prefix & 0x8000 != 0;
            // The last coefficient has no following EOB. The next bits in this
            // case belong to the next block, even when they match an EOB code.
            if length != 0 && !(ends_block && k + run == 63) {
                bits.consume_prefix(length);
                let value = (prefix as i32) >> 16;
                if value == 0 {
                    break;
                }
                k += run;
                let index = *ZIGZAG.get(k).ok_or("JPEG AC run exceeds block")?;
                coeff[index] = value * i32::from(qtable[index]);
                k += 1;
                if ends_block {
                    break;
                }
                continue;
            }
        }
        let sym = ac_table.decode(bits)?;
        if sym == 0 {
            break;
        }
        let run = sym >> 4;
        let size = sym & 15;
        if size == 0 {
            if run != 15 {
                return Err("invalid JPEG AC run".into());
            }
            k += 16;
            if k > 64 {
                return Err("JPEG AC run exceeds block".into());
            }
        } else {
            k += usize::from(run);
            if k >= 64 {
                return Err("JPEG AC run exceeds block".into());
            }
            let index = ZIGZAG[k];
            // The four-bit category and sixteen-bit quantizer give
            // a product bounded by 32767 * 65535.
            coeff[index] = decode_amplitude(bits.read_bits(size)?, size) * i32::from(qtable[index]);
            k += 1;
        }
    }
    if k == 1 {
        output.fill_dc(coeff[0], frame.precision);
    } else {
        inverse(&coeff, frame.precision, k, &mut output);
    }
    Ok(())
}

fn category(v: i32) -> u8 {
    if v == 0 {
        0
    } else {
        (32 - v.unsigned_abs().leading_zeros()) as u8
    }
}
fn amplitude(v: i32, n: u8) -> u32 {
    if v >= 0 {
        v as u32
    } else {
        ((1i32 << n) + v - 1) as u32
    }
}
fn decode_amplitude(v: u32, n: u8) -> i32 {
    if v < (1u32 << (n - 1)) {
        v as i32 + 1 - (1i32 << n)
    } else {
        v as i32
    }
}
fn write_value(w: &mut BitWriter, h: &HuffmanEncoder, v: i32) -> Result<(), String> {
    let n = category(v);
    h.encode_with_suffix(n, amplitude(v, n), n, w)
}
/// Emits `(symbol, extra bits, bit count)` for every AC coefficient of a
/// quantized block: runs of sixteen zeros as `0xF0`, the end of block as `0x00`,
/// and otherwise `(run << 4) | size`. Like libjpeg's `encode_one_block` (and its
/// statistics twin `htest_one_block`), run-length-16 codes are only emitted when
/// a nonzero coefficient actually follows; a trailing zero run is one EOB.
fn for_each_ac(
    quant: &[i32; 64],
    mut nonzero: u64,
    mut emit: impl FnMut(u8, u32, u8) -> Result<(), String>,
) -> Result<(), String> {
    let mut previous = 0;
    while nonzero != 0 {
        let position = nonzero.trailing_zeros() as usize;
        nonzero &= nonzero - 1;
        let mut run = position - previous - 1;
        while run >= 16 {
            emit(0xf0, 0, 0)?;
            run -= 16;
        }
        let value = quant[ZIGZAG[position]];
        let size = category(value);
        emit(((run as u8) << 4) | size, amplitude(value, size), size)?;
        previous = position;
    }
    if previous != 63 {
        emit(0, 0, 0)?;
    }
    Ok(())
}
fn read_value(r: &mut BitReader<'_>, h: &HuffmanTable, max_category: u8) -> Result<i32, String> {
    let n = h.decode(r)?;
    if n > max_category {
        return Err(format!(
            "JPEG DC category {n} exceeds the {max_category} limit"
        ));
    }
    if n == 0 {
        Ok(0)
    } else {
        Ok(decode_amplitude(r.read_bits(n)?, n))
    }
}
/// Allocate the frame buffer without aborting when the request cannot be met.
fn allocate_samples<T: DecodedSample>(length: usize) -> Result<Vec<T>, String> {
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(length)
        .map_err(|_| "JPEG frame is too large to allocate".to_owned())?;
    samples.resize(length, T::default());
    Ok(samples)
}
fn expect(r: &mut MarkerReader<'_>, m: Marker) -> Result<(), String> {
    let (x, p) = r.read_segment()?;
    if x != m || !p.is_empty() {
        Err("unexpected JPEG marker".into())
    } else {
        Ok(())
    }
}
fn sof_payload(
    f: &SequentialFrame,
    sampling: &[(u8, u8); 3],
    colorspace: JpegColorSpace,
) -> Vec<u8> {
    let mut p = vec![
        f.precision,
        (f.height as u16 >> 8) as u8,
        f.height as u8,
        (f.width as u16 >> 8) as u8,
        f.width as u8,
        f.components,
    ];
    for c in 0..usize::from(f.components) {
        let (h, v) = sampling[c];
        p.extend([
            colorspace.component_id(c),
            (h << 4) | v,
            colorspace.table_id(c),
        ]);
    }
    p
}
fn sos_payload(components: &[u8], colorspace: JpegColorSpace) -> Vec<u8> {
    let mut p = vec![components.len() as u8];
    for &component in components {
        let table = colorspace.table_id(usize::from(component));
        p.extend([
            colorspace.component_id(usize::from(component)),
            (table << 4) | table,
        ]);
    }
    p.extend([0, 63, 0]);
    p
}
/// One DQT segment carrying a single table, the way `emit_dqt` writes it.
fn dqt_payload(id: u8, t: &[u16; 64]) -> Vec<u8> {
    // libjpeg emits 16-bit entries (Pq=1) as soon as one table value exceeds
    // 255.
    let wide = t.iter().any(|&value| value > 255);
    let mut p = Vec::with_capacity(if wide { 130 } else { 65 });
    p.push((u8::from(wide) << 4) | id);
    for &index in &ZIGZAG {
        let value = t[index];
        if wide {
            p.extend(value.to_be_bytes());
        } else {
            p.push(value as u8);
        }
    }
    p
}
/// One DHT segment carrying a single table, the way `emit_dht` writes it.
fn dht_payload(id: u8, is_ac: bool, spec: &Spec) -> Vec<u8> {
    let mut p = Vec::with_capacity(1 + spec.counts.len() + spec.values.len());
    p.push(if is_ac { 0x10 | id } else { id });
    p.extend(&spec.counts);
    p.extend(&spec.values);
    p
}
/// Multi-scan test helpers encode synthetic frames without colour metadata, so
/// they use the table layout libjpeg assigns to YCbCr.
#[cfg(test)]
fn test_colorspace(components: u8) -> JpegColorSpace {
    if components == 1 {
        JpegColorSpace::Grayscale
    } else {
        JpegColorSpace::Ycbcr
    }
}
fn parse_sof(p: &[u8], marker: Marker, baseline: bool) -> Result<FrameHeader, String> {
    if p.len() < 6 {
        return Err("truncated SOF".into());
    }
    if p[1..3] == [0, 0] || p[3..5] == [0, 0] {
        return Err("JPEG frame dimensions must be nonzero".into());
    }
    let n = p[5];
    if p.len() != 6 + usize::from(n) * 3 {
        return Err("invalid SOF length".into());
    }
    if !(1..=3).contains(&n) {
        return Err("JPEG SOF has no components".into());
    }
    if !matches!(p[0], 8 | 12) {
        return Err(format!("unsupported JPEG frame precision {}", p[0]));
    }
    // The transfer syntax owns the process: Process 1 (`.50`) is baseline SOF0
    // with 8-bit samples. Process 2/4 (`.51`) is SOF1 for 8/12-bit, but
    // fo-dicom/libjpeg emit 8-bit extended streams with the baseline SOF0 marker,
    // so SOF0 is also accepted at 8-bit (never at 12-bit).
    if baseline {
        if marker != Marker::Sof0 {
            return Err("baseline JPEG requires a SOF0 marker".into());
        }
        if p[0] != 8 {
            return Err(format!(
                "baseline JPEG requires 8-bit precision, got {}",
                p[0]
            ));
        }
    } else if marker == Marker::Sof0 {
        if p[0] != 8 {
            return Err(format!(
                "extended sequential JPEG with a SOF0 marker requires 8-bit precision, got {}",
                p[0]
            ));
        }
    } else if marker != Marker::Sof1 {
        return Err("extended sequential JPEG requires a SOF0 or SOF1 marker".into());
    }
    let mut qids = [0u8; 3];
    let mut component_ids = [0u8; 3];
    let mut sampling = [(1u8, 1u8); 3];
    for (i, c) in p[6..].chunks_exact(3).enumerate() {
        if c[2] > 3 || component_ids[..i].contains(&c[0]) {
            return Err("JPEG SOF component definitions are invalid".into());
        }
        qids[i] = c[2];
        component_ids[i] = c[0];
        let (h, v) = (c[1] >> 4, c[1] & 15);
        if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
            return Err(format!(
                "unsupported JPEG sampling factor {h}x{v} for component {}",
                c[0]
            ));
        }
        sampling[i] = (h, v);
    }
    if n == 2 {
        return Err("JPEG two-component images are unsupported".into());
    }
    // Upsampling a component by a fractional ratio has no libjpeg/T.81
    // behaviour to match, so require H_i to divide Hmax and V_i to divide Vmax.
    let (hmax, vmax) = max_sampling(&sampling, n);
    for i in 0..usize::from(n) {
        let (h, v) = sampling[i];
        if hmax % h != 0 || vmax % v != 0 {
            return Err(format!(
                "JPEG sampling factor {h}x{v} for component {} does not divide the frame maximum {hmax}x{vmax}",
                component_ids[i]
            ));
        }
    }
    Ok(FrameHeader {
        width: usize::from(u16::from_be_bytes([p[3], p[4]])),
        height: usize::from(u16::from_be_bytes([p[1], p[2]])),
        precision: p[0],
        components: n,
        sampling,
        qids,
        ids: component_ids,
        max_dc_category: if marker == Marker::Sof0 { 11 } else { 15 },
    })
}
fn parse_dri(p: &[u8]) -> Result<Option<u16>, String> {
    if p.len() != 2 {
        return Err("JPEG DRI payload must contain two bytes".into());
    }
    let interval = u16::from_be_bytes([p[0], p[1]]);
    Ok(if interval == 0 { None } else { Some(interval) })
}
fn parse_sos(p: &[u8], component_ids: &[u8]) -> Result<Vec<(u8, u8, u8)>, String> {
    if p.len() < 3 {
        return Err("truncated SOS".into());
    }
    let n = usize::from(p[0]);
    if n == 0 || n > component_ids.len() || p.len() != 4 + 2 * n {
        return Err("invalid SOS length".into());
    }
    if p[p.len() - 3] != 0 || p[p.len() - 2] != 63 || p[p.len() - 1] != 0 {
        return Err("unsupported JPEG scan parameters".into());
    }
    let mut selectors = Vec::with_capacity(n);
    for index in 0..n {
        let at = 1 + 2 * index;
        let id = p[at];
        let component = component_ids
            .iter()
            .position(|&candidate| candidate == id)
            .ok_or_else(|| format!("JPEG SOS references unknown component {id}"))?;
        if selectors
            .iter()
            .any(|&(existing, _, _)| usize::from(existing) == component)
        {
            return Err(format!("JPEG SOS repeats component {id}"));
        }
        selectors.push((component as u8, p[at + 1] >> 4, p[at + 1] & 15));
    }
    Ok(selectors)
}
fn parse_dqt(p: &[u8], q: &mut [[u16; 64]; 4], baseline: bool) -> Result<(), String> {
    let mut i = 0;
    while i < p.len() {
        let info = p[i];
        i += 1;
        let precision = info >> 4;
        // Pq=1 (16-bit entries) is what libjpeg writes once a value exceeds
        // 255 and what fo-dicom emits for low-quality 12-bit encodes. Baseline
        // (Process 1) keeps the 8-bit Pq=0 form.
        if precision > 1 || info & 15 > 3 {
            return Err("unsupported DQT".into());
        }
        if baseline && precision != 0 {
            return Err("baseline JPEG requires 8-bit (Pq=0) quantization tables".into());
        }
        let entry_bytes = 1 + usize::from(precision);
        if i + 64 * entry_bytes > p.len() {
            return Err("unsupported DQT".into());
        }
        for k in 0..64 {
            let value = if precision == 0 {
                u16::from(p[i + k])
            } else {
                let at = i + 2 * k;
                u16::from_be_bytes([p[at], p[at + 1]])
            };
            q[usize::from(info & 15)][ZIGZAG[k]] = value;
        }
        i += 64 * entry_bytes;
    }
    Ok(())
}
fn parse_dht(
    p: &[u8],
    dc: &mut [Option<HuffmanTable>; 4],
    ac: &mut [Option<HuffmanTable>; 4],
) -> Result<(), String> {
    let mut i = 0;
    while i < p.len() {
        let info = p[i];
        i += 1;
        if i + 16 > p.len() {
            return Err("truncated DHT".into());
        }
        let counts = &p[i..i + 16];
        i += 16;
        let total = counts.iter().map(|&x| usize::from(x)).sum::<usize>();
        if i + total > p.len() {
            return Err("truncated DHT values".into());
        }
        let t = HuffmanTable::new(counts, &p[i..i + total])?;
        i += total;
        let slot = if info & 15 > 3 {
            return Err("unsupported Huffman table id".into());
        } else {
            usize::from(info & 15)
        };
        if info >> 4 == 0 {
            dc[slot] = Some(t)
        } else if info >> 4 == 1 {
            ac[slot] = Some(t)
        } else {
            return Err("unsupported Huffman class".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    fn pooling(step_x: usize, step_y: usize, component: usize, smoothing: u32) -> Pooling {
        Pooling {
            step_x,
            step_y,
            component,
            smoothing,
        }
    }
    use super::*;

    #[test]
    fn byte_decode_matches_word_decode_for_visible_pixels() {
        let (width, height) = (35, 19);
        for (precision, bytes_per_sample, components, subsample) in [
            (8, 1, 1, false),
            (8, 1, 3, false),
            (8, 1, 3, true),
            (8, 2, 1, false),
            (12, 2, 1, false),
            (12, 2, 3, true),
        ] {
            let samples = (0..width * height * usize::from(components))
                .map(|i| ((i * 131 + i / 4 * 17) & ((1 << precision) - 1)) as u16)
                .collect();
            let frame =
                SequentialFrame::new(width, height, precision, components, samples).unwrap();
            let color = if components == 1 {
                JpegColorSpace::Grayscale
            } else {
                JpegColorSpace::Ycbcr
            };
            let baseline = precision == 8;
            let encoded = frame
                .encode_with_colorspace(90, !baseline, subsample, 0, Some(3), color)
                .unwrap();
            let layout = FrameExpectation {
                width,
                height,
                precision,
                components,
            };
            let bytes =
                SequentialFrame::decode_bytes(&encoded, &layout, baseline, bytes_per_sample)
                    .unwrap();
            let words = SequentialFrame::decode_expected(&encoded, Some(&layout), baseline)
                .unwrap()
                .samples;
            if bytes_per_sample == 1 {
                assert!(bytes.iter().copied().map(u16::from).eq(words));
            } else {
                assert!(bytes
                    .iter()
                    .copied()
                    .eq(words.into_iter().flat_map(u16::to_le_bytes)));
            }
        }
    }

    #[test]
    fn partial_mcu_keeps_only_visible_pixels() {
        let full = SequentialFrame::new(
            8,
            8,
            8,
            1,
            (0..64).map(|i| ((i * 47) % 256) as u16).collect(),
        )
        .unwrap();
        let mut encoded = full
            .encode_with_smoothing(90, false, false, 0, Some(1))
            .unwrap();
        let decoded = SequentialFrame::decode(&encoded).unwrap();
        let sof = encoded
            .windows(2)
            .position(|marker| marker == [0xff, 0xc0])
            .unwrap();
        encoded[sof + 5..sof + 9].copy_from_slice(&[0, 5, 0, 3]);
        let cropped = SequentialFrame::decode(&encoded).unwrap();
        let expected: Vec<_> = decoded
            .samples
            .chunks_exact(8)
            .take(5)
            .flat_map(|row| row[..3].iter().copied())
            .collect();
        assert_eq!(cropped.samples, expected);
        encoded[sof + 6] = 0;
        assert!(SequentialFrame::decode(&encoded).is_err());
    }

    #[test]
    fn round_trips_baseline_frame() {
        let f = SequentialFrame::new(9, 7, 8, 1, (0..63).map(|x| x as u16 * 3).collect()).unwrap();
        let d =
            SequentialFrame::decode(&f.encode_with_smoothing(100, false, false, 0, None).unwrap())
                .unwrap();
        assert_eq!(d.width, f.width);
        assert_eq!(d.samples.len(), f.samples.len());
        let max = d
            .samples
            .iter()
            .zip(f.samples.iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(max < 32, "max={max} first={:?}", &d.samples[..10]);
    }

    #[test]
    fn repeated_dc_mcus_match_separate_color_scans_across_restarts_and_edges() {
        let (width, height) = (385, 17);
        let samples = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    if x < 256 {
                        [15, 108, 201]
                    } else if x < 352 {
                        [191, 40, 30]
                    } else {
                        [(y * 5) as u16, 52, ((x * 2) % 256) as u16]
                    }
                })
            })
            .collect();
        let frame = SequentialFrame::new(width, height, 8, 3, samples).unwrap();
        let encode = |scans: &[Vec<u8>]| {
            let data = frame
                .encode_scans(90, false, false, 0, Some(17), scans)
                .unwrap();
            SequentialFrame::decode(&data).unwrap().samples
        };
        assert_eq!(
            encode(&[vec![2, 0, 1]]),
            encode(&[vec![0], vec![1], vec![2]])
        );
    }

    #[test]
    fn repeated_grayscale_mcus_can_use_a_full_32_bit_prefix() {
        let mut lengths = [0; 16];
        lengths[15] = 1;
        let zero = HuffmanTable::new(&lengths, &[0]).unwrap();
        let sof = [8, 0, 8, 0, 16, 1, 1, 0x11, 0];
        let header = parse_sof(&sof, Marker::Sof0, true).unwrap();
        let mut samples = [0u16; 128];
        let consumed = decode_scan(
            &[0; 8],
            0,
            &[(0, &zero, &zero)],
            &header,
            &[[1; 64]; 4],
            None,
            &mut samples,
        )
        .unwrap();
        assert_eq!(consumed, 8);
        assert_eq!(samples, [128; 128]);
    }

    #[test]
    fn round_trips_422_component_sampling() {
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let encoded = frame
            .encode_with_smoothing(90, false, true, 0, None)
            .unwrap();
        assert!(encoded.windows(3).any(|w| w == [0xff, 0xc0, 0x00]));
        let decoded = SequentialFrame::decode(&encoded).unwrap();
        assert_eq!(decoded.sampling, [(2, 1), (1, 1), (1, 1)]);
        let max = decoded
            .samples
            .iter()
            .zip(frame.samples.iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(max < 160, "max={max}");
    }

    #[test]
    fn restart_intervals_preserve_reconstructed_samples() {
        let samples = (0..17 * 9).map(|v| ((v * 37) % 256) as u16).collect();
        let mono = SequentialFrame::new(17, 9, 8, 1, samples).unwrap();
        let plain = SequentialFrame::decode(
            &mono
                .encode_with_smoothing(90, false, false, 0, None)
                .unwrap(),
        )
        .unwrap();
        let restarted = mono
            .encode_with_smoothing(90, false, false, 0, Some(1))
            .unwrap();
        assert!(restarted.windows(2).any(|w| w == [0xff, 0xd0]));
        let decoded = SequentialFrame::decode(&restarted).unwrap();
        assert_eq!(decoded.samples, plain.samples);

        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let colour = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let plain = SequentialFrame::decode(
            &colour
                .encode_with_smoothing(90, false, true, 0, None)
                .unwrap(),
        )
        .unwrap();
        let restarted = colour
            .encode_with_smoothing(90, false, true, 0, Some(2))
            .unwrap();
        assert!(restarted.windows(2).any(|w| w == [0xff, 0xd0]));
        assert_eq!(
            SequentialFrame::decode(&restarted).unwrap().samples,
            plain.samples
        );
    }

    /// Rewrites every table 0 reference to table 3 in DQT/DHT/SOF/SOS while
    /// leaving table 1 alone, so the entropy data stays valid. Only the table
    /// identifiers differ from the original codestream.
    fn renumber_table_zero_to_three(stream: &[u8]) -> Vec<u8> {
        let mut out = stream.to_vec();
        let mut at = 2; // after SOI
        while at + 4 <= out.len() {
            let marker = out[at + 1];
            let length = usize::from(u16::from_be_bytes([out[at + 2], out[at + 3]]));
            let payload = at + 4;
            match marker {
                0xdb => {
                    let mut p = payload;
                    while p < at + 2 + length {
                        let precision = out[p] >> 4;
                        if out[p] & 0x0f == 0 {
                            out[p] = (out[p] & 0xf0) | 3;
                        }
                        p += 1 + 64 * if precision == 1 { 2 } else { 1 };
                    }
                }
                0xc4 => {
                    let mut p = payload;
                    while p < at + 2 + length {
                        let total: usize = out[p + 1..p + 17].iter().map(|&c| usize::from(c)).sum();
                        if out[p] & 0x0f == 0 {
                            out[p] = (out[p] & 0xf0) | 3;
                        }
                        p += 17 + total;
                    }
                }
                0xc0 | 0xc1 => {
                    let count = usize::from(out[payload + 5]);
                    for component in 0..count {
                        let qid = payload + 6 + 3 * component + 2;
                        if out[qid] == 0 {
                            out[qid] = 3;
                        }
                    }
                }
                0xda => {
                    let count = usize::from(out[payload]);
                    for component in 0..count {
                        let selector = payload + 1 + 2 * component + 1;
                        if out[selector] == 0 {
                            out[selector] = 0x33;
                        }
                    }
                    break; // entropy data follows; nothing else to renumber
                }
                0xd9 => break,
                _ => {}
            }
            at += 2 + length;
        }
        out
    }

    #[test]
    fn decodes_quantization_and_huffman_table_ids_three() {
        let samples = (0..8 * 8).map(|v| ((v * 37) % 256) as u16).collect();
        let frame = SequentialFrame::new(8, 8, 8, 1, samples).unwrap();
        let encoded = frame
            .encode_with_smoothing(90, false, false, 0, None)
            .unwrap();
        let reference = SequentialFrame::decode(&encoded).unwrap();
        let renumbered = renumber_table_zero_to_three(&encoded);
        assert_eq!(
            SequentialFrame::decode(&renumbered).unwrap().samples,
            reference.samples,
            "table ids 0..=3 are legal (T.81 B.2.4.2/B.2.4.3)"
        );
    }

    /// 16x8 single-component stream with a custom DC table (one code), an AC
    /// table holding only EOB, and the given quantization value. Each of the
    /// two blocks codes `category` followed by the largest positive amplitude.
    fn crafted_dc_stream(sof: Marker, precision: u8, category: u8, quant: u16) -> Vec<u8> {
        let mut out = MarkerWriter::default();
        out.write_marker(Marker::Soi).unwrap();
        // Baseline (SOF0) streams require Pq=0 (8-bit) tables, so only widen the
        // table to Pq=1 when the value does not fit a byte (the extended case).
        let wide = quant > 255;
        let mut dqt = vec![u8::from(wide) << 4];
        for _ in 0..64 {
            if wide {
                dqt.extend(quant.to_be_bytes());
            } else {
                dqt.push(quant as u8);
            }
        }
        out.write_segment(Marker::Dqt, &dqt).unwrap();
        let sof_payload = vec![precision, 0, 8, 0, 16, 1, 1, 0x11, 0];
        out.write_segment(sof, &sof_payload).unwrap();
        // DC table 0: one code of length 1 for `category`; AC table 0: EOB.
        let mut dht = vec![0x00, 1];
        dht.extend([0u8; 15]);
        dht.push(category);
        dht.push(0x10);
        dht.push(1);
        dht.extend([0u8; 15]);
        dht.push(0);
        out.write_segment(Marker::Dht, &dht).unwrap();
        out.write_segment(Marker::Sos, &[1, 1, 0x00, 0, 63, 0])
            .unwrap();
        let mut bits = BitWriter::default();
        for _ in 0..2 {
            bits.write_bits(0, 1).unwrap(); // the single DC code
            bits.write_bits((1u32 << category) - 1, category).unwrap();
            bits.write_bits(0, 1).unwrap(); // EOB
        }
        out.write_raw(&bits.finish().unwrap());
        out.write_marker(Marker::Eoi).unwrap();
        out.into_bytes()
    }

    #[test]
    fn rejects_dc_categories_above_the_process_limit() {
        let error =
            SequentialFrame::decode(&crafted_dc_stream(Marker::Sof0, 8, 12, 1)).unwrap_err();
        assert!(error.contains("exceeds the 11 limit"), "{error}");
    }

    #[test]
    fn dequantization_overflow_is_a_managed_error() {
        // Category 15 reaches 32767; two blocks at q=65535 overflow i32.
        let error =
            SequentialFrame::decode(&crafted_dc_stream(Marker::Sof1, 12, 15, 65535)).unwrap_err();
        assert!(error.contains("outside the i32 range"), "{error}");
    }

    #[test]
    fn rejects_an_oversized_sof_before_allocating() {
        let mut stream = MarkerWriter::default();
        stream.write_marker(Marker::Soi).unwrap();
        // 65535x65535 single component: 4.29e9 samples, above 1<<28.
        stream
            .write_segment(Marker::Sof1, &[8, 0xff, 0xff, 0xff, 0xff, 1, 1, 0x11, 0])
            .unwrap();
        stream.write_marker(Marker::Eoi).unwrap();
        let error = SequentialFrame::decode(&stream.into_bytes()).unwrap_err();
        assert!(error.contains("sample limit"), "{error}");
    }

    #[test]
    fn rejects_wrong_restart_marker_and_truncated_interval() {
        let frame =
            SequentialFrame::new(17, 9, 8, 1, (0..17 * 9).map(|v| (v % 251) as u16).collect())
                .unwrap();
        let mut encoded = frame
            .encode_with_smoothing(100, false, false, 0, Some(1))
            .unwrap();
        let restart = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xd0])
            .unwrap();
        let mut wrong = encoded.clone();
        wrong[restart + 1] = 0xd1;
        assert!(SequentialFrame::decode(&wrong).is_err());

        encoded.drain(restart..restart + 2);
        assert!(SequentialFrame::decode(&encoded).is_err());
    }

    /// (start of the DQT marker, total segment length including the marker)
    fn dqt_segment(stream: &[u8]) -> (usize, usize) {
        let start = stream
            .windows(2)
            .position(|window| window == [0xff, 0xdb])
            .unwrap();
        let length = usize::from(u16::from_be_bytes([stream[start + 2], stream[start + 3]]));
        (start, 2 + length)
    }

    /// Per-table `Pq` nibbles in the order the segment carries them.
    fn dqt_precisions(payload: &[u8]) -> Vec<u8> {
        let mut precisions = Vec::new();
        let mut at = 0;
        while at < payload.len() {
            let info = payload[at];
            let precision = info >> 4;
            precisions.push(precision);
            at += 1 + 64 * if precision == 0 { 1 } else { 2 };
        }
        precisions
    }

    /// Number of `0xFF`-prefixed segments with the given marker code.
    fn segment_offsets(stream: &[u8], marker: u8) -> Vec<usize> {
        stream
            .windows(2)
            .enumerate()
            .filter(|(_, window)| window[0] == 0xff && window[1] == marker)
            .map(|(index, _)| index)
            .collect()
    }

    #[test]
    fn sequential_palette_writes_no_app_single_dqt_and_component_id_zero() {
        let samples = (0..16 * 8).map(|value| (value % 256) as u16).collect();
        let frame = SequentialFrame::new(16, 8, 8, 1, samples).unwrap();
        let encoded = frame
            .encode_with_colorspace(90, true, false, 0, None, JpegColorSpace::Unknown)
            .unwrap();
        // JCS_UNKNOWN: no APP marker, one DQT for the only referenced table.
        assert_eq!(&encoded[..2], &[0xff, 0xd8]);
        assert_eq!(&encoded[2..4], &[0xff, 0xdb]);
        let (start, total) = dqt_segment(&encoded);
        assert_eq!(total, 2 + 2 + 65);
        // 8-bit extended data still uses SOF0, and JCS_UNKNOWN numbers the
        // component from zero.
        let sof = start + total;
        assert_eq!(&encoded[sof..sof + 2], &[0xff, 0xc0]);
        assert_eq!(encoded[sof + 4 + 6], 0, "SOF component id");
        let sos = segment_offsets(&encoded, 0xda)[0];
        assert_eq!(encoded[sos + 4 + 1], 0, "SOS component id");
        // DC and AC tables are separate DHT segments, as libjpeg writes them.
        assert_eq!(segment_offsets(&encoded, 0xc4).len(), 2);
    }

    #[test]
    fn sequential_rgb_writes_jfif_two_dqts_and_ycbcr_ids() {
        let samples = (0..16 * 8 * 3).map(|value| (value % 256) as u16).collect();
        let frame = SequentialFrame::new(16, 8, 8, 3, samples).unwrap();
        let encoded = frame
            .encode_with_colorspace(90, true, false, 0, None, JpegColorSpace::Ycbcr)
            .unwrap();
        assert_eq!(
            &encoded[..6],
            &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10],
            "JFIF APP0 follows SOI"
        );
        // One DQT segment per referenced quantization table.
        let (first, first_total) = dqt_segment(&encoded);
        assert_eq!(first, 20);
        let second = first + first_total;
        assert_eq!(&encoded[second..second + 2], &[0xff, 0xdb]);
        let second_length = usize::from(u16::from_be_bytes([
            encoded[second + 2],
            encoded[second + 3],
        ]));
        assert_eq!(2 + second_length, 2 + 2 + 65);
        // SOF0 (8-bit data) with component IDs 1/2/3, 1x1 sampling, tables 0/1/1.
        let sof = second + 2 + second_length;
        assert_eq!(&encoded[sof..sof + 2], &[0xff, 0xc0]);
        let components = &encoded[sof + 4 + 6..sof + 4 + 15];
        assert_eq!(components, &[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
        // Separate DHTs in jcmarker.c order: DC0, AC0, DC1, AC1.
        let dhts: Vec<u8> = segment_offsets(&encoded, 0xc4)
            .into_iter()
            .map(|offset| encoded[offset + 4])
            .collect();
        assert_eq!(dhts, [0x00, 0x10, 0x01, 0x11]);
        let sos = segment_offsets(&encoded, 0xda)[0];
        assert_eq!(&encoded[sos + 4..sos + 10], &[3, 1, 0x00, 2, 0x11, 3]);
    }

    #[test]
    fn ac_runs_only_emit_zrl_before_a_nonzero_coefficient() {
        // Trailing zeros are one EOB, never a run of ZRL codes.
        let mut quant = [0i32; 64];
        quant[0] = 5;
        let mut symbols = Vec::new();
        for_each_ac(
            &quant,
            super::super::dct::ac_mask(&quant),
            |symbol, _, _| {
                symbols.push(symbol);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(symbols, [0x00]);

        // A full run of sixteen zeros before a coefficient is one 0xF0, then
        // the coefficient's symbol, then the EOB for the trailing zeros.
        let mut quant = [0i32; 64];
        quant[0] = 5;
        quant[ZIGZAG[17]] = 1;
        let mut symbols = Vec::new();
        for_each_ac(
            &quant,
            super::super::dct::ac_mask(&quant),
            |symbol, _, _| {
                symbols.push(symbol);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(symbols, [0xf0, 0x01, 0x00]);
    }

    #[test]
    fn twelve_bit_quality_ten_emits_sixteen_bit_quantization_tables() {
        let samples = (0..8 * 8).map(|v| ((v * 53) % 4096) as u16).collect();
        let frame = SequentialFrame::new(8, 8, 12, 1, samples).unwrap();
        let encoded = frame
            .encode_with_smoothing(10, true, false, 0, None)
            .unwrap();
        let (start, total) = dqt_segment(&encoded);
        assert_eq!(
            dqt_precisions(&encoded[start + 4..start + total]),
            [1],
            "a 12-bit table above 255 uses Pq=1, like libjpeg with force_baseline=FALSE"
        );
        let decoded = SequentialFrame::decode(&encoded).unwrap();
        let max = decoded
            .samples
            .iter()
            .zip(frame.samples.iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(max < 1024, "max={max}");
    }

    #[test]
    fn twelve_bit_default_quality_keeps_eight_bit_quantization_tables() {
        let samples = (0..8 * 8).map(|v| ((v * 53) % 4096) as u16).collect();
        let frame = SequentialFrame::new(8, 8, 12, 1, samples).unwrap();
        let encoded = frame
            .encode_with_smoothing(90, true, false, 0, None)
            .unwrap();
        let (start, total) = dqt_segment(&encoded);
        assert_eq!(dqt_precisions(&encoded[start + 4..start + total]), [0]);
        // A one-component frame references only table 0, so libjpeg emits one
        // DQT segment with one byte per entry.
        assert_eq!(total, 2 + 2 + 65);
    }

    #[test]
    fn decodes_sixteen_bit_quantization_tables() {
        let samples = (0..8 * 8).map(|v| ((v * 53) % 4096) as u16).collect();
        let frame = SequentialFrame::new(8, 8, 12, 1, samples).unwrap();
        let encoded = frame
            .encode_with_smoothing(90, true, false, 0, None)
            .unwrap();
        let (start, total) = dqt_segment(&encoded);
        let payload = &encoded[start + 4..start + total];
        // Same table values, widened to the Pq=1 (16-bit) representation that
        // libjpeg writes once an entry exceeds 255.
        let mut wide = Vec::new();
        let mut at = 0;
        while at < payload.len() {
            wide.push(0x10 | (payload[at] & 0x0f));
            for &value in &payload[at + 1..at + 65] {
                wide.extend(u16::from(value).to_be_bytes());
            }
            at += 65;
        }
        let mut stream = encoded[..start].to_vec();
        stream.extend_from_slice(&[0xff, 0xdb]);
        stream.extend_from_slice(&u16::try_from(wide.len() + 2).unwrap().to_be_bytes());
        stream.extend_from_slice(&wide);
        stream.extend_from_slice(&encoded[start + total..]);
        assert_eq!(
            SequentialFrame::decode(&stream).unwrap(),
            SequentialFrame::decode(&encoded).unwrap()
        );
    }

    #[test]
    fn rejects_missing_quantization_table_for_a_selector() {
        let frame = SequentialFrame::new(
            8,
            8,
            8,
            3,
            (0..8 * 8 * 3).map(|v| (v % 256) as u16).collect(),
        )
        .unwrap();
        let mut encoded = frame
            .encode_with_smoothing(90, false, false, 0, None)
            .unwrap();
        // libjpeg writes one DQT segment per referenced table, so the chroma
        // table is the second `ff db` segment.
        let first = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xdb])
            .unwrap();
        let first_total =
            2 + usize::from(u16::from_be_bytes([encoded[first + 2], encoded[first + 3]]));
        let second = first + first_total;
        assert_eq!(&encoded[second..second + 2], &[0xff, 0xdb]);
        let second_total = 2 + usize::from(u16::from_be_bytes([
            encoded[second + 2],
            encoded[second + 3],
        ]));
        encoded.drain(second..second + second_total);
        let error = SequentialFrame::decode(&encoded).unwrap_err();
        assert!(error.contains("quantization table 1"), "{error}");
    }

    #[test]
    fn validates_component_sampling_factors() {
        // T.81 allows any 1..=4 factors; 4:2:0 is 2x2 on the luma component.
        let mut payload = vec![8, 0, 8, 0, 8, 3, 1, 0x22, 0, 2, 0x11, 0, 3, 0x11, 0];
        assert_eq!(
            parse_sof(&payload, Marker::Sof0, true).unwrap().sampling,
            [(2, 2), (1, 1), (1, 1)]
        );
        // Mixed factors stay legal as long as they divide the frame maximum.
        payload = vec![8, 0, 8, 0, 8, 3, 1, 0x21, 0, 2, 0x22, 0, 3, 0x11, 0];
        assert_eq!(
            parse_sof(&payload, Marker::Sof0, true).unwrap().sampling,
            [(2, 1), (2, 2), (1, 1)]
        );
        // Zero and out-of-range factors are rejected.
        payload = vec![8, 0, 8, 0, 8, 3, 1, 0x01, 0, 2, 0x11, 0, 3, 0x11, 0];
        let error = parse_sof(&payload, Marker::Sof0, true).unwrap_err();
        assert!(error.contains("sampling factor"), "{error}");
        payload = vec![8, 0, 8, 0, 8, 3, 1, 0x51, 0, 2, 0x11, 0, 3, 0x11, 0];
        let error = parse_sof(&payload, Marker::Sof0, true).unwrap_err();
        assert!(error.contains("sampling factor 5x1"), "{error}");
        // A factor that does not divide the maximum cannot be upsampled.
        payload = vec![8, 0, 8, 0, 8, 3, 1, 0x31, 0, 2, 0x21, 0, 3, 0x11, 0];
        let error = parse_sof(&payload, Marker::Sof0, true).unwrap_err();
        assert!(error.contains("does not divide"), "{error}");
        // Two components remain unsupported.
        payload = vec![8, 0, 8, 0, 8, 2, 1, 0x11, 0, 2, 0x11, 0];
        assert!(parse_sof(&payload, Marker::Sof0, true).is_err());
    }

    #[test]
    fn parses_restart_interval_segments() {
        assert_eq!(parse_dri(&[0, 0]).unwrap(), None);
        assert_eq!(parse_dri(&[0, 3]).unwrap(), Some(3));
        assert!(parse_dri(&[0]).is_err());
        assert!(parse_dri(&[0, 1, 2]).is_err());
    }

    #[test]
    fn accepts_zero_based_component_identifiers() {
        let samples = (0..8 * 8 * 3).map(|v| (v % 256) as u16).collect();
        let frame = SequentialFrame::new(8, 8, 8, 3, samples).unwrap();
        let mut encoded = frame
            .encode_with_smoothing(90, false, false, 0, None)
            .unwrap();
        let sof = encoded
            .windows(2)
            .position(|window| window == [0xff, 0xc0])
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
        let decoded = SequentialFrame::decode(&encoded).unwrap();
        assert_eq!(decoded.width, frame.width);
        assert_eq!(decoded.height, frame.height);
    }

    #[test]
    fn decodes_non_interleaved_multi_scan_streams() {
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let single = SequentialFrame::decode(
            &frame
                .encode_with_smoothing(90, false, false, 0, None)
                .unwrap(),
        )
        .unwrap();
        let per_component = frame
            .encode_scans(90, false, false, 0, None, &[vec![0], vec![1], vec![2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&per_component).unwrap().samples,
            single.samples,
            "one scan per component"
        );
        let mixed = frame
            .encode_scans(90, false, false, 0, None, &[vec![0, 1], vec![2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&mixed).unwrap().samples,
            single.samples,
            "interleaved subset scan"
        );

        let samples = (0..16 * 8 * 3)
            .map(|v| ((v * 61) & 0x0fff) as u16)
            .collect();
        let frame = SequentialFrame::new(16, 8, 12, 3, samples).unwrap();
        let single = SequentialFrame::decode(
            &frame
                .encode_with_smoothing(90, true, false, 0, None)
                .unwrap(),
        )
        .unwrap();
        let per_component = frame
            .encode_scans(90, true, false, 0, None, &[vec![0], vec![1], vec![2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&per_component).unwrap().samples,
            single.samples,
            "12-bit scans"
        );
    }

    #[test]
    fn fancy_upsamples_422_chroma_with_libjpeg_triangle_filter() {
        let (width, height) = (17, 2);
        // The decoder replicates chroma across pixel pairs, so these are the
        // true half-resolution rows. Row 1 is chosen so that a swapped rounding
        // bias (+2 instead of +1 on even columns) would change the result.
        let rows = [
            [0u16, 40, 80, 120, 160, 200, 240, 20, 60],
            [0, 2, 6, 10, 14, 18, 22, 26, 30],
        ];
        let expected = [
            [
                0u16, 10, 30, 50, 70, 90, 110, 130, 150, 170, 190, 210, 230, 185, 75, 30, 50,
            ],
            [0, 1, 1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29],
        ];
        let mut samples = vec![0u16; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                samples[index] = 77;
                samples[index + 1] = rows[y][x / 2];
                samples[index + 2] = rows[y][x / 2];
            }
        }
        fancy_upsample(&mut samples, width, height, 8, 3, &[(2, 1), (1, 1), (1, 1)]);
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                assert_eq!(samples[index], 77, "luma at {x},{y}");
                assert_eq!(samples[index + 1], expected[y][x], "cb at {x},{y}");
                assert_eq!(samples[index + 2], expected[y][x], "cr at {x},{y}");
            }
        }

        // A single chroma value survives the filter unchanged.
        let mut flat = vec![100u16; width * height * 3];
        fancy_upsample(&mut flat, width, height, 8, 3, &[(2, 1), (1, 1), (1, 1)]);
        assert!(flat.iter().all(|&value| value == 100));
    }

    #[test]
    fn decodes_non_interleaved_422_scans() {
        // Column counts that are multiples of 16 keep the interleaved and the
        // non-interleaved luma block grids identical, so the decoded samples
        // must equal those of the single interleaved scan exactly.
        let samples = (0..32 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 9, 8, 3, samples).unwrap();
        let single = SequentialFrame::decode(
            &frame
                .encode_with_smoothing(90, false, true, 0, None)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(single.sampling, [(2, 1), (1, 1), (1, 1)]);
        let luma_then_chroma = frame
            .encode_scans(90, false, true, 0, None, &[vec![0], vec![1, 2]])
            .unwrap();
        let decoded = SequentialFrame::decode(&luma_then_chroma).unwrap();
        assert_eq!(decoded.sampling, [(2, 1), (1, 1), (1, 1)]);
        assert_eq!(
            decoded.samples, single.samples,
            "luma scan then chroma scan"
        );
        let two_then_one = frame
            .encode_scans(90, false, true, 0, None, &[vec![0, 1], vec![2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&two_then_one).unwrap().samples,
            single.samples,
            "luma+cb scan then cr scan"
        );

        // An odd column count exercises the non-interleaved luma grid
        // (ceil(width/8) blocks instead of the interleaved 2*ceil(width/16)).
        // The interleaved scan's trailing padding block encodes the replicated
        // edge column, so both layouts decode to the same visible samples; the
        // lossy difference against the source (max 114 here) is plain 4:2:2
        // subsampling error, not a scan-layout artefact.
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let single = SequentialFrame::decode(
            &frame
                .encode_with_smoothing(90, false, true, 0, None)
                .unwrap(),
        )
        .unwrap();
        let luma_then_chroma = frame
            .encode_scans(90, false, true, 0, None, &[vec![0], vec![1, 2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&luma_then_chroma).unwrap().samples,
            single.samples,
            "odd width luma scan then chroma scan"
        );
        let two_then_one = frame
            .encode_scans(90, false, true, 0, None, &[vec![0, 1], vec![2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&two_then_one).unwrap().samples,
            single.samples,
            "odd width luma+cb scan then cr scan"
        );
    }

    #[test]
    fn multi_scan_restart_intervals_preserve_reconstructed_samples() {
        let samples = (0..32 * 9 * 3).map(|v| ((v * 23) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 9, 8, 3, samples).unwrap();
        let plain = SequentialFrame::decode(
            &frame
                .encode_scans(90, false, true, 0, None, &[vec![0], vec![1, 2]])
                .unwrap(),
        )
        .unwrap();
        // The luma scan spends more than eight restart markers, so the chroma
        // scan only decodes when each scan restarts the RST index at zero.
        let restarted = frame
            .encode_scans(90, false, true, 0, Some(1), &[vec![0], vec![1, 2]])
            .unwrap();
        assert!(restarted.windows(2).any(|w| w == [0xff, 0xd0]));
        assert_eq!(
            SequentialFrame::decode(&restarted).unwrap().samples,
            plain.samples
        );
    }

    #[test]
    fn rejects_repeated_or_missing_components_across_scans() {
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let per_component = frame
            .encode_scans(90, false, false, 0, None, &[vec![0], vec![1], vec![2]])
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
        let error = SequentialFrame::decode(&repeated).unwrap_err();
        assert!(error.contains("more than one scan"), "{error}");
        let missing = frame
            .encode_scans(90, false, false, 0, None, &[vec![0], vec![1]])
            .unwrap();
        let error = SequentialFrame::decode(&missing).unwrap_err();
        assert!(error.contains("every component"), "{error}");
    }

    #[test]
    fn rejects_unknown_component_in_a_non_interleaved_scan() {
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let mut stream = frame
            .encode_scans(90, false, false, 0, None, &[vec![0], vec![1], vec![2]])
            .unwrap();
        let third = stream
            .windows(2)
            .enumerate()
            .filter(|(_, window)| *window == [0xff, 0xda])
            .map(|(index, _)| index)
            .nth(2)
            .unwrap();
        stream[third + 5] = 9;
        let error = SequentialFrame::decode(&stream).unwrap_err();
        assert!(error.contains("unknown component 9"), "{error}");
    }

    #[test]
    fn rejects_more_than_three_components_without_panicking() {
        let mut payload = vec![8, 0, 8, 0, 8, 4];
        for id in 1..=4 {
            payload.extend([id, 0x11, 0]);
        }
        assert!(parse_sof(&payload, Marker::Sof0, true).is_err());
    }

    #[test]
    fn round_trips_420_component_sampling() {
        let sampling = [(2, 2), (1, 1), (1, 1)];
        for (width, height) in [(32, 9), (17, 9)] {
            let samples: Vec<u16> = (0..width * height * 3)
                .map(|v| ((v * 19) % 256) as u16)
                .collect();
            let frame = SequentialFrame::new(width, height, 8, 3, samples).unwrap();
            let interleaved = frame
                .encode_scans_with(90, false, &sampling, 0, None, &[vec![0, 1, 2]])
                .unwrap();
            let decoded = SequentialFrame::decode(&interleaved).unwrap();
            assert_eq!(decoded.sampling, sampling);
            // The decoder replicates each chroma sample over a 2x2 pixel block.
            for y in 0..height {
                for x in 0..width {
                    let anchor = ((y / 2) * 2 * width + (x / 2) * 2) * 3;
                    let index = (y * width + x) * 3;
                    assert_eq!(decoded.samples[index + 1], decoded.samples[anchor + 1]);
                    assert_eq!(decoded.samples[index + 2], decoded.samples[anchor + 2]);
                }
            }
            // Every scan layout decodes to the same samples.
            for scans in [
                vec![vec![0u8], vec![1, 2]],
                vec![vec![0u8], vec![1], vec![2]],
                vec![vec![0u8, 1], vec![2]],
            ] {
                let split = frame
                    .encode_scans_with(90, false, &sampling, 0, None, &scans)
                    .unwrap();
                assert_eq!(
                    SequentialFrame::decode(&split).unwrap().samples,
                    decoded.samples,
                    "{width}x{height} scans {scans:?}"
                );
            }
        }

        // With aligned block grids the 4:2:0 luma decodes like 4:4:4 luma.
        let samples = (0..32 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 9, 8, 3, samples).unwrap();
        let plain = SequentialFrame::decode(
            &frame
                .encode_with_smoothing(90, false, false, 0, None)
                .unwrap(),
        )
        .unwrap();
        let sampled = SequentialFrame::decode(
            &frame
                .encode_scans_with(90, false, &sampling, 0, None, &[vec![0, 1, 2]])
                .unwrap(),
        )
        .unwrap();
        for (index, (a, b)) in plain.samples.iter().zip(sampled.samples.iter()).enumerate() {
            if index % 3 == 0 {
                assert_eq!(a, b, "luma sample {index}");
            }
        }
    }

    #[test]
    fn decodes_generic_component_sampling_factors() {
        // 4:1:1 keeps luma full size and repeats each chroma sample over four
        // pixels; it exercises the generic integral upsampling path.
        let sampling = [(4, 1), (1, 1), (1, 1)];
        let samples = (0..32 * 9 * 3).map(|v| ((v * 11) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 9, 8, 3, samples).unwrap();
        let interleaved = frame
            .encode_scans_with(90, false, &sampling, 0, None, &[vec![0, 1, 2]])
            .unwrap();
        let decoded = SequentialFrame::decode(&interleaved).unwrap();
        assert_eq!(decoded.sampling, sampling);
        for y in 0..9 {
            for x in 0..32 {
                let anchor = (y * 32 + (x / 4) * 4) * 3;
                let index = (y * 32 + x) * 3;
                assert_eq!(decoded.samples[index + 1], decoded.samples[anchor + 1]);
                assert_eq!(decoded.samples[index + 2], decoded.samples[anchor + 2]);
            }
        }
        let split = frame
            .encode_scans_with(90, false, &sampling, 0, None, &[vec![0], vec![1, 2]])
            .unwrap();
        assert_eq!(
            SequentialFrame::decode(&split).unwrap().samples,
            decoded.samples
        );
    }

    #[test]
    fn rejects_decoding_only_sampling_on_encode() {
        let samples = (0..32 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 9, 8, 3, samples).unwrap();
        let sampling = [(2, 2), (1, 1), (1, 1)];
        let encoded = frame
            .encode_scans_with(90, false, &sampling, 0, None, &[vec![0, 1, 2]])
            .unwrap();
        let decoded = SequentialFrame::decode(&encoded).unwrap();
        let error = decoded
            .encode_with_smoothing(90, false, false, 0, None)
            .unwrap_err();
        assert!(error.contains("decode-only"), "{error}");
        // The encoder's own sampling validation rejects fractional ratios too.
        let error = frame
            .encode_scans_with(
                90,
                false,
                &[(3, 1), (2, 1), (1, 1)],
                0,
                None,
                &[vec![0, 1, 2]],
            )
            .unwrap_err();
        assert!(error.contains("does not divide"), "{error}");
    }

    #[test]
    fn fancy_upsamples_420_chroma_with_libjpeg_triangle_filter() {
        let (width, height) = (8, 4);
        // Half-resolution chroma plane; the decoder spreads each sample over a
        // 2x2 pixel block before the filter runs.
        let plane = [[0u16, 40, 80, 120], [160, 200, 240, 20]];
        let expected = [
            [0u16, 10, 30, 50, 70, 90, 110, 120],
            [40, 50, 70, 90, 110, 114, 101, 95],
            [120, 130, 150, 170, 190, 161, 84, 45],
            [160, 170, 190, 210, 230, 185, 75, 20],
        ];
        let mut samples = vec![0u16; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                samples[index] = 77;
                samples[index + 1] = plane[y / 2][x / 2];
                samples[index + 2] = plane[y / 2][x / 2];
            }
        }
        fancy_upsample(&mut samples, width, height, 8, 3, &[(2, 2), (1, 1), (1, 1)]);
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                assert_eq!(samples[index], 77, "luma at {x},{y}");
                assert_eq!(samples[index + 1], expected[y][x], "cb at {x},{y}");
                assert_eq!(samples[index + 2], expected[y][x], "cr at {x},{y}");
            }
        }
    }

    #[test]
    fn fancy_upsamples_440_chroma_with_libjpeg_triangle_filter() {
        let (width, height) = (6, 4);
        let plane = [[10u16, 20, 30, 40, 50, 60], [110, 120, 130, 140, 150, 160]];
        let expected = [
            [10u16, 20, 30, 40, 50, 60],
            [35, 45, 55, 65, 75, 85],
            [85, 95, 105, 115, 125, 135],
            [110, 120, 130, 140, 150, 160],
        ];
        let mut samples = vec![0u16; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                samples[index] = 77;
                samples[index + 1] = plane[y / 2][x];
                samples[index + 2] = plane[y / 2][x];
            }
        }
        // Luma is 1x2 so the frame maximum is 1x2; chroma is 1x1 and therefore
        // expands vertically only.
        fancy_upsample(&mut samples, width, height, 8, 3, &[(1, 2), (1, 1), (1, 1)]);
        for y in 0..height {
            for x in 0..width {
                let index = (y * width + x) * 3;
                assert_eq!(samples[index], 77, "luma at {x},{y}");
                assert_eq!(samples[index + 1], expected[y][x], "cb at {x},{y}");
                assert_eq!(samples[index + 2], expected[y][x], "cr at {x},{y}");
            }
        }
    }
    #[test]
    fn fullsize_smoothing_matches_libjpeg_kernel() {
        // libjpeg `fullsize_smooth_downsample` (jcsample.c:396): the sample keeps
        // weight 1-8*SF and each of its eight neighbours SF, SF = factor/1024.
        let impulse: Vec<u16> = vec![0, 0, 0, 0, 100, 0, 0, 0, 0];
        let frame = SequentialFrame::new(3, 3, 8, 1, impulse).unwrap();
        let expected = [[10u32, 10, 10], [10, 22, 10], [10, 10, 10]];
        for v in 0..3 {
            for u in 0..3 {
                assert_eq!(
                    frame.smooth_sample(pooling(1, 1, 0, 100), u, v),
                    expected[v][u],
                    "impulse at {u},{v}"
                );
            }
        }
        // A one-column frame clamps both horizontal neighbours.
        let frame = SequentialFrame::new(1, 3, 8, 1, vec![10, 20, 30]).unwrap();
        let column: Vec<u32> = (0..3)
            .map(|v| frame.smooth_sample(pooling(1, 1, 0, 100), 0, v))
            .collect();
        assert_eq!(column, [13, 20, 27]);
        // factor 25 shrinks the neighbour weight and leaves the centre exact.
        let gradient: Vec<u16> = vec![10, 20, 30, 40, 50, 60, 70, 80, 90];
        let frame = SequentialFrame::new(3, 3, 8, 1, gradient).unwrap();
        let expected = [[13u32, 22, 31], [41, 50, 59], [69, 78, 87]];
        for v in 0..3 {
            for u in 0..3 {
                assert_eq!(
                    frame.smooth_sample(pooling(1, 1, 0, 25), u, v),
                    expected[v][u],
                    "gradient at {u},{v}"
                );
            }
        }
    }

    #[test]
    fn h2v2_smoothing_matches_libjpeg_kernel() {
        // libjpeg `h2v2_smooth_downsample` (jcsample.c:307): the four pooled
        // samples share (1-5*SF)/4, edge neighbours SF/2, corner neighbours SF/4.
        let mut samples = vec![0u16; 4 * 4 * 3];
        for y in 0..4 {
            let index = (y * 4 + 2) * 3 + 1;
            samples[index] = if y == 2 { 100 } else { 0 };
            samples[index + 1] = samples[index];
        }
        let frame = SequentialFrame::new(4, 4, 8, 3, samples).unwrap();
        // A 2x2 plane covers a corner, both edges and the interior.
        let expected = [[2u32, 5], [5, 13]];
        for v in 0..2 {
            for u in 0..2 {
                assert_eq!(
                    frame.smooth_sample(pooling(2, 2, 1, 100), u, v),
                    expected[v][u],
                    "chroma at {u},{v}"
                );
            }
        }
    }

    #[test]
    fn smoothing_keeps_unsmoothed_sampling_ratios() {
        // libjpeg only smooths fullsize and h2v2 components; 2:1 horizontal and
        // other integral ratios keep the plain downsample (`smoothok` is cleared
        // and JTRC_SMOOTH_NOTIMPL is traced).
        let samples = (0..32 * 8 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(32, 8, 8, 3, samples).unwrap();
        for v in 0..4 {
            for u in 0..16 {
                assert_eq!(
                    frame.smooth_sample(pooling(2, 1, 1, 100), u, v),
                    frame.cell_sample(pooling(2, 1, 1, 0), u, v)
                );
                assert_eq!(
                    frame.smooth_sample(pooling(4, 1, 1, 100), u, v),
                    frame.cell_sample(pooling(4, 1, 1, 0), u, v)
                );
            }
        }
    }

    #[test]
    fn smoothing_leaves_flat_samples_unchanged() {
        for components in [1u8, 3] {
            let samples = vec![77u16; 17 * 9 * usize::from(components)];
            let frame = SequentialFrame::new(17, 9, 8, components, samples.clone()).unwrap();
            let stream = frame
                .encode_with_smoothing(100, false, components == 3, 100, None)
                .unwrap();
            assert_eq!(SequentialFrame::decode(&stream).unwrap().samples, samples);
        }
    }

    #[test]
    fn smoothing_changes_the_codestream_and_rejects_out_of_range() {
        let samples = (0..17 * 9 * 3).map(|v| ((v * 19) % 256) as u16).collect();
        let frame = SequentialFrame::new(17, 9, 8, 3, samples).unwrap();
        let plain = frame
            .encode_with_smoothing(90, false, true, 0, None)
            .unwrap();
        let smoothed = frame
            .encode_with_smoothing(90, false, true, 100, None)
            .unwrap();
        assert_ne!(plain, smoothed);
        assert_eq!(
            SequentialFrame::decode(&smoothed).unwrap().samples.len(),
            17 * 9 * 3
        );
        let error = frame
            .encode_with_smoothing(90, false, true, 101, None)
            .unwrap_err();
        assert!(error.contains("0..=100"), "{error}");
    }

    #[test]
    fn baseline_rejects_twelve_bit_precision_and_sixteen_bit_tables() {
        // SOF0 with 12-bit precision is not the baseline process.
        let payload = vec![12u8, 0, 8, 0, 8, 1, 1, 0x11, 0];
        let error = parse_sof(&payload, Marker::Sof0, true).unwrap_err();
        assert!(error.contains("8-bit"), "{error}");
        // A Pq=1 (16-bit) quantization table is not baseline.
        let mut dqt = vec![0x10u8];
        dqt.extend([1u8; 128]);
        let mut q = [[0u16; 64]; 4];
        let error = parse_dqt(&dqt, &mut q, true).unwrap_err();
        assert!(error.contains("Pq=0"), "{error}");
    }

    #[test]
    fn accepts_at_most_one_trailing_pad_byte() {
        let frame = SequentialFrame::new(8, 8, 8, 1, (0..64).map(|v| v as u16).collect()).unwrap();
        let encoded = frame
            .encode_with_smoothing(90, false, false, 0, None)
            .unwrap();
        assert!(encoded.ends_with(&[0xffu8, 0xd9]), "stream must end in EOI");

        // One 0x00 is the DICOM even-length pad and is accepted; adding it must
        // not change the reconstructed samples (baseline is lossy, so compare
        // against the unpadded decode, not the source).
        let mut padded = encoded.clone();
        padded.push(0x00);
        assert_eq!(
            SequentialFrame::decode(&padded).unwrap().samples,
            SequentialFrame::decode(&encoded).unwrap().samples
        );

        // Two trailing bytes (even zeros) is a spliced/over-padded stream.
        let mut two = encoded.clone();
        two.extend([0x00, 0x00]);
        let error = SequentialFrame::decode(&two).unwrap_err();
        assert!(error.contains("trailing"), "{error}");

        // A single non-zero byte after EOI is garbage.
        let mut garbage = encoded.clone();
        garbage.push(0x01);
        assert!(SequentialFrame::decode(&garbage).is_err());

        // Zero then non-zero is also rejected.
        let mut mixed = encoded.clone();
        mixed.extend([0x00, 0x01]);
        assert!(SequentialFrame::decode(&mixed).is_err());
    }
}
