//! File naming from a template such as `Kund-Projekt-YYMMDD-001.raw`.
//!
//! The window builds a `Spec` (blocks in a chosen order plus a running number), the worker
//! turns every picture into a new name, and a picture's XMP sidecars follow it. A new name is
//! never an existing file: numbers already taken are skipped, so no run ever swaps names.

use crate::sidecars::{Kind, Sidecar};
use crate::{Job, Transfer};
use chrono::{Datelike, NaiveDate};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const MAX_NAME: usize = 200;

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Spec {
    pub client: String,
    pub project: String,
    pub job: String,
    /// Order of the text and date blocks; the running number always comes last.
    pub order: Vec<String>,
    pub on: HashMap<String, bool>,
    /// Tokens: YYYY, YY, MMMM (month name), MM, DD. Anything else is kept as typed.
    pub date_format: String,
    pub separator: String,
    /// "lower", "upper" or "keep".
    pub ext_case: String,
    pub digits: usize,
    pub move_files: bool,
    /// Use a known client found in the original file name instead of `client`.
    pub detect_clients: bool,
    pub known_clients: Vec<String>,
    pub language: String,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            client: String::new(),
            project: String::new(),
            job: String::new(),
            order: ["client", "project", "job", "date"].map(str::to_owned).to_vec(),
            on: HashMap::new(),
            date_format: "YYMMDD".to_owned(),
            separator: "-".to_owned(),
            ext_case: "lower".to_owned(),
            digits: 3,
            move_files: false,
            detect_clients: true,
            known_clients: Vec::new(),
            language: "sv".to_owned(),
        }
    }
}

impl Spec {
    fn is_on(&self, block: &str) -> bool {
        self.on
            .get(block)
            .copied()
            .unwrap_or(block != "job")
    }

    /// Everything before the running number; empty blocks are skipped without a stray separator.
    fn prefix(&self, client: &str, date: Option<NaiveDate>) -> String {
        let parts: Vec<String> = self
            .order
            .iter()
            .filter(|block| self.is_on(block))
            .map(|block| match block.as_str() {
                "client" => clean(client),
                "project" => clean(&self.project),
                "job" => clean(&self.job),
                "date" => date
                    .map(|date| clean(&format_date(&self.date_format, date, self.language != "en")))
                    .unwrap_or_default(),
                _ => String::new(),
            })
            .filter(|part| !part.is_empty())
            .collect();
        parts.join(&clean(&self.separator))
    }
}

/// Removes characters Windows and macOS forbid in names, and edge dots and spaces.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c))
        .collect::<String>()
        .trim_matches(|c: char| c == ' ' || c == '.')
        .to_owned()
}

const SV_MONTHS: [&str; 12] = [
    "januari", "februari", "mars", "april", "maj", "juni", "juli", "augusti", "september",
    "oktober", "november", "december",
];
const EN_MONTHS: [&str; 12] = [
    "january", "february", "march", "april", "may", "june", "july", "august", "september",
    "october", "november", "december",
];

pub(crate) fn format_date(format: &str, date: NaiveDate, swedish: bool) -> String {
    let months = if swedish { SV_MONTHS } else { EN_MONTHS };
    let mut out = String::new();
    let mut rest = format;
    while let Some(next) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix("YYYY") {
            out += &format!("{:04}", date.year());
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("YY") {
            out += &format!("{:02}", date.year().rem_euclid(100));
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("MMMM") {
            out += months[date.month0() as usize];
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("MM") {
            out += &format!("{:02}", date.month());
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix("DD") {
            out += &format!("{:02}", date.day());
            rest = tail;
        } else {
            out.push(next);
            rest = &rest[next.len_utf8()..];
        }
    }
    out
}

/// A known client written as a word in the original name ("Privat-070622-002.jpg").
pub(crate) fn detect_client<'a>(stem: &str, known: &'a [String]) -> Option<&'a str> {
    stem.split(|c: char| !c.is_alphabetic())
        .filter(|token| !token.is_empty())
        .find_map(|token| {
            known
                .iter()
                .find(|name| name.to_lowercase() == token.to_lowercase())
                .map(String::as_str)
        })
}

pub(crate) struct Item<'a> {
    pub source: &'a Path,
    pub folder: PathBuf,
    pub date: Option<NaiveDate>,
    pub modified: Option<SystemTime>,
    pub sidecars: Vec<Sidecar>,
}

fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn digits(mut number: usize) -> usize {
    let mut count = 1;
    while number >= 10 {
        number /= 10;
        count += 1;
    }
    count
}

fn file_name(prefix: &str, separator: &str, number: usize, width: usize, extension: Option<&str>) -> String {
    let mut name = if prefix.is_empty() {
        format!("{number:0width$}")
    } else {
        format!("{prefix}{separator}{number:0width$}")
    };
    if let Some(extension) = extension {
        name.push('.');
        name.push_str(extension);
    }
    name
}

fn extension(path: &Path, case: &str) -> Option<String> {
    let extension = path.extension()?.to_string_lossy().into_owned();
    Some(match case {
        "upper" => extension.to_uppercase(),
        "keep" => extension,
        _ => extension.to_lowercase(),
    })
}

/// One new image path per item. Pictures sharing a folder and prefix are numbered 1, 2, 3…
/// in order of modification time, then path; the number gets more digits when the group
/// needs them. A target that already exists on disk (and is not the picture's own file) is
/// skipped, so existing numbering is kept and nothing is ever overwritten or swapped.
pub(crate) fn assign(spec: &Spec, items: &[Item]) -> io::Result<Vec<PathBuf>> {
    let separator = clean(&spec.separator);
    let mut groups: BTreeMap<(PathBuf, String), Vec<usize>> = BTreeMap::new();
    for (index, item) in items.iter().enumerate() {
        let stem = item
            .source
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let client = if spec.detect_clients {
            detect_client(&stem, &spec.known_clients).unwrap_or(&spec.client)
        } else {
            &spec.client
        };
        groups
            .entry((item.folder.clone(), spec.prefix(client, item.date)))
            .or_default()
            .push(index);
    }

    let mut taken: HashSet<String> = HashSet::new();
    let mut targets = vec![PathBuf::new(); items.len()];
    for ((folder, prefix), mut members) in groups {
        members.sort_by(|&a, &b| {
            (items[a].modified, items[a].source).cmp(&(items[b].modified, items[b].source))
        });
        let mut width = spec.digits.clamp(1, 9).max(digits(members.len()));
        'widths: loop {
            let mut local = taken.clone();
            let mut chosen = Vec::with_capacity(members.len());
            for &index in &members {
                let item = &items[index];
                let own: HashSet<String> = std::iter::once(key(item.source))
                    .chain(item.sidecars.iter().map(|sidecar| key(&sidecar.path)))
                    .collect();
                let extension = extension(item.source, &spec.ext_case);
                let mut number = 1;
                loop {
                    if digits(number) > width {
                        width += 1;
                        continue 'widths;
                    }
                    let name = file_name(&prefix, &separator, number, width, extension.as_deref());
                    if name.len() > MAX_NAME {
                        return Err(io::Error::other(format!("Namnet blir för långt: {name}")));
                    }
                    let candidate = folder.join(name);
                    let paths: Vec<PathBuf> = std::iter::once(candidate.clone())
                        .chain(item.sidecars.iter().map(|sidecar| sidecar.target_path(&candidate)))
                        .collect();
                    let free = paths.iter().all(|path| {
                        let key = key(path);
                        !local.contains(&key)
                            && (own.contains(&key) || fs::symlink_metadata(path).is_err())
                    });
                    if free {
                        local.extend(paths.iter().map(|path| key(path)));
                        chosen.push((index, candidate));
                        break;
                    }
                    number += 1;
                }
            }
            taken = local;
            for (index, candidate) in chosen {
                targets[index] = candidate;
            }
            break;
        }
    }
    Ok(targets)
}

