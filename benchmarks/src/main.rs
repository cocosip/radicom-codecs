mod compare;
mod corpus;

use std::collections::BTreeMap;
use std::env;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;

use corpus::Result;
use radicom::io::file::DicomFile;
use radicom::model::dataset::Dataset;
use radicom::model::transfer_syntax::syntaxes;
use radicom::pixel::codec::CodecRegistry;
use radicom::pixel::{PixelData, PixelDataRef};
use radicom_codecs_tool::{params_for, select_formats, unsupported_reason, TargetFormat};

/// Encoder parameters for the byte-level comparison.
///
/// The C/C++ reference bridge hard-codes OpenJPH's default quantization step
/// (`quantizationStep_ = -1.0f` in `HTJpeg2000EncodeStream`), which Rust spells
/// `quality = 0`. The codec's own default is a mid-range quality so `.203`
/// really compresses; pin `quality = 0` here so both sides still emit identical
/// codestreams.
fn comparison_params(target: &TargetFormat) -> Option<radicom::pixel::codec::CodecParams> {
    use radicom::pixel::codec::{CodecParams, HtJ2kParams};

    match params_for(target) {
        Some(params) => Some(params),
        None if target.suffix == "htj2k_lossy" => {
            let codec = radicom_codecs::codec_registry()
                .get_codec(&target.syntax)
                .ok()?;
            let CodecParams::HtJpeg2000(params) = codec.default_params() else {
                return None;
            };
            Some(CodecParams::HtJpeg2000(HtJ2kParams {
                quality: 0,
                ..params
            }))
        }
        None => None,
    }
}

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    radicom_codecs::install();
    match args.as_slice() {
        [command, selection, output, roots @ ..] if command == "extract" => {
            let mut paths = BTreeMap::new();
            for root in roots {
                let (name, path) = root.split_once('=').ok_or("expected corpus-name=path")?;
                if paths.insert(name.to_owned(), PathBuf::from(path)).is_some() {
                    return Err(format!("duplicate root {name}").into());
                }
            }
            corpus::extract(Path::new(selection), Path::new(output), &paths)
        }
        [command, dir, runs, options @ ..] if command == "run" && options.len() <= 2 => {
            if cfg!(debug_assertions) {
                return Err("use --release for timing".into());
            }
            let format = options
                .first()
                .map(String::as_str)
                .filter(|arg| *arg != "all");
            benchmark(
                Path::new(dir),
                runs.parse()?,
                format,
                options.get(1).map(String::as_str),
            )
        }
        [command, dir] if command == "verify" => {
            let cases = corpus::load(Path::new(dir))?;
            if cases.is_empty() {
                return Err("no DICOM fixtures".into());
            }
            println!("verified {} fixtures", cases.len());
            Ok(())
        }
        [command, input, index, output] if command == "frame" => {
            corpus::frame_metadata(Path::new(input), index.parse()?, Path::new(output))
        }
        [command, input] if command == "syntax" => {
            println!(
                "{}",
                DicomFile::open(input)?.dataset.transfer_syntax().uid()
            );
            Ok(())
        }
        [command, template, syntax, stream, output] if command == "pack-stream" => {
            corpus::pack_stream(
                Path::new(template),
                syntax,
                Path::new(stream),
                Path::new(output),
            )
        }
        [command, input, index, format, direction, runs, output] if command == "frame-run" => {
            frame_run(
                Path::new(input),
                index.parse()?,
                format,
                direction,
                runs.parse()?,
                Path::new(output),
            )
        }
        [command, dir, native, runs, filters @ ..]
            if command == "compare" && filters.len() <= 2 =>
        {
            if cfg!(debug_assertions) {
                return Err("use --release for timing".into());
            }
            let format = filters
                .first()
                .map(String::as_str)
                .filter(|value| *value != "all");
            compare::run(
                Path::new(dir),
                Path::new(native),
                runs.parse()?,
                format,
                filters.get(1).map(String::as_str),
            )
        }
        _ => Err(concat!(
            "usage:\n",
            "  extract SELECTION OUTPUT ROOT=PATH...\n",
            "  verify FIXTURES\n",
            "  run FIXTURES RUNS [FORMAT|all] [CASE]\n",
            "  frame INPUT_DCM INDEX OUTPUT\n",
            "  syntax INPUT_DCM\n",
            "  frame-run INPUT_DCM INDEX FORMAT encode|decode RUNS OUTPUT\n",
            "  compare FIXTURES NATIVE_EXE RUNS [FORMAT|all] [CASE]\n",
            "  pack-stream TEMPLATE_DCM TARGET_UID INPUT_STREAM OUTPUT_DCM"
        )
        .into()),
    }
}

