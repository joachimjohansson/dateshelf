use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) struct Progress {
    file: Option<File>,
    last: Option<(u8, Instant)>,
    started: Option<Instant>,
}

impl Progress {
    pub(crate) fn new(path: Option<&Path>) -> io::Result<Self> {
        let file = path
            .map(|path| OpenOptions::new().append(true).open(path))
            .transpose()?;
        Ok(Self {
            file,
            last: None,
            started: None,
        })
    }

    pub(crate) fn send(
        &mut self,
        phase: u8,
        found: usize,
        done: usize,
        total: usize,
        failed: usize,
        force: bool,
    ) {
        let Some(file) = &mut self.file else { return };
        let now = Instant::now();
        if self.last.is_none_or(|(previous, _)| previous != phase) {
            self.started = Some(now);
        }
        if !force
            && self.last.is_some_and(|(previous, time)| {
                previous == phase && now.duration_since(time) < Duration::from_millis(125)
            })
        {
            return;
        }
        let millis = now.duration_since(self.started.unwrap_or(now)).as_millis();
        let event = format!("{phase}\t{found}\t{done}\t{total}\t{failed}\t{millis}\n");
        let _ = file.write_all(event.as_bytes());
        self.last = Some((phase, now));
    }
}
