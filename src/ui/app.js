"use strict";

async function load() {
  const status = document.getElementById("status");
  const table = document.getElementById("proposals");
  const body = table.querySelector("tbody");
  const token = new URLSearchParams(location.search).get("token") || "";
  try {
    const response = await fetch("/api/proposals", {
      headers: { "X-Ark-Token": token },
      cache: "no-store",
    });
    const data = await response.json();
    if (!response.ok) {
      throw new Error(data.error || response.statusText);
    }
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

document.addEventListener("DOMContentLoaded", load);
