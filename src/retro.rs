use std::io::{self, Write};

use anyhow::{Context, Result, ensure};
use uuid::Uuid;

use crate::install::{launcher, shell_quote};
use crate::project::Project;
use crate::proposals::{Store, Task};

pub fn print(project: &Project, key: Option<String>) -> Result<()> {
    let task = Task {
        source: Some("retro".into()),
        session_id: "project".into(),
        prompt_id: key.unwrap_or_else(|| Uuid::new_v4().to_string()),
    };
    if let Some(context) = instructions(project, task)? {
        io::stdout().lock().write_all(context.as_bytes())?;
    }
    Ok(())
}

pub fn instructions(project: &Project, task: Task) -> Result<Option<String>> {
    ensure!(
        !task.session_id.trim().is_empty() && !task.prompt_id.trim().is_empty(),
        "session and task identifiers must contain text"
    );
    let id = task.id();
    let executable = launcher()?;
    let executable = executable
        .to_str()
        .context("the ark executable path is not UTF-8")?;
    let context = format!(
        "Perform a short retrospective on the work you just completed. Could one change to an existing project instruction or skill prevent a problem you observed in this task?
If there is no concrete evidence, finish without creating a proposal.
If there is evidence, write the next action you verified during the task. If a rule already covers the same point, edit that sentence. Choose one file whose scope matches the rule.
The supported targets are the project root CLAUDE.md, AGENTS.md, GEMINI.md, .agents/skills/<name>/SKILL.md, and .claude/skills/<name>/SKILL.md. The target must already exist.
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
    let store = Store::open(project)?;
    if !store.record_task(id, &task)? {
        return Ok(None);
    }
    Ok(Some(context))
}
