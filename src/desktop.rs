//! Portable desktop boundary. Native dialogs select paths; the bundled Rust worker
//! alone reads, plans and moves files. The webview only receives progress and reports.

use crate::report::{self, Summary, summarize};
use crate::settings::{self, Settings};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::{Mutex, MutexGuard};
use tauri::{Manager, State};
use tauri_plugin_updater::UpdaterExt;
use tempfile::NamedTempFile;


#[derive(Debug, Serialize)]
struct CommandError {
    code: &'static str,
    detail: String,
}

impl CommandError {
    fn new(code: &'static str, detail: impl ToString) -> Self {
        Self {
            code,
            detail: detail.to_string(),
        }
    }

    fn code(code: &'static str) -> Self {
        Self::new(code, "")
    }
}

type Invoke<T> = Result<T, CommandError>;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum JobStatus {
    #[default]
    Idle,
    Running,
    Cancelling,
    PreviewReady,
    Empty,
    Complete,
    Warning,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Progress {
    phase: usize,
    found: usize,
    done: usize,
    total: usize,
    failed: usize,
    millis: usize,
}

impl Progress {
    /// The worker emits six tab-separated numbers. A malformed record cannot
    /// accidentally grant permission to apply a plan.
    fn parse(line: &[u8]) -> Option<Self> {
        let mut fields = std::str::from_utf8(line).ok()?.split('\t');
        let [phase, found, done, total, failed, millis] =
            std::array::from_fn(|_| fields.next().and_then(|value| value.parse::<usize>().ok()));
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            phase: phase?,
            found: found?,
            done: done?,
            total: total?,
            failed: failed?,
            millis: millis?,
        })
    }
}

#[derive(Clone, Default, Serialize)]
struct JobSnapshot {
    status: JobStatus,
    apply: bool,
    can_apply: bool,
    can_save: bool,
    /// Counts for the summary tiles; the rows themselves are fetched in pages.
    summary: Option<Summary>,
    progress: Option<Progress>,
}

#[derive(Default)]
struct Desktop {
    job: Option<Job>,
    snapshot: JobSnapshot,
    approved_settings: Option<Settings>,
    /// The file list the approved preview showed; apply may act only on these.
    approved_plan: Option<NamedTempFile>,
    report: Option<File>,
}

struct Job {
    child: Child,
    settings: Settings,
    report: File,
    // Keep the names alive until the worker exits. The progress read handle has
    // its own cursor so a write from the worker never changes where polling reads.
    _progress_file: NamedTempFile,
    progress_reader: File,
    progress_pending: Vec<u8>,
    completion: Option<Progress>,
    cancel_file: NamedTempFile,
    /// Written by a preview, read by an apply. Kept alive until the next run.
    plan: NamedTempFile,
    /// The naming template the worker reads at start; kept so the file outlives the run.
    _spec: Option<NamedTempFile>,
}

/// Settings as compared between a preview and its apply: saved templates and the list of
/// recent names do not change what a run does, so editing them must not void the preview.
fn comparable(settings: &Settings) -> Settings {
    let mut settings = settings.clone();
    if let Some(rename) = settings.rename.as_object_mut() {
        rename.remove("presets");
        rename.remove("recent");
    }
    settings
}

/// Renaming without moving works in the source folder alone, so no destination is needed.
fn renames_in_place(settings: &Settings) -> bool {
    settings.mode == "rename"
        && !settings
            .rename
            .get("move_files")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
}

type Session = Mutex<Desktop>;

