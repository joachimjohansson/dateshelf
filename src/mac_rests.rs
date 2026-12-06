use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

pub(crate) fn is_archive_dir(name: &OsStr) -> bool {
    [".Spotlight-V100", ".fseventsd", ".AppleDouble", "__MACOSX"]
        .iter()
        .any(|candidate| name.eq_ignore_ascii_case(candidate))
}

pub(crate) fn is_volume_trash(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(".Trashes")
        || name.eq_ignore_ascii_case(".Trash")
        || name
            .to_str()
            .and_then(|name| name.split_once('-'))
            .is_some_and(|(prefix, suffix)| {
                prefix.eq_ignore_ascii_case(".Trash")
                    && !suffix.is_empty()
                    && suffix.bytes().all(|byte| byte.is_ascii_digit())
            })
}

pub(crate) fn is_appledouble(path: &Path) -> bool {
    if !path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("._"))
    {
        return false;
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.file_type().is_file() || crate::is_link(&metadata) {
        return false;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0; APPLEDOUBLE_MAGIC.len()];
    file.read_exact(&mut magic).is_ok() && magic == APPLEDOUBLE_MAGIC
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn recognizes_exact_archive_and_trash_directory_names() {
        for name in [
            ".Spotlight-V100",
            ".spotlight-v100",
            ".fseventsd",
            ".AppleDouble",
            "__MACOSX",
        ] {
            assert!(is_archive_dir(OsStr::new(name)), "{name}");
        }
        for name in ["Spotlight-V100", "__MACOSX-old", ".Trash"] {
            assert!(!is_archive_dir(OsStr::new(name)), "{name}");
        }
        for name in [".Trashes", ".Trash", ".trash", ".Trash-1", ".Trash-123456"] {
            assert!(is_volume_trash(OsStr::new(name)), "{name}");
        }
        for name in [".Trash-", ".Trash-12x", ".Trash-١"] {
            assert!(!is_volume_trash(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn recognizes_only_appledouble_header_on_prefixed_regular_files() -> std::io::Result<()> {
        let temp = tempfile::tempdir()?;
        let apple = temp.path().join("._photo.jpg");
        fs::write(
            &apple,
            [APPLEDOUBLE_MAGIC.as_slice(), &[0, 0, 0, 0]].concat(),
        )?;
        let ordinary = temp.path().join("._notes.txt");
        fs::write(&ordinary, b"plain hidden data")?;
        let ordinary_name = temp.path().join("photo.jpg");
        fs::write(&ordinary_name, APPLEDOUBLE_MAGIC)?;
        let directory = temp.path().join("._folder");
        fs::create_dir(&directory)?;

        assert!(is_appledouble(&apple));
        assert!(!is_appledouble(&ordinary));
        assert!(!is_appledouble(&ordinary_name));
        assert!(!is_appledouble(&directory));
        Ok(())
    }
}
