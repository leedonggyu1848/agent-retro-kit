"use strict";

const token = new URLSearchParams(location.search).get("token") || "";
const byId = (id) => document.getElementById(id);
let generation = 0;
let targets = [];
let previewPath = "";
let filePath = "";
const review = document.getElementById("review");
const detail = document.getElementById("proposal-detail");
const reviewResult = document.getElementById("review-result");
let selectedId = null;

async function api(path, selection) {
  const headers = { "X-Ark-Token": token };
  const options = { headers, cache: "no-store" };
  if (selection) {
    headers["Content-Type"] = "application/json";
    options.method = "POST";
    options.body = JSON.stringify(selection);
  }
  const response = await fetch(path, options);
  const data = await response.json();
  if (!response.ok) {
    throw Object.assign(new Error(data.error || response.statusText), { status: response.status, hint: data.hint });
  }
  return data;
}

function submissionTime(seconds) {
  const date = new Date(seconds * 1000);
  return seconds == null || Number.isNaN(date.getTime())
    ? "unknown"
    : date.toISOString().replace("T", " ").replace(".000Z", "");
}

const targetApi = (path) => api("/api/targets/" + encodeURIComponent(path));
const proposalApi = (id) => api("/api/proposals/" + encodeURIComponent(id));
const positions = (proposal) => proposal.current_ranges ?? proposal.ranges;
let currentFile = null;
let selectionVersion = 0;

function sourceLines(source) {
  if (!source) return [];
  const lines = source.split(/\r?\n/);
  if (lines.at(-1) === "") lines.pop();
  return lines;
}

// Insertions use the gap after 'start'. At the top of a file the first line is its anchor.
function lineMarks(proposals, lineCount) {
  const marks = new Map();
  for (const proposal of proposals) {
    if (proposal.new_file) continue;
    const touched = new Set();
    for (const { start, length } of positions(proposal)) {
      const first = Math.max(1, start);
      const last = Math.min(lineCount, first + Math.max(1, length) - 1);
      for (let n = first; n <= last; n++) touched.add(n);
    }
    for (const n of touched) {
      const mark = marks.get(n) || { count: 0, stale: false };
      mark.count++;
      mark.stale ||= proposal.stale;
      marks.set(n, mark);
    }
  }
  return marks;
}

function renderSource(panel, source, proposals, errorLine, emptyText) {
  const lines = sourceLines(source);
  const marks = lineMarks(proposals, lines.length);
  const fragment = document.createDocumentFragment();
  for (const [index, content] of lines.entries()) {
    const number = index + 1;
    const row = element("div", null, "source-line");
    row.dataset.line = number;
    row.tabIndex = -1;
    const gutter = element("span", number, "line-no");
    gutter.setAttribute("aria-label", "Line " + number);
    row.append(gutter, element("code", content || " "));
    const mark = marks.get(number);
    const labels = [];
    if (mark) labels.push(proposalCount(mark.count));
    if (mark?.stale) labels.push("⚠ stale");
    if (errorLine === number) labels.push("⚠ parse error");
    if (labels.length) {
      row.classList.add(mark?.stale || errorLine === number ? "flagged" : "marked");
      row.append(element("span", labels.join(" · "), "line-note"));
    }
    fragment.append(row);
  }
  panel.replaceChildren(lines.length ? fragment : element("p", emptyText, "empty"));
}

function overlaps(left, right) {
  // In zero-based, half-open coordinates an insertion also touches either boundary.
  const start = range => range.start - (range.length ? 1 : 0);
  const leftEnd = start(left) + left.length;
  const rightEnd = start(right) + right.length;
  if (left.length && right.length) return start(left) < rightEnd && start(right) < leftEnd;
  return start(left) <= rightEnd && start(right) <= leftEnd;
}

function selectedProposal() {
  return currentFile?.proposals.find(p => p.id === selectedId);
}

function jumpLine() {
  const proposal = selectedProposal();
  const range = proposal && !proposal.new_file && positions(proposal)[0];
  return range ? byId("file-source").querySelector('[data-line="' + Math.max(1, range.start) + '"]') : null;
}

