#![cfg_attr(windows, windows_subsystem = "windows")]

//! Dateshelf: one executable with two roles. Started without arguments it
//! opens the desktop window (`desktop`); started with arguments it is the sorting
//! worker that plans or applies a run and reports progress to the window.

mod classify;
mod cleanup;
mod desktop;
mod mac_rests;
mod metadata;
mod progress;
mod rename;
mod report;
mod settings;
mod sidecars;
mod transfer;

use chrono::{DateTime, Datelike, Local, NaiveDate};
use clap::Parser;
use classify::{Category, classify, is_image};
use progress::Progress;
use sidecars::Sidecar;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use transfer::Stamp;
use walkdir::{DirEntry, WalkDir};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Parser)]
#[command(version, about = "Sorterar bilder. Förhandsvisning som standard.")]
struct Args {
    /// Mapp, hårddisk eller iPhoto-bibliotek att söka i.
    source: PathBuf,
    /// Målkatalog. Skapas vid körning om den saknas.
    destination: PathBuf,
    /// Utför planen. Lösa bilder flyttas, biblioteksoriginal kopieras.
    #[arg(long)]
    apply: bool,
    /// Flytta även original från iPhoto/Bilder. Avsett för en bibliotekskopia.
    #[arg(long)]
    move_library: bool,
    #[arg(long)]
    clean_empty: bool,
    /// JSON naming template; renames pictures instead of keeping their names.
    #[arg(long, hide = true)]
    rename_spec: Option<PathBuf>,
    #[arg(long, hide = true)]
    progress_file: Option<PathBuf>,
    #[arg(long, hide = true)]
    cancel_file: Option<PathBuf>,
    /// Preview writes the files it showed here; apply touches only those files.
    #[arg(long, hide = true)]
    plan_file: Option<PathBuf>,
    /// Sökväg till ExifTool eller dess namn på PATH.
    #[arg(long, default_value = "exiftool")]
    exiftool: PathBuf,
}

fn main() -> ExitCode {
    if std::env::args_os().len() == 1 {
        return desktop::run();
    }

    match run(Args::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::Interrupted) =>
        {
            println!("AVBRUTEN\t{error}");
            ExitCode::from(2)
        }
        Err(error) => {
            eprintln!("Fel: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Job {
    image: Transfer,
    sidecars: Vec<Transfer>,
    copy: bool,
    date_origin: Option<(&'static str, NaiveDate)>,
}

struct Transfer {
    source: PathBuf,
    target: PathBuf,
    stamp: Stamp,
}

/// Pictures grouped by size, each with a lazily computed fingerprint. Identical files
/// share a size, but many different pictures do too (every uncompressed RAW from one
/// camera has the same size), so size alone would force a byte comparison against
/// hundreds of files per picture. The fingerprint (size plus three 64 KB samples) cuts
/// those down to real candidates; only those are compared byte for byte.
#[derive(Default)]
struct ImageIndex(HashMap<u64, Vec<(PathBuf, std::cell::Cell<Option<blake3::Hash>>)>>);

impl ImageIndex {
    fn insert(&mut self, size: u64, path: PathBuf) {
        self.0.entry(size).or_default().push((path, Default::default()));
    }

    /// Earlier pictures that might be identical to `path` (same size and fingerprint).
    fn candidates(&self, size: u64, path: &Path) -> io::Result<Vec<&PathBuf>> {
        let Some(entries) = self.0.get(&size) else {
            return Ok(Vec::new());
        };
        let own = fingerprint(path, size)?;
        let mut found = Vec::new();
        for (candidate, cached) in entries {
            let print = match cached.get() {
                Some(print) => print,
                None => {
                    let print = fingerprint(candidate, size)?;
                    cached.set(Some(print));
                    print
                }
            };
            if print == own {
                found.push(candidate);
            }
        }
        Ok(found)
    }
}

/// Size plus the start, middle and end of the file. Different pictures almost never
/// share all three, while identical files always do.
fn fingerprint(path: &Path, size: u64) -> io::Result<blake3::Hash> {
    use std::io::{Read, Seek, SeekFrom};
    const SAMPLE: u64 = 64 * 1024;
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());
    let offsets = if size <= 3 * SAMPLE {
        vec![0]
    } else {
        vec![0, (size - SAMPLE) / 2, size - SAMPLE]
    };
    for offset in offsets {
        file.seek(SeekFrom::Start(offset))?;
        // read_to_end on a take() reads exactly the sample (or to the end), never a short read.
        let mut sample = Vec::with_capacity(SAMPLE as usize);
        file.by_ref().take(SAMPLE).read_to_end(&mut sample)?;
        hasher.update(&sample);
    }
    Ok(hasher.finalize())
}

#[derive(Default)]
struct Scan {
    images: Vec<PathBuf>,
    xmps: Vec<PathBuf>,
    mac_files: Vec<PathBuf>,
    thumbnails: Vec<PathBuf>,
}

struct Cancellation(Option<File>);

impl Cancellation {
    fn check(&self) -> io::Result<()> {
        if let Some(file) = &self.0
            && file.metadata()?.len() > 0
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Körningen avbröts på begäran.",
            ));
        }
        Ok(())
    }
}

