use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Photo,
    Screenshot,
    Meme,
}

pub fn is_image(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };

    matches!(
        extension.to_ascii_lowercase().as_str(),
        "jpg"
            | "jpeg"
            | "jpe"
            | "jfif"
            | "png"
            | "apng"
            | "gif"
            | "bmp"
            | "dib"
            | "tif"
            | "tiff"
            | "webp"
            | "heic"
            | "heif"
            | "hif"
            | "avif"
            | "jxl"
            | "jxr"
            | "wdp"
            | "hdp"
            | "jp2"
            | "jpf"
            | "jpm"
            | "jpx"
            | "jph"
            | "j2k"
            | "j2c"
            | "jpc"
            | "pict"
            | "pct"
            | "psd"
            | "psb"
            | "psdt"
            | "ai"
            | "ait"
            | "eps"
            | "epsf"
            | "eps2"
            | "eps3"
            | "svg"
            | "xcf"
            | "pcx"
            | "ico"
            | "psp"
            | "pspimage"
            | "pbm"
            | "pgm"
            | "ppm"
            | "exr"
            | "hdr"
            | "bpg"
            | "flif"
            | "dpx"
            | "pcd"
            | "pgf"
            | "dng"
            | "cr2"
            | "cr3"
            | "nef"
            | "nrw"
            | "arw"
            | "srf"
            | "sr2"
            | "raf"
            | "orf"
            | "rw2"
            | "pef"
            | "ptx"
            | "3fr"
            | "ari"
            | "bay"
            | "cap"
            | "eip"
            | "erf"
            | "fff"
            | "gpr"
            | "iiq"
            | "k25"
            | "kdc"
            | "mdc"
            | "mef"
            | "mos"
            | "mrw"
            | "obm"
            | "rwl"
            | "rwz"
            | "x3f"
    )
}

pub fn classify(
    path: &Path,
    width: Option<u32>,
    height: Option<u32>,
    camera: bool,
    screenshot_metadata: bool,
) -> Category {
    let name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_lowercase()
        .replace(['_', '-', '.'], " ");

    if name
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| matches!(word, "meme" | "memes" | "dank"))
        || name.contains("reaction image")
    {
        return Category::Meme;
    }

    if [
        "screenshot",
        "screen shot",
        "screen capture",
        "skärmdump",
        "skarmdump",
        "skärmavbild",
        "skarmavbild",
    ]
    .iter()
    .any(|term| name.contains(term))
        || screenshot_metadata
    {
        return Category::Screenshot;
    }

    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // shortcut: Format and geometry only suggest a category; add visual classification if needed.
    if !camera && let (Some(width), Some(height)) = (width, height) {
        let (long, short) = (width.max(height), width.min(height));
        let long = u64::from(long);
        let short = u64::from(short);
        let sixteen_to_ten = long * 100 >= short * 158 && long * 100 <= short * 162;
        let sixteen_to_nine = long * 100 >= short * 177 && long * 100 <= short * 180;
        let mobile = long * 100 >= short * 214 && long * 100 <= short * 224;
        if matches!(extension.as_str(), "png" | "bmp" | "webp")
            && short >= 700
            && (sixteen_to_ten || sixteen_to_nine || mobile)
        {
            return Category::Screenshot;
        }
        if matches!(extension.as_str(), "gif" | "webp")
            && (320..=768).contains(&short)
            && long * 100 <= short * 120
        {
            return Category::Meme;
        }
    }

    Category::Photo
}

#[cfg(test)]
mod tests {
    use super::{Category, classify, is_image};
    use std::path::Path;

    #[test]
    fn recognizes_images_and_classifies_conservatively() {
        assert!(is_image(Path::new("photo.CR3")));
        assert!(is_image(Path::new("screen.HEIC")));
        for path in [
            "artwork.PSD",
            "large.PSB",
            "template.PSDT",
            "vector.AI",
            "print.EPS",
            "drawing.SVG",
            "photo.JP2",
            "photo.JPX",
            "scan.JFIF",
            "poster.PICT",
            "animation.APNG",
            "image.JXR",
            "image.WDP",
            "image.HDP",
            "gimp.XCF",
            "icon.ICO",
            "screen.PCX",
        ] {
            assert!(is_image(Path::new(path)), "{path} should be recognized");
        }
        assert!(!is_image(Path::new("movie.mp4")));
        assert!(!is_image(Path::new("document.pdf")));
        assert!(!is_image(Path::new("clip.thm")));

        assert_eq!(
            classify(
                Path::new("holiday_meme.jpg"),
                Some(4032),
                Some(3024),
                true,
                false
            ),
            Category::Meme
        );
        assert_eq!(
            classify(
                Path::new("IMG_1234.jpg"),
                Some(4032),
                Some(3024),
                true,
                false
            ),
            Category::Photo
        );
        assert_eq!(
            classify(Path::new("image.png"), Some(1080), Some(1920), false, false),
            Category::Screenshot
        );
        assert_eq!(
            classify(
                Path::new("IMG_1234.jpg"),
                Some(4032),
                Some(3024),
                true,
                true
            ),
            Category::Screenshot
        );
        assert_eq!(
            classify(Path::new("image.png"), Some(1000), Some(1000), false, false),
            Category::Photo
        );
        assert_eq!(
            classify(
                Path::new("reaction.gif"),
                Some(500),
                Some(480),
                false,
                false
            ),
            Category::Meme
        );
        assert_eq!(
            classify(Path::new("wide.jpg"), Some(1920), Some(1080), false, false),
            Category::Photo
        );
        assert_eq!(
            classify(
                Path::new("poster.psd"),
                Some(1920),
                Some(1080),
                false,
                false
            ),
            Category::Photo
        );
        assert_eq!(
            classify(
                Path::new("vector.svg"),
                Some(1080),
                Some(1920),
                false,
                false
            ),
            Category::Photo
        );
    }
}