impl Desktop {
    fn lock(session: &Session) -> Invoke<MutexGuard<'_, Self>> {
        session
            .lock()
            .map_err(|error| CommandError::new("worker_status", error))
    }

    /// The shell always launches its own executable directly. The `--` separator
    /// keeps even paths beginning with dashes out of the option parser.
    fn start(&mut self, settings: Settings, apply: bool) -> Invoke<JobSnapshot> {
        self.refresh()?;
        if self.job.is_some() {
            return Err(CommandError::code("busy"));
        }
        if settings.source.trim().is_empty()
            || (settings.target.trim().is_empty() && !renames_in_place(&settings))
        {
            return Err(CommandError::code("missing_paths"));
        }
        if apply && self.approved_settings.as_ref() != Some(&comparable(&settings)) {
            return Err(CommandError::code("preview_required"));
        }
        let plan = match apply {
            true => self
                .approved_plan
                .take()
                .ok_or_else(|| CommandError::code("preview_required"))?,
            false => NamedTempFile::new().map_err(|error| CommandError::new("worker_start", error))?,
        };
        self.approved_plan = None;
        let job = Job::spawn(settings, apply, plan)
            .map_err(|error| CommandError::new("worker_start", error))?;
        self.job = Some(job);
        self.approved_settings = None;
        self.report = None;
        self.snapshot = JobSnapshot {
            status: JobStatus::Running,
            apply,
            ..JobSnapshot::default()
        };
        Ok(self.snapshot.clone())
    }

    /// A preview is actionable only after a normal worker exit and its numeric
    /// phase-five completion record. Human report text is never parsed as a command.
    fn refresh(&mut self) -> Invoke<()> {
        let Some(job) = &mut self.job else {
            return Ok(());
        };
        job.read_progress(&mut self.snapshot.progress)?;
        let Some(exit_status) = job
            .child
            .try_wait()
            .map_err(|error| CommandError::new("worker_status", error))?
        else {
            return Ok(());
        };

        let mut job = self.job.take().expect("active job was just waited on");
        // The worker can append a final record between the first read and try_wait.
        // Never allow applying when that completion record could not be read.
        let progress_readable = job.read_progress(&mut self.snapshot.progress).is_ok();
        let completion = if progress_readable {
            job.completion
        } else {
            None
        };
        let apply = self.snapshot.apply;
        let (status, can_apply) = outcome(exit_status, completion, apply);
        self.snapshot.status = status;
        self.snapshot.can_apply = can_apply;
        if can_apply {
            self.approved_settings = Some(comparable(&job.settings));
            self.approved_plan = Some(job.plan);
        }
        self.snapshot.can_save = true;
        self.report = Some(job.report);
        let report = self
            .report
            .as_ref()
            .expect("finished job supplied a report");
        self.snapshot.summary = Some(
            summarize(report).map_err(|error| CommandError::new("report_read", error))?,
        );
        Ok(())
    }

    fn request_cancel(&mut self) -> Invoke<JobSnapshot> {
        self.refresh()?;
        if let Some(job) = &self.job
            && self.snapshot.status != JobStatus::Cancelling
        {
            // The engine checks between complete file groups. Killing the worker
            // could interrupt transfer verification and strand a partial operation.
            job.cancel_file
                .as_file()
                .set_len(1)
                .map_err(|error| CommandError::new("cancel_failed", error))?;
            self.snapshot.status = JobStatus::Cancelling;
        }
        Ok(self.snapshot.clone())
    }
}

impl Job {
    fn spawn(settings: Settings, apply: bool, plan: NamedTempFile) -> io::Result<Self> {
        let mut report = tempfile::tempfile()?;
        if let Err(error) = settings::save(&settings) {
            writeln!(report, "settings_write: {error}")?;
        }
        let in_place = renames_in_place(&settings);
        let spec_file = if settings.mode == "rename" {
            let mut spec = settings.rename.clone();
            if !spec.is_object() {
                spec = serde_json::json!({});
            }
            spec["language"] = settings.language.clone().into();
            let mut file = NamedTempFile::new()?;
            file.write_all(spec.to_string().as_bytes())?;
            file.flush()?;
            Some(file)
        } else {
            None
        };
        let progress = NamedTempFile::new()?;
        let progress_reader = progress.reopen()?;
        let cancel_file = NamedTempFile::new()?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg("--progress-file")
            .arg(progress.path())
            .arg("--cancel-file")
            .arg(cancel_file.path())
            .arg("--plan-file")
            .arg(plan.path());
        if !settings.exiftool.is_empty() {
            command.arg("--exiftool").arg(&settings.exiftool);
        }
        if let Some(spec) = &spec_file {
            command.arg("--rename-spec").arg(spec.path());
        }
        if settings.move_library && !in_place {
            command.arg("--move-library");
        }
        if settings.clean_empty && !in_place {
            command.arg("--clean-empty");
        }
        if apply {
            command.arg("--apply");
        }
        command
            .arg("--")
            .arg(&settings.source)
            .arg(if in_place { &settings.source } else { &settings.target });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW suppresses the child console in a graphical session.
            command.creation_flags(0x0800_0000);
        }
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(report.try_clone()?))
            .stderr(Stdio::from(report.try_clone()?))
            .spawn()?;
        Ok(Self {
            child,
            settings,
            report,
            _progress_file: progress,
            progress_reader,
            progress_pending: Vec::new(),
            completion: None,
            cancel_file,
            plan,
            _spec: spec_file,
        })
    }

    fn read_progress(&mut self, current: &mut Option<Progress>) -> Invoke<()> {
        self.progress_reader
            .read_to_end(&mut self.progress_pending)
            .map_err(|error| CommandError::new("progress_read", error))?;
        let Some(last_line_end) = self
            .progress_pending
            .iter()
            .rposition(|&byte| byte == b'\n')
        else {
            return Ok(());
        };
        for line in self.progress_pending[..last_line_end].split(|&byte| byte == b'\n') {
            if let Some(update) = Progress::parse(line) {
                if update.phase == 5 {
                    self.completion = Some(update);
                }
                // The window shows the completion record too: its total is the action count.
                *current = Some(update);
            }
        }
        self.progress_pending.drain(..=last_line_end);
        Ok(())
    }
}

