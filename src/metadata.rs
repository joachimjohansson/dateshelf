use chrono::NaiveDate;
use exif::{In, Tag, Value as ExifValue};
use serde_json::Value;
use std::{
    collections::HashMap,
    error::Error,
    fs::File,
    io::{BufRead, BufReader, Seek, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const BATCH_SIZE: usize = 128;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImageMetadata {
    pub date: Option<NaiveDate>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub camera: bool,
    pub screenshot: bool,
}

pub fn date_from_filename(path: &Path) -> Option<NaiveDate> {
    let stem = path.file_stem()?.to_str()?;
    let (prefix_and_date, sequence) = stem.rsplit_once('-')?;
    let (prefix, date) = prefix_and_date.rsplit_once('-')?;
    if prefix.chars().filter(|c| c.is_alphabetic()).count() < 3
        || !(1..=9).contains(&sequence.len())
        || !sequence.bytes().all(|byte| byte.is_ascii_digit())
        || !date.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let year_digits = match date.len() {
        6 => 2,
        8 => 4,
        _ => return None,
    };
    let (year, month_day) = date.split_at(year_digits);
    let mut year: i32 = year.parse().ok()?;
    if year_digits == 2 {
        year += if year >= 70 { 1900 } else { 2000 };
    } else if year < 1000 {
        return None;
    }
    NaiveDate::from_ymd_opt(
        year,
        month_day[..2].parse().ok()?,
        month_day[2..].parse().ok()?,
    )
}

pub fn read_native(files: &[PathBuf]) -> Vec<ImageMetadata> {
    files
        .iter()
        .map(|path| {
            let Ok(mut file) = File::open(path) else {
                return ImageMetadata::default();
            };
            if let Some(exif) = fuji_raw_exif(&mut file) {
                let mut info = ImageMetadata::default();
                apply_exif(&mut info, &exif);
                return info;
            }
            // The EXIF reader slurps a whole TIFF-based file (CR2, NEF, DNG, ARW) into memory,
            // which for a 30 MB RAW means reading the entire picture just for a date.
            // Metadata sits at the start, so cap the read; a file whose metadata lies further
            // in yields no date here and is then handed to ExifTool by `read_hybrid`.
            let mut reader = BufReader::new(std::io::Read::take(file, 1024 * 1024));
            let (width, height) = reader.fill_buf().ok().and_then(dimensions).unzip();
            let mut info = ImageMetadata {
                width,
                height,
                ..ImageMetadata::default()
            };
            if let Ok(exif) = exif::Reader::new().read_from_container(&mut reader) {
                apply_exif(&mut info, &exif);
            }
            info
        })
        .collect()
}

/// Fujifilm RAF files are not TIFF: a 160-byte header points at an embedded JPEG whose
/// EXIF holds the capture data. Reads just that JPEG head instead of asking ExifTool.
fn fuji_raw_exif(file: &mut File) -> Option<exif::Exif> {
    use std::io::Read;
    let mut header = [0u8; 92];
    if file.read_exact(&mut header).is_err() || !header.starts_with(b"FUJIFILMCCD-RAW ") {
        file.rewind().ok()?;
        return None;
    }
    let offset = u32::from_be_bytes(header[84..88].try_into().ok()?) as u64;
    file.seek(std::io::SeekFrom::Start(offset)).ok()?;
    let mut jpeg = Vec::new();
    file.take(512 * 1024).read_to_end(&mut jpeg).ok()?;
    exif::Reader::new()
        .read_from_container(&mut std::io::Cursor::new(jpeg))
        .ok()
}

/// Copies the fields the sorter uses out of a parsed EXIF block.
fn apply_exif(info: &mut ImageMetadata, exif: &exif::Exif) {
    let field = |tag| Some(&exif.get_field(tag, In::PRIMARY)?.value);
    let text = |tag| {
        let ExifValue::Ascii(values) = field(tag)? else {
            return None;
        };
        std::str::from_utf8(values.first()?)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    info.date = [Tag::DateTimeOriginal, Tag::DateTimeDigitized]
        .into_iter()
        .find_map(|tag| text(tag).and_then(parse_date));
    info.camera = text(Tag::Make).is_some() && text(Tag::Model).is_some();
    info.screenshot = is_screenshot_software(text(Tag::Software).unwrap_or_default());
    info.width = info
        .width
        .or_else(|| field(Tag::PixelXDimension)?.get_uint(0));
    info.height = info
        .height
        .or_else(|| field(Tag::PixelYDimension)?.get_uint(0));
}

pub(crate) fn is_small_png(path: &Path) -> bool {
    File::open(path)
        .and_then(|file| {
            let mut reader = BufReader::new(file);
            let bytes = reader.fill_buf()?;
            Ok(bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                && dimensions(bytes).is_some_and(|(w, h)| w > 0 && h > 0 && w.max(h) <= 512))
        })
        .unwrap_or(false)
}

fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let le_u16 = |at| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as u32);
    let le_u32 = |at| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let be_u32 = |at| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16)? == b"IHDR" {
        return Some((be_u32(16)?, be_u32(20)?));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some((le_u16(6)?, le_u16(8)?));
    }
    if bytes.starts_with(b"BM") {
        return match le_u32(14)? {
            12 => Some((le_u16(18)?, le_u16(20)?)),
            40.. => Some((le_u32(18)?, (le_u32(22)? as i32).unsigned_abs())),
            _ => None,
        };
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12)? == b"WEBP" {
        return match bytes.get(12..16)? {
            b"VP8X" => Some(((le_u32(24)? & 0xFF_FFFF) + 1, (le_u32(26)? >> 8) + 1)),
            b"VP8L" if bytes.get(20) == Some(&0x2F) => {
                let dimensions = le_u32(21)?;
                Some(((dimensions & 0x3FFF) + 1, ((dimensions >> 14) & 0x3FFF) + 1))
            }
            b"VP8 " if bytes.get(23..26)? == [0x9D, 0x01, 0x2A] => {
                Some((le_u16(26)? & 0x3FFF, le_u16(28)? & 0x3FFF))
            }
            _ => None,
        };
    }
    None
}