/// Gives every job its template name. In place, jobs whose name would not change are dropped.
pub(crate) fn name_jobs(jobs: &mut Vec<Job>, spec: &Spec, in_place: bool) -> io::Result<()> {
    let kinds: Vec<Vec<Kind>> = jobs
        .iter()
        .map(|job| {
            job.sidecars
                .iter()
                .map(|sidecar| {
                    if sidecar.target == job.image.target.with_extension("xmp") {
                        Kind::Stem
                    } else {
                        Kind::FullName
                    }
                })
                .collect()
        })
        .collect();
    let targets = {
        let items: Vec<Item> = jobs
            .iter()
            .zip(&kinds)
            .map(|(job, kinds)| Item {
                source: &job.image.source,
                folder: job.image.target.parent().unwrap_or(Path::new("")).to_path_buf(),
                date: job.date_origin.map(|(_, date)| date),
                modified: job.image.stamp.modified,
                sidecars: job
                    .sidecars
                    .iter()
                    .zip(kinds)
                    .map(|(sidecar, kind)| Sidecar {
                        path: sidecar.source.clone(),
                        kind: *kind,
                    })
                    .collect(),
            })
            .collect();
        assign(spec, &items)?
    };
    for ((job, kinds), target) in jobs.iter_mut().zip(kinds).zip(targets) {
        for (sidecar, kind) in job.sidecars.iter_mut().zip(kinds) {
            sidecar.target = Sidecar {
                path: sidecar.source.clone(),
                kind,
            }
            .target_path(&target);
        }
        job.image.target = target;
    }
    if in_place {
        jobs.retain(|job| job.image.target != job.image.source);
    }
    Ok(())
}

/// Renames the picture and its sidecars as one group; a failure puts back what was done.
pub(crate) fn apply_in_place(job: &Job) -> io::Result<()> {
    let files: Vec<&Transfer> = std::iter::once(&job.image).chain(&job.sidecars).collect();
    let mut done: Vec<&Transfer> = Vec::new();
    for file in files {
        if let Err(error) = rename_one(&file.source, &file.target) {
            for earlier in done.into_iter().rev() {
                let _ = rename_one(&earlier.target, &earlier.source);
            }
            return Err(error);
        }
        done.push(file);
    }
    Ok(())
}

fn rename_one(from: &Path, to: &Path) -> io::Result<()> {
    if key(from) == key(to) && from != to {
        // Only the case changes: go through a temporary name so case-insensitive disks accept it.
        let temporary = from.with_extension(format!("dateshelf-{}", std::process::id()));
        fs::rename(from, &temporary)?;
        return fs::rename(&temporary, to).inspect_err(|_| {
            let _ = fs::rename(&temporary, from);
        });
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} finns redan", to.display()),
        ));
    }
    fs::rename(from, to)
}

