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
    throw new Error([data.error || response.statusText, data.hint].filter(Boolean).join(" "));
  }
  return data;
}

function submissionTime(seconds) {
  const date = new Date(seconds * 1000);
  return seconds == null || Number.isNaN(date.getTime())
    ? "unknown"
    : date.toISOString().replace("T", " ").replace(".000Z", "");
}

async function loadProposals(version) {
  const status = document.getElementById("status");
  const table = document.getElementById("proposals");
  const body = table.querySelector("tbody");
  try {
    const data = await api("/api/proposals");
    if (generation !== version) return;
    const proposals = data.proposals.filter((entry) => entry.path === filePath);
    body.replaceChildren();
    for (const proposal of proposals) {
      const row = document.createElement("tr");
      const id = row.insertCell();
      id.textContent = proposal.id;
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = proposal.title;
      button.addEventListener("click", () => showProposal(proposal.id));
      row.insertCell().append(button);
      row.insertCell().textContent = proposal.path;
      row.insertCell().textContent = submissionTime(proposal.submitted_at);
      body.append(row);
    }
    table.hidden = proposals.length === 0;
    status.textContent = table.hidden ? "No pending proposals." : "";
    if (!proposals.some((proposal) => proposal.id === selectedId)) {
      selectedId = null;
      detail.hidden = true;
    }
  } catch (error) {
    if (generation !== version) return;
    table.hidden = true;
    status.textContent = `Could not load proposals: ${error.message}`;
  }
}

async function showProposal(id) {
  const version = generation;
  review.disabled = true;
  detail.hidden = true;
  selectedId = null;
  reviewResult.textContent = "Loading proposal…";
  try {
    const proposal = await api(`/api/proposals/${encodeURIComponent(id)}`);
    if (generation !== version) return;
    selectedId = proposal.id;
    const title = document.getElementById("proposal-title");
    title.textContent = proposal.title;
    document.getElementById("proposal-path").textContent = proposal.path;
    const state = [proposal.status];
    if (proposal.new_file) state.push("new file");
    if (proposal.edited) state.push("edited");
    document.getElementById("proposal-state").textContent = state.join(", ");
    document.getElementById("proposal-submitted").textContent = submissionTime(proposal.submitted_at);
    document.getElementById("proposal-reason").textContent = proposal.reason;
    document.getElementById("proposal-diff").textContent = proposal.diff || "No changes.";
    document.getElementById("proposal-actions").hidden =
      proposal.status !== "pending" && proposal.status !== "applying";
    detail.hidden = false;
    reviewResult.textContent = "";
    title.focus();
  } catch (error) {
    if (generation !== version) return;
    reviewResult.textContent = `Could not load proposal: ${error.message}`;
  } finally {
    if (generation === version) review.disabled = false;
  }
}

async function processProposal(action) {
  const version = generation;
  if (selectedId === null) {
    return;
  }
  review.disabled = true;
  reviewResult.textContent = action === "merge" ? "Merging…" : "Rejecting…";
  try {
    const { message } = await api(`/api/proposals/${action}`, { id: selectedId });
    if (generation !== version) return;
    selectedId = null;
    detail.hidden = true;
    reviewResult.textContent = message;
  } catch (error) {
    if (generation !== version) return;
    reviewResult.textContent = `Could not ${action} proposal: ${error.message}`;
  }
  await loadProposals(version);
  if (generation === version) {
    review.disabled = false;
    reviewResult.focus();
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

function skillUrl(path) {
  return "#/skills?" + new URLSearchParams({ path });
}

function skillItem(skill, selected) {
  const item = element("li");
  const details = element("details");
  const summary = element("summary");
  summary.append(element("strong", skill.name ?? "Skill metadata unavailable"), element("code", skill.path));
  const description = element("p", skill.error ?? skill.description, skill.error ? "error" : "");
  description.tabIndex = -1;
  const body = element("pre", skill.body || "No body to display.");
  details.append(summary, description, body);
  details.open = selected;
  item.append(details);
  return item;
}

async function loadSkills(version, overview, path) {
  const status = byId(overview ? "health-status" : "skills-status");
  const list = byId(overview ? "health" : "skills");
  list.replaceChildren();
  status.textContent = "Loading skills…";
  if (overview) {
    byId("error-count").textContent = "…";
    byId("skill-count").textContent = "";
  }
  try {
    const { skills } = await api("/api/skills");
    if (version !== generation) return;
    status.textContent = skills.length ? "" : "No project skills found.";
    if (overview) {
      byId("error-count").textContent = skills.filter((skill) => skill.error).length;
      byId("skill-count").textContent = skills.length === 1 ? "1 project skill" : skills.length + " project skills";
      for (const skill of skills) {
        const row = element("li");
        const state = link(skill.error ? "Error" : "Healthy", skillUrl(skill.path));
        state.className = skill.error ? "error" : "healthy";
        state.setAttribute("aria-label", state.textContent + " · " + skill.path);
        row.append(element("code", skill.path), state);
        list.append(row);
      }
    } else {
      for (const skill of skills) list.append(skillItem(skill, skill.path === path));
      const selected = list.querySelector("details[open] p");
      if (selected) selected.focus();
      else if (path) status.textContent = "Skill not found: " + path;
    }
  } catch (error) {
    if (version !== generation) return;
    status.textContent = "Could not load skills: " + error.message;
    if (overview) byId("error-count").textContent = "—";
  }
}

function readRoute() {
  const [route, query] = (location.hash.slice(1) || "/").split("?");
  if (route === "/") return { view: "overview", title: "Knowledge map" };
  if (route === "/skills") return { view: "skills", title: "Project skills", path: new URLSearchParams(query).get("path") };
  if (route.startsWith("/file/") && route.length > 6) {
    try {
      const path = decodeURIComponent(route.slice(6));
      return { view: "file", title: path, path };
    } catch {
      // An invalid percent escape falls through to the unknown route.
    }
  }
  return { view: "missing", title: "Page not found" };
}

function renderRoute() {
  const version = ++generation;
  const { view, title, path } = readRoute();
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
  if (file) {
    const group = element("li");
    group.append(link("Target files", "#/"));
    crumbs.append(group);
  }
  const current = element("li", overview ? "Overview" : title);
  current.setAttribute("aria-current", "page");
  crumbs.append(current);
  document.title = title + " · agent-retro-kit";
  byId("page-title").textContent = title;
  if (version > 1) byId("page-title").focus();

  if (overview) {
    loadMap(version);
    loadSkills(version, true);
    if (findingFile) byId("file-search").focus();
  } else if (file) {
    filePath = path;
    previewPath = path;
    selectedId = null;
    review.disabled = false;
    detail.hidden = true;
    byId("proposals").hidden = true;
    byId("status").textContent = "Loading proposals…";
    reviewResult.textContent = "";
    loadProposals(version);
  } else if (skills) {
    loadSkills(version, false, path);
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

let gUntil = 0;
document.addEventListener("keydown", (event) => {
  if (event.ctrlKey || event.altKey || event.metaKey || event.isComposing || event.repeat ||
      event.target.closest("input, textarea, select, [contenteditable=true]") || !byId("shortcuts").checked) {
    gUntil = 0;
    return;
  }
  const chord = performance.now() < gUntil;
  gUntil = 0;
  if (event.key === "/") findFile();
  else if (event.key === "g") gUntil = performance.now() + 1500;
  else if (chord && event.key === "o") location.hash = "#/";
  else if (chord && event.key === "s") location.hash = "#/skills";
  else if (chord && event.key === "f") goToFile();
  else return;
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
window.addEventListener("hashchange", renderRoute);
renderRoute();
