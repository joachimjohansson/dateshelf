use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Stem,
    FullName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sidecar {
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
}

impl Sidecar {
    pub(crate) fn target_path(&self, image_target: &Path) -> PathBuf {
        match self.kind {
            Kind::Stem => image_target.with_extension("xmp"),
            Kind::FullName => {
                let mut target = image_target.as_os_str().to_os_string();
                target.push(".xmp");
                PathBuf::from(target)
            }
        }
    }
}

pub(crate) fn associate(images: &[PathBuf], xmps: &[PathBuf]) -> HashMap<PathBuf, Vec<Sidecar>> {
    let mut by_parent_and_name: HashMap<(String, String), Vec<&PathBuf>> = HashMap::new();
    let mut by_parent_and_stem: HashMap<(String, String), Vec<&PathBuf>> = HashMap::new();

    for image in images {
        let Some(parent) = image.parent() else {
            continue;
        };
        let parent = normalize(parent);
        if let Some(filename) = image.file_name() {
            by_parent_and_name
                .entry((parent.clone(), normalize_part(filename)))
                .or_default()
                .push(image);
        }
        if let Some(stem) = image.file_stem() {
            by_parent_and_stem
                .entry((parent, normalize_part(stem)))
                .or_default()
                .push(image);
        }
    }

    let mut result: HashMap<PathBuf, Vec<Sidecar>> = HashMap::new();
    let mut occupied_targets: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    for xmp in xmps {
        if !is_xmp(xmp) {
            continue;
        }
        let (Some(parent), Some(xmp_stem)) = (xmp.parent(), xmp.file_stem()) else {
            continue;
        };
        let parent = normalize(parent);
        let full_matches = by_parent_and_name.get(&(parent.clone(), normalize_part(xmp_stem)));
        let full_match = match full_matches {
            Some(images) if images.len() == 1 => Some(images[0]),
            _ => None,
        };
        let selected = if let Some(image) = full_match {
            Some((image, Kind::FullName))
        } else if full_matches.is_some_and(|matches| !matches.is_empty()) {
            None
        } else {
            select_stem_match(by_parent_and_stem.get(&(parent, normalize_part(xmp_stem))))
                .map(|image| (image, Kind::Stem))
        };

        if let Some((image, kind)) = selected {
            let sidecar = Sidecar {
                path: xmp.clone(),
                kind,
            };
            let destination_key = normalize(&sidecar.target_path(image));
            if occupied_targets
                .entry(image.to_path_buf())
                .or_default()
                .insert(destination_key)
            {
                result.entry(image.to_path_buf()).or_default().push(sidecar);
            }
        }
    }
    result
}

pub(crate) fn orphan_candidates(
    xmps: &[PathBuf],
    check_cancel: impl Fn() -> io::Result<()>,
) -> io::Result<Vec<PathBuf>> {
    check_cancel()?;
    let mut by_directory: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for xmp in xmps {
        check_cancel()?;
        if !is_xmp(xmp)
            || xmp.ancestors().any(crate::is_cleanup_protected)
            || xmp
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("._"))
        {
            continue;
        }
        match fs::symlink_metadata(xmp) {
            Ok(metadata) if !crate::is_link(&metadata) && metadata.is_file() => {}
            Ok(_) => continue,
            Err(error) => {
                eprintln!("Behöll XMP-fil med oläsbar sökväg {xmp:?}: {error}");
                continue;
            }
        }
        if let Some(directory) = xmp.parent() {
            by_directory
                .entry(directory.to_path_buf())
                .or_default()
                .push(xmp.clone());
        }
    }

    let mut candidates = Vec::new();
    for (directory, sidecars) in by_directory {
        check_cancel()?;
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("Behöll XMP-filer i oläsbar mapp {directory:?}: {error}");
                continue;
            }
        };
        let mut sibling_names = HashSet::new();
        let mut sibling_stems = HashSet::new();
        let mut readable = true;
        for entry in entries {
            check_cancel()?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    readable = false;
                    eprintln!("Behöll XMP-filer i ofullständigt läst mapp {directory:?}: {error}");
                    break;
                }
            };
            let path = entry.path();
            let Some(name) = path.file_name() else {
                continue;
            };
            if name.to_string_lossy().starts_with("._") || is_xmp(&path) {
                continue;
            }
            sibling_names.insert(normalize_part(name));
            if let Some(stem) = path.file_stem() {
                sibling_stems.insert(normalize_part(stem));
            }
        }
        if !readable {
            continue;
        }
        for xmp in sidecars {
            check_cancel()?;
            let Some(stem) = xmp.file_stem() else {
                continue;
            };
            let stem = normalize_part(stem);
            if !sibling_names.contains(&stem) && !sibling_stems.contains(&stem) {
                candidates.push(xmp);
            }
        }
    }
    candidates.sort();
    Ok(candidates)
}

fn select_stem_match<'a>(images: Option<&Vec<&'a PathBuf>>) -> Option<&'a PathBuf> {
    let images = images?;
    if images.len() == 1 {
        return Some(images[0]);
    }
    let raws: Vec<_> = images.iter().filter(|path| is_raw(path)).collect();
    let others_are_jpegs = images
        .iter()
        .filter(|path| !is_raw(path))
        .all(|path| is_jpeg(path));
    if raws.len() == 1 && others_are_jpegs {
        Some(raws[0])
    } else {
        None
    }
}

