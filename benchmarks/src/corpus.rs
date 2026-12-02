use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use radicom::io::file::DicomFile;
use radicom::model::dataset::Dataset;
use radicom::model::tag::Tag;
use radicom::model::transfer_syntax::{self, syntaxes};
use radicom::model::vr::Vr;
use radicom::pixel::{PixelData, PixelDataRef};
use serde::Deserialize;

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    id: String,
    root: String,
    path: PathBuf,
    frames: Vec<u32>,
    crop: Option<[usize; 4]>,
    #[serde(default)]
    encoded: bool,
    #[serde(default)]
    trim_jpeg_tail: bool,
}

pub fn extract(selection: &Path, dir: &Path, roots: &BTreeMap<String, PathBuf>) -> Result<()> {
    let entries: Vec<Selection> = serde_json::from_slice(&fs::read(selection)?)?;
    let mut seen = BTreeSet::new();
    if entries.is_empty()
        || entries.iter().any(|entry| {
            entry.id.is_empty()
                || !entry
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                || !seen.insert(&entry.id)
        })
    {
        return Err("selection must contain unique descriptive filename stems".into());
    }
    fs::create_dir(dir)?;
    for entry in &entries {
        let root = roots
            .get(&entry.root)
            .ok_or_else(|| format!("missing corpus root {}", entry.root))?;
        if entry
            .path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(format!("{}: expected a corpus-relative path", entry.id).into());
        }
        let path = dir.join(format!("{}.dcm", entry.id));
        extract_one(entry, &root.join(&entry.path), &path)
            .map_err(|error| format!("{}: {error}", entry.id))?;
    }
    Ok(())
}

fn extract_one(entry: &Selection, input: &Path, output: &Path) -> Result<()> {
    let file = DicomFile::open(input)?;
    let source_syntax = file.dataset.transfer_syntax();
    if file
        .dataset
        .get_str(Tag::new(0x28, 0x0301))
        .is_ok_and(|value| value.trim() == "YES")
    {
        return Err("source declares Burned In Annotation YES".into());
    }
    if entry.frames.is_empty()
        || (entry.encoded && (!source_syntax.is_encapsulated() || entry.crop.is_some()))
    {
        return Err("select frames and crop native samples only".into());
    }
    let source = if !entry.encoded && source_syntax.is_encapsulated() {
        file.dataset
            .clone_with_syntax(syntaxes::EXPLICIT_VR_LITTLE_ENDIAN.clone(), None)?
    } else {
        file.dataset
    };
    // Build a new dataset from the pixel module allowlist. No original file
    // meta, identity, private tags, sequences or overlays are copied.
    let mut output_dataset = Dataset::new();
    output_dataset.set_transfer_syntax(if entry.encoded {
        source_syntax
    } else {
        syntaxes::EXPLICIT_VR_LITTLE_ENDIAN.clone()
    });
    for tag in [
        Tag::ROWS,
        Tag::COLUMNS,
        Tag::SAMPLES_PER_PIXEL,
        Tag::BITS_ALLOCATED,
        Tag::BITS_STORED,
        Tag::HIGH_BIT,
        Tag::PIXEL_REPRESENTATION,
        Tag::PHOTOMETRIC_INTERPRETATION,
        Tag::PLANAR_CONFIGURATION,
        Tag::new(0x28, 0x1101),
        Tag::new(0x28, 0x1102),
        Tag::new(0x28, 0x1103),
        Tag::new(0x28, 0x1201),
        Tag::new(0x28, 0x1202),
        Tag::new(0x28, 0x1203),
        Tag::new(0x28, 0x1221),
        Tag::new(0x28, 0x1222),
        Tag::new(0x28, 0x1223),
    ] {
        if let Some(item) = source.item(&tag) {
            output_dataset.insert_or_update(item.clone());
        }
    }
    if let Some([_, _, width, height]) = entry.crop {
        output_dataset.insert_value(Tag::ROWS, u16::try_from(height)?);
        output_dataset.insert_value(Tag::COLUMNS, u16::try_from(width)?);
    }
    insert_identity(&mut output_dataset, &entry.id);
    let view = PixelDataRef::from_dataset(&source)?;
    let mut pixels = PixelData::create_new(&mut output_dataset)?;
    for &index in &entry.frames {
        let frame = view.get_frame(index)?;
        let bytes = frame.data()?;
        if entry.encoded {
            let data = if entry.trim_jpeg_tail {
                if !bytes.starts_with(&[0xff, 0xd8])
                    || bytes.len() < 5
                    || bytes[bytes.len() - 3..bytes.len() - 1] != [0xff, 0xd9]
                {
                    return Err("expected one byte after JPEG EOI".into());
                }
                &bytes[..bytes.len() - 1]
            } else {
                &bytes
            };
            pixels.add_frame(data)?;
        } else {
            let mut data = crop(&view, &bytes, entry.crop)?;
            if source.transfer_syntax().uid() == syntaxes::EXPLICIT_VR_BIG_ENDIAN.uid()
                && view.bits_allocated()? == 16
            {
                for word in data.as_chunks_mut::<2>().0 {
                    word.swap(0, 1);
                }
            }
            pixels.add_frame(data)?;
        }
    }
    DicomFile::from_dataset(output_dataset).save(output)?;
    Ok(())
}

fn insert_identity(dataset: &mut Dataset, id: &str) {
    // Stable FNV-1a over the fixture ID keeps regeneration independent of order.
    let suffix = id.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    dataset.insert_str(Tag::SOP_CLASS_UID, Vr::Ui, "1.2.840.10008.5.1.4.1.1.7");
    dataset.insert_str(
        Tag::SOP_INSTANCE_UID,
        Vr::Ui,
        format!("2.25.253728193650242205976105460186264900.{suffix}"),
    );
    dataset.insert_str(Tag::new(0x12, 0x62), Vr::Cs, "YES");
    dataset.insert_str(
        Tag::new(0x12, 0x63),
        Vr::Lo,
        "Rebuilt from a pixel module allowlist",
    );
}