function renderQueue(file) {
  const nodes = file.proposals.map(p => {
    const item = element("li");
    const button = element("button");
    button.type = "button";
    button.dataset.id = p.id;
    button.append(element("strong", p.title));
    const state = p.stale ? "⚠ Stale" : p.new_file ? "New file" : "Pending";
    button.append(element("span", state + " · " + p.id.slice(0, 8), p.stale ? "stale-text" : "note"));
    button.addEventListener("click", () => selectProposal(p.id));
    item.append(button);
    return item;
  });
  byId("proposals").replaceChildren(...nodes);
}

function proposalsOverlap(selected, other) {
  if (selected.new_file || other.new_file) return false;
  const ranges = selected.base_group === other.base_group ? p => p.ranges : positions;
  return ranges(selected).some(left => ranges(other).some(right => overlaps(left, right)));
}

function renderDiff(diff) {
  const panel = byId("proposal-diff");
  if (!diff) {
    panel.textContent = "No changes.";
    return;
  }
  const fragment = document.createDocumentFragment();
  const lines = diff.split("\n");
  for (const [index, line] of lines.entries()) {
    let style = "";
    if (index > 1 && line.startsWith("+")) style = "diff-add";
    if (index > 1 && line.startsWith("-")) style = "diff-remove";
    fragment.append(element("span", line + (index < lines.length - 1 ? "\n" : ""), style));
  }
  panel.replaceChildren(fragment);
}

async function selectProposal(id, focusChoice = false) {
  const request = ++selectionVersion;
  const version = generation;
  selectedId = id;
  detail.hidden = true;
  for (const button of byId("proposals").querySelectorAll("button")) {
    if (button.dataset.id === id) {
      button.setAttribute("aria-current", "true");
      if (focusChoice) button.focus();
    } else button.removeAttribute("aria-current");
  }
  byId("jump").hidden = !jumpLine();
  byId("detail-status").textContent = id ? "Loading proposal…" : "No proposal selected.";
  if (!id) return;
  try {
    const p = await proposalApi(id);
    if (request !== selectionVersion || generation !== version) return;
    byId("proposal-title").textContent = p.title;
    byId("proposal-id").textContent = p.id;
    byId("proposal-state").textContent =
      [p.status, p.new_file && "new file", p.edited && "edited", selectedProposal().stale && "⚠ stale"].filter(Boolean).join(" · ");
    byId("proposal-submitted").textContent = submissionTime(p.submitted_at);
    byId("proposal-reason").textContent = p.reason;
    renderDiff(p.diff);
    const warning = byId("overlap");
    const other = currentFile.proposals.filter(other => other.id !== id);
    let message = "";
    if (p.new_file && currentFile.exists) message = "This path already exists. Review the current file before merging.";
    else if (p.new_file && other.some(entry => entry.new_file)) message = "These proposals create the same file. Only one can create it.";
    else if (other.some(entry => proposalsOverlap(selectedProposal(), entry))) {
      message = "Overlapping changes. Merging one proposal may require rebasing the other.";
    }
    warning.textContent = message;
    warning.hidden = !message;
    if (message) byId("merge").setAttribute("aria-describedby", warning.id);
    else byId("merge").removeAttribute("aria-describedby");
    byId("proposal-actions").hidden = !["pending", "applying"].includes(p.status);
    byId("detail-status").textContent = "";
    detail.hidden = false;
  } catch (error) {
    if (request === selectionVersion && generation === version) byId("detail-status").textContent = error.message;
  }
}

async function loadFile(version, preferredId) {
  review.disabled = true;
  detail.hidden = true;
  try {
    const file = await targetApi(filePath);
    if (version !== generation) return;
    currentFile = file;
    const pending = file.proposals.length;
    byId("status").textContent = pending ? pending + " pending · Submission order" : "No pending proposals.";
    const empty = file.exists ? "This file is empty." : "No file at this path.";
    renderSource(byId("file-source"), file.body, file.proposals, null, empty);
    renderQueue(file);
    byId("back-overview").hidden = pending !== 0;
    const commands = file.proposals.filter(p => p.stale).map(p => "ark rebase " + p.id);
    byId("commands").textContent = commands.join("\n");
    byId("rebase").hidden = !commands.length;
    byId("copy-status").textContent = "";
    const selection = file.proposals.find(p => p.id === preferredId) || file.proposals[0];
    await selectProposal(selection?.id ?? null);
  } catch (error) {
    if (generation !== version) return;
    currentFile = null;
    selectedId = null;
    byId("status").textContent = "Could not load file: " + error.message;
    for (const id of ["proposals", "file-source", "detail-status"]) byId(id).replaceChildren();
    for (const id of ["rebase", "jump", "back-overview"]) byId(id).hidden = true;
  } finally {
    if (generation === version) review.disabled = false;
  }
}

