//! Reconstruct HT detail bands directly into their wavelet rows.
#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
use super::super::cleanup::BlockOutput;
use super::super::packet::DecodedBlock;
use super::*;

pub(super) trait BandSample: crate::scratch::Word {
    type Scale: Copy;
    fn scale(encoded: u16, guard: u8, orientation: u8) -> Self::Scale;
    fn scalar(bits: i32, scale: Self::Scale) -> Self;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    fn output(dst: &mut [Self], scale: Self::Scale) -> BlockOutput<'_>;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn synthesize(wavelet: &wavelet::HtWaveletLayout, stripe: &mut [Self]) -> Result<(), String>;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe fn append(
        layout: &crate::frame::Layout,
        precision: u8,
        pixels: &[Self],
        out: &mut Vec<u8>,
    ) -> Result<(), String>;
}

impl BandSample for i32 {
    type Scale = u32;
    fn scale(encoded: u16, guard: u8, _: u8) -> u32 {
        (31 - bit_plane_depth(encoded, guard).max(1)).clamp(0, 30) as u32
    }
    fn scalar(bits: i32, shift: u32) -> Self {
        let value = (bits & i32::MAX) >> shift;
        if bits < 0 {
            -value
        } else {
            value
        }
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    fn output(dst: &mut [Self], shift: u32) -> BlockOutput<'_> {
        BlockOutput::Shifted(dst, shift)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn synthesize(wavelet: &wavelet::HtWaveletLayout, stripe: &mut [Self]) -> Result<(), String> {
        wavelet.inverse_53(stripe, false)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe fn append(
        layout: &crate::frame::Layout,
        precision: u8,
        pixels: &[Self],
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        unsafe { crate::frame::append_mono_integer(layout, precision, pixels, out) }
    }
}

impl BandSample for f32 {
    type Scale = f32;
    fn scale(encoded: u16, guard: u8, orientation: u8) -> f32 {
        decode_delta(encoded, orientation, kmax(encoded, guard).max(1))
    }
    fn scalar(bits: i32, delta: f32) -> Self {
        let value = (bits & i32::MAX) as f32 * delta;
        if bits < 0 {
            -value
        } else {
            value
        }
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    fn output(dst: &mut [Self], delta: f32) -> BlockOutput<'_> {
        BlockOutput::Dequantized(dst, delta)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn synthesize(wavelet: &wavelet::HtWaveletLayout, stripe: &mut [Self]) -> Result<(), String> {
        wavelet.inverse_97(stripe)
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    unsafe fn append(
        layout: &crate::frame::Layout,
        precision: u8,
        pixels: &[Self],
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        unsafe { crate::frame::append_mono_float(layout, pixels, precision, out) };
        Ok(())
    }
}

pub(super) struct Block<'a, S> {
    item: DecodedBlock<'a>,
    width: usize,
    height: usize,
    scale: S,
}

impl<'a, S: Copy> Block<'a, S> {
    pub(super) fn new(block: &CodeBlock, item: DecodedBlock<'a>, scale: S) -> Self {
        Self {
            item,
            width: block.width as usize,
            height: block.height as usize,
            scale,
        }
    }
    pub(super) fn decode<T: BandSample<Scale = S>>(
        &self,
        dst: &mut [T],
        stride: usize,
        cleanup: &mut CleanupDecoder,
    ) -> Result<(), String> {
        let missing = u32::from(self.item.zero_bitplanes);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        if cleanup.decode_into(
            self.item.data,
            self.width,
            self.height,
            missing,
            T::output(dst, self.scale),
            stride,
        )? {
            return Ok(());
        }
        let samples = cleanup.decode(self.item.data, self.width, self.height, missing)?;
        for (row, values) in dst.chunks_mut(stride).zip(samples.chunks_exact(self.width)) {
            for (out, &bits) in row.iter_mut().zip(values) {
                *out = T::scalar(bits, self.scale);
            }
        }
        Ok(())
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) struct Stripes<'a, T: BandSample> {
    blocks: std::vec::IntoIter<Vec<(usize, Block<'a, T::Scale>)>>,
    low: Vec<T>,
    border: Vec<T>,
    stripe: Vec<T>,
    rows: usize,
}
/// The low-pass plane and the stripe go back to the per-thread pool.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
impl<T: BandSample> Drop for Stripes<'_, T> {
    fn drop(&mut self) {
        crate::scratch::recycle(std::mem::take(&mut self.low));
        crate::scratch::recycle(std::mem::take(&mut self.stripe));
    }
}
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
impl<'a, T: BandSample> Stripes<'a, T> {
    pub(super) fn new(
        component: &Component,
        decoded: Vec<DecodedBlock<'a>>,
        quant: &Quantization,
        low: Vec<T>,
        block_height: usize,
        layout: &crate::frame::Layout,
    ) -> Self {
        let (width, height) = (layout.width, layout.height);
        let rows = (2 * block_height).max(8);
        let mut slots: Vec<Vec<_>> = (0..height.div_ceil(rows)).map(|_| Vec::new()).collect();
        let mut decoded = decoded.into_iter().peekable();
        for band in component.bands(component.levels, 0) {
            let index = subband_index(component.levels, band.orientation) as usize;
            let step = quant.step(index).unwrap_or(QStep {
                exponent: 0,
                mantissa: 0,
            });
            let scale = T::scale(
                (u16::from(step.exponent) << 11) | (step.mantissa & 0x07ff),
                quant.guard_bits,
                band.orientation,
            );
            let high = band.orientation >= 2;
            for block in &band.code_blocks {
                if let Some(item) = decoded.next_if(|item| item.index == block.index) {
                    let y = if high {
                        block.y0 as usize - height.div_ceil(2)
                    } else {
                        block.y0 as usize
                    };
                    let line = 2 * y + usize::from(high);
                    slots[line / rows].push((
                        (line % rows) * width + block.x0 as usize,
                        Block::new(block, item, scale),
                    ));
                }
            }
        }

        Self {
            blocks: slots.into_iter(),
            low,
            border: vec![T::default(); 8 * width],
            stripe: crate::scratch::with_capacity((rows + 8) * width),
            rows,
        }
    }
    fn next(
        &mut self,
        index: usize,
        layout: &crate::frame::Layout,
        cleanup: &mut CleanupDecoder,
    ) -> Result<&[T], String> {
        let rows = self.rows;
        let (width, height) = (layout.width, layout.height);
        let low_width = width.div_ceil(2);
        // Four rows on either side cover all four irreversible lifting steps.
        let halo = 4;
        let blocks = self.blocks.next().ok_or("missing HTJ2K stripe")?;
        let start = index * rows;
        let end = (start + rows).min(height);
        let prefix = if index == 0 { 0 } else { 2 * halo };
        self.stripe.clear();
        self.stripe
            .extend_from_slice(&self.border[..prefix * width]);
        self.stripe
            .resize((prefix + end - start) * width, T::default());
        let fresh = &mut self.stripe[prefix * width..];
        for y in (start..end).step_by(2) {
            fresh[(y - start) * width..][..low_width]
                .copy_from_slice(&self.low[y / 2 * low_width..][..low_width]);
        }
        for (offset, block) in blocks {
            block.decode(&mut fresh[offset..], 2 * width, cleanup)?;
        }
        if end < height {
            self.border
                .copy_from_slice(&fresh[fresh.len() - 2 * halo * width..]);
        }

        let count = prefix + end - start;
        T::synthesize(
            &wavelet::HtWaveletLayout::new(width, count, 1),
            &mut self.stripe,
        )?;
        let first = prefix / 2;
        let last = if end == height { count } else { count - halo };
        Ok(&self.stripe[first * width..last * width])
    }
    pub(super) fn write_mono(
        mut self,
        layout: &crate::frame::Layout,
        precision: u8,
        cleanup: &mut CleanupDecoder,
        parts: &mut Vec<Vec<u8>>,
    ) -> Result<(), String> {
        for index in 0..self.blocks.len() {
            let stripe = self.next(index, layout, cleanup)?;
            let mut bytes =
                Vec::with_capacity(stripe.len() * usize::from(layout.bits_allocated / 8));
            unsafe { T::append(layout, precision, stripe, &mut bytes)? };
            parts.push(bytes);
        }
        Ok(())
    }
}
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
pub(super) fn write_rgb(
    mut channels: [Stripes<'_, i32>; 3],
    layout: &crate::frame::Layout,
    cleanup: &mut CleanupDecoder,
    mct: bool,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    out.reserve(layout.frame_len);
    let [y, cb, cr] = &mut channels;
    for index in 0..y.blocks.len() {
        let rows = [
            y.next(index, layout, cleanup)?,
            cb.next(index, layout, cleanup)?,
            cr.next(index, layout, cleanup)?,
        ];
        let pixels = rows[0].len();
        // Geometry, AVX2 and the RGB8 destination were validated by the caller.
        unsafe {
            if mct {
                crate::frame::ht_rgb8::pack_integer::<true>(rows, pixels, out)
            } else {
                crate::frame::ht_rgb8::pack_integer::<false>(rows, pixels, out)
            }
        }
    }
    Ok(())
}
