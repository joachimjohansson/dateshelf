// Window logic. The Rust side (src/desktop.rs) owns all file work; this script collects
// settings, starts/cancels runs and renders the polled snapshot, the summary tiles and
// the paged result table.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const FIELDS = ["source", "target", "exiftool"];
const CHECKS = ["clean_empty", "move_library"];
const PAGE = 200;
const TILES = ["move", "rename", "copy", "duplicate", "screenshot", "meme", "xmp", "archive", "folder", "kept", "skipped", "warning"];
const SUMMARY_KEY = { move: "moves", rename: "renames", copy: "copies", duplicate: "duplicates", screenshot: "screenshots", meme: "memes", xmp: "xmp", archive: "archive", folder: "folders", kept: "kept", skipped: "skipped", warning: "warnings" };

let snap = { status: "idle" };
let dirty = false; // settings edited since the last preview
let pollTimer = null;
let filter = "all";
let loaded = 0;
let queryTimer = null;
let mode = "sort";

// State of the naming dialog; saved with the settings and read by the worker as the template.
const RN_DEFAULT = {
  client: "", project: "", job: "",
  order: ["client", "project", "job", "date"],
  on: { client: true, project: true, job: false, date: true },
  date_format: "YYMMDD", separator: "-", ext_case: "lower", digits: 3,
  move_files: false, detect_clients: true,
  recent: { client: [], project: [], job: [] }, presets: [],
};
const RN_PRESET_KEYS = ["client", "project", "job", "order", "on", "date_format", "separator", "ext_case", "digits", "move_files", "detect_clients"];
let rn = structuredClone(RN_DEFAULT);
const MONTHS = {
  sv: ["januari", "februari", "mars", "april", "maj", "juni", "juli", "augusti", "september", "oktober", "november", "december"],
  en: ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"],
};
const pad2 = (n) => String(n).padStart(2, "0");

/** Clients the window recognises in original names: always Privat, plus those used before. */
function knownClients() {
  return [...new Set(["Privat", ...rn.recent.client, rn.client].map((s) => s.trim()).filter(Boolean))];
}