fn frame_run(
    input: &Path,
    index: u32,
    format: &str,
    direction: &str,
    runs: usize,
    output: &Path,
) -> Result<()> {
    if cfg!(debug_assertions) || runs == 0 {
        return Err("use a Release build and at least one run".into());
    }
    let encode = match direction {
        "encode" => true,
        "decode" => false,
        _ => return Err("expected encode or decode".into()),
    };
    let target = select_formats(Some(format))?.remove(0);
    let source = corpus::single_frame(&DicomFile::open(input)?.dataset, index)?;
    let (elapsed, result) = measure_frame(&source, &target, encode, runs)?;
    std::fs::write(output, pixels(&result)?)?;
    println!("{elapsed:.6}");
    Ok(())
}

fn measure_frame(
    source: &Dataset,
    target: &TargetFormat,
    encode: bool,
    runs: usize,
) -> Result<(f64, Dataset)> {
    if (!encode && source.transfer_syntax().uid() != target.syntax.uid())
        || (encode && source.transfer_syntax().is_encapsulated())
    {
        return Err("source transfer syntax does not match the requested operation".into());
    }
    let src = PixelDataRef::from_dataset(source)?;
    let codec = radicom_codecs::codec_registry().get_codec(&target.syntax)?;
    let params = comparison_params(target).unwrap_or_else(|| codec.default_params());
    let mut template = source.clone();
    template.remove(&radicom::model::tag::Tag::PIXEL_DATA);
    template.remove(&radicom::model::tag::Tag::NUMBER_OF_FRAMES);
    template.set_transfer_syntax(if encode {
        target.syntax.clone()
    } else {
        syntaxes::EXPLICIT_VR_LITTLE_ENDIAN.clone()
    });
    let operation = || {
        let mut output = template.clone();
        let mut dst = PixelData::create_new(&mut output)?;
        if encode {
            codec.encode(&src, &mut dst, &params)?;
        } else {
            codec.decode(&src, &mut dst, &params)?;
        }
        Ok::<_, radicom::error::Error>(output)
    };
    let result = operation()?;
    let elapsed = time(runs, operation)?;
    Ok((elapsed, result))
}

fn benchmark(dir: &Path, runs: usize, format: Option<&str>, selected: Option<&str>) -> Result<()> {
    if runs == 0 {
        return Err("runs must be at least 1".into());
    }
    let targets = select_formats(format)?;
    let cases = corpus::load(dir)?;
    let mut measurements = 0;
    println!("case\tsyntax\toperation\tmedian_ms\tinput_bytes\toutput_bytes");
    for (id, source) in cases
        .iter()
        .filter(|(id, _)| selected.is_none_or(|selected| id == selected))
    {
        if source.transfer_syntax().is_encapsulated() {
            if targets
                .iter()
                .any(|target| target.syntax.uid() == source.transfer_syntax().uid())
            {
                report_decode(id, source, pixel_size(source)?, runs)
                    .map_err(|error| format!("{id}: {error}"))?;
                measurements += 1;
            }
        } else {
            let pixels = PixelDataRef::from_dataset(source)?;
            for target in &targets {
                let pi = pixels
                    .photometric_interpretation()
                    .and_then(|pi| pi.as_str());
                if pi == Some("PALETTE COLOR")
                    && matches!(target.suffix, "j2k_lossy" | "htj2k_lossy")
                {
                    eprintln!(
                        "skip {id} {}: indexed color requires lossless wavelet coding",
                        target.suffix
                    );
                    continue;
                }
                if let Some(reason) = unsupported_reason(target, &pixels) {
                    eprintln!("skip {id} {}: {reason}", target.suffix);
                    continue;
                }
                encode(id, source, target, runs)
                    .map_err(|error| format!("{id} {}: {error}", target.suffix))?;
                measurements += 1;
            }
        }
    }
    if measurements == 0 {
        return Err("no matching benchmark cases".into());
    }
    Ok(())
}

