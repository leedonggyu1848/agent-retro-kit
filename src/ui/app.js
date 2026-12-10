"use strict";

async function readApi(path) {
  const token = new URLSearchParams(location.search).get("token") || "";
  const response = await fetch(path, {
    headers: { "X-Ark-Token": token },
    cache: "no-store",
  });
  const data = await response.json();
  if (!response.ok) {
    throw new Error(data.error || response.statusText);
  }
  return data;
}

async function loadProposals() {
  const status = document.getElementById("status");
  const table = document.getElementById("proposals");
  const body = table.querySelector("tbody");
  try {
    const data = await readApi("/api/proposals");
    body.replaceChildren();
    for (const proposal of data.proposals) {
      const row = document.createElement("tr");
      for (const value of [proposal.id, proposal.title, proposal.path]) {
        const cell = document.createElement("td");
        cell.textContent = value;
        row.append(cell);
      }
      body.append(row);
    }
    table.hidden = data.proposals.length === 0;
    status.textContent =
      data.proposals.length === 0 ? "No pending proposals." : "";
  } catch (error) {
    table.hidden = true;
    status.textContent = `Could not load proposals: ${error.message}`;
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
    const { skills } = await readApi("/api/skills");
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
  loadProposals();
  loadSkills();
});