/// Reads every file natively first (a few KB each) and asks ExifTool only about files
/// where that found no date: formats the native reader cannot parse, or pictures without
/// EXIF dates. On the author's archive this sent about 1 file in 100 to ExifTool and gave
/// identical sort targets for the rest. If ExifTool cannot run, the native result stands
/// and `exiftool_ok` is cleared so the caller can say so once.
pub fn read_hybrid(
    executable: &Path,
    files: &[PathBuf],
    exiftool_ok: &mut bool,
) -> Vec<ImageMetadata> {
    let mut result = read_native(files);
    if !*exiftool_ok {
        return result;
    }
    let undated: Vec<usize> = (0..files.len()).filter(|&i| result[i].date.is_none()).collect();
    if undated.is_empty() {
        return result;
    }
    // ExifTool is CPU-bound (about 25 ms per file even with warm caches), so several
    // processes run side by side. Four keeps a spinning disk from thrashing.
    let chunks: Vec<&[usize]> = undated.chunks(BATCH_SIZE).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let outcomes = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..chunks.len().min(4) {
            scope.spawn(|| {
                loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(chunk) = chunks.get(n) else { break };
                    let paths: Vec<PathBuf> = chunk.iter().map(|&i| files[i].clone()).collect();
                    let outcome = read_batch(executable, &paths).map_err(|error| error.to_string());
                    outcomes.lock().unwrap().push((n, outcome));
                }
            });
        }
    });
    let mut failure = None;
    for (n, outcome) in outcomes.into_inner().unwrap() {
        match outcome {
            Ok(values) => {
                for (&i, info) in chunks[n].iter().zip(values) {
                    result[i] = info;
                }
            }
            Err(error) => failure = Some(error),
        }
    }
    if let Some(error) = failure {
        eprintln!("ExifTool är inte tillgängligt. Använder inbyggd metadataläsning. {error}");
        *exiftool_ok = false;
    }
    result
}

/// Reads metadata in bounded ExifTool invocations. Results correspond to `files` order.
pub fn read_batch(
    executable: &Path,
    files: &[PathBuf],
) -> Result<Vec<ImageMetadata>, Box<dyn Error>> {
    let mut result = Vec::with_capacity(files.len());
    for batch in files.chunks(BATCH_SIZE) {
        let paths: Vec<_> = batch.iter().map(|path| exiftool_path(path)).collect();
        let mut arguments = tempfile::tempfile()?;
        for path in paths.iter().flatten() {
            writeln!(arguments, "{path}")?;
        }
        arguments.rewind()?;
        let mut command = Command::new(executable);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let output = command
            .args(["-config", "", "-charset", "filename=UTF8"])
            .arg("-json")
            .arg("-DateTimeOriginal")
            .arg("-CreateDate")
            .arg("-CreationTime")
            .arg("-DateCreated")
            .arg("-MediaCreateDate")
            .arg("-TrackCreateDate")
            .arg("-ImageWidth")
            .arg("-ImageHeight")
            .arg("-ExifImageWidth")
            .arg("-ExifImageHeight")
            .arg("-Make")
            .arg("-Model")
            .arg("-CameraModelName")
            .arg("-Software")
            .arg("-ScreenCaptureType")
            .args(["-@", "-"])
            .stdin(Stdio::from(arguments))
            .output()
            .map_err(|error| format!("Kunde inte starta ExifTool ({executable:?}): {error}"))?;
        if paths.iter().all(Option::is_none) {
            result.extend(batch.iter().map(|_| ImageMetadata::default()));
            continue;
        }
        let records: Vec<Value> = serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "ExifTool gav inget läsbart metadatasvar: {error}. {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })?;
        let by_path: HashMap<_, _> = records
            .iter()
            .filter_map(|record| Some((record.get("SourceFile")?.as_str()?, record)))
            .collect();
        for (original, path) in batch.iter().zip(&paths) {
            let mut info = if let Some(record) = path.as_deref().and_then(|path| by_path.get(path))
            {
                if let Some(error) = record.get("Error").and_then(Value::as_str) {
                    eprintln!("ExifTool kunde inte tolka {original:?}: {error}");
                }
                parse_record(record)
            } else {
                eprintln!(
                    "ExifTool saknar metadata för {original:?}. Försöker med inbyggd läsning."
                );
                ImageMetadata::default()
            };
            if info.date.is_none() {
                let native = read_native(std::slice::from_ref(original))
                    .pop()
                    .unwrap_or_default();
                info.date = native.date;
                info.width = info.width.or(native.width);
                info.height = info.height.or(native.height);
                info.camera |= native.camera;
                info.screenshot |= native.screenshot;
            }
            result.push(info);
        }
    }
    Ok(result)
}