async function processProposal(action) {
  if (review.disabled || !selectedId || detail.hidden || byId("proposal-actions").hidden) return;
  const version = generation;
  const id = selectedId;
  const before = currentFile.proposals.length;
  review.disabled = true;
  reviewResult.textContent = action === "merge" ? "Merging…" : "Rejecting…";
  let message;
  let success = false;
  try {
    ({ message } = await api("/api/proposals/" + action, { id }));
    success = true;
  } catch (error) {
    message = "Could not " + action + " proposal: " + error.message;
    if (error.status === 409 && error.hint) message += "\n" + error.hint;
  }
  if (version !== generation) return;
  await loadFile(version, id);
  if (version !== generation) return;
  reviewResult.textContent = success && currentFile
    ? message + "\n" + filePath + " pending " + before + " → " + currentFile.proposals.length
    : message;
  reviewResult.focus();
}

async function copyCommands() {
  if (byId("rebase").hidden || review.disabled) return;
  const version = generation;
  try {
    await navigator.clipboard.writeText(byId("commands").textContent);
    if (generation === version) byId("copy-status").textContent = "Copied.";
  } catch {
    if (generation === version) byId("copy-status").textContent = "Copy unavailable. Select and copy the commands above.";
  }
}

function element(tag, value, className) {
  const node = document.createElement(tag);
  if (value != null) node.textContent = value;
  if (className) node.className = className;
  return node;
}

function link(label, href) {
  const node = element("a", label);
  node.href = href;
  return node;
}

function fileUrl(path) {
  return "#/file/" + path.split("/").map(encodeURIComponent).join("/");
}

const kindLabel = { instruction: "Instruction", skill: "Skill", new_skill: "New skill" };
const series = [
  { key: "merged_30d", label: "Merged", color: "merged" },
  { key: "rejected_30d", label: "Rejected", color: "rejected" },
  { key: "pending", label: "Pending", color: "pending" },
];
const activityCount = (file) => file.pending + file.merged_30d + file.rejected_30d;
const allTimeCount = (file) => file.pending + file.merged + file.rejected;

function proposalCount(count) {
  return count === 1 ? "1 proposal" : count + " proposals";
}

function preview(file) {
  previewPath = file.path;
  const panel = byId("preview");
  const heading = element("h3");
  heading.append(link(file.path, fileUrl(file.path)));
  const counts = element("dl", null, "preview-counts");
  for (const { key, label } of series) {
    const group = element("div");
    group.append(element("dt", label), element("dd", file[key]));
    counts.append(group);
  }
  panel.replaceChildren(element("p", kindLabel[file.kind], "kind"), heading, counts);
  if (file.pending_titles.length) {
    const titles = element("ul");
    for (const title of file.pending_titles) titles.append(element("li", title));
    panel.append(element("h4", "Pending proposals"), titles);
  }
}

function chartRow(file, maximum) {
  const row = element("li");
  const anchor = link("", fileUrl(file.path));
  anchor.setAttribute("aria-label", [file.path, ...series.map(({ key, label }) => file[key] + " " + label)].join(", "));
  const caption = element("span", null, "bar-caption");
  caption.append(element("code", file.path), element("strong", activityCount(file)));
  const track = element("span", null, "track");
  for (const { key, color } of series) {
    if (!file[key]) continue;
    const segment = element("span", null, color);
    segment.style.width = (100 * file[key] / maximum) + "%";
    track.append(segment);
  }
  anchor.append(caption, track);
  anchor.addEventListener("mouseenter", () => preview(file));
  anchor.addEventListener("focus", () => preview(file));
  row.append(anchor);
  return row;
}

function tableRow(file) {
  const row = element("tr");
  const path = element("th");
  path.scope = "row";
  path.append(link(file.path, fileUrl(file.path)));
  row.append(path);
  const decided = file.merged_30d + file.rejected_30d;
  const rate = decided ? Math.round(100 * file.rejected_30d / decided) + "%" : "—";
  const latest = file.latest_submitted_at == null && !allTimeCount(file) ? "—" : submissionTime(file.latest_submitted_at);
  for (const value of [kindLabel[file.kind], file.pending, file.merged_30d, file.rejected_30d, rate, latest]) {
    row.insertCell().textContent = value;
  }
  return row;
}

