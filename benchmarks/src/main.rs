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
use radicom::pixel::codec::{CodecParams, CodecRegistry, JpegParams};
use radicom::pixel::{PixelData, PixelDataRef};
use radicom_codecs_tool::{params_for, select_formats, unsupported_reason, TargetFormat};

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
    let params = match target.suffix {
        "jpeg_lossless_14" => CodecParams::Jpeg(JpegParams {
            predictor: 2,
            ..Default::default()
        }),
        _ => params_for(target).unwrap_or_else(|| codec.default_params()),
    };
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
                if pi == Some("YBR_FULL_422")
                    && !matches!(target.suffix, "jpeg_baseline" | "jpeg_process2_4")
                {
                    eprintln!(
                        "skip {id} {}: this fixture benchmarks packed YBR through sequential JPEG",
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
    let params = params_for(target);
    let convert = || source.clone_with_syntax(target.syntax.clone(), params.clone());
    let encoded = convert()?;
    let expected = decode(&encoded)?;
    let original = pixels(source)?;
    let restored = pixels(&expected)?;
    if !target.syntax.is_lossy() && original != restored {
        return Err("lossless round trip changed the pixels".into());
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

fn pixel_size(dataset: &Dataset) -> Result<usize> {
    let view = PixelDataRef::from_dataset(dataset)?;
    let mut len = 0;
    for index in 0..view.number_of_frames() {
        len += usize::try_from(view.get_frame(index)?.size())?;
    }
    Ok(len)
}