fn outcome(exit: ExitStatus, completion: Option<Progress>, apply: bool) -> (JobStatus, bool) {
    if exit.code() == Some(2) {
        return (JobStatus::Cancelled, false);
    }
    let Some(completion) = completion else {
        return (JobStatus::Failed, false);
    };
    if exit.code().is_none_or(|code| code > 1) {
        return (JobStatus::Failed, false);
    }
    let can_apply = !apply && completion.total > 0;
    let status = if !exit.success() || completion.failed > 0 {
        JobStatus::Warning
    } else if apply {
        JobStatus::Complete
    } else if can_apply {
        JobStatus::PreviewReady
    } else {
        JobStatus::Empty
    };
    (status, can_apply)
}

#[tauri::command]
fn get_settings() -> Invoke<Settings> {
    settings::load().map_err(|error| CommandError::new("settings_read", error))
}

#[tauri::command]
fn save_settings(settings: Settings) -> Invoke<()> {
    settings::save(&settings).map_err(|error| CommandError::new("settings_write", error))
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PathKind {
    Source,
    Target,
    Exiftool,
}

#[tauri::command]
async fn pick_path(
    window: tauri::WebviewWindow,
    kind: PathKind,
    current: String,
    title: String,
) -> Invoke<Option<String>> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_parent(&window);
    let current = Path::new(&current);
    let start = if current.is_dir() {
        Some(current)
    } else {
        current.parent().filter(|path| path.is_absolute())
    };
    if let Some(directory) = start {
        dialog = dialog.set_directory(directory);
    }
    let selection = match kind {
        PathKind::Source => dialog.set_can_create_directories(false).pick_folder().await,
        PathKind::Target => dialog.set_can_create_directories(true).pick_folder().await,
        PathKind::Exiftool => dialog.pick_file().await,
    };
    match selection {
        Some(selected) => selected
            .path()
            .to_str()
            .map(|path| Some(path.to_owned()))
            .ok_or_else(|| CommandError::code("path_encoding")),
        None => Ok(None),
    }
}

/// One page of the finished report for the table, filtered by kind and text.
#[tauri::command]
fn report_rows(
    session: State<'_, Session>,
    kind: String,
    query: String,
    offset: usize,
    limit: usize,
) -> Invoke<report::Page> {
    let report = Desktop::lock(&session)?
        .report
        .as_ref()
        .ok_or_else(|| CommandError::code("report_missing"))?
        .try_clone()
        .map_err(|error| CommandError::new("report_read", error))?;
    report::page(&report, &kind, &query, offset, limit.min(500))
        .map_err(|error| CommandError::new("report_read", error))
}

/// Folder to use for a dropped path: the path itself, or the folder holding a dropped file.
#[tauri::command]
fn dir_of(path: String) -> Option<String> {
    let path = Path::new(&path);
    let dir = if path.is_dir() { path } else { path.parent()? };
    dir.to_str().map(str::to_owned)
}

fn opener() -> &'static str {
    if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// Counts files whose original name contains one of the known client names.
#[tauri::command]
async fn scan_clients(source: String, known: Vec<String>) -> Vec<(String, usize)> {
    tauri::async_runtime::spawn_blocking(move || {
        crate::rename::count_clients(Path::new(&source), &known)
    })
    .await
    .unwrap_or_default()
}

