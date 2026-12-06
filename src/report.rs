//! Turns the worker's plain-text report into typed rows for the window.
//!
//! The worker (`main.rs`) writes one tab-separated line per action to stdout and its
//! warnings to stderr, both into one file. This is the only place that knows that format;
//! the window receives counts and pages of rows and never parses text itself.

use serde::Serialize;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek};

/// What a row is, used for the summary tiles and the table filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    /// A picture sorted into the date folders.
    Move,
    /// A picture renamed in place.
    Rename,
    Duplicate,
    Screenshot,
    Meme,
    /// An XMP file that follows its picture.
    Xmp,
    /// Standalone XMP, Mac leftovers and thumbnails moved to their archive folders.
    Archive,
    /// An empty folder to remove.
    Folder,
    /// A folder that was kept, with the reason.
    Kept,
    /// A picture skipped (library copy already present, or not in the preview).
    Skipped,
    Warning,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Row {
    kind: Kind,
    /// True for a copy (library originals) rather than a move.
    copy: bool,
    from: String,
    to: String,
    note: String,
}

#[derive(Clone, Default, Debug, Serialize)]
pub(crate) struct Summary {
    moves: usize,
    renames: usize,
    copies: usize,
    duplicates: usize,
    screenshots: usize,
    memes: usize,
    xmp: usize,
    archive: usize,
    folders: usize,
    kept: usize,
    skipped: usize,
    warnings: usize,
    /// The first few warning texts, shown in the summary without opening the table.
    warning_samples: Vec<String>,
}

/// Parses one report line. `None` means a summary or progress line that carries no row.
pub(crate) fn parse_line(line: &str) -> Option<Row> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return None;
    }
    let mut fields = line.split('\t');
    let head = fields.next()?;
    let (a, b, c) = (
        fields.next().map(clean_path),
        fields.next().map(clean_path),
        fields.next().map(str::to_owned),
    );
    let row = |kind, copy, from: Option<String>, to: Option<String>, note: Option<String>| {
        Some(Row {
            kind,
            copy,
            from: from.unwrap_or_default(),
            to: to.unwrap_or_default(),
            note: note.unwrap_or_default(),
        })
    };
    match head {
        "FLYTTA" | "KOPIERA" => {
            let kind = classify_target(b.as_deref().unwrap_or_default());
            // The date line is the fourth field: "Datum från bildmetadata: 2008-12-09".
            row(kind, head == "KOPIERA", a, b, c)
        }
        "DÖP OM" => row(Kind::Rename, false, a, b, c),
        "DÖP OM XMP" => row(Kind::Xmp, false, a, b, None),
        "FLYTTA XMP" | "KOPIERA XMP" => row(Kind::Xmp, head.starts_with("KOPIERA"), a, b, None),
        "ARKIVERA XMP" | "ARKIVERA MAC" | "ARKIVERA MINIATYR" | "ARKIVERADE XMP"
        | "ARKIVERADE MAC" | "ARKIVERADE MINIATYR" => row(Kind::Archive, false, a, b, None),
        "TA BORT MAPP" | "TOG BORT MAPP" => row(Kind::Folder, false, a, None, b),
        "BIBLIOTEKSKOPIA FINNS REDAN" => row(Kind::Skipped, false, a, None, Some("library_copy".into())),
        "INTE I FÖRHANDSVISNINGEN" => row(Kind::Skipped, false, a, None, b),
        _ => parse_other(line),
    }
}

/// Lines without a known action word: summaries to ignore, kept-folder notices, and warnings.
fn parse_other(line: &str) -> Option<Row> {
    const IGNORED: [&str; 10] = [
        "Genomförda:",
        "Förhandsvisning, planerade:",
        "Fristående XMP:",
        "Mac-rester:",
        "Miniatyrer:",
        "Delresultat:",
        "Inga bildfiler hittades",
        "Inte med i förhandsvisningen",
        "AVBRUTEN\t",
        "Ytterligare ",
    ];
    if IGNORED.iter().any(|prefix| line.starts_with(prefix)) {
        return None;
    }
    // Example paths listed under "BEHÅLL MAPP" start with two spaces.
    if line.starts_with("BEHÅLL MAPP") || line.starts_with("  ") {
        return Some(Row {
            kind: Kind::Kept,
            copy: false,
            from: clean_path(line.trim()),
            to: String::new(),
            note: String::new(),
        });
    }
    Some(Row {
        kind: Kind::Warning,
        copy: false,
        from: line.to_owned(),
        to: String::new(),
        note: String::new(),
    })
}

fn classify_target(target: &str) -> Kind {
    let parts = || target.split(['\\', '/']);
    if parts().any(|part| part == "Dubbletter") {
        Kind::Duplicate
    } else if parts().any(|part| part == "Misstänkta screenshots") {
        Kind::Screenshot
    } else if parts().any(|part| part == "Misstänkta memes") {
        Kind::Meme
    } else {
        Kind::Move
    }
}

/// Folder lines are Rust debug strings (`"\\\\?\\E:\\x"`); plain paths pass through unchanged.
fn clean_path(raw: &str) -> String {
    let Some(inner) = raw.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) else {
        return raw.to_owned();
    };
    let unescaped = inner.replace("\\\\", "\\");
    unescaped
        .strip_prefix(r"\\?\")
        .unwrap_or(&unescaped)
        .to_owned()
}