function renderFiles() {
  const query = byId("file-search").value.trim().toLowerCase();
  const files = targets.filter((file) => file.path.toLowerCase().includes(query));
  const hasPending = targets.some((file) => file.pending > 0);
  const chartFiles = hasPending ? files : files.filter((file) => activityCount(file) > 0);
  const maximum = chartFiles.length ? activityCount(chartFiles[0]) : 0;
  byId("bars").replaceChildren(...chartFiles.map((file) => chartRow(file, maximum)));
  byId("activity").hidden = !chartFiles.length;
  if (chartFiles.length) preview(chartFiles.find((file) => file.path === previewPath) || chartFiles[0]);
  byId("targets").tBodies[0].replaceChildren(...files.map(tableRow));

  const messages = [];
  if (!hasPending) messages.push("No pending proposals.");
  if (!files.length) messages.push(query ? "No matching files." : "No target files.");
  else if (!chartFiles.length) messages.push("No activity in the last 30 days.");
  else if (query) messages.push(files.length + " matching files.");
  byId("map-status").textContent = messages.join(" ");
}

async function loadMap(version) {
  const search = byId("file-search");
  search.value = "";
  byId("skeleton").hidden = false;
  byId("activity").hidden = true;
  byId("map-status").textContent = "Loading file activity…";
  byId("targets").tBodies[0].replaceChildren();
  for (const id of ["pending-count", "decisions-count", "top-file"]) byId(id).textContent = "…";
  for (const id of ["pending-files", "decision-split", "top-count"]) byId(id).textContent = "";
  targets = [];
  try {
    const data = await api("/api/targets");
    if (version !== generation) return;
    targets = data.targets.sort((a, b) => activityCount(b) - activityCount(a) || a.path.localeCompare(b.path));
    const total = (key) => targets.reduce((sum, file) => sum + file[key], 0);
    const merged = total("merged_30d");
    const rejected = total("rejected_30d");
    byId("pending-count").textContent = total("pending");
    const pendingFiles = targets.filter((file) => file.pending > 0).length;
    byId("pending-files").textContent = pendingFiles === 1 ? "Across 1 file" : "Across " + pendingFiles + " files";
    byId("decisions-count").textContent = merged + rejected;
    byId("decision-split").textContent = merged + " merged · " + rejected + " rejected";
    const top = targets.filter((file) => file.kind === "instruction" && allTimeCount(file))
      .sort((a, b) => allTimeCount(b) - allTimeCount(a) || a.path.localeCompare(b.path))[0];
    byId("top-file").replaceChildren(top ? link(top.path, fileUrl(top.path)) : "—");
    byId("top-count").textContent = top ? proposalCount(allTimeCount(top)) + " to date" : "No proposals to date";
    renderFiles();
  } catch (error) {
    if (version !== generation) return;
    byId("map-status").textContent = "Could not load file activity: " + error.message;
    for (const id of ["pending-count", "decisions-count", "top-file"]) byId(id).textContent = "—";
  } finally {
    if (version === generation) byId("skeleton").hidden = true;
  }
}

function skillUrl(path, proposal) {
  const query = new URLSearchParams({ path });
  if (proposal) query.set("proposal", proposal);
  return "#/skills?" + query;
}

async function loadHealth(version) {
  const status = byId("health-status");
  const list = byId("health");
  list.replaceChildren();
  status.textContent = "Loading skills…";
  byId("error-count").textContent = "…";
  byId("skill-count").textContent = "";
  try {
    const { skills } = await api("/api/skills");
    if (version !== generation) return;
    status.textContent = skills.length ? "" : "No project skills found.";
    byId("error-count").textContent = skills.filter(skill => skill.error).length;
    byId("skill-count").textContent = skills.length === 1 ? "1 project skill" : skills.length + " project skills";
    for (const skill of skills) {
      const row = element("li");
      const state = link(skill.error ? "Error" : "Healthy", skillUrl(skill.path));
      state.className = skill.error ? "error" : "healthy";
      state.setAttribute("aria-label", state.textContent + " · " + skill.path);
      row.append(element("code", skill.path), state);
      list.append(row);
    }
  } catch (error) {
    if (version !== generation) return;
    status.textContent = "Could not load skills: " + error.message;
    byId("error-count").textContent = "—";
  }
}

