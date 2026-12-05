use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;

use crate::install::launcher;
use crate::project::Project;
use crate::proposals::{Store, Task};

#[derive(Deserialize)]
struct Stop {
    cwd: PathBuf,
    session_id: String,
    prompt_id: Option<String>,
    stop_hook_active: bool,
}

pub fn run() -> Result<()> {
    let stop: Stop =
        serde_json::from_reader(io::stdin().lock()).context("read Claude Code Stop input")?;
    if stop.stop_hook_active {
        return Ok(());
    }
    let prompt_id = stop
        .prompt_id
        .context("Stop input is missing prompt_id. Update Claude Code to 2.1.196 or later.")?;
    ensure!(
        !stop.session_id.is_empty() && !prompt_id.is_empty(),
        "Stop input has an empty session_id or prompt_id"
    );
    let project = Project::for_claude(&stop.cwd)?;
    let task = Task {
        session_id: stop.session_id,
        prompt_id,
    };
    let id = task.id();
    let executable = launcher()?;
    let executable = executable
        .to_str()
        .context("the ark executable path is not UTF-8")?;
    let context = format!(
        "Perform a short retrospective on the work you just completed. Could one change to an existing project instruction or skill prevent a problem you observed in this task?
If there is no concrete evidence, finish without creating a proposal.
If there is evidence, write the next action you verified during the task. If a rule already covers the same point, edit that sentence. Choose one file whose scope matches the rule.
The supported targets are the project root CLAUDE.md, AGENTS.md, and .claude/skills/<name>/SKILL.md. The target must already exist.
Run the following commands from the project root {}. Replace <path> with the target's quoted project-relative path.

{} draft --task {id} <path>

The command prints an editable copy. Edit only that copy. Its parent directory name is the proposal ID.
Submit the copy using this command, with a short title and a reason that states what happened and how the edit would prevent it.

{} submit <proposal-id> --title '<title>' --reason '<observed problem and reason>'

Leave the proposal pending for the user to review. Finish the task after the retrospective.
",
        project.root.path().display(),
        shell_quote(executable),
        shell_quote(executable),
    );
    let store = Store::open(&project)?;
    if !store.record_task(id, &task)? {
        return Ok(());
    }
    let response = json!({
        "hookSpecificOutput": {
            "hookEventName": "Stop",
            "additionalContext": context,
        }
    });
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    serde_json::to_writer(&mut stdout, &response)?;
    writeln!(stdout)?;
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