/// How many files in `source` carry each known client name (names only; nothing is read).
pub(crate) fn count_clients(source: &Path, known: &[String]) -> Vec<(String, usize)> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for entry in walkdir::WalkDir::new(source)
        .same_file_system(true)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file() && crate::is_image(entry.path()))
        .take(500_000)
    {
        let stem = entry
            .path()
            .file_stem()
            .map(OsStr::to_string_lossy)
            .unwrap_or_default();
        if let Some(name) = detect_client(&stem, known) {
            *counts.entry(name).or_default() += 1;
        }
    }
    let mut found: Vec<(String, usize)> = counts
        .into_iter()
        .map(|(name, count)| (name.to_owned(), count))
        .collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(client: &str, project: &str) -> Spec {
        Spec {
            client: client.to_owned(),
            project: project.to_owned(),
            known_clients: vec!["Privat".to_owned(), "GHP".to_owned()],
            ..Spec::default()
        }
    }

    fn item<'a>(source: &'a Path, folder: &Path, day: u32, sidecars: Vec<Sidecar>) -> Item<'a> {
        Item {
            source,
            folder: folder.to_path_buf(),
            date: NaiveDate::from_ymd_opt(2026, 12, day),
            modified: None,
            sidecars,
        }
    }

    #[test]
    fn formats_dates_with_tokens_and_month_names() {
        let date = NaiveDate::from_ymd_opt(2026, 3, 7).unwrap();
        assert_eq!(format_date("YYMMDD", date, true), "260307");
        assert_eq!(format_date("YYYY-MM-DD", date, true), "2026-03-07");
        assert_eq!(format_date("DD MMMM YYYY", date, true), "07 mars 2026");
        assert_eq!(format_date("MMMM", date, false), "march");
    }

    #[test]
    fn skips_empty_blocks_without_double_separators() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 6);
        assert_eq!(spec("GHP", "Brollop").prefix("GHP", date), "GHP-Brollop-261206");
        assert_eq!(spec("Privat", "").prefix("Privat", date), "Privat-261206");
        let mut custom = spec("GHP", "Brollop");
        custom.separator = "_".into();
        custom.order = ["date", "client"].map(str::to_owned).to_vec();
        assert_eq!(custom.prefix("GHP", date), "261206_GHP");
        assert_eq!(clean("a/b:c?. "), "abc");
    }

    #[test]
    fn numbers_per_day_widens_and_keeps_extension_case() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let folder = folder.path();
        let names = ["a.CR3", "b.cr3", "c.CR3"];
        let paths: Vec<PathBuf> = names.iter().map(|name| folder.join(name)).collect();
        let mut items: Vec<Item> = paths.iter().map(|path| item(path, folder, 6, vec![])).collect();
        items.push(item(&paths[0], folder, 7, vec![]));
        let mut one = spec("GHP", "");
        one.digits = 1;
        let targets = assign(&one, &items)?;
        let names: Vec<String> = targets
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["GHP-261206-1.cr3", "GHP-261206-2.cr3", "GHP-261206-3.cr3", "GHP-261207-1.cr3"]);

        // Ten pictures on one day with one digit: the width grows to two for the whole group.
        let many: Vec<PathBuf> = (0..10).map(|n| folder.join(format!("p{n}.jpg"))).collect();
        let items: Vec<Item> = many.iter().map(|path| item(path, folder, 6, vec![])).collect();
        let targets = assign(&one, &items)?;
        assert!(targets[0].ends_with("GHP-261206-01.jpg"));
        assert!(targets[9].ends_with("GHP-261206-10.jpg"));
        Ok(())
    }

    #[test]
    fn sidecars_follow_and_taken_numbers_are_skipped() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let folder = folder.path();
        fs::write(folder.join("GHP-261206-001.cr3"), b"existing")?;
        let source = folder.join("IMG_1.CR3");
        let xmp = folder.join("IMG_1.xmp");
        let sidecar = Sidecar { path: xmp, kind: Kind::Stem };
        let items = vec![item(&source, folder, 6, vec![sidecar.clone()])];
        let targets = assign(&spec("GHP", ""), &items)?;
        assert_eq!(targets[0], folder.join("GHP-261206-002.cr3"));
        assert_eq!(sidecar.target_path(&targets[0]), folder.join("GHP-261206-002.xmp"));
        Ok(())
    }

    #[test]
    fn detects_known_clients_in_original_names() {
        let known = vec!["Privat".to_owned(), "GHP".to_owned()];
        assert_eq!(detect_client("Privat-070622-002", &known), Some("Privat"));
        assert_eq!(detect_client("ghp_0001", &known), Some("GHP"));
        assert_eq!(detect_client("IMG_4128", &known), None);
        assert_eq!(detect_client("Privatliv", &known), None);
    }

    #[test]
    fn in_place_rename_moves_the_group_and_rolls_back() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let folder = folder.path();
        let (image, xmp) = (folder.join("a.CR3"), folder.join("a.xmp"));
        fs::write(&image, b"i")?;
        fs::write(&xmp, b"x")?;
        let job = |target: &str| Job {
            image: Transfer { source: image.clone(), target: folder.join(target), stamp: crate::transfer::Stamp::read(&image).unwrap() },
            sidecars: vec![Transfer { source: xmp.clone(), target: folder.join(target).with_extension("xmp"), stamp: crate::transfer::Stamp::read(&xmp).unwrap() }],
            copy: false,
            date_origin: None,
        };
        // The sidecar target is taken, so the whole group is put back.
        fs::write(folder.join("n.xmp"), b"blocker")?;
        assert!(apply_in_place(&job("n.cr3")).is_err());
        assert!(image.exists() && xmp.exists() && !folder.join("n.cr3").exists());
        fs::remove_file(folder.join("n.xmp"))?;
        apply_in_place(&job("n.cr3"))?;
        assert!(folder.join("n.cr3").exists() && folder.join("n.xmp").exists() && !image.exists());
        Ok(())
    }
}