function skillTile(skill, selected) {
  const item = element("li");
  const tile = link("", skillUrl(skill.path, skill.id));
  if (skill === selected) tile.setAttribute("aria-current", "true");
  const state = skill.id ? "New skill proposal" : skill.error ? (skill.error_line ? "⚠ Parse error" : "⚠ Read error") : "✓ Healthy";
  tile.append(element("span", state, skill.error ? "stale-text" : "kind"),
    element("strong", skill.title || skill.name || skill.path.split("/").at(-2)),
    element("code", skill.path));
  item.append(tile);
  return item;
}

async function loadSkills(version, path, id) {
  const status = byId("skills-status");
  const list = byId("skills");
  list.replaceChildren();
  byId("skill-detail").hidden = true;
  status.textContent = "Loading skills…";
  try {
    const [{ skills }, { proposals }] = await Promise.all([api("/api/skills"), api("/api/proposals")]);
    if (version !== generation) return;
    const entries = skills.concat(proposals.filter(p => p.new_file));
    const skill = path ? entries.find(s => s.path === path && (!id || s.id === id)) : entries[0];
    list.replaceChildren(...entries.map(s => skillTile(s, skill)));
    if (!skill) {
      status.textContent = path ? "Skill not found: " + path : "No project skills found.";
      return;
    }
    const proposed = Boolean(skill.id);
    byId("skill-title").textContent = skill.title || skill.name || "Skill metadata unavailable";
    byId("skill-path").textContent = skill.path;
    const message = byId("skill-message");
    message.className = skill.error ? "warning" : "note";
    message.textContent = skill.error || skill.description || "New skill proposal";
    byId("skill-source-title").textContent = proposed ? "Proposed Markdown" : "Markdown source";
    const source = byId("skill-source");
    source.replaceChildren();
    const reviewLink = byId("skill-review");
    reviewLink.href = fileUrl(skill.path) + (proposed ? "?proposal=" + encodeURIComponent(skill.id) : "");
    reviewLink.hidden = true;
    byId("skill-detail").hidden = false;
    if (path) (skill.error ? message : byId("skill-title")).focus();
    status.textContent = "";
    if (skill.error && !skill.error_line) {
      source.textContent = "Source unavailable.";
      return;
    }
    const file = await targetApi(skill.path);
    if (version !== generation) return;
    reviewLink.hidden = !file.proposals.length;
    if (proposed) {
      const proposal = await proposalApi(skill.id);
      if (version !== generation) return;
      renderSource(source, proposal.new_file_source, [], null, "This proposal is empty.");
    } else {
      renderSource(source, file.body, file.proposals, skill.error_line, "This file is empty.");
    }
  } catch (error) {
    if (version === generation) status.textContent = "Could not load skills: " + error.message;
  }
}

function readRoute() {
  const [route, query] = (location.hash.slice(1) || "/").split("?");
  const params = new URLSearchParams(query);
  const proposal = params.get("proposal");
  if (route === "/") return { view: "overview", title: "Knowledge map" };
  if (route === "/skills") return { view: "skills", title: "Project skills", path: params.get("path"), proposal };
  if (route.startsWith("/file/") && route.length > 6) {
    try {
      const path = decodeURIComponent(route.slice(6));
      return { view: "file", title: path, path, proposal };
    } catch {
      // An invalid percent escape falls through to the unknown route.
    }
  }
  return { view: "missing", title: "Page not found" };
}