fn is_xmp(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| normalize_part(extension) == "xmp")
}

fn is_raw(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        matches!(
            normalize_part(extension).as_str(),
            "arw"
                | "cr2"
                | "cr3"
                | "dng"
                | "erf"
                | "fff"
                | "iiq"
                | "kdc"
                | "mef"
                | "mos"
                | "mrw"
                | "nef"
                | "nrw"
                | "orf"
                | "pef"
                | "raf"
                | "raw"
                | "rw2"
                | "rwl"
                | "sr2"
                | "srf"
                | "x3f"
        )
    })
}

fn is_jpeg(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        matches!(normalize_part(extension).as_str(), "jpg" | "jpeg" | "jpe")
    })
}

fn normalize(path: &Path) -> String {
    normalize_part(path.as_os_str())
}

fn normalize_part(value: &std::ffi::OsStr) -> String {
    let value = value.to_string_lossy();
    if cfg!(windows) {
        value.to_lowercase().replace('/', "\\")
    } else {
        value.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io;

    #[test]
    fn associates_exact_names_and_unambiguous_stems() {
        let images = paths(&[
            "day/DSC_1.CR3",
            "day/DSC_1.JPG",
            "day/DSC_2.CR3",
            "other/DSC_1.CR3",
        ]);
        let xmps = paths(&[
            "day/DSC_1.CR3.xmp",
            "day/DSC_1.xmp",
            "day/DSC_2.xmp",
            "other/DSC_1.xmp",
        ]);
        let result = associate(&images, &xmps);
        let raw = &result[&PathBuf::from("day/DSC_1.CR3")];
        assert_eq!(raw.len(), 2);
        assert_eq!(raw[0].kind, Kind::FullName);
        assert_eq!(
            raw[0].target_path(Path::new("2024/DSC_1_2.CR3")),
            PathBuf::from("2024/DSC_1_2.CR3.xmp")
        );
        assert_eq!(raw[1].kind, Kind::Stem);
        assert_eq!(
            raw[1].target_path(Path::new("2024/DSC_1_2.CR3")),
            PathBuf::from("2024/DSC_1_2.xmp")
        );
        assert_eq!(result[&PathBuf::from("day/DSC_2.CR3")][0].kind, Kind::Stem);
        assert_eq!(result[&PathBuf::from("other/DSC_1.CR3")].len(), 1);
        assert!(!result.contains_key(&PathBuf::from("day/DSC_1.JPG")));
    }

    #[test]
    fn leaves_ambiguous_stems_unassigned() {
        let images = paths(&["day/IMG_1.CR2", "day/IMG_1.NEF", "day/IMG_1.JPG"]);
        let xmps = paths(&["day/IMG_1.xmp"]);
        assert!(associate(&images, &xmps).is_empty());
        let images = paths(&["day/IMG_1.CR2", "day/IMG_1.png"]);
        assert!(associate(&images, &xmps).is_empty());
    }

    #[test]
    fn orphan_candidates_preserves_any_xmp_with_a_possible_neighbor() -> io::Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let orphan = root.join("orphan.xmp");
        let raw_sidecar = root.join("raw.xmp");
        let camera_file = root.join("raw.CR3");
        let unsupported_sidecar = root.join("document.xmp");
        let unsupported_file = root.join("document.txt");
        let directory_sidecar = root.join("folder.xmp");
        let neighboring_directory = root.join("folder");
        let apple_sidecar = root.join("._hidden.xmp");
        let library = root.join("legacy.photoslibrary");
        let library_sidecar = library.join("Masters").join("ignored.xmp");
        fs::create_dir_all(&neighboring_directory)?;
        fs::create_dir_all(library_sidecar.parent().unwrap())?;
        for path in [
            &orphan,
            &raw_sidecar,
            &camera_file,
            &unsupported_sidecar,
            &unsupported_file,
            &directory_sidecar,
            &apple_sidecar,
            &library_sidecar,
        ] {
            fs::write(path, b"preserve")?;
        }
        let candidates = orphan_candidates(
            &paths(&[
                orphan.to_str().unwrap(),
                raw_sidecar.to_str().unwrap(),
                unsupported_sidecar.to_str().unwrap(),
                directory_sidecar.to_str().unwrap(),
                apple_sidecar.to_str().unwrap(),
                library_sidecar.to_str().unwrap(),
            ]),
            || Ok(()),
        )?;
        assert_eq!(candidates, vec![orphan.clone()]);
        for path in [
            &orphan,
            &raw_sidecar,
            &camera_file,
            &unsupported_sidecar,
            &unsupported_file,
            &directory_sidecar,
            &apple_sidecar,
            &library_sidecar,
        ] {
            assert!(path.exists(), "scanning must not mutate {:?}", path);
        }
        Ok(())
    }

    #[test]
    fn orphan_scan_propagates_cancellation() {
        let error = orphan_candidates(&[], || Err(io::Error::other("cancelled"))).unwrap_err();
        assert_eq!(error.to_string(), "cancelled");
    }

    fn paths(values: &[&str]) -> Vec<PathBuf> {
        values.iter().map(PathBuf::from).collect()
    }
}