fn crop(view: &PixelDataRef<'_>, bytes: &[u8], rectangle: Option<[usize; 4]>) -> Result<Vec<u8>> {
    let columns = view.width() as usize;
    let rows = view.height() as usize;
    let [x, y, width, height] = rectangle.unwrap_or([0, 0, columns, rows]);
    let bits = view.bits_allocated()?;
    let bytes_per_pixel = if view.photometric_interpretation().and_then(|pi| pi.as_str())
        == Some("YBR_FULL_422")
    {
        if !(x | width | columns).is_multiple_of(2) || bits != 8 || view.planar_configuration() != 0
        {
            return Err(
                "packed YBR_FULL_422 requires 8 bits, planar zero and even horizontal bounds"
                    .into(),
            );
        }
        2
    } else {
        if !matches!(bits, 8 | 16) || (rectangle.is_some() && view.planar_configuration() == 1) {
            return Err("only 8- and 16-bit samples and interleaved crops are supported".into());
        }
        usize::from(bits / 8) * usize::from(view.samples_per_pixel())
    };
    if width == 0
        || height == 0
        || x > columns
        || y > rows
        || width > columns - x
        || height > rows - y
    {
        return Err("crop is outside the source frame".into());
    }
    let frame_len = columns * rows * bytes_per_pixel;
    if bytes.len() != frame_len {
        return Err(format!(
            "expected {frame_len} native frame bytes, got {}",
            bytes.len()
        )
        .into());
    }
    let stride = columns * bytes_per_pixel;
    let mut cropped = Vec::with_capacity(width * height * bytes_per_pixel);
    for row in bytes.chunks_exact(stride).skip(y).take(height) {
        cropped.extend_from_slice(&row[x * bytes_per_pixel..(x + width) * bytes_per_pixel]);
    }
    Ok(cropped)
}

pub fn load(dir: &Path) -> Result<Vec<(String, Dataset)>> {
    let mut paths = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    paths.retain(|entry| entry.path().extension().is_some_and(|ext| ext == "dcm"));
    paths.sort_by_key(|entry| entry.file_name());
    paths
        .into_iter()
        .map(|entry| {
            let path = entry.path();
            let id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or("invalid fixture name")?;
            let file =
                DicomFile::open(&path).map_err(|error| format!("{}: {error}", path.display()))?;
            if file.is_partial {
                return Err(format!("{}: incomplete DICOM fixture", path.display()).into());
            }
            PixelDataRef::from_dataset(&file.dataset)?;
            Ok((id.to_owned(), file.dataset))
        })
        .collect()
}

pub fn frame_metadata(path: &Path, index: u32, output: &Path) -> Result<()> {
    let file = DicomFile::open(path)?;
    let view = PixelDataRef::from_dataset(&file.dataset)?;
    let frame = view.get_frame(index)?;
    let shape = frame_shape(&view)?;
    fs::write(output, frame.data()?)?;
    println!(
        "{} {} {} {} {} {} {}",
        shape[0], shape[1], shape[2], shape[3], shape[4], shape[5], shape[6]
    );
    Ok(())
}

pub fn frame_shape(view: &PixelDataRef<'_>) -> Result<[u32; 7]> {
    let pi = view
        .photometric_interpretation()
        .and_then(|pi| pi.as_str())
        .ok_or("missing photometric interpretation")?;
    let compressed = view.transfer_syntax().is_encapsulated();
    if !compressed
        && view.samples_per_pixel() > 1
        && (pi != "RGB" || view.planar_configuration() != 0)
    {
        return Err("native comparison requires interleaved RGB or one sample per pixel".into());
    }
    if view.high_bit() + 1 != view.bits_stored() {
        return Err("native comparison requires right-aligned stored bits".into());
    }
    Ok([
        view.width(),
        view.height(),
        view.bits_stored().into(),
        (view.bits_allocated()? / 8).into(),
        view.samples_per_pixel().into(),
        view.pixel_representation().into(),
        u32::from(view.samples_per_pixel() == 3),
    ])
}

pub fn single_frame(source: &Dataset, index: u32) -> Result<Dataset> {
    let pixels = PixelDataRef::from_dataset(source)?;
    let data = pixels.get_frame(index)?;
    let mut frame = source.clone();
    frame.remove(&Tag::PIXEL_DATA);
    frame.remove(&Tag::NUMBER_OF_FRAMES);
    PixelData::create_new(&mut frame)?.add_frame(data.data()?)?;
    Ok(frame)
}

pub fn pack_stream(template: &Path, syntax: &str, stream: &Path, output: &Path) -> Result<()> {
    let mut dataset = DicomFile::open(template)?.dataset;
    dataset.remove(&Tag::PIXEL_DATA);
    dataset.remove(&Tag::NUMBER_OF_FRAMES);
    dataset.set_transfer_syntax(transfer_syntax::parse(syntax)?);
    if !dataset.transfer_syntax().is_encapsulated() {
        return Err("expected an encapsulated transfer syntax".into());
    }
    let id = output
        .file_stem()
        .and_then(|id| id.to_str())
        .ok_or("invalid output filename")?;
    insert_identity(&mut dataset, id);
    PixelData::create_new(&mut dataset)?.add_frame(fs::read(stream)?)?;
    DicomFile::from_dataset(dataset).save(output)?;
    Ok(())
}
