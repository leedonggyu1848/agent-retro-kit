"use strict";

const token = new URLSearchParams(location.search).get("token") || "";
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

async function loadProposals() {
  const status = document.getElementById("status");
  const table = document.getElementById("proposals");
  const body = table.querySelector("tbody");
  try {
    const { proposals } = await api("/api/proposals");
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
    table.hidden = true;
    status.textContent = `Could not load proposals: ${error.message}`;
  }
}

async function showProposal(id) {
  review.disabled = true;
  detail.hidden = true;
  selectedId = null;
  reviewResult.textContent = "Loading proposal…";
  try {
    const proposal = await api(`/api/proposals/${encodeURIComponent(id)}`);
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
    reviewResult.textContent = `Could not load proposal: ${error.message}`;
  } finally {
    review.disabled = false;
  }
}

async function processProposal(action) {
  if (selectedId === null) {
    return;
  }
  review.disabled = true;
  reviewResult.textContent = action === "merge" ? "Merging…" : "Rejecting…";
  try {
    const { message } = await api(`/api/proposals/${action}`, { id: selectedId });
    selectedId = null;
    detail.hidden = true;
    reviewResult.textContent = message;
  } catch (error) {
    reviewResult.textContent = `Could not ${action} proposal: ${error.message}`;
  } finally {
    await loadProposals();
    review.disabled = false;
    reviewResult.focus();
  }
}

function skillItem(skill) {
  const item = document.createElement("li");
  const details = document.createElement("details");
  const summary = document.createElement("summary");
  const name = document.createElement("strong");
  name.textContent = skill.name ?? "Skill metadata unavailable";
  const path = document.createElement("code");
  path.textContent = skill.path;
  const description = document.createElement("span");
  description.textContent = skill.error ?? skill.description;
  summary.append(name, path, description);

  const body = document.createElement("pre");
  body.textContent = skill.body || "No body to display.";
  details.append(summary, body);
  item.append(details);
  return item;
}

async function loadSkills() {
  const status = document.getElementById("skills-status");
  const list = document.getElementById("skills");
  try {
    const { skills } = await api("/api/skills");
    for (const skill of skills) {
      list.append(skillItem(skill));
    }
    list.hidden = skills.length === 0;
    status.textContent = skills.length === 0 ? "No project skills found." : "";
  } catch (error) {
    status.textContent = `Could not load skills: ${error.message}`;
  }
}

document.addEventListener("DOMContentLoaded", () => {
  document.getElementById("merge").addEventListener("click", () => processProposal("merge"));
  document.getElementById("reject").addEventListener("click", () => processProposal("reject"));
  loadProposals();
  loadSkills();
});