fn encode(id: &str, source: &Dataset, target: &TargetFormat, runs: usize) -> Result<()> {
    let params = comparison_params(target);
    let convert = || source.clone_with_syntax(target.syntax.clone(), params.clone());
    let encoded = convert()?;
    let expected = decode(&encoded)?;
    let original = pixels(source)?;
    let restored = pixels(&expected)?;
    if !target.syntax.is_lossy() && original != restored {
        // A lossless codec may normalize a subsampled native layout instead of
        // preserving it: JPEG 2000 converts packed YBR_FULL_422 to
        // full-resolution RGB, so the round trip is exact in RGB space while the
        // native frame grows. Only that documented widening is accepted; any
        // other difference, including a dropped component, still fails.
        let normalized = normalized_rgb_frame_len(source)?;
        let label = PixelDataRef::from_dataset(&expected)?
            .photometric_interpretation()
            .and_then(|pi| pi.as_str());
        if normalized != Some(restored.len()) || label != Some("RGB") {
            return Err("lossless round trip changed the pixels".into());
        }
        // Framing alone cannot prove the widening was lossless, so re-encode the
        // normalized frame. A codestream is a deterministic function of the
        // samples, so encoding the decoded RGB frame reproduces the first
        // codestream exactly only when those samples equal the planes the
        // encoder derived from the packed YBR source.
        //
        // ponytail: this proves the decode side and the frame the encoder
        // actually coded, not that the encoder's YBR-to-RGB step is itself
        // lossless -- a codec that quantized on encode would decode to its own
        // quantized output and still re-encode identically. Encoder-side loss on
        // a lossless syntax is caught by the byte-equality path that every
        // non-normalizing fixture uses, and by the `ref-*` interop fixtures.
        let reencoded = expected.clone_with_syntax(target.syntax.clone(), params.clone())?;
        if pixels(&reencoded)? != pixels(&encoded)? {
            return Err("lossless normalization did not re-encode identically".into());
        }
        eprintln!(
            "{id} {}: lossless normalization widened the native frame from {} to {} bytes",
            target.suffix,
            original.len(),
            restored.len()
        );
    }
    let elapsed = time(runs, convert)?;
    println!(
        "{id}\t{}\tencode\t{elapsed:.6}\t{}\t{}",
        target.syntax.uid(),
        original.len(),
        pixel_size(&encoded)?
    );
    report_decode(id, &encoded, pixel_size(&encoded)?, runs)
}

fn report_decode(id: &str, source: &Dataset, input_bytes: usize, runs: usize) -> Result<()> {
    let output = pixels(&decode(source)?)?;
    let elapsed = time(runs, || decode(source))?;
    println!(
        "{id}\t{}\tdecode\t{elapsed:.6}\t{input_bytes}\t{}",
        source.transfer_syntax().uid(),
        output.len()
    );
    Ok(())
}

fn decode(source: &Dataset) -> std::result::Result<Dataset, radicom::error::Error> {
    source.clone_with_syntax(syntaxes::EXPLICIT_VR_LITTLE_ENDIAN.clone(), None)
}

fn time<T, E>(
    runs: usize,
    mut operation: impl FnMut() -> std::result::Result<T, E>,
) -> std::result::Result<f64, E> {
    let mut times = Vec::with_capacity(runs);
    for _ in 0..runs {
        let start = Instant::now();
        let result = operation()?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        black_box(result);
    }
    times.sort_by(f64::total_cmp);
    Ok((times[(runs - 1) / 2] + times[runs / 2]) / 2.0)
}

fn pixels(dataset: &Dataset) -> Result<Vec<u8>> {
    let view = PixelDataRef::from_dataset(dataset)?;
    let mut output = Vec::new();
    for index in 0..view.number_of_frames() {
        output.extend_from_slice(&view.get_frame(index)?.data()?);
    }
    Ok(output)
}

/// Native length of the full-resolution three-sample layout: what a lossless
/// codec must produce when it normalizes a packed YBR source to RGB.
///
/// Only `YBR_FULL` and `YBR_FULL_422` qualify, matching the set the JPEG 2000
/// adapter converts (`frame::converted_from_ybr`). `None` keeps every other
/// source on the strict byte-equality path.
/// The caller pairs this framing check with `encode`'s re-encode comparison, so a
/// wrong-length or non-RGB widening still fails.
fn normalized_rgb_frame_len(source: &Dataset) -> Result<Option<usize>> {
    let view = PixelDataRef::from_dataset(source)?;
    if !matches!(
        view.photometric_interpretation(),
        Some(
            radicom::pixel::photometric::PhotometricInterpretation::YbrFull
                | radicom::pixel::photometric::PhotometricInterpretation::YbrFull422
        )
    ) || view.samples_per_pixel() != 3
    {
        return Ok(None);
    }
    let frames = usize::try_from(view.number_of_frames())?;
    Ok(Some(
        usize::try_from(view.width())?
            * usize::try_from(view.height())?
            * 3
            * usize::from(view.bits_allocated()? / 8)
            * frames,
    ))
}

