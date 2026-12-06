use crate::{is_cleanup_protected, is_link, is_reparse, is_system_dir};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;
use walkdir::WalkDir;

pub fn clean(
    source: &Path,
    destination: &Path,
    planned_moves: HashSet<&Path>,
    apply: bool,
    check_cancel: impl Fn() -> io::Result<()>,
) -> io::Result<(usize, usize)> {
    let mut empty = HashSet::new();
    let mut errors = 0;
    let mut removable = 0;
    let mut error_samples = Vec::new();
    let mut blockers: HashMap<&'static str, (usize, Vec<std::path::PathBuf>)> = HashMap::new();
    let walker = WalkDir::new(source)
        .same_file_system(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            entry.file_type().is_dir()
                && !entry.path_is_symlink()
                && !is_reparse(entry)
                && !is_cleanup_protected(entry.path())
                && !is_system_dir(entry.file_name())
                && entry.path() != destination
        });
    let mut dirs = Vec::new();
    for entry in walker {
        check_cancel()?;
        match entry {
            Ok(entry) => dirs.push(entry.into_path()),
            Err(error) => {
                errors += 1;
                if error_samples.len() < 5 {
                    error_samples.push(format!("Mappstädning: {error}"));
                }
            }
        }
    }
    for folder in dirs.into_iter().rev() {
        check_cancel()?;
        // The chosen source folder itself goes too once nothing is left in it, but never a
        // drive root, and never a folder that holds (or is) the destination.
        if destination.starts_with(&folder) || (folder == source && source.parent().is_none()) {
            continue;
        }
        match clean_folder(source, &folder, &planned_moves, &empty, apply) {
            Ok(FolderStatus::Clean { metadata_files }) => {
                let action = if apply {
                    "TOG BORT MAPP"
                } else {
                    "TA BORT MAPP"
                };
                let reason = if metadata_files == 0 {
                    "tom mapp"
                } else {
                    "endast metadata"
                };
                println!("{action}\t{folder:?}\t{reason}");
                removable += 1;
                if !apply {
                    empty.insert(folder);
                }
            }
            Ok(FolderStatus::Blocked(reason)) => {
                let (count, samples) = blockers.entry(reason).or_default();
                *count += 1;
                if samples.len() < 3 {
                    samples.push(folder);
                }
            }
            Err(error) => {
                errors += 1;
                if error_samples.len() < 5 {
                    error_samples.push(format!("Mappstädning i {folder:?}: {error}"));
                }
            }
        }
    }
    for (reason, (count, examples)) in blockers {
        eprintln!("BEHÅLL MAPP: {count} mappar innehåller {reason}.");
        for folder in examples {
            eprintln!("  {folder:?}");
        }
    }
    for message in &error_samples {
        eprintln!("{message}");
    }
    if errors > error_samples.len() {
        eprintln!(
            "Ytterligare {} fel vid mappstädning.",
            errors - error_samples.len()
        );
    }
    Ok((errors, removable))
}

fn clean_folder(
    source: &Path,
    folder: &Path,
    planned_moves: &HashSet<&Path>,
    empty: &HashSet<std::path::PathBuf>,
    apply: bool,
) -> io::Result<FolderStatus> {
    check_directory(source, folder)?;
    let mut junk = Vec::new();
    let mut blocker = None;
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        if !apply && (planned_moves.contains(path.as_path()) || empty.contains(&path)) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if disposable(&path, &metadata) {
            junk.push(path);
        } else if blocker.is_none() {
            blocker = Some(blocker_reason(&metadata));
        }
    }
    if let Some(reason) = blocker {
        return Ok(FolderStatus::Blocked(reason));
    }
    if apply {
        check_directory(source, folder)?;
        for path in &junk {
            if !disposable(path, &fs::symlink_metadata(path)?) {
                return Ok(FolderStatus::Blocked(
                    "innehållet ändrades under städningen",
                ));
            }
            remove_metadata_file(path)?;
        }
    }
    if apply {
        fs::remove_dir(folder)?;
    }
    Ok(FolderStatus::Clean {
        metadata_files: junk.len(),
    })
}

enum FolderStatus {
    Clean { metadata_files: usize },
    Blocked(&'static str),
}

fn blocker_reason(metadata: &fs::Metadata) -> &'static str {
    if metadata.is_dir() {
        "undermappar"
    } else if is_link(metadata) {
        "symboliska länkar eller omdirigeringar"
    } else {
        "andra filer, till exempel XMP"
    }
}

