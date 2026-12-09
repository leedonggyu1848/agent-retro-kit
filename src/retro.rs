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
        "Perform a short retrospective on the task you just finished. Propose at most one change that clearly cuts tokens or time the next time similar work is done.

1. Find waste. Name one part of this task that wasted effort: rereading the same files, rerunning failed commands, asking the user what the project could have answered, an error caught only in review, or redone work. If you cannot state its size (repeats, rough tokens or minutes), finish without a proposal.
2. Pick the fix. Use the first option that applies:
   - A rule a machine can check: have a lint, test, script, or CI check enforce it, and add one line saying when to run the command. If the script or rule does not exist yet, put its content in the reason.
   - A repeated multi-step procedure: wrap it in one command and point to that command.
   - A procedure that needs judgment: edit the sentence that covers it, or add one.
   - No existing file fits and the procedure will recur: do not create a proposal. Suggest a new skill in your final reply with its name, when to use it, and its steps.
3. Edit one existing file: the project root AGENTS.md or the matching .agents/skills/<name>/SKILL.md. Every line is read on every task, so when you add a line, remove one that is no longer needed if you can.

Run the following commands from the project root {}. Replace <path> with the target's quoted project-relative path.

{} draft --task {id} <path>

The command prints an editable copy. Edit only that copy. Its parent directory name is the proposal ID.
Submit the copy with a short title and a reason that states the waste and its size, how the change removes it, and how to confirm the effect.

{} submit <proposal-id> --title '<title>' --reason '<waste, fix, and how to confirm>'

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