fn run(args: Args) -> Result<bool> {
    let cancel = Cancellation(args.cancel_file.as_ref().map(File::open).transpose()?);
    cancel.check()?;
    let unresolved_source = std::path::absolute(&args.source)?;
    let source = fs::canonicalize(unresolved_source)?;
    let spec: Option<rename::Spec> = args
        .rename_spec
        .as_ref()
        .map(|path| -> Result<_> { Ok(serde_json::from_slice(&fs::read(path)?)?) })
        .transpose()?;
    // Renaming without moving works inside the source folder: no destination, no duplicate
    // review, no cleanup. A path that cannot exist stands in for the destination.
    let in_place = spec.as_ref().is_some_and(|spec| !spec.move_files);
    let destination = if in_place {
        source.join(".dateshelf-no-destination")
    } else {
        canonical_future(&std::path::absolute(&args.destination)?)?
    };
    let clean_empty = args.clean_empty && !in_place;
    if !source.is_dir()
        || source.starts_with(&destination)
        || source.ancestors().skip(1).any(is_library)
        || destination.ancestors().any(is_library)
    {
        return Err(
            "Välj en källmapp eller bibliotekets rot och ett separat mål utanför biblioteket."
                .into(),
        );
    }

    let mut progress = Progress::new(args.progress_file.as_deref())?;
    let mut approved = match (&args.plan_file, args.apply) {
        (Some(path), true) => Some(Plan::read(path)?),
        _ => None,
    };
    let mut shown = Plan::default();
    let mut not_shown = 0;
    let mut scan_warnings = 0;
    progress.send(0, 0, 0, 0, 0, true);
    let Scan {
        images: paths,
        xmps,
        mac_files,
        thumbnails,
    } = scan(
        &source,
        &destination,
        true,
        clean_empty,
        &mut scan_warnings,
        &mut progress,
        &cancel,
    )?;
    cancel.check()?;
    let found = paths.len();
    progress.send(1, found, 0, found, 0, true);
    if paths.is_empty() {
        println!("Inga bildfiler hittades. Läsvarningar: {scan_warnings}.");
    }
    let orphans = if clean_empty {
        sidecars::orphan_candidates(&xmps, || cancel.check())?
    } else {
        Vec::new()
    };
    let mut sidecars = sidecars::associate(&paths, &xmps);
    let _lock = if args.apply
        && !in_place
        && (!paths.is_empty()
            || !orphans.is_empty()
            || !mac_files.is_empty()
            || !thumbnails.is_empty())
    {
        fs::create_dir_all(&destination)?;
        safe_dir(&destination, &destination)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(destination.join(".dateshelf.lock"))?;
        lock.try_lock()
            .map_err(|error| format!("Kunde inte låsa målkatalogen: {error}"))?;
        Some(lock)
    } else {
        None
    };
    // With a saved preview plan, sorting reuses the preview's decisions instead of
    // reviewing every picture again. Without one (command line), review as usual.
    let (jobs, skipped) = if let Some(plan) = approved.as_mut() {
        (plan.take_jobs(&paths, &mut not_shown, &cancel)?, 0)
    } else {
        let mut existing = ImageIndex::default();
        if !paths.is_empty() && !in_place {
            for path in scan(
                &destination,
                &destination,
                false,
                false,
                &mut scan_warnings,
                &mut progress,
                &cancel,
            )?
            .images
            {
                cancel.check()?;
                // Index existing pictures by size only. Identical files always share a size,
                // so the destination is never read in full; only same-size candidates are
                // compared byte for byte below. Hashing the whole archive took minutes per run.
                let size = fs::metadata(&path)
                    .map_err(|error| {
                        format!(
                            "Kunde inte läsa befintlig målfil {}: {error}",
                            path.display()
                        )
                    })?
                    .len();
                existing.insert(size, path);
            }
        }
        let mut first_in_batch = ImageIndex::default();
        let mut names = HashSet::new();
        let mut jobs = Vec::new();
        let mut skipped = 0;
        let mut exiftool_ok = true;

        let mut processed = 0;
        for batch in paths.chunks(256) {
            cancel.check()?;
            let batch_metadata = metadata::read_hybrid(&args.exiftool, batch, &mut exiftool_ok);
            assert_eq!(batch_metadata.len(), batch.len());
            for (path, info) in batch.iter().zip(batch_metadata) {
                cancel.check()?;
                let stamp = Stamp::read(path)?;
                let library = path.ancestors().any(is_library);
                if in_place && library {
                    // Library originals belong to their program; they are never renamed.
                    processed += 1;
                    continue;
                }
                let copy = library && !args.move_library;
                let companions = sidecars.remove(path).unwrap_or_default();
                let mut existing_match = false;
                let mut complete_copy = false;
                for candidate in existing.candidates(stamp.size, path)? {
                    if identical(candidate, path)? {
                        existing_match = true;
                        if copy && same_sidecars(candidate, &companions)? {
                            complete_copy = true;
                            break;
                        }
                        if !copy {
                            break;
                        }
                    }
                }
                processed += 1;
                progress.send(1, found, processed, found, 0, false);
                if complete_copy {
                    skipped += 1;
                    shown.already_copied.insert(path.clone());
                    println!("BIBLIOTEKSKOPIA FINNS REDAN\t{}", display_path(path));
                    continue;
                }
                let duplicate =
                    !in_place && (existing_match || matches_index(&first_in_batch, stamp.size, path)?);
                if !duplicate {
                    first_in_batch.insert(stamp.size, path.clone());
                }
                let date_origin = info
                    .date
                    .map(|date| ("bildmetadata", date))
                    .or_else(|| metadata::date_from_filename(path).map(|date| ("filnamn", date)))
                    .or_else(|| {
                        stamp
                            .modified
                            .map(|time| ("ändringsdatum", DateTime::<Local>::from(time).date_naive()))
                    });
                let date = date_origin.map(|(_, date)| date);
                let year =
                    date.map_or_else(|| "Okänt datum".to_owned(), |d| format!("{:04}", d.year()));
                let relative = if duplicate {
                    PathBuf::from(year).join("Dubbletter")
                } else {
                    match classify(path, info.width, info.height, info.camera, info.screenshot) {
                        Category::Screenshot => PathBuf::from("Misstänkta screenshots"),
                        Category::Meme => PathBuf::from("Misstänkta memes"),
                        Category::Photo => date_folder(date, year),
                    }
                };
                let target = if in_place {
                    path.clone()
                } else {
                    let folder = destination.join(relative);
                    safe_dir(&destination, &folder)?;
                    reserve_name(path, &folder, &companions, &mut names)?
                };
                let sidecars = companions
                    .into_iter()
                    .map(|sidecar| -> Result<_> {
                        let destination = sidecar.target_path(&target);
                        let stamp = Stamp::read(&sidecar.path)?;
                        Ok(Transfer {
                            source: sidecar.path,
                            target: destination,
                            stamp,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                jobs.push(Job {
                    image: Transfer {
                        source: path.clone(),
                        target,
                        stamp,
                    },
                    sidecars,
                    copy,
                    date_origin,
                });
            }
        }
        let mut jobs = jobs;
        if let Some(spec) = &spec {
            rename::name_jobs(&mut jobs, spec, in_place)?;
        }
        (jobs, skipped)
    };

    progress.send(1, found, found, found, 0, true);
    if args.apply {
        progress.send(2, found, 0, jobs.len(), 0, true);
    }
    let mut failures = 0;
    for (index, job) in jobs.iter().enumerate() {
        // A picture and its sidecars must finish as a group before cancellation.
        if let Err(error) = cancel.check() {
            if args.apply {
                progress.send(2, found, index - failures, jobs.len(), failures, true);
                println!(
                    "Delresultat: {} genomförda, {} återstår, {failures} fel. Mappstädningen har inte startat.",
                    index - failures,
                    jobs.len() - index
                );
            }
            return Err(error.into());
        }
        let action = if in_place {
            "DÖP OM"
        } else if job.copy {
            "KOPIERA"
        } else {
            "FLYTTA"
        };
        // A preview never touches files; only an apply run executes the job.
        let applied: Result<()> = if !args.apply {
            Ok(())
        } else if in_place {
            rename::apply_in_place(job).map_err(Into::into)
        } else {
            apply_job(&destination, job)
        };
        if let Err(error) = applied {
            failures += 1;
            eprintln!(
                "Fel vid {:?} → {:?}: {error}",
                job.image.source, job.image.target
            );
        } else {
            println!(
                "{action}\t{}\t{}\t{}",
                display_path(&job.image.source),
                display_path(&job.image.target),
                job.date_origin.map_or_else(
                    || "Okänt datum".to_owned(),
                    |(source, date)| format!("Datum från {source}: {date}")
                )
            );
            for sidecar in &job.sidecars {
                println!(
                    "{action} XMP\t{}\t{}",
                    display_path(&sidecar.source),
                    display_path(&sidecar.target)
                );
            }
        }
        if args.apply {
            progress.send(
                2,
                found,
                index + 1 - failures,
                jobs.len(),
                failures,
                index + 1 == jobs.len(),
            );
        }
    }
    cancel.check()?;
    let mut cleanup_actions = 0;
    let cleanup_errors = if clean_empty {
        progress.send(3, found, jobs.len() - failures, jobs.len(), failures, true);
        let current_orphans = if args.apply {
            sidecars::orphan_candidates(&orphans, || cancel.check())?
        } else {
            orphans
        };
        // Archiving follows the same rule: only files the preview listed.
        let listed = |files: Vec<PathBuf>, shown: &mut Plan| -> Vec<PathBuf> {
            files
                .into_iter()
                .filter(|path| {
                    shown.archive.insert(path.clone());
                    approved
                        .as_ref()
                        .is_none_or(|plan| plan.archive.contains(path))
                })
                .collect()
        };
        let current_orphans = listed(current_orphans, &mut shown);
        let mac_files = listed(mac_files, &mut shown);
        let thumbnails = listed(thumbnails, &mut shown);
        let (archived, archive_errors) = archive_files(
            &source,
            &destination,
            &current_orphans,
            Archive::Xmp,
            args.apply,
            &cancel,
        )?;
        let (archived_mac, mac_errors) = archive_files(
            &source,
            &destination,
            &mac_files,
            Archive::Mac,
            args.apply,
            &cancel,
        )?;
        let (archived_thumbnails, thumbnail_errors) = archive_files(
            &source,
            &destination,
            &thumbnails,
            Archive::Thumbnail,
            args.apply,
            &cancel,
        )?;
        let moves = jobs
            .iter()
            .filter(|job| !job.copy)
            .flat_map(|job| std::iter::once(&job.image).chain(&job.sidecars))
            .map(|file| file.source.as_path())
            .chain(archived.iter().map(PathBuf::as_path))
            .chain(archived_mac.iter().map(PathBuf::as_path))
            .chain(archived_thumbnails.iter().map(PathBuf::as_path))
            .collect();
        let (errors, removable) =
            cleanup::clean(&source, &destination, moves, args.apply, || cancel.check())?;
        progress.send(4, found, jobs.len() - failures, jobs.len(), failures, true);
        cleanup_actions =
            archived.len() + archived_mac.len() + archived_thumbnails.len() + removable;
        archive_errors + mac_errors + thumbnail_errors + errors
    } else {
        0
    };
    // Phase 5 is the machine-readable completion record. The desktop shell only
    // offers "apply" when it sees this record with at least one planned action.
    if let (Some(path), false) = (&args.plan_file, args.apply) {
        shown.jobs = jobs.iter().map(PlannedJob::from).collect();
        shown.write(path)?;
    }
    if not_shown > 0 {
        println!(
            "Inte med i förhandsvisningen och därför orörda: {not_shown}. Förhandsvisa igen för att ta med dem."
        );
    }
    let actions = jobs.len() - failures + cleanup_actions;
    progress.send(5, found, actions, actions, failures + cleanup_errors, true);
    let mode = if args.apply {
        "Genomförda"
    } else {
        "Förhandsvisning, planerade"
    };
    println!(
        "{mode}: {}. Bibliotekskopior som redan finns: {skipped}. Läsvarningar: {scan_warnings}. Flytt- eller kopieringsfel: {failures}.",
        jobs.len() - failures
    );
    Ok(failures == 0 && scan_warnings == 0 && cleanup_errors == 0)
}

/// Everything a preview decided, saved so that "Sortera bilder" carries out exactly
/// that plan without reviewing the pictures again. Each file keeps the size and
/// modification time it had at the preview; a file whose stamp differs is left alone.
/// Copies are verified while they are written (see transfer::publish).
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Plan {
    jobs: Vec<PlannedJob>,
    /// Standalone XMP files, Mac leftovers and thumbnails the preview listed for archiving.
    archive: HashSet<PathBuf>,
    /// Library pictures the preview found already copied; neither moved nor "new".
    already_copied: HashSet<PathBuf>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PlannedJob {
    image: PlannedFile,
    sidecars: Vec<PlannedFile>,
    copy: bool,
    /// Where the date came from ("bildmetadata", "filnamn", "ändringsdatum") and the date.
    date_origin: Option<(String, String)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PlannedFile {
    source: PathBuf,
    target: PathBuf,
    size: u64,
    /// Modification time as signed nanoseconds since 1970, so older files round-trip too.
    modified: Option<i128>,
}

impl From<&Transfer> for PlannedFile {
    fn from(file: &Transfer) -> Self {
        Self {
            source: file.source.clone(),
            target: file.target.clone(),
            size: file.stamp.size,
            modified: file.stamp.modified.map(nanos_since_epoch),
        }
    }
}

impl From<&Job> for PlannedJob {
    fn from(job: &Job) -> Self {
        Self {
            image: (&job.image).into(),
            sidecars: job.sidecars.iter().map(Into::into).collect(),
            copy: job.copy,
            date_origin: job
                .date_origin
                .map(|(origin, date)| (origin.to_owned(), date.to_string())),
        }
    }
}

fn nanos_since_epoch(time: std::time::SystemTime) -> i128 {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    }
}

impl PlannedFile {
    /// Rebuilds a transfer only if the file still has the size and time seen at preview.
    fn current(&self) -> Option<Transfer> {
        let stamp = Stamp::read(&self.source).ok()?;
        if stamp.size != self.size || stamp.modified.map(nanos_since_epoch) != self.modified {
            return None;
        }
        Some(Transfer {
            source: self.source.clone(),
            target: self.target.clone(),
            stamp,
        })
    }
}

impl Plan {
    /// Turns the saved plan into jobs. Pictures that changed, vanished or appeared
    /// since the preview are reported and left where they are.
    fn take_jobs(
        &mut self,
        found: &[PathBuf],
        not_shown: &mut usize,
        cancel: &Cancellation,
    ) -> Result<Vec<Job>> {
        let planned: HashSet<&Path> = self.jobs.iter().map(|job| job.image.source.as_path()).collect();
        for path in found
            .iter()
            .filter(|path| !planned.contains(path.as_path()) && !self.already_copied.contains(*path))
        {
            *not_shown += 1;
            println!("INTE I FÖRHANDSVISNINGEN\t{}\tny bild", display_path(path));
        }
        let mut jobs = Vec::new();
        for planned in std::mem::take(&mut self.jobs) {
            cancel.check()?;
            let image = planned.image.current();
            let sidecars: Option<Vec<_>> = planned.sidecars.iter().map(PlannedFile::current).collect();
            let (Some(image), Some(sidecars)) = (image, sidecars) else {
                *not_shown += 1;
                println!(
                    "INTE I FÖRHANDSVISNINGEN\t{}\tändrad eller borttagen efter förhandsvisningen",
                    display_path(&planned.image.source)
                );
                continue;
            };
            jobs.push(Job {
                image,
                sidecars,
                copy: planned.copy,
                date_origin: planned.date_origin.and_then(|(origin, date)| {
                    let origin = match origin.as_str() {
                        "bildmetadata" => "bildmetadata",
                        "filnamn" => "filnamn",
                        _ => "ändringsdatum",
                    };
                    Some((origin, date.parse().ok()?))
                }),
            });
        }
        Ok(jobs)
    }

    fn read(path: &Path) -> Result<Self> {
        serde_json::from_reader(BufReader::new(File::open(path)?))
            .map_err(|error| format!("Förhandsvisningens plan kunde inte läsas: {error}").into())
    }

    fn write(&self, path: &Path) -> Result<()> {
        let file = File::create(path)?;
        serde_json::to_writer(&file, self)?;
        file.sync_all()?;
        Ok(())
    }
}

enum Archive {
    Xmp,
    Mac,
    Thumbnail,
}

fn archive_files(
    source: &Path,
    destination: &Path,
    files: &[PathBuf],
    kind: Archive,
    apply: bool,
    cancel: &Cancellation,
) -> Result<(Vec<PathBuf>, usize)> {
    let (section, preview, completed) = match kind {
        Archive::Xmp => ("Fristående XMP", "ARKIVERA XMP", "ARKIVERADE XMP"),
        Archive::Mac => ("Mac-rester", "ARKIVERA MAC", "ARKIVERADE MAC"),
        Archive::Thumbnail => ("Miniatyrer", "ARKIVERA MINIATYR", "ARKIVERADE MINIATYR"),
    };
    let mut names = HashSet::new();
    let mut archived = Vec::new();
    let mut errors = 0;
    for path in files {
        cancel.check()?;
        let mut archive = || -> Result<PathBuf> {
            let parent = path.parent().unwrap();
            safe_dir(source, parent)?;
            let relative = parent.strip_prefix(source)?;
            let folder = destination.join(section).join(relative);
            safe_dir(destination, &folder)?;
            let target = reserve_name(path, &folder, &[], &mut names)?;
            if apply {
                let stamp = Stamp::read(path)?;
                apply_job(
                    destination,
                    &Job {
                        image: Transfer {
                            source: path.clone(),
                            target: target.clone(),
                            stamp,
                        },
                        sidecars: Vec::new(),
                        copy: false,
                        date_origin: None,
                    },
                )?;
            }
            Ok(target)
        };
        match archive() {
            Ok(target) => {
                let action = if apply { completed } else { preview };
                println!(
                    "{action}\t{}\t{}",
                    display_path(path),
                    display_path(&target)
                );
                archived.push(path.clone());
            }
            Err(error) => {
                errors += 1;
                eprintln!("{section} {}: {error}", display_path(path));
            }
        }
    }
    println!("{section}: {}. Arkiveringsfel: {errors}.", archived.len());
    Ok((archived, errors))
}

fn display_path(path: &Path) -> String {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    {
        if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{unc}");
        }
        path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned()
    }
    #[cfg(not(windows))]
    path.into_owned()
}

fn apply_job(root: &Path, job: &Job) -> Result<()> {
    let folder = job.image.target.parent().unwrap();
    safe_dir(root, folder)?;
    fs::create_dir_all(folder)?;
    transfer::execute(job)
}

fn canonical_future(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match fs::canonicalize(ancestor) {
            Ok(resolved) => {
                let tail = path.strip_prefix(ancestor).unwrap();
                if tail
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_)))
                {
                    return Err(io::Error::other("Ogiltig sökväg för målkatalogen."));
                }
                return Ok(if tail.as_os_str().is_empty() {
                    resolved
                } else {
                    resolved.join(tail)
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(
        "Ingen befintlig överordnad målmapp hittades.",
    ))
}

fn is_library(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    name == "iphoto library"
        || name == "iphoto-bibliotek"
        || [
            ".photolibrary",
            ".migratedphotolibrary",
            ".photoslibrary",
            ".migratedphotoslibrary",
            ".iphotolibrary",
        ]
        .iter()
        .any(|ext| name.ends_with(ext))
}

fn is_original_dir(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    name.eq_ignore_ascii_case("Originals") || name.eq_ignore_ascii_case("Masters")
}

fn is_system_dir(name: &std::ffi::OsStr) -> bool {
    mac_rests::is_volume_trash(name)
        || ["$RECYCLE.BIN", "System Volume Information"]
            .iter()
            .any(|dir| name.eq_ignore_ascii_case(dir))
}

fn is_cleanup_protected(path: &Path) -> bool {
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    is_library(path)
        || matches!(name.as_str(), ".git" | ".svn" | ".rawstudio")
        || [".lrdata", ".lrcat-data", ".app", ".bundle", ".sparsebundle"]
            .iter()
            .any(|extension| name.ends_with(extension))
        || (path
            .parent()
            .is_some_and(|parent| parent.parent().is_none())
            && matches!(
                name.as_str(),
                "windows" | "program files" | "program files (x86)" | "programdata" | "windowsapps"
            ))
}

fn scan(
    root: &Path,
    destination: &Path,
    source: bool,
    include_mac: bool,
    warnings: &mut usize,
    progress: &mut Progress,
    cancel: &Cancellation,
) -> io::Result<Scan> {
    if !source && !root.exists() {
        return Ok(Scan::default());
    }
    let allowed = |entry: &DirEntry| {
        let path = entry.path();
        if (source && path == destination) || entry.path_is_symlink() || is_reparse(entry) {
            return false;
        }
        let name = entry.file_name();
        let apple_prefixed = name.to_string_lossy().starts_with("._");
        if is_system_dir(name)
            || (apple_prefixed && (!include_mac || !entry.file_type().is_file()))
            || (!include_mac
                && (mac_rests::is_archive_dir(name) || name.eq_ignore_ascii_case(".thumbnail")))
        {
            return false;
        }
        // Program packages (.app, .bundle, Lightroom previews, system folders) hold
        // images the owning program needs; never pull pictures out of them.
        if source
            && entry.depth() > 0
            && entry.file_type().is_dir()
            && is_cleanup_protected(path)
            && !is_library(path)
        {
            return false;
        }
        !source
            || entry.depth() == 0
            || !path.parent().is_some_and(is_library)
            || (entry.file_type().is_dir() && is_original_dir(path))
    };
    let mut scan = Scan::default();
    for entry in WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(allowed)
    {
        cancel.check()?;
        match entry {
            Ok(entry) if entry.file_type().is_file() => {
                let path = entry.path();
                let apple_prefixed = entry.file_name().to_string_lossy().starts_with("._");
                let folders = || {
                    path.ancestors()
                        .skip(1)
                        .take_while(|part| part.starts_with(root))
                        .filter_map(Path::file_name)
                };
                let in_mac_dir = folders().any(mac_rests::is_archive_dir);
                if include_mac
                    && (in_mac_dir || (apple_prefixed && mac_rests::is_appledouble(path)))
                {
                    if !path.ancestors().any(is_cleanup_protected)
                        && entry.metadata().is_ok_and(|metadata| !is_link(&metadata))
                    {
                        scan.mac_files.push(entry.into_path());
                    }
                } else if include_mac
                    && folders().any(|name| name.eq_ignore_ascii_case(".thumbnail"))
                    && entry.metadata().is_ok_and(|metadata| !is_link(&metadata))
                    && !path.ancestors().any(is_cleanup_protected)
                    && metadata::is_small_png(path)
                {
                    scan.thumbnails.push(entry.into_path());
                } else if !apple_prefixed && !in_mac_dir {
                    if is_image(path) {
                        scan.images.push(entry.into_path());
                        if source {
                            progress.send(0, scan.images.len(), 0, 0, 0, false);
                        }
                    } else if source
                        && path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("xmp"))
                    {
                        scan.xmps.push(entry.into_path());
                    }
                }
            }
            Ok(entry) if source && entry.file_type().is_dir() && is_library(entry.path()) => {
                if !fs::read_dir(entry.path()).is_ok_and(|children| {
                    children.filter_map(std::result::Result::ok).any(|child| {
                        is_original_dir(&child.path())
                            && child.file_type().is_ok_and(|kind| kind.is_dir())
                    })
                }) {
                    *warnings += 1;
                    eprintln!(
                        "Hittade ingen läsbar Originals- eller Masters-mapp i {:?}",
                        entry.path()
                    );
                }
            }
            Ok(_) => {}
            Err(error) => {
                *warnings += 1;
                eprintln!("Kunde inte läsa: {error}");
            }
        }
    }
    Ok(scan)
}

fn is_reparse(_entry: &DirEntry) -> bool {
    #[cfg(windows)]
    {
        _entry.file_type().is_dir() && _entry.metadata().is_ok_and(|meta| is_link(&meta))
    }
    #[cfg(not(windows))]
    false
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn safe_dir(root: &Path, folder: &Path) -> io::Result<()> {
    for part in folder.ancestors() {
        match fs::symlink_metadata(part) {
            Ok(meta) if is_link(&meta) || !meta.is_dir() => {
                return Err(io::Error::other(format!(
                    "Osäker eller ogiltig målmapp: {}",
                    part.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if part == root {
            break;
        }
    }
    Ok(())
}

fn date_folder(date: Option<NaiveDate>, year: String) -> PathBuf {
    let folder = PathBuf::from(year);
    date.map_or_else(
        || folder.clone(),
        |d| {
            folder
                .join(d.format("%Y-%m").to_string())
                .join(d.to_string())
        },
    )
}

fn matches_index(index: &ImageIndex, size: u64, path: &Path) -> io::Result<bool> {
    for reference in index.candidates(size, path)? {
        if identical(reference, path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn identical(a: &Path, b: &Path) -> io::Result<bool> {
    let mut a = BufReader::new(File::open(a)?);
    let mut b = BufReader::new(File::open(b)?);
    loop {
        let x = a.fill_buf()?;
        let y = b.fill_buf()?;
        let n = x.len().min(y.len());
        if n == 0 {
            return Ok(x.is_empty() && y.is_empty());
        }
        if x[..n] != y[..n] {
            return Ok(false);
        }
        a.consume(n);
        b.consume(n);
    }
}

fn same_sidecars(image: &Path, sidecars: &[Sidecar]) -> io::Result<bool> {
    for sidecar in sidecars {
        let target = sidecar.target_path(image);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        }
        if !identical(&sidecar.path, &target)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn reserve_name(
    path: &Path,
    folder: &Path,
    sidecars: &[Sidecar],
    names: &mut HashSet<PathBuf>,
) -> io::Result<PathBuf> {
    'suffixes: for suffix in 0.. {
        let file_name = if suffix == 0 {
            path.file_name().unwrap().to_os_string()
        } else {
            let mut name = OsString::from(path.file_stem().unwrap());
            name.push(format!("_{suffix}"));
            if let Some(ext) = path.extension() {
                name.push(".");
                name.push(ext);
            }
            name
        };
        let candidate = folder.join(file_name);
        let mut keys = Vec::with_capacity(sidecars.len() + 1);
        for target in std::iter::once(candidate.clone()).chain(
            sidecars
                .iter()
                .map(|sidecar| sidecar.target_path(&candidate)),
        ) {
            let key = if cfg!(any(windows, target_os = "macos")) {
                PathBuf::from(target.to_string_lossy().to_lowercase())
            } else {
                target.clone()
            };
            if names.contains(&key) {
                continue 'suffixes;
            }
            if keys.contains(&key) {
                return Err(io::Error::other("Flera XMP-filer har samma målnamn."));
            }
            match fs::symlink_metadata(&target) {
                Ok(_) => continue 'suffixes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            keys.push(key);
        }
        names.extend(keys);
        return Ok(candidate);
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_duplicates_need_equal_size_and_equal_bytes() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let write = |name: &str, bytes: &[u8]| -> io::Result<PathBuf> {
            let path = dir.path().join(name);
            fs::write(&path, bytes)?;
            Ok(path)
        };
        let (a, same, other_bytes, other_size) = (
            write("a", b"abcd")?,
            write("same", b"abcd")?,
            write("other_bytes", b"abce")?,
            write("other_size", b"abcde")?,
        );
        let mut index = ImageIndex::default();
        index.insert(4, a);
        assert!(matches_index(&index, 4, &same)?);
        assert!(!matches_index(&index, 4, &other_bytes)?);
        assert!(!matches_index(&index, 5, &other_size)?);
        Ok(())
    }
}