fn exiftool_path(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    if path.contains(['\n', '\r']) {
        return None;
    }
    #[cfg(windows)]
    {
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return Some(format!("//{}", unc.replace('\\', "/")));
        }
        Some(
            path.strip_prefix(r"\\?\")
                .unwrap_or(path)
                .replace('\\', "/"),
        )
    }
    #[cfg(not(windows))]
    Some(path.to_owned())
}

fn parse_record(record: &Value) -> ImageMetadata {
    let date = [
        "DateTimeOriginal",
        "DateCreated",
        "CreateDate",
        "CreationTime",
        "MediaCreateDate",
        "TrackCreateDate",
    ]
    .iter()
    .find_map(|tag| record.get(tag).and_then(Value::as_str).and_then(parse_date));
    let width = first_u32(record, &["ImageWidth", "ExifImageWidth"]);
    let height = first_u32(record, &["ImageHeight", "ExifImageHeight"]);
    let make = text(record, "Make");
    let model = text(record, "Model").or_else(|| text(record, "CameraModelName"));
    let camera = make.is_some() && model.is_some();
    let software = text(record, "Software").unwrap_or_default();
    let screen_capture = text(record, "ScreenCaptureType").is_some();
    let screenshot = screen_capture || is_screenshot_software(software);

    ImageMetadata {
        date,
        width,
        height,
        camera,
        screenshot,
    }
}

fn is_screenshot_software(software: &str) -> bool {
    let software = software.to_ascii_lowercase();
    [
        "screenshot",
        "screen capture",
        "snipping tool",
        "snip & sketch",
        "windows snip",
    ]
    .iter()
    .any(|signal| software.contains(signal))
}

fn text<'a>(record: &'a Value, tag: &str) -> Option<&'a str> {
    record
        .get(tag)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn first_u32(record: &Value, tags: &[&str]) -> Option<u32> {
    tags.iter().find_map(|tag| {
        record.get(tag).and_then(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
    })
}

fn parse_date(value: &str) -> Option<NaiveDate> {
    // ExifTool formats dates with either ISO separators or EXIF's YYYY:MM:DD.
    let date = value.get(..10)?;
    if date.starts_with("0000") {
        return None;
    }
    let normalized =
        if date.as_bytes().get(4) == Some(&b':') && date.as_bytes().get(7) == Some(&b':') {
            format!("{}-{}-{}", &date[..4], &date[5..7], &date[8..10])
        } else {
            date.to_owned()
        };
    NaiveDate::parse_from_str(&normalized, "%Y-%m-%d").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_local_calendar_day_and_basic_signals() {
        let record = serde_json::json!({
            "DateTimeOriginal": "2021:07:18 23:59:59-05:00",
            "ImageWidth": 3024,
            "ImageHeight": 4032,
            "Make": "Apple",
            "Model": "iPhone 12",
            "Software": "iOS 15.2"
        });
        let metadata = parse_record(&record);
        assert_eq!(metadata.date, NaiveDate::from_ymd_opt(2021, 7, 18));
        assert_eq!((metadata.width, metadata.height), (Some(3024), Some(4032)));
        assert!(metadata.camera);
        assert!(!metadata.screenshot);
    }

    #[test]
    fn falls_through_invalid_capture_dates() {
        let record = serde_json::json!({ "DateTimeOriginal": "unknown", "CreateDate": "2020-02-29T12:00:00Z" });
        assert_eq!(
            parse_record(&record).date,
            NaiveDate::from_ymd_opt(2020, 2, 29)
        );
    }
}
#[test]
fn reads_dates_from_archive_filenames() {
    assert_eq!(
        date_from_filename(Path::new("Privat-070622-002.jpg")),
        NaiveDate::from_ymd_opt(2007, 6, 22)
    );
    assert_eq!(
        date_from_filename(Path::new("Studio-BO-080731-413.jpg")),
        NaiveDate::from_ymd_opt(2008, 7, 31)
    );
    assert_eq!(
        date_from_filename(Path::new("Album-19991231-001.jpg")),
        NaiveDate::from_ymd_opt(1999, 12, 31)
    );
    for name in [
        "Privat-070231-002.jpg",
        "IMG_070622.jpg",
        "Studio-080731-41a.jpg",
        "1-070622-002.jpg",
    ] {
        assert_eq!(date_from_filename(Path::new(name)), None);
    }
}
