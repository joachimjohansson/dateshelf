// Window logic. The Rust side (src/desktop.rs) owns all file work; this script collects
// settings, starts/cancels runs and renders the polled snapshot, the summary tiles and
// the paged result table.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const FIELDS = ["source", "target", "exiftool"];
const CHECKS = ["clean_empty", "move_library"];
const PAGE = 200;
const TILES = ["move", "copy", "duplicate", "screenshot", "meme", "xmp", "archive", "folder", "kept", "skipped", "warning"];
const SUMMARY_KEY = { move: "moves", copy: "copies", duplicate: "duplicates", screenshot: "screenshots", meme: "memes", xmp: "xmp", archive: "archive", folder: "folders", kept: "kept", skipped: "skipped", warning: "warnings" };

let snap = { status: "idle" };
let dirty = false; // settings edited since the last preview
let pollTimer = null;
let filter = "all";
let loaded = 0;
let queryTimer = null;

/** Reads the form into the Settings shape expected by settings.rs. */
function currentSettings() {
  const s = { language: document.documentElement.lang };
  FIELDS.forEach((f) => (s[f] = $(f).value.trim()));
  CHECKS.forEach((c) => (s[c] = $(c).checked));
  return s;
}

function showError(error) {
  const code = error && error.code ? error.code : "unknown";
  const key = "err_" + code;
  $("status-text").textContent = t(key) !== key ? t(key) : t("err_generic", { code, detail: error?.detail ?? String(error) });
}

/** Formats milliseconds as "1 h 4 min", "3 min" or "40 s". */
function duration(ms) {
  const s = Math.round(ms / 1000);
  if (s >= 3600) return `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min`;
  if (s >= 60) return `${Math.round(s / 60)} min`;
  return `${Math.max(s, 1)} s`;
}

/** Phase numbers come from main.rs: 0 scan, 1 review, 2 sort, 3-4 cleanup, 5 done. */
function progressText(p) {
  if (!p) return "";
  $("bar-fill").style.transform = `scaleX(${p.phase === 0 || !p.total ? 0 : p.done / p.total})`;
  if (p.phase === 0) return t("scanning", p);
  if (p.phase === 1) return t("reviewing", p);
  if (p.phase === 2) {
    let text = t("sorting", { ...p, left: p.total - p.done });
    // Estimate only from measured pace, and only once a few images are done.
    if (p.done >= 3 && p.done < p.total) text += " · " + t("eta", { time: duration((p.millis / p.done) * (p.total - p.done)) });
    return text;
  }
  return t("cleaning");
}

const isRunning = () => snap.status === "running" || snap.status === "cancelling";
const imageCount = (s) => (s ? s.moves + s.copies + s.duplicates + s.screenshots + s.memes : 0);
const canApply = () => snap.can_apply && !dirty;

/** The three-step indicator: done / active / todo per step. */
function renderSteps() {
  let states;
  if (isRunning()) states = snap.apply ? ["done", "done", "active"] : ["done", "active", "todo"];
  else if (canApply()) states = ["done", "done", "active"];
  else if (snap.apply && (snap.status === "complete" || snap.status === "warning")) states = ["done", "done", "done"];
  else states = ["active", "todo", "todo"];
  document.querySelectorAll(".steps li").forEach((li, i) => (li.dataset.state = states[i]));
}

function renderActions() {
  const running = isRunning();
  const summary = snap.summary;
  const primary = $("primary");
  primary.hidden = running;
  primary.textContent = canApply() ? (imageCount(summary) ? t("sort_n", { n: imageCount(summary) }) : t("sort_cleanup")) : t("preview");
  $("cancel").hidden = !running;
  $("cancel").disabled = snap.status === "cancelling";
  $("save").disabled = running || !snap.can_save;
  const finished = snap.apply && (snap.status === "complete" || snap.status === "warning");
  $("open").hidden = !finished;
  document.body.classList.toggle("busy", running);
  document.querySelectorAll("input, [data-pick], #advanced summary").forEach((el) => (el.disabled = running));
}

function renderStatus() {
  const p = snap.progress;
  const messages = {
    cancelling: t("cancelling"),
    preview_ready: t("preview_ready"),
    empty: t("empty"),
    complete: t("complete"),
    warning: t("warning"),
    failed: t("failed"),
    cancelled: t("cancelled"),
  };
  if (snap.status === "running") $("status-text").textContent = progressText(p);
  else if (messages[snap.status]) $("status-text").textContent = messages[snap.status];
  else if (snap.status === "idle") $("status-text").textContent = t("idle");
  if (!isRunning()) $("bar-fill").style.transform = `scaleX(${["complete", "preview_ready", "warning"].includes(snap.status) ? 1 : 0})`;
}