/// Opens a folder in the system file manager.
#[tauri::command]
fn open_folder(path: String) -> Invoke<()> {
    let path = Path::new(&path);
    if !path.is_dir() {
        return Err(CommandError::code("folder_missing"));
    }
    Command::new(opener())
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|error| CommandError::new("open_failed", error))
}

/// Crash report: a panic writes the backtrace here; the next start offers to send it as a GitHub issue.
fn crash_file() -> Option<PathBuf> {
    Some(settings::settings_path().ok()?.parent()?.join("crash-report.txt"))
}

/// Replaces the user profile folder so the (public) issue does not name the user.
fn anonymize(text: &str) -> String {
    match std::env::var("USERPROFILE") {
        Ok(home) if !home.is_empty() => text.replace(&home, "%USERPROFILE%").replace(&home.replace('\\', "/"), "%USERPROFILE%"),
        _ => text.to_string(),
    }
}

fn install_crash_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let report = format!(
            "Thread: {}
{}

{}",
            thread.name().unwrap_or("unnamed"),
            info,
            std::backtrace::Backtrace::force_capture()
        );
        if let Some(file) = crash_file() {
            let _ = std::fs::write(file, anonymize(&report));
        }
        default(info);
    }));
}

#[tauri::command]
fn crash_report() -> Option<String> {
    std::fs::read_to_string(crash_file()?).ok().filter(|r| !r.trim().is_empty())
}

#[tauri::command]
fn crash_clear() {
    if let Some(file) = crash_file() {
        let _ = std::fs::remove_file(file);
    }
}

/// Opens only the new-issue page of this app's own repository.
#[tauri::command]
fn open_issue_url(url: String) -> Invoke<()> {
    if !url.starts_with("https://github.com/joachimjohansson/dateshelf/issues/new?") || url.len() > 8000 {
        return Err(CommandError::code("bad_url"));
    }
    Command::new(opener())
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|error| CommandError::new("open_failed", error))
}

/// Opens the ExifTool download page in the browser (fixed address, never caller-supplied).
#[tauri::command]
fn open_exiftool_page() -> Invoke<()> {
    Command::new(opener())
        .arg("https://exiftool.org/")
        .spawn()
        .map(|_| ())
        .map_err(|error| CommandError::new("open_failed", error))
}

/// True when `path` names an existing file; the window warns when ExifTool is missing.
#[tauri::command]
fn file_exists(path: String) -> bool {
    !path.is_empty() && Path::new(&path).is_file()
}

/// Looks for ExifTool on PATH, in the usual install folders and in unpacked downloads.
#[tauri::command]
fn find_exiftool() -> Option<String> {
    let names: &[&str] = if cfg!(windows) {
        &["exiftool.exe", "exiftool(-k).exe"]
    } else {
        &["exiftool"]
    };
    let mut folders: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    // The installer puts its optional ExifTool download next to the program.
    if let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|p| p.join("exiftool"))) {
        folders.insert(0, dir);
    }
    for fixed in [
        "C:\\Program Files\\ExifTool",
        "C:\\Windows",
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/usr/bin",
    ] {
        folders.push(fixed.into());
    }
    // An unzipped download is often nested one folder deep: Downloads\exiftool-X\exiftool-X\.
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let downloads = Path::new(&home).join("Downloads");
        for entry in std::fs::read_dir(downloads).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().to_lowercase().starts_with("exiftool") {
                folders.push(entry.path());
                for inner in std::fs::read_dir(entry.path()).into_iter().flatten().flatten() {
                    folders.push(inner.path());
                }
            }
        }
    }
    folders
        .iter()
        .flat_map(|folder| names.iter().map(move |name| folder.join(name)))
        .find(|candidate| candidate.is_file())
        .and_then(|found| found.to_str().map(str::to_owned))
}

#[tauri::command]
fn start_job(session: State<'_, Session>, settings: Settings, apply: bool) -> Invoke<JobSnapshot> {
    Desktop::lock(&session)?.start(settings, apply)
}

#[tauri::command]
fn poll_job(session: State<'_, Session>) -> Invoke<JobSnapshot> {
    let mut state = Desktop::lock(&session)?;
    state.refresh()?;
    Ok(state.snapshot.clone())
}

