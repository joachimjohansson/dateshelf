use crate::{Job, Result, Transfer, is_link};
use std::fs::{self, File, FileTimes};
use std::io::{self, BufReader};
use std::path::Path;
use std::time::SystemTime;
use tempfile::Builder;

#[derive(PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) size: u64,
    pub(crate) modified: Option<SystemTime>,
}

impl Stamp {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_file() || is_link(&metadata) {
            return Err(io::Error::other("Källan är inte längre en vanlig fil."));
        }
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }

    pub(crate) fn check(&self, path: &Path) -> io::Result<()> {
        if *self == Self::read(path)? {
            Ok(())
        } else {
            Err(io::Error::other("Källfilen ändrades efter att den lästes."))
        }
    }
}

fn hash_file(file: File) -> io::Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut BufReader::with_capacity(128 * 1024, file), &mut hasher)?;
    Ok(hasher.finalize())
}

pub(crate) fn execute(job: &Job) -> Result<()> {
    let files = || job.sidecars.iter().chain(std::iter::once(&job.image));
    for file in files() {
        file.stamp.check(&file.source)?;
        match fs::symlink_metadata(&file.target) {
            Ok(_) => return Err(format!("Målfilen finns redan: {:?}", file.target).into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    // Publish the whole group or none of it: if any file fails, the copies already
    // made are removed again so the picture and its XMP files stay together in the source.
    let mut published: Vec<(&Transfer, Published)> = Vec::new();
    let result = (|| -> Result<()> {
        for file in files() {
            let how = publish(file, job.copy)?;
            published.push((file, how));
        }
        #[cfg(unix)]
        File::open(job.image.target.parent().unwrap())?.sync_all()?;
        if !job.copy {
            for (file, how) in &published {
                // A renamed file has no source left to compare.
                if *how != Published::Moved {
                    file.stamp.check(&file.source)?;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        // Links and copies leave the source in place, so their targets can simply go.
        // Renamed files are renamed back to where they came from.
        let stranded: Vec<_> = published
            .into_iter()
            .filter(|(file, how)| match how {
                Published::Moved => fs::rename(&file.target, &file.source).is_err(),
                _ => fs::remove_file(&file.target).is_err(),
            })
            .map(|(file, _)| &file.target)
            .collect();
        if stranded.is_empty() {
            return Err(error);
        }
        return Err(format!("{error} Kopior som inte kunde tas bort från målet: {stranded:?}").into());
    }
    if !job.copy {
        for (file, how) in &published {
            if *how == Published::Moved {
                continue;
            }
            fs::remove_file(&file.source).map_err(|error| {
                format!(
                    "Målfilen finns kvar. Källan {:?} kunde inte tas bort: {error}",
                    file.source
                )
            })?;
        }
    }
    Ok(())
}

/// How a file reached the destination, which decides how to undo or finish it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Published {
    Linked,
    Copied,
    /// Renamed on the same volume: instant, and the source is already gone.
    Moved,
}

fn publish(file: &Transfer, copy: bool) -> Result<Published> {
    file.stamp.check(&file.source)?;
    let folder = file.target.parent().unwrap();
    if !copy {
        // A hard link publishes a same-volume move without rewriting data or replacing a file.
        match fs::hard_link(&file.source, &file.target) {
            Ok(()) => return Ok(Published::Linked),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Err(error.into()),
            Err(_) => {}
        }
        // exFAT and FAT have no hard links, but a rename within one volume is just as
        // instant. Without this every move on such a disk was a full copy: three passes
        // over the data on the same spinning disk. The target is re-checked first because
        // rename would replace an existing file; the destination lock excludes this program.
        if matches!(fs::symlink_metadata(&file.target), Err(e) if e.kind() == io::ErrorKind::NotFound)
            && fs::rename(&file.source, &file.target).is_ok()
        {
            return Ok(Published::Moved);
        }
    }
    {
        let mut temp = Builder::new()
            .prefix(".dateshelf-")
            .tempfile_in(folder)?;
        // The source is hashed as it is read, so verification needs no extra read of it.
        let mut hasher = blake3::Hasher::new();
        let mut source = File::open(&file.source)?;
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let n = io::Read::read(&mut source, &mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
            io::Write::write_all(temp.as_file_mut(), &buffer[..n])?;
        }
        if hash_file(temp.reopen()?)? != hasher.finalize() {
            return Err("Den tillfälliga kopian stämmer inte med källan.".into());
        }
        file.stamp.check(&file.source)?;
        if let Some(time) = file.stamp.modified {
            temp.as_file()
                .set_times(FileTimes::new().set_modified(time))?;
        }
        temp.as_file().sync_all()?;
        temp.persist_noclobber(&file.target)?;
    }
    Ok(Published::Copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_destination_preserves_both_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let source = directory.path().join("source.jpg");
        let target = directory.path().join("target.jpg");
        fs::write(&source, b"source")?;
        fs::write(&target, b"existing")?;
        let mut job = Job {
            image: Transfer {
                stamp: Stamp::read(&source)?,
                source,
                target,
            },
            sidecars: Vec::new(),
            copy: false,
            date_origin: None,
        };
        assert!(execute(&job).is_err());
        job.copy = true;
        assert!(execute(&job).is_err());
        assert_eq!(fs::read(&job.image.source)?, b"source");
        assert_eq!(fs::read(&job.image.target)?, b"existing");
        assert_eq!(fs::read_dir(directory.path())?.count(), 2);
        Ok(())
    }

    #[test]
    fn failed_group_leaves_no_partial_copy_on_target() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let image = directory.path().join("a.jpg");
        let xmp = directory.path().join("a.xmp");
        fs::write(&image, b"image")?;
        fs::write(&xmp, b"xmp")?;
        let out = directory.path().join("out");
        fs::create_dir(&out)?;
        let transfer = |source: &Path, target: &Path| -> Result<Transfer> {
            Ok(Transfer {
                stamp: Stamp::read(source)?,
                source: source.to_path_buf(),
                target: target.to_path_buf(),
            })
        };
        // The XMP is published first. The image then fails (its target folder does
        // not exist), which must undo the already published XMP.
        let image_transfer = transfer(&image, &out.join("missing").join("a.jpg"))?;
        let job = Job {
            image: image_transfer,
            sidecars: vec![transfer(&xmp, &out.join("a.xmp"))?],
            copy: true,
            date_origin: None,
        };
        assert!(execute(&job).is_err());
        assert_eq!(fs::read_dir(&out)?.count(), 0, "partial XMP copy was left behind");
        assert!(image.exists() && xmp.exists());
        Ok(())
    }
}