/** Summary tiles: one button per non-empty kind; a click filters the table. */
function renderSummary() {
  const s = snap.summary;
  const show = s && !isRunning();
  $("summary").hidden = !show;
  $("results").hidden = !show;
  if (!show) return;
  const done = snap.apply;
  const tiles = $("tiles");
  tiles.replaceChildren();
  for (const kind of TILES) {
    const count = s[SUMMARY_KEY[kind]];
    if (!count) continue;
    const button = document.createElement("button");
    button.className = "tile";
    button.dataset.kind = kind;
    button.setAttribute("aria-pressed", filter === kind);
    const label = done && ["move", "copy", "folder"].includes(kind) ? t(`tile_${kind}_done`) : t(`tile_${kind}`);
    const number = document.createElement("strong");
    number.textContent = count.toLocaleString(document.documentElement.lang);
    const text = document.createElement("span");
    text.textContent = label;
    button.append(number, text);
    button.addEventListener("click", () => {
      filter = filter === kind ? "all" : kind;
      renderSummary();
      loadRows(true);
    });
    tiles.append(button);
  }
  const list = $("warnings");
  list.hidden = !s.warnings;
  list.replaceChildren(...s.warning_samples.map((text) => Object.assign(document.createElement("li"), { textContent: text })));
  if (s.warnings > s.warning_samples.length) {
    list.append(Object.assign(document.createElement("li"), { textContent: `+ ${s.warnings - s.warning_samples.length}` }));
  }
}

function renderRow(row) {
  const tr = document.createElement("tr");
  const kind = row.kind === "move" && row.copy ? "copy" : row.kind;
  const action = document.createElement("td");
  const pill = Object.assign(document.createElement("span"), { className: `pill ${kind}`, textContent: t(`act_${kind}`) });
  action.append(pill);
  tr.append(action);
  const cell = (text, title) => {
    const td = document.createElement("td");
    td.className = "path";
    td.title = title ?? text;
    td.textContent = text;
    return td;
  };
  if (row.kind === "warning") {
    const td = cell(row.from);
    td.colSpan = 2;
    tr.append(td);
  } else {
    const note = row.note === "library_copy" ? t("skip_library_copy") : row.note;
    tr.append(cell(row.from), cell(row.to || (row.kind === "folder" || row.kind === "skipped" ? note : ""), row.note));
  }
  return tr;
}

/** Fetches a page of rows for the current filter and search text. */
async function loadRows(reset) {
  if (reset) {
    loaded = 0;
    $("rows").replaceChildren();
  }
  try {
    const page = await invoke("report_rows", { kind: filter, query: $("query").value.trim(), offset: loaded, limit: PAGE });
    page.rows.forEach((row) => $("rows").append(renderRow(row)));
    loaded += page.rows.length;
    $("more").hidden = loaded >= page.total;
    $("filter-label").textContent = page.total ? t("showing", { shown: loaded.toLocaleString(), total: page.total.toLocaleString() }) : t("no_rows");
  } catch (e) {
    showError(e);
  }
}

function render() {
  const previous = $("summary").hidden;
  renderSteps();
  renderActions();
  renderStatus();
  renderSummary();
  if (!$("summary").hidden && (previous || loaded === 0)) loadRows(true);
}

async function poll() {
  try {
    snap = await invoke("poll_job");
    if (!isRunning()) filter = "all";
    render();
    if (isRunning()) return;
  } catch (e) {
    showError(e);
  }
  clearInterval(pollTimer);
  pollTimer = null;
}

async function start(apply) {
  try {
    filter = "all";
    loaded = 0;
    snap = await invoke("start_job", { settings: currentSettings(), apply });
    dirty = false;
    render();
    pollTimer ??= setInterval(poll, 200);
  } catch (e) {
    showError(e);
  }
}

/** Checks the ExifTool path, updates the warning banner and the settings dialog line. */
async function checkExif() {
  const path = $("exiftool").value.trim();
  const ok = await invoke("file_exists", { path }).catch(() => false);
  $("exif-warning").hidden = ok;
  $("exif-state").textContent = ok ? t("exif_ok") : path ? t("exif_bad") : t("exif_none");
  $("exif-state").classList.toggle("bad", !ok);
  return ok;
}

/** Asks the backend (GitHub Releases) for a newer version; quiet unless the user asked. */
async function checkUpdate(manual) {
  try {
    const update = await invoke("check_update");
    if (update) {
      $("update-text").textContent = t("update_found", { v: update.version });
      $("update-banner").hidden = false;
    }
    if (manual) $("update-state").textContent = update ? t("update_found", { v: update.version }) : t("update_none");
  } catch {
    if (manual) $("update-state").textContent = t("update_fail");
  }
}

function markDirty() {
  if (snap.can_apply && !dirty) {
    dirty = true;
    render();
  }
}

