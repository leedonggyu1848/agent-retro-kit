use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::install::{Agent, HookEvent};
use crate::project::Project;
use crate::proposals::Task;
use crate::retro::instructions;
use crate::turn;

#[derive(Deserialize)]
struct ClaudeStop {
    cwd: PathBuf,
    session_id: String,
    prompt_id: Option<String>,
    stop_hook_active: bool,
}

#[derive(Deserialize)]
struct CodexStop {
    cwd: PathBuf,
    session_id: String,
    turn_id: String,
    stop_hook_active: bool,
}

/// `UserPromptSubmit` input from Claude Code and Codex.
#[derive(Deserialize)]
struct PromptSubmit {
    cwd: PathBuf,
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyStop {
    conversation_id: String,
    #[serde(default)]
    root_conversation_id: Option<String>,
    cwd: Option<PathBuf>,
    workspace_paths: Vec<PathBuf>,
    fully_idle: bool,
    execution_num: u64,
    #[serde(default)]
    continuation_active: bool,
    termination_reason: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyInvocation {
    conversation_id: String,
    #[serde(default)]
    root_conversation_id: Option<String>,
    cwd: Option<PathBuf>,
    #[serde(default)]
    workspace_paths: Vec<PathBuf>,
    #[serde(default)]
    invocation_num: Option<u64>,
}

pub fn run(agent: Agent, event: HookEvent) -> Result<()> {
    let response = match (event, agent) {
        (HookEvent::Stop, Agent::Claude) => claude_stop(read_input("Claude Code Stop")?)?,
        (HookEvent::Stop, Agent::Codex) => codex_stop(read_input("Codex Stop")?)?,
        (HookEvent::Stop, Agent::Agy) => agy_stop(read_input("Antigravity Stop")?)?,
        (HookEvent::TurnStart, Agent::Claude) => {
            let input: PromptSubmit = read_input("Claude Code UserPromptSubmit")?;
            let root = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from);
            let project = Project::for_session(&input.cwd, root.as_deref())?;
            turn::start(&project, agent, &input.session_id, false)?;
            None
        }
        (HookEvent::TurnStart, Agent::Codex) => {
            let input: PromptSubmit = read_input("Codex UserPromptSubmit")?;
            let project = Project::for_native_hook(&input.cwd, None, agent)?;
            turn::start(&project, agent, &input.session_id, false)?;
            None
        }
        (HookEvent::TurnStart, Agent::Agy) => {
            agy_start(read_input("Antigravity PreInvocation")?)?;
            Some(json!({}))
        }
    };
    if let Some(response) = response {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &response)?;
        writeln!(stdout)?;
    }
    Ok(())
}

fn read_input<T: DeserializeOwned>(event: &str) -> Result<T> {
    serde_json::from_reader(io::stdin().lock()).with_context(|| format!("read {event} input"))
}

fn claude_stop(stop: ClaudeStop) -> Result<Option<Value>> {
    if stop.stop_hook_active {
        return Ok(None);
    }
    let prompt_id = stop
        .prompt_id
        .context("Stop input is missing prompt_id. Update Claude Code to 2.1.196 or later.")?;
    let root = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from);
    let project = Project::for_session(&stop.cwd, root.as_deref())?;
    if !turn::long_enough(&project, Agent::Claude, &stop.session_id)? {
        return Ok(None);
    }
    let task = Task {
        source: None,
        session_id: stop.session_id,
        prompt_id,
    };
    Ok(instructions(&project, task)?.map(|context| {
        json!({
            "hookSpecificOutput": {"hookEventName": "Stop", "additionalContext": context}
        })
    }))
}

fn codex_stop(stop: CodexStop) -> Result<Option<Value>> {
    if stop.stop_hook_active {
        return Ok(Some(json!({})));
    }
    let project = Project::for_native_hook(&stop.cwd, None, Agent::Codex)?;
    if !turn::long_enough(&project, Agent::Codex, &stop.session_id)? {
        return Ok(Some(json!({})));
    }
    let task = Task {
        source: Some("codex".into()),
        session_id: stop.session_id,
        prompt_id: stop.turn_id,
    };
    let response = match instructions(&project, task)? {
        Some(context) => json!({"decision": "block", "reason": context}),
        None => json!({}),
    };
    Ok(Some(response))
}

/// Reports whether an Antigravity event comes from a subagent conversation.
fn is_subagent(conversation: &str, root: Option<&str>) -> bool {
    root.is_some_and(|root| root != conversation)
}

fn agy_project(cwd: Option<&Path>, workspace_paths: &[PathBuf]) -> Result<Project> {
    let primary = workspace_paths.first();
    let cwd = match (cwd, primary) {
        (Some(cwd), _) => cwd.to_owned(),
        (None, Some(primary)) => primary.clone(),
        (None, None) => std::env::current_dir().context("find the current directory")?,
    };
    let cwd = cwd.canonicalize().context("resolve Antigravity cwd")?;
    let roots = workspace_paths
        .iter()
        .map(|p| p.canonicalize())
        .collect::<io::Result<Vec<_>>>()
        .context("resolve Antigravity workspace")?;
    let root = roots
        .iter()
        .filter(|root| cwd.starts_with(root))
        .max_by_key(|root| root.components().count())
        .map(PathBuf::as_path)
        .or(primary.map(PathBuf::as_path));
    Project::for_native_hook(&cwd, root, Agent::Agy)
}

fn agy_start(invocation: AgyInvocation) -> Result<()> {
    let conversation = invocation.conversation_id;
    if is_subagent(&conversation, invocation.root_conversation_id.as_deref())
        || invocation.invocation_num.is_some_and(|number| number != 0)
    {
        return Ok(());
    }
    let project = agy_project(invocation.cwd.as_deref(), &invocation.workspace_paths)?;
    turn::start(&project, Agent::Agy, &conversation, true)
}

fn agy_stop(stop: AgyStop) -> Result<Option<Value>> {
    let allow = || Ok(Some(json!({"decision":"allow"})));
    if is_subagent(&stop.conversation_id, stop.root_conversation_id.as_deref())
        || stop.workspace_paths.is_empty()
    {
        return allow();
    }
    let finished =
        stop.termination_reason == "NO_TOOL_CALL" || stop.termination_reason == "model_stop";
    let retrospective =
        finished && stop.fully_idle && !stop.continuation_active && stop.execution_num == 0;
    if !stop.fully_idle {
        return allow();
    }
    // The turn is over, so the next PreInvocation starts a new turn.
    let project = agy_project(stop.cwd.as_deref(), &stop.workspace_paths)?;
    turn::end(&project, Agent::Agy, &stop.conversation_id)?;
    if !retrospective || !turn::long_enough(&project, Agent::Agy, &stop.conversation_id)? {
        return allow();
    }
    let task = Task {
        source: Some("agy".into()),
        session_id: stop.conversation_id,
        prompt_id: Uuid::new_v4().to_string(),
    };
    let response = match instructions(&project, task)? {
        Some(context) => json!({"decision":"continue", "reason": context}),
        None => json!({"decision":"allow"}),
    };
    Ok(Some(response))
}