function renderRoute(preferredId) {
  const version = ++generation;
  const { view, title, path, proposal } = readRoute();
  const overview = view === "overview";
  const file = view === "file";
  const skills = view === "skills";
  byId("overview").hidden = !overview;
  byId("file-view").hidden = !file;
  byId("skills-view").hidden = !skills;
  for (const [id, current] of [["overview-link", overview], ["skills-link", skills]]) {
    if (current) byId(id).setAttribute("aria-current", "page");
    else byId(id).removeAttribute("aria-current");
  }
  const crumbs = byId("breadcrumbs");
  const root = element("li");
  root.append(link("agent-retro-kit", "#/"));
  crumbs.replaceChildren(root);
  byId("file-keys").hidden = !file;
  byId("up-key").hidden = overview;
  if (skills && path) {
    const group = element("li");
    group.append(link("Project skills", "#/skills"));
    crumbs.append(group);
  }
  if (file) {
    const group = element("li");
    group.append(link("Target files", "#/"));
    crumbs.append(group);
  }
  const current = element("li", overview ? "Overview" : skills && path ? path : title);
  current.setAttribute("aria-current", "page");
  crumbs.append(current);
  document.title = title + " · agent-retro-kit";
  byId("page-title").textContent = title;
  if (version > 1) byId("page-title").focus();

  if (overview) {
    loadMap(version);
    loadHealth(version);
    if (findingFile) byId("file-search").focus();
  } else if (file) {
    filePath = path;
    previewPath = path;
    selectedId = null;
    currentFile = null;
    detail.hidden = true;
    for (const id of ["file-source", "proposals", "detail-status"]) byId(id).replaceChildren();
    for (const id of ["rebase", "back-overview", "jump"]) byId(id).hidden = true;
    byId("status").textContent = "Loading file…";
    reviewResult.textContent = "";
    loadFile(version, preferredId || proposal);
  } else if (skills) {
    loadSkills(version, path, proposal);
  }
  findingFile = false;
}

let findingFile = false;
function findFile() {
  if (readRoute().view === "overview") {
    byId("file-search").focus();
    byId("file-search").select();
  } else {
    findingFile = true;
    location.hash = "#/";
  }
}

async function goToFile() {
  const version = generation;
  let path = previewPath || filePath || targets[0]?.path;
  if (!path) {
    try {
      const data = await api("/api/targets");
      path = data.targets[0]?.path;
    } catch {
      // The finder displays the target API error on the overview.
    }
  }
  if (generation !== version) return;
  if (path) location.hash = fileUrl(path);
  else findFile();
}

function reload() {
  if (readRoute().view === "file" && review.disabled) return;
  renderRoute(selectedId);
}

function fileShortcut(key) {
  if (!currentFile || review.disabled) return false;
  switch (key) {
    case "j":
    case "k": {
      const queue = currentFile.proposals;
      const index = queue.findIndex(p => p.id === selectedId);
      const next = queue[index + (key === "j" ? 1 : -1)];
      if (next) selectProposal(next.id, true);
      break;
    }
    case "m": processProposal("merge"); break;
    case "r": processProposal("reject"); break;
    case "o": jumpLine()?.focus(); break;
    case "c": copyCommands(); break;
    default: return false;
  }
  return true;
}

let gUntil = 0;
document.addEventListener("keydown", (event) => {
  const target = event.target instanceof Element ? event.target : document.activeElement;
  if (event.defaultPrevented || event.ctrlKey || event.altKey || event.metaKey || event.isComposing || event.keyCode === 229 || event.repeat ||
      target.isContentEditable || target.closest("input, textarea, select, [role=textbox]") || !byId("shortcuts").checked) {
    gUntil = 0;
    return;
  }
  const route = readRoute();
  const chord = performance.now() < gUntil;
  gUntil = 0;
  if (event.key === "/") findFile();
  else if (event.key === "g") gUntil = performance.now() + 1500;
  else if (chord && event.key === "o") location.hash = "#/";
  else if (chord && event.key === "s") location.hash = "#/skills";
  else if (chord && event.key === "f") goToFile();
  else if (chord) return;
  else if (event.key === "u") reload();
  else if (event.key === "Backspace" && route.view !== "overview") {
    location.hash = route.view === "skills" && route.path ? "#/skills" : "#/";
  } else if (route.view !== "file" || !fileShortcut(event.key)) return;
  event.preventDefault();
});

document.querySelector(".skip").addEventListener("click", (event) => {
  event.preventDefault();
  byId("main").focus();
});
byId("file-search").addEventListener("input", () => {
  if (byId("skeleton").hidden && targets.length) renderFiles();
});
byId("find").addEventListener("click", findFile);
byId("merge").addEventListener("click", () => processProposal("merge"));
byId("reject").addEventListener("click", () => processProposal("reject"));
byId("jump").addEventListener("click", () => jumpLine()?.focus());
byId("copy").addEventListener("click", copyCommands);
for (const button of document.querySelectorAll(".reload")) button.addEventListener("click", reload);
window.addEventListener("hashchange", () => renderRoute());
renderRoute();