fn pixel_size(dataset: &Dataset) -> Result<usize> {
    let view = PixelDataRef::from_dataset(dataset)?;
    let mut len = 0;
    for index in 0..view.number_of_frames() {
        len += usize::try_from(view.get_frame(index)?.size())?;
    }
    Ok(len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use radicom::model::tag::Tag;
    use radicom::model::vr::Vr;

    fn frame(bits: u16, samples: u16, photometric: &str, columns: u16) -> Dataset {
        let mut dataset = Dataset::new();
        dataset.set_transfer_syntax(syntaxes::EXPLICIT_VR_LITTLE_ENDIAN.clone());
        dataset.insert_value(Tag::ROWS, 2u16);
        dataset.insert_value(Tag::COLUMNS, columns);
        dataset.insert_value(Tag::BITS_ALLOCATED, bits);
        dataset.insert_value(Tag::BITS_STORED, bits);
        dataset.insert_value(Tag::HIGH_BIT, bits - 1);
        dataset.insert_value(Tag::SAMPLES_PER_PIXEL, samples);
        dataset.insert_value(Tag::PIXEL_REPRESENTATION, 0u16);
        dataset.insert_value(Tag::PLANAR_CONFIGURATION, 0u16);
        dataset.insert_str(Tag::PHOTOMETRIC_INTERPRETATION, Vr::Cs, photometric);
        let len = usize::from(columns) * 2 * usize::from(samples) * usize::from(bits / 8);
        let mut pixel = PixelData::create_new(&mut dataset).expect("pixel data");
        pixel.add_frame(vec![0u8; len]).expect("frame");
        dataset
    }

    #[test]
    fn only_ybr_sources_expect_a_widened_rgb_frame() {
        // 4x2 packed 4:2:2 is 16 bytes and normalizes to 4x2x3 = 24 RGB bytes.
        assert_eq!(
            normalized_rgb_frame_len(&frame(8, 3, "YBR_FULL_422", 4)).unwrap(),
            Some(24)
        );
        assert_eq!(
            normalized_rgb_frame_len(&frame(8, 3, "YBR_FULL", 4)).unwrap(),
            Some(24)
        );
        // Already full resolution: the round trip must stay byte exact.
        assert_eq!(
            normalized_rgb_frame_len(&frame(8, 3, "RGB", 4)).unwrap(),
            None
        );
        assert_eq!(
            normalized_rgb_frame_len(&frame(8, 1, "MONOCHROME2", 4)).unwrap(),
            None
        );
    }

    /// The re-encode identity is the only thing proving the widening preserved
    /// the samples, so prove it is not vacuous: a single changed RGB sample must
    /// produce a different codestream.
    #[test]
    fn reencoding_a_changed_rgb_frame_differs() {
        radicom_codecs::install();
        let source = DicomFile::open("fixtures/ybr422.dcm").expect("fixture").dataset;
        let target = select_formats(Some("j2k_lossless"))
            .expect("format")
            .remove(0);
        let encoded = source
            .clone_with_syntax(target.syntax.clone(), comparison_params(&target))
            .expect("encode");
        let mut decoded = decode(&encoded).expect("decode");
        let mut raw = pixels(&decoded).expect("pixels");
        assert_eq!(raw.len(), 196608);
        // Flip one least-significant bit of the first decoded RGB sample.
        raw[0] ^= 1;
        decoded.remove(&radicom::model::tag::Tag::PIXEL_DATA);
        decoded.remove(&radicom::model::tag::Tag::NUMBER_OF_FRAMES);
        PixelData::create_new(&mut decoded)
            .expect("pixel data")
            .add_frame(&raw)
            .expect("frame");
        let reencoded = decoded
            .clone_with_syntax(target.syntax.clone(), comparison_params(&target))
            .expect("re-encode");
        assert_ne!(
            pixels(&reencoded).expect("codestream"),
            pixels(&encoded).expect("codestream"),
            "a changed sample must change the codestream"
        );
    }
}