#[tauri::command]
fn cancel_job(session: State<'_, Session>) -> Invoke<JobSnapshot> {
    Desktop::lock(&session)?.request_cancel()
}

#[tauri::command]
async fn save_report(
    window: tauri::WebviewWindow,
    session: State<'_, Session>,
    title: String,
    filename: String,
) -> Invoke<bool> {
    let report = Desktop::lock(&session)?
        .report
        .as_ref()
        .ok_or_else(|| CommandError::code("report_missing"))?
        .try_clone()
        .map_err(|error| CommandError::new("report_read", error))?;
    let Some(selection) = rfd::AsyncFileDialog::new()
        .set_parent(&window)
        .set_title(title)
        .add_filter("TXT", &["txt"])
        .set_file_name(filename)
        .save_file()
        .await
    else {
        return Ok(false);
    };
    let mut path = selection.path().to_path_buf();
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
    {
        path.set_extension("txt");
    }
    tauri::async_runtime::spawn_blocking(move || write_report(report, path))
        .await
        .map_err(|error| CommandError::new("report_write", error))?
        .map_err(|error| CommandError::new("report_write", error))?;
    Ok(true)
}

fn write_report(mut report: File, path: PathBuf) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid report path"))?;
    let mut output = NamedTempFile::new_in(directory)?;
    report.rewind()?;
    output.write_all(&[0xEF, 0xBB, 0xBF])?;
    io::copy(&mut report, &mut output)?;
    output.as_file().sync_all()?;
    output.persist(path)?;
    Ok(())
}

#[derive(Serialize)]
struct UpdateInfo {
    version: String,
}

/// Asks GitHub Releases whether a newer signed version exists.
#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Invoke<Option<UpdateInfo>> {
    let update = app
        .updater()
        .map_err(|error| CommandError::new("update_failed", error))?
        .check()
        .await
        .map_err(|error| CommandError::new("update_failed", error))?;
    Ok(update.map(|update| UpdateInfo {
        version: update.version,
    }))
}

/// Downloads, verifies (signature) and installs the update, then restarts. Never during a run.
#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Invoke<()> {
    if active_job(&app) {
        return Err(CommandError::code("busy"));
    }
    let Some(update) = app
        .updater()
        .map_err(|error| CommandError::new("update_failed", error))?
        .check()
        .await
        .map_err(|error| CommandError::new("update_failed", error))?
    else {
        return Ok(());
    };
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|error| CommandError::new("update_failed", error))?;
    app.restart()
}

fn active_job(app: &tauri::AppHandle) -> bool {
    let session = app.state::<Session>();
    let Ok(mut state) = session.lock() else {
        return true;
    };
    let _ = state.refresh();
    state.job.is_some()
}

/// Block closing the final window and platform quit commands alike until the
/// worker has completed or acknowledged cooperative cancellation.
pub(crate) fn run() -> ExitCode {
    install_crash_hook();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Session::default())
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            pick_path,
            start_job,
            poll_job,
            cancel_job,
            save_report,
            report_rows,
            dir_of,
            open_exiftool_page,
            crash_report,
            crash_clear,
            open_issue_url,
            file_exists,
            find_exiftool,
            open_folder,
            check_update,
            scan_clients,
            install_update
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && active_job(window.app_handle())
            {
                api.prevent_close();
            }
        })
        .build(tauri::generate_context!());
    match app {
        Ok(app) => {
            app.run(|handle, event| {
                if let tauri::RunEvent::ExitRequested { api, .. } = event
                    && active_job(handle)
                {
                    api.prevent_exit();
                }
            });
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_accepts_exactly_six_numbers() {
        assert_eq!(Progress::parse(b"5\t2\t2\t2\t0\t50").unwrap().phase, 5);
        assert!(Progress::parse(b"5\t2\t2\t2\t0\t50\textra").is_none());
        assert!(Progress::parse(b"5\t2\t2\t2\t\t50").is_none());
    }

    #[test]
    fn worker_can_rewrite_and_reread_an_open_plan_file() -> io::Result<()> {
        // The shell holds the plan open while the worker process writes and reads it by path.
        let plan = NamedTempFile::new()?;
        std::fs::write(plan.path(), b"{\"a\":\"\"}")?;
        assert_eq!(std::fs::read(plan.path())?, b"{\"a\":\"\"}");
        Ok(())
    }
}
