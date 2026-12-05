use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::install::Agent;
use crate::project::Project;
use crate::proposals::Task;
use crate::retro::instructions;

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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgyStop {
    conversation_id: String,
    cwd: Option<PathBuf>,
    workspace_paths: Vec<PathBuf>,
    fully_idle: bool,
    execution_num: u64,
    #[serde(default)]
    continuation_active: bool,
    termination_reason: String,
}

pub fn run(agent: Agent) -> Result<()> {
    let response = match agent {
        Agent::Claude => claude_stop(read_stop("Claude Code")?)?,
        Agent::Codex => codex_stop(read_stop("Codex")?)?,
        Agent::Agy => agy_stop(read_stop("Antigravity")?)?,
    };
    if let Some(response) = response {
        let mut stdout = io::stdout().lock();
        serde_json::to_writer(&mut stdout, &response)?;
        writeln!(stdout)?;
    }
    Ok(())
}

fn read_stop<T: DeserializeOwned>(agent: &str) -> Result<T> {
    serde_json::from_reader(io::stdin().lock()).with_context(|| format!("read {agent} Stop input"))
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

fn agy_stop(stop: AgyStop) -> Result<Option<Value>> {
    let finished =
        stop.termination_reason == "NO_TOOL_CALL" || stop.termination_reason == "model_stop";
    if !finished || !stop.fully_idle || stop.continuation_active || stop.execution_num != 0 {
        return Ok(Some(json!({"decision":"allow"})));
    }
    let Some(primary) = stop.workspace_paths.first() else {
        return Ok(Some(json!({"decision":"allow"})));
    };
    let cwd = stop
        .cwd
        .as_deref()
        .unwrap_or(primary)
        .canonicalize()
        .context("resolve Antigravity cwd")?;
    let roots = stop
        .workspace_paths
        .iter()
        .map(|p| p.canonicalize())
        .collect::<io::Result<Vec<_>>>()
        .context("resolve Antigravity workspace")?;
    let root = roots
        .iter()
        .filter(|root| cwd.starts_with(root))
        .max_by_key(|root| root.components().count())
        .map(PathBuf::as_path)
        .unwrap_or(primary);
    let project = Project::for_native_hook(&cwd, Some(root), Agent::Agy)?;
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
