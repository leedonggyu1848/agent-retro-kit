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
    let root = shell_quote(&project.root.path().to_string_lossy());
    let ark = shell_quote(executable);
    let context = format!(
        "Stop unless you can estimate wasted repeats, tokens, or minutes from the task just finished. Prefer a check or command. Propose at most one edit to the existing root AGENTS.md or a matching .agents/skills/<name>/SKILL.md.
Create a new .agents/skills/<name>/SKILL.md only if no existing file fits and you can cite where the same multi-step procedure repeated, in this task or in earlier ones. Name it with lowercase letters, digits, and hyphens, keep the drafted frontmatter name, and fill in a description of when to use it. Put the evidence in the reason.
In {root}, use {ark} for both commands. Use a quoted project-relative path.
draft --task {id} '<path>'
Edit only the copy at the printed path.
submit <same-id> --title '<short title>' --reason '<waste and size, fix, verification>'
Leave pending for review.
"
    );
    let store = Store::open(project)?;
    if !store.record_task(id, &task)? {
        return Ok(None);
    }
    Ok(Some(context))
}