// The Windows branch changes only the read-only attribute.
#[cfg_attr(windows, allow(clippy::permissions_set_readonly_false))]
fn remove_metadata_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        let was_readonly = permissions.readonly();
        if was_readonly {
            permissions.set_readonly(false);
            fs::set_permissions(path, permissions)?;
        }
        if let Err(error) = fs::remove_file(path) {
            if was_readonly
                && let Ok(mut permissions) =
                    fs::metadata(path).map(|metadata| metadata.permissions())
            {
                permissions.set_readonly(true);
                let _ = fs::set_permissions(path, permissions);
            }
            return Err(error);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

fn check_directory(source: &Path, folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let device = fs::symlink_metadata(source)?.dev();
    for part in folder.ancestors() {
        let info = fs::symlink_metadata(part)?;
        if !info.is_dir() || is_link(&info) {
            return Err(io::Error::other("Sökvägen är inte längre en vanlig mapp."));
        }
        #[cfg(unix)]
        if info.dev() != device {
            return Err(io::Error::other("Sökvägen ligger på en annan volym."));
        }
        if part == source {
            return Ok(());
        }
    }
    Err(io::Error::other("Sökvägen ligger utanför källan."))
}

fn disposable(path: &Path, metadata: &fs::Metadata) -> bool {
    let name = path.file_name().unwrap_or_default();
    metadata.is_file()
        && !is_link(metadata)
        && [
            ".DS_Store",
            ".localized",
            "Thumbs.db",
            "ehthumbs.db",
            "ehthumbs_vista.db",
            "desktop.ini",
        ]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_empty_and_cache_only_folders() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let source = fs::canonicalize(temp.path())?;
        let empty = source.join("empty");
        let cache = source.join("nested/cache");
        let keep = source.join("keep");
        let picasa = source.join("picasa");
        let appledouble = source.join("appledouble");
        let library = source.join("test.photolibrary/Originals");
        let destination = source.join("protected/output");
        for folder in [
            &empty,
            &cache,
            &keep,
            &picasa,
            &appledouble,
            &library,
            &destination,
        ] {
            fs::create_dir_all(folder)?;
        }
        fs::write(cache.join(".DS_Store"), b"cache")?;
        fs::write(cache.join("Thumbs.db"), b"cache")?;
        fs::write(cache.join("ehthumbs.db"), b"cache")?;
        fs::write(cache.join("ehthumbs_vista.db"), b"cache")?;
        fs::write(cache.join("desktop.ini"), b"cache")?;
        fs::write(keep.join("metadata.xmp"), [])?;
        fs::write(keep.join(".DS_Store"), b"cache")?;
        fs::create_dir(keep.join("Thumbs.db"))?;
        fs::write(keep.join("Thumbs.db/custom.db"), b"unknown data")?;
        fs::write(picasa.join("Picasa.ini"), b"edits")?;
        fs::write(appledouble.join("._photo.jpg"), b"resource metadata")?;
        assert_eq!(
            clean(&source, &destination, HashSet::new(), false, || Ok(()))?.0,
            0
        );
        assert!(cache.join(".DS_Store").is_file() && empty.is_dir());
        assert_eq!(
            clean(&source, &destination, HashSet::new(), true, || Ok(()))?.0,
            0
        );
        assert!(!empty.exists() && !source.join("nested").exists());
        assert!(keep.join("metadata.xmp").exists());
        assert!(keep.join(".DS_Store").exists());
        assert!(keep.join("Thumbs.db").is_dir());
        assert!(picasa.join("Picasa.ini").exists());
        assert!(appledouble.join("._photo.jpg").exists());
        assert!(library.is_dir() && destination.is_dir());
        assert!(source.join("protected").is_dir());
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn removes_readonly_metadata_files() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let source = fs::canonicalize(temp.path())?;
        let destination = source.join("destination");
        let folder = source.join("folder");
        fs::create_dir(&folder)?;
        let metadata_file = folder.join("desktop.ini");
        fs::write(&metadata_file, b"metadata")?;
        let mut permissions = fs::metadata(&metadata_file)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&metadata_file, permissions)?;

        assert_eq!(
            clean(&source, &destination, HashSet::new(), true, || Ok(()))?.0,
            0
        );
        assert!(!folder.exists());
        Ok(())
    }

    #[test]
    fn disposable_names_are_exact_and_case_insensitive() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        for name in [
            ".DS_Store",
            "THUMBS.DB",
            "EhThumbs.DB",
            "EHthumbs_Vista.DB",
            "Desktop.INI",
        ] {
            let path = temp.path().join(name);
            fs::write(path, b"metadata")?;
        }
        for name in [
            "custom.db",
            "thumbs.db.bak",
            ".picasa.ini",
            "Picasa.ini",
            "._x.jpg",
        ] {
            let path = temp.path().join(name);
            fs::write(&path, b"keep")?;
            assert!(!disposable(&path, &fs::symlink_metadata(&path)?), "{name}");
        }
        for name in [
            ".DS_Store",
            "THUMBS.DB",
            "EhThumbs.DB",
            "EHthumbs_Vista.DB",
            "Desktop.INI",
        ] {
            let path = temp.path().join(name);
            assert!(disposable(&path, &fs::symlink_metadata(&path)?), "{name}");
        }
        Ok(())
    }

    #[test]
    fn folders_holding_only_empty_folders_go_including_the_source_itself() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let base = fs::canonicalize(temp.path())?;
        let destination = base.join("dest");
        let source = base.join("work");
        fs::create_dir_all(source.join("a/b/c"))?;
        fs::create_dir_all(source.join("a/d"))?;
        fs::create_dir_all(&destination)?;
        // Preview lists every level, root included, and changes nothing.
        let (errors, removable) = clean(&source, &destination, HashSet::new(), false, || Ok(()))?;
        assert_eq!((errors, removable), (0, 5));
        assert!(source.join("a/b/c").is_dir());
        let (errors, removable) = clean(&source, &destination, HashSet::new(), true, || Ok(()))?;
        assert_eq!((errors, removable), (0, 5));
        assert!(!source.exists() && destination.is_dir());

        // One real file anywhere keeps its whole chain of parents, root included.
        fs::create_dir_all(source.join("a/b"))?;
        fs::create_dir_all(source.join("x/y"))?;
        fs::write(source.join("a/b/photo.xmp"), b"x")?;
        clean(&source, &destination, HashSet::new(), true, || Ok(()))?;
        assert!(source.join("a/b/photo.xmp").exists() && !source.join("x").exists());
        Ok(())
    }
}