const cleanName = (s) => s.replace(/[<>:"/\\|?*\x00-\x1f]/g, "").replace(/^[ .]+|[ .]+$/g, "");

/** Same rules as src/rename.rs, only used to show an example; the worker decides the real names. */
function exampleName() {
  const d = new Date(2026, 11, 6);
  const lang = document.documentElement.lang === "en" ? "en" : "sv";
  const date = rn.date_format.replace(/YYYY|YY|MMMM|MM|DD/g, (tok) =>
    ({ YYYY: String(d.getFullYear()), YY: pad2(d.getFullYear() % 100), MMMM: MONTHS[lang][d.getMonth()], MM: pad2(d.getMonth() + 1), DD: pad2(d.getDate()) })[tok]);
  const texts = { client: rn.client, project: rn.project, job: rn.job, date };
  const sep = cleanName(rn.separator);
  const parts = rn.order.filter((k) => rn.on[k]).map((k) => cleanName(texts[k] ?? "")).filter(Boolean);
  const number = "1".padStart(Math.max(1, rn.digits), "0");
  const ext = { lower: "cr3", upper: "CR3", keep: "CR3" }[rn.ext_case] ?? "cr3";
  return `${[...parts, number].join(parts.length ? sep : "")}.${ext}`;
}

/** Reads the form into the Settings shape expected by settings.rs. */
function currentSettings() {
  const s = { language: document.documentElement.lang, mode, rename: { ...rn, known_clients: knownClients() } };
  FIELDS.forEach((f) => (s[f] = $(f).value.trim()));
  CHECKS.forEach((c) => (s[c] = $(c).checked));
  return s;
}

// A panic leaves crash-report.txt; the next start offers to send it as a GitHub issue.
async function offerCrashReport() {
  let report;
  try { report = await invoke("crash_report"); } catch { return; }
  if (!report || document.querySelector("dialog[open]")) return;
  $("crash-body").value = report;
  $("crash-dlg").showModal();
}
const closeCrash = () => { invoke("crash_clear").catch(() => {}); $("crash-dlg").close(); };
$("crash-close").addEventListener("click", closeCrash);
$("crash-dlg").addEventListener("cancel", () => invoke("crash_clear").catch(() => {}));
$("crash-send").addEventListener("click", async () => {
  const version = (await window.__TAURI__.app?.getVersion?.().catch(() => "?")) ?? "?";
  const note = $("crash-note").value.trim();
  const head = (note ? note + "\n\n" : "") + "Dateshelf " + version + ", " + navigator.userAgent + "\n\n";
  const fence = "```";
  const url = (r) => "https://github.com/joachimjohansson/dateshelf/issues/new?title=" + encodeURIComponent("Crash in Dateshelf " + version) + "&body=" + encodeURIComponent(head + fence + "\n" + r + "\n" + fence);
  let r = $("crash-body").value;
  while (url(r).length > 7000 && r.length > 200) r = r.slice(0, Math.floor(r.length * 0.8)) + "\n… (truncated)";
  try { await invoke("open_issue_url", { url: url(r) }); } catch (e) { return showError(e); }
  closeCrash();
});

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
const imageCount = (s) => (s ? s.moves + s.renames + s.copies + s.duplicates + s.screenshots + s.memes : 0);
const renamesInPlace = () => mode === "rename" && !rn.move_files;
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
  primary.textContent = canApply()
    ? imageCount(summary)
      ? t(renamesInPlace() ? "sort_rename_n" : "sort_n", { n: imageCount(summary) })
      : t("sort_cleanup")
    : t("preview");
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
    const label = done && ["move", "rename", "copy", "folder"].includes(kind) ? t(`tile_${kind}_done`) : t(`tile_${kind}`);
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

/** Shows the mode switch state, the current example name and hides the target when not needed. */
function renderMode() {
  document.querySelectorAll("[data-mode]").forEach((b) => b.setAttribute("aria-pressed", b.dataset.mode === mode));
  $("rename-bar").hidden = mode !== "rename";
  $("target-field").hidden = renamesInPlace();
  $("rn-example").textContent = exampleName();
  $("advanced").hidden = renamesInPlace();
}

function render() {
  const previous = $("summary").hidden;
  renderMode();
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
    if (mode === "rename") remember();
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

function chip(text, onClick) {
  const button = Object.assign(document.createElement("button"), { className: "chip", textContent: text, type: "button" });
  button.addEventListener("click", onClick);
  return button;
}

const persist = () => invoke("save_settings", { settings: currentSettings() }).catch(showError);

/** The pictures' template changed: refresh the examples and require a new preview. */
function changed() {
  markDirty();
  $("rn-live").textContent = exampleName();
  $("rn-example").textContent = exampleName();
}

function remember() {
  for (const key of ["client", "project", "job"]) {
    const value = rn[key].trim();
    if (value) rn.recent[key] = [value, ...rn.recent[key].filter((v) => v !== value)].slice(0, 8);
  }
}

function moveBlock(i, delta) {
  [rn.order[i], rn.order[i + delta]] = [rn.order[i + delta], rn.order[i]];
  renderBlocks();
  changed();
}

function renderBlocks() {
  const list = $("rn-blocks");
  list.replaceChildren();
  rn.order.forEach((key, i) => {
    const li = document.createElement("li");
    const box = Object.assign(document.createElement("input"), { type: "checkbox", checked: !!rn.on[key] });
    box.addEventListener("change", () => {
      rn.on[key] = box.checked;
      changed();
    });
    const name = Object.assign(document.createElement("span"), { textContent: t("rn_block_" + key) });
    const up = Object.assign(document.createElement("button"), { className: "ghost small", textContent: "↑", title: t("rn_up"), disabled: i === 0 });
    const down = Object.assign(document.createElement("button"), { className: "ghost small", textContent: "↓", title: t("rn_down"), disabled: i === rn.order.length - 1 });
    up.addEventListener("click", () => moveBlock(i, -1));
    down.addEventListener("click", () => moveBlock(i, 1));
    li.append(box, name, up, down);
    list.append(li);
  });
  const seq = document.createElement("li");
  seq.className = "fixed";
  seq.textContent = `${t("rn_seq")} (${"1".padStart(rn.digits, "0")})`;
  list.append(seq);
}

function renderPresets(selected = "") {
  const select = $("rn-preset");
  select.replaceChildren(new Option("—", ""), ...rn.presets.map((p) => new Option(p.name, p.name)));
  select.value = selected;
}

function renderRename() {
  for (const key of ["client", "project", "job"]) {
    const id = "rn-" + key;
    $(id).value = rn[key];
    $(id + "-list").replaceChildren(...rn.recent[key].map((value) => new Option(value, value)));
    $(id + "-chips").replaceChildren(
      ...rn.recent[key].slice(0, 6).map((value) =>
        chip(value, () => {
          rn[key] = value;
          renderRename();
          changed();
        })
      )
    );
  }
  $("rn-date").value = rn.date_format;
  $("rn-sep").value = rn.separator;
  $("rn-ext").value = rn.ext_case;
  $("rn-digits").value = rn.digits;
  $("rn-detect").checked = rn.detect_clients;
  $("rn-move").checked = rn.move_files;
  renderBlocks();
  renderPresets($("rn-preset").value);
  $("rn-live").textContent = exampleName();
}

/** Known clients that occur in the original names of the chosen folder (names only). */
async function refreshFound() {
  const box = $("rn-found");
  box.replaceChildren();
  const source = $("source").value.trim();
  if (!rn.detect_clients || !source) return;
  try {
    const found = await invoke("scan_clients", { source, known: knownClients() });
    for (const [name, n] of found) {
      box.append(
        chip(t("rn_found", { name, n: n.toLocaleString() }), () => {
          rn.client = name;
          renderRename();
          changed();
        })
      );
    }
  } catch {
    // Detection is a convenience; the template still works without it.
  }
}

function setupRename() {
  document.querySelectorAll("[data-mode]").forEach((button) =>
    button.addEventListener("click", () => {
      mode = button.dataset.mode;
      markDirty();
      render();
      persist();
    })
  );
  $("open-rename").addEventListener("click", () => {
    renderRename();
    $("rename").showModal();
    refreshFound();
  });
  $("rename-close").addEventListener("click", () => {
    $("rename").close();
    render();
    persist();
  });
  for (const key of ["client", "project", "job"]) {
    $("rn-" + key).addEventListener("input", (e) => {
      rn[key] = e.target.value;
      changed();
    });
  }
  const bind = (id, apply) => $(id).addEventListener("input", (e) => {
    apply(e.target);
    changed();
    renderBlocks();
  });
  bind("rn-date", (el) => (rn.date_format = el.value));
  bind("rn-sep", (el) => (rn.separator = el.value));
  bind("rn-ext", (el) => (rn.ext_case = el.value));
  bind("rn-digits", (el) => (rn.digits = Math.min(9, Math.max(1, Number.parseInt(el.value, 10) || 3))));
  $("rn-detect").addEventListener("change", (e) => {
    rn.detect_clients = e.target.checked;
    changed();
    refreshFound();
  });
  $("rn-move").addEventListener("change", (e) => {
    rn.move_files = e.target.checked;
    changed();
    render();
  });
  document.querySelectorAll("[data-token]").forEach((button) =>
    button.addEventListener("click", () => {
      rn.date_format += button.dataset.token;
      $("rn-date").value = rn.date_format;
      changed();
    })
  );
  $("rn-preset").addEventListener("change", (e) => {
    const preset = rn.presets.find((p) => p.name === e.target.value);
    if (!preset) return;
    for (const key of RN_PRESET_KEYS) if (preset[key] !== undefined) rn[key] = structuredClone(preset[key]);
    renderRename();
    changed();
  });
  $("rn-preset-save").addEventListener("click", () => {
    const name = $("rn-preset-name").value.trim() || $("rn-preset").value;
    if (!name) return;
    const preset = { name };
    for (const key of RN_PRESET_KEYS) preset[key] = structuredClone(rn[key]);
    rn.presets = [...rn.presets.filter((p) => p.name !== name), preset];
    $("rn-preset-name").value = "";
    renderPresets(name);
    persist();
  });
  $("rn-preset-delete").addEventListener("click", () => {
    rn.presets = rn.presets.filter((p) => p.name !== $("rn-preset").value);
    renderPresets();
    persist();
  });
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
  mode = settings.mode === "rename" ? "rename" : "sort";
  const saved = settings.rename && typeof settings.rename === "object" ? settings.rename : {};
  rn = { ...structuredClone(RN_DEFAULT), ...saved };
  rn.on = { ...RN_DEFAULT.on, ...(saved.on || {}) };
  rn.recent = { ...RN_DEFAULT.recent, ...(saved.recent || {}) };
  rn.presets = Array.isArray(saved.presets) ? saved.presets : [];
  delete rn.known_clients;
  setupRename();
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
  offerCrashReport();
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
    $("confirm-text").textContent = n ? t(renamesInPlace() ? "confirm_rename" : "confirm_sort", { n: n.toLocaleString() }) : t("confirm_cleanup");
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