/** Dropping a folder (or a file inside one) fills the field under the pointer. */
async function setupDrop() {
  const webview = window.__TAURI__.webview?.getCurrentWebview?.();
  if (!webview) return;
  const fieldAt = (position) => {
    const ratio = window.devicePixelRatio || 1;
    return document.elementFromPoint(position.x / ratio, position.y / ratio)?.closest("[data-drop]");
  };
  await webview.onDragDropEvent(async ({ payload }) => {
    document.querySelectorAll("[data-drop]").forEach((el) => el.classList.remove("over"));
    if (payload.type === "over") fieldAt(payload.position)?.classList.add("over");
    if (payload.type !== "drop" || isRunning() || !payload.paths.length) return;
    const target = fieldAt(payload.position)?.dataset.drop ?? ($("source").value ? "target" : "source");
    const dir = await invoke("dir_of", { path: payload.paths[0] });
    if (dir) {
      $(target).value = dir;
      markDirty();
    }
  });
}

async function init() {
  let settings = {};
  try {
    settings = await invoke("get_settings");
  } catch (e) {
    showError(e);
  }
  FIELDS.forEach((f) => ($(f).value = settings[f] ?? ""));
  CHECKS.forEach((c) => ($(c).checked = settings[c] ?? c === "clean_empty"));
  // Show the risky option openly when it is on, so it is never a hidden surprise.
  if (settings.move_library) $("advanced").open = true;
  document.documentElement.lang = settings.language || "sv";
  applyLanguage(document.documentElement.lang);
  render();

  // First use: look for ExifTool and remember it; if none is found, open the settings once.
  if (!(await checkExif())) {
    const found = await invoke("find_exiftool").catch(() => null);
    if (found) {
      $("exiftool").value = found;
      invoke("save_settings", { settings: currentSettings() }).catch(showError);
      await checkExif();
    } else if (!localStorage.getItem("exif_asked")) {
      localStorage.setItem("exif_asked", "1");
      $("settings").showModal();
    }
  }

  checkUpdate(false);
  $("update-check").addEventListener("click", () => checkUpdate(true));
  $("update-now").addEventListener("click", async () => {
    $("update-text").textContent = t("update_installing");
    try {
      await invoke("install_update");
    } catch (e) {
      showError(e);
    }
  });
  $("open-settings").addEventListener("click", () => $("settings").showModal());
  $("exif-fix").addEventListener("click", () => $("settings").showModal());
  $("settings-close").addEventListener("click", () => {
    $("settings").close();
    invoke("save_settings", { settings: currentSettings() }).catch(showError);
  });
  $("exif-download").addEventListener("click", () => invoke("open_exiftool_page").catch(showError));
  $("exiftool").addEventListener("input", () => {
    markDirty();
    checkExif();
  });

  document.querySelectorAll("[data-lang]").forEach((button) =>
    button.addEventListener("click", () => {
      applyLanguage(button.dataset.lang);
      invoke("save_settings", { settings: currentSettings() }).catch(showError);
      render();
      if (!$("summary").hidden) loadRows(true);
    })
  );
  ["source", "target", ...CHECKS].forEach((id) => $(id).addEventListener("input", markDirty));

  document.querySelectorAll("[data-pick]").forEach((button) =>
    button.addEventListener("click", async () => {
      const kind = button.dataset.pick;
      try {
        const path = await invoke("pick_path", { kind, current: $(kind).value, title: t("pick_" + kind) });
        if (path) {
          $(kind).value = path;
          markDirty();
          if (kind === "exiftool") checkExif();
        }
      } catch (e) {
        showError(e);
      }
    })
  );

  $("primary").addEventListener("click", () => {
    if (!canApply()) return start(false);
    const n = imageCount(snap.summary);
    $("confirm-text").textContent = n ? t("confirm_sort", { n: n.toLocaleString() }) : t("confirm_cleanup");
    $("confirm").showModal();
  });
  $("confirm-yes").addEventListener("click", () => {
    $("confirm").close();
    start(true);
  });
  $("confirm-no").addEventListener("click", () => $("confirm").close());
  $("cancel").addEventListener("click", async () => {
    try {
      snap = await invoke("cancel_job");
      render();
    } catch (e) {
      showError(e);
    }
  });
  $("save").addEventListener("click", async () => {
    try {
      if (await invoke("save_report", { title: t("report_title"), filename: t("report_file") })) $("status-text").textContent = t("saved");
    } catch (e) {
      showError(e);
    }
  });
  $("open").addEventListener("click", () => invoke("open_folder", { path: $("target").value.trim() }).catch(showError));
  $("more").addEventListener("click", () => loadRows(false));
  $("query").addEventListener("input", () => {
    clearTimeout(queryTimer);
    queryTimer = setTimeout(() => loadRows(true), 200);
  });
  window.addEventListener("beforeunload", () => invoke("save_settings", { settings: currentSettings() }));
  setupDrop().catch(() => {});
}

init();
