use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use radicom::model::dataset::Dataset;
use radicom::model::tag::Tag;
use radicom::pixel::{PixelData, PixelDataRef};
use radicom_codecs_tool::{select_formats, unsupported_reason, TargetFormat};

use crate::corpus::{self, Result};
use crate::{measure_frame, pixels};

struct Native {
    child: Child,
    input: Option<BufWriter<ChildStdin>>,
    output: BufReader<ChildStdout>,
}

impl Native {
    fn start(executable: &Path) -> Result<Self> {
        let mut child = Command::new(executable.canonicalize()?)
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        eprintln!("C/C++ reference process PID {}", child.id());
        Ok(Self {
            input: child.stdin.take().map(BufWriter::new),
            output: BufReader::new(child.stdout.take().expect("configured native stdout")),
            child,
        })
    }

    fn measure(&mut self, case: &Case<'_>, encode: bool, bytes: &[u8]) -> Result<(f64, Vec<u8>)> {
        let mut request = [0u32; 11];
        request[..3].copy_from_slice(&[case.syntax, u32::from(encode), case.runs.try_into()?]);
        request[3..10].copy_from_slice(&case.shape);
        request[10] = bytes.len().try_into()?;
        let header = request.map(u32::to_le_bytes);
        let input = self.input.as_mut().expect("native process input is open");
        input.write_all(header.as_flattened())?;
        input.write_all(bytes)?;
        input.flush()?;
        let mut length = [0; 4];
        let mut median = [0; 8];
        self.output.read_exact(&mut length)?;
        self.output.read_exact(&mut median)?;
        let length = u32::from_le_bytes(length) as usize;
        if !(1..=256 * 1024 * 1024).contains(&length) {
            return Err("native codec failed or returned an invalid response length".into());
        }
        let mut data = vec![0; length];
        self.output.read_exact(&mut data)?;
        Ok((f64::from_le_bytes(median), data))
    }

    fn finish(mut self) -> Result<()> {
        drop(self.input.take());
        let status = self.child.wait()?;
        if !status.success() {
            return Err(format!("native reference exited with {status}").into());
        }
        Ok(())
    }
}

struct Case<'a> {
    id: &'a str,
    index: u32,
    target: &'a TargetFormat,
    syntax: u32,
    runs: usize,
    shape: [u32; 7],
}

pub fn run(
    dir: &Path,
    executable: &Path,
    runs: usize,
    format: Option<&str>,
    selected: Option<&str>,
) -> Result<()> {
    if !(1..=100_000).contains(&runs) {
        return Err("runs must be between 1 and 100000".into());
    }
    let targets = select_formats(format)?;
    let fixtures = corpus::load(dir)?;
    let mut native = Native::start(executable)?;
    let mut cases = 0;
    let mut failures = 0;
    println!("case\tframe\tsyntax\toperation\tstream\trust_ms\tnative_ms\tbytes_equal\trust_matches_source\tnative_matches_source");
    for (id, dataset) in fixtures
        .iter()
        .filter(|(id, _)| selected.is_none_or(|name| name == id))
    {
        let view = PixelDataRef::from_dataset(dataset)?;
        let compressed = view.transfer_syntax().is_encapsulated();
        let Ok(shape) = corpus::frame_shape(&view) else {
            eprintln!("skip {id}: layout is outside the native adapter");
            continue;
        };
        for target in &targets {
            let Some(syntax) = target.syntax.uid().strip_prefix("1.2.840.10008.1.2.4.") else {
                continue;
            };
            let syntax = syntax.parse()?;
            if compressed {
                if target.syntax.uid() != view.transfer_syntax().uid() {
                    continue;
                }
            } else if !supported_input(&view, target, syntax) {
                continue;
            }
            for index in 0..view.number_of_frames() {
                cases += 1;
                let case = Case {
                    id,
                    index,
                    target,
                    syntax,
                    runs,
                    shape,
                };
                let result = corpus::single_frame(dataset, index)
                    .and_then(|source| compare(&mut native, &case, &source, compressed));
                if let Err(error) = result {
                    failures += 1;
                    eprintln!("{} frame {} {}: {error}", id, index, target.suffix);
                }
            }
        }
    }
    native.finish()?;
    eprintln!("compared {cases} frame/syntax cases, {failures} execution errors");
    if cases == 0 || failures != 0 {
        return Err("comparison did not complete successfully".into());
    }
    Ok(())
}

fn supported_input(view: &PixelDataRef<'_>, target: &TargetFormat, syntax: u32) -> bool {
    let bits = view.bits_stored();
    if matches!(syntax, 57 | 70) && !matches!(bits, 8 | 12 | 16) {
        return false; // The native JPEG wrapper selects 8-, 12- or 16-bit precision.
    }
    let palette =
        view.photometric_interpretation().and_then(|pi| pi.as_str()) == Some("PALETTE COLOR");
    !(palette && matches!(syntax, 91 | 203)) && unsupported_reason(target, view).is_none()
}

fn compare(native: &mut Native, case: &Case<'_>, source: &Dataset, compressed: bool) -> Result<()> {
    let original = pixels(source)?;
    if compressed {
        return compare_decode(native, case, source, "fixture", None);
    }
    let (rust_ms, rust_encoded) = measure_frame(source, case.target, true, case.runs)?;
    let (native_ms, native_stream) = native.measure(case, true, &original)?;
    let mut native_encoded = rust_encoded.clone();
    native_encoded.remove(&Tag::PIXEL_DATA);
    native_encoded.remove(&Tag::NUMBER_OF_FRAMES);
    PixelData::create_new(&mut native_encoded)?.add_frame(native_stream)?;
    println!(
        "{}\t{}\t{}\tencode\tgenerated\t{rust_ms:.6}\t{native_ms:.6}\t{}\t-\t-",
        case.id,
        case.index,
        case.syntax,
        pixels(&rust_encoded)? == pixels(&native_encoded)?
    );
    compare_decode(native, case, &rust_encoded, "rust", Some(&original))?;
    compare_decode(native, case, &native_encoded, "native", Some(&original))
}

fn compare_decode(
    native: &mut Native,
    case: &Case<'_>,
    source: &Dataset,
    producer: &str,
    original: Option<&[u8]>,
) -> Result<()> {
    let input = pixels(source)?;
    let (rust_ms, decoded) = measure_frame(source, case.target, false, case.runs)?;
    let (native_ms, native_pixels) = native.measure(case, false, &input)?;
    let rust_pixels = pixels(&decoded)?;
    let equality = |pixels: &[u8]| match original {
        Some(original) if original == pixels => "true",
        Some(_) => "false",
        None => "-",
    };
    println!(
        "{}\t{}\t{}\tdecode\t{producer}\t{rust_ms:.6}\t{native_ms:.6}\t{}\t{}\t{}",
        case.id,
        case.index,
        case.syntax,
        rust_pixels == native_pixels,
        equality(&rust_pixels),
        equality(&native_pixels)
    );
    Ok(())
}