fn rows(file: &File) -> io::Result<impl Iterator<Item = Row>> {
    let mut file = file.try_clone()?;
    file.rewind()?;
    Ok(BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|bytes| parse_line(&String::from_utf8_lossy(&bytes))))
}

pub(crate) fn summarize(file: &File) -> io::Result<Summary> {
    let mut summary = Summary::default();
    for row in rows(file)? {
        match row.kind {
            Kind::Move if row.copy => summary.copies += 1,
            Kind::Move => summary.moves += 1,
            Kind::Rename => summary.renames += 1,
            Kind::Duplicate => summary.duplicates += 1,
            Kind::Screenshot => summary.screenshots += 1,
            Kind::Meme => summary.memes += 1,
            Kind::Xmp => summary.xmp += 1,
            Kind::Archive => summary.archive += 1,
            Kind::Folder => summary.folders += 1,
            Kind::Kept => summary.kept += usize::from(row.from.starts_with("BEHÅLL")),
            Kind::Skipped => summary.skipped += 1,
            Kind::Warning => {
                summary.warnings += 1;
                if summary.warning_samples.len() < 5 {
                    summary.warning_samples.push(row.from);
                }
            }
        }
    }
    Ok(summary)
}

#[derive(Serialize)]
pub(crate) struct Page {
    total: usize,
    rows: Vec<Row>,
}

/// One page of rows, optionally limited to a kind ("all" or a kind name) and a text filter.
pub(crate) fn page(
    file: &File,
    kind: &str,
    query: &str,
    offset: usize,
    limit: usize,
) -> io::Result<Page> {
    let query = query.to_lowercase();
    let wanted = |row: &Row| {
        let kind_matches = match kind {
            "all" => true,
            // Copies are shown with the moves: the tile counts them separately.
            "move" => row.kind == Kind::Move && !row.copy,
            "copy" => row.kind == Kind::Move && row.copy,
            other => serde_json::to_value(row.kind)
                .ok()
                .and_then(|value| value.as_str().map(|name| name == other))
                .unwrap_or(false),
        };
        kind_matches
            && (query.is_empty()
                || row.from.to_lowercase().contains(&query)
                || row.to.to_lowercase().contains(&query))
    };
    let mut total = 0;
    let mut selected = Vec::new();
    for row in rows(file)?.filter(wanted) {
        if total >= offset && selected.len() < limit {
            selected.push(row);
        }
        total += 1;
    }
    Ok(Page {
        total,
        rows: selected,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn classifies_actions_by_word_and_target_folder() {
        let kind = |line: &str| parse_line(line).map(|row| row.kind);
        assert_eq!(kind("FLYTTA\tE:\\a.jpg\tE:\\2008\\2008-12\\2008-12-09\\a.jpg\tx"), Some(Kind::Move));
        assert_eq!(kind("FLYTTA\ta\tE:\\2008\\Dubbletter\\a.jpg\tx"), Some(Kind::Duplicate));
        assert_eq!(kind("KOPIERA\ta\tE:\\Misstänkta screenshots\\a.png\tx"), Some(Kind::Screenshot));
        assert_eq!(kind("FLYTTA\ta\tE:/Misstänkta memes/a.gif\tx"), Some(Kind::Meme));
        assert_eq!(kind("FLYTTA XMP\ta.xmp\tb.xmp"), Some(Kind::Xmp));
        assert_eq!(kind("DÖP OM\ta.jpg\tb.jpg\tx"), Some(Kind::Rename));
        assert_eq!(kind("DÖP OM XMP\ta.xmp\tb.xmp"), Some(Kind::Xmp));
        assert_eq!(kind("ARKIVERA MAC\ta\tb"), Some(Kind::Archive));
        assert_eq!(kind("TA BORT MAPP\t\"\\\\\\\\?\\\\E:\\\\x\"\ttom mapp"), Some(Kind::Folder));
        assert_eq!(kind("Förhandsvisning, planerade: 3. Bibliotekskopior"), None);
        assert_eq!(kind("Fel vid \"a\" → \"b\": nej"), Some(Kind::Warning));
    }

    #[test]
    fn folder_paths_are_unescaped_and_summary_counts_rows() -> io::Result<()> {
        let row = parse_line("TA BORT MAPP\t\"\\\\\\\\?\\\\E:\\\\Bilder\\\\tom\"\ttom mapp").unwrap();
        assert_eq!(row.from, "E:\\Bilder\\tom");
        let mut file = tempfile::tempfile()?;
        writeln!(file, "FLYTTA\ta\tE:\\2009\\x.jpg\td")?;
        writeln!(file, "KOPIERA\ta\tE:\\2009\\y.jpg\td")?;
        writeln!(file, "FLYTTA\ta\tE:\\2009\\Dubbletter\\z.jpg\td")?;
        writeln!(file, "Fel: något")?;
        let summary = summarize(&file)?;
        assert_eq!((summary.moves, summary.copies, summary.duplicates, summary.warnings), (1, 1, 1, 1));
        let page = page(&file, "duplicate", "", 0, 10)?;
        assert_eq!((page.total, page.rows.len()), (1, 1));
        Ok(())
    }
}
