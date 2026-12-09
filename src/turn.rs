//! Turn duration threshold: the saved setting and the per-session turn start records.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::files::Directory;
use crate::install::Agent;
use crate::project::Project;
use crate::proposals::STATE_DIRECTORY;

const CONFIG: &str = "config.json";
const MIN_MINUTES: &str = "min_minutes";
const TURN_DIRECTORY: &str = "turns";
pub const DEFAULT_MIN_MINUTES: u64 = 5;

/// When a session's current turn started.
#[derive(Serialize, Deserialize)]
struct Turn {
    agent: String,
    session: String,
    /// Seconds since the Unix epoch.
    started_at: u64,
    /// Whether the agent reported that this turn ended (Antigravity `fullyIdle`).
    #[serde(default)]
    ended: bool,
}

/// Saves `minutes` to `.ark/config.json`, or keeps the saved value when it is `None`.
/// Returns the threshold in effect.
pub fn save_min_minutes(project: &Project, minutes: Option<u64>) -> Result<u64> {
    let state = project.root.create_child(STATE_DIRECTORY)?;
    let existing = state.read(CONFIG)?;
    let path = state.path().join(CONFIG);
    let mut config: Map<String, Value> = match &existing {
        Some(snapshot) => serde_json::from_slice(&snapshot.contents)
            .with_context(|| format!("parse {} as a JSON object", path.display()))?,
        None => Map::new(),
    };
    let saved = parse_min_minutes(&config, &path)?;
    let minutes = match (minutes, saved) {
        (Some(minutes), _) => minutes,
        (None, Some(saved)) => return Ok(saved),
        (None, None) => DEFAULT_MIN_MINUTES,
    };
    if saved == Some(minutes) {
        return Ok(minutes);
    }
    config.insert(MIN_MINUTES.to_owned(), json!(minutes));
    let contents = format!("{}\n", serde_json::to_string_pretty(&config)?);
    let original = existing.as_ref().map(|file| file.contents.as_slice());
    state.replace(CONFIG, original, contents.as_bytes())?;
    Ok(minutes)
}

fn parse_min_minutes(config: &Map<String, Value>, path: &std::path::Path) -> Result<Option<u64>> {
    config
        .get(MIN_MINUTES)
        .map(|value| {
            value.as_u64().with_context(|| {
                format!(
                    "{}: {MIN_MINUTES} must be a non-negative integer",
                    path.display()
                )
            })
        })
        .transpose()
}

fn min_minutes(state: Option<&Directory>) -> Result<u64> {
    let Some(state) = state else {
        return Ok(DEFAULT_MIN_MINUTES);
    };
    let Some(snapshot) = state.read(CONFIG)? else {
        return Ok(DEFAULT_MIN_MINUTES);
    };
    let path = state.path().join(CONFIG);
    let config: Map<String, Value> = serde_json::from_slice(&snapshot.contents)
        .with_context(|| format!("parse {} as a JSON object", path.display()))?;
    Ok(parse_min_minutes(&config, &path)?.unwrap_or(DEFAULT_MIN_MINUTES))
}

/// Returns a file name for the session that is safe for any session ID.
fn record_name(agent: Agent, session: &str) -> String {
    let namespace = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"ark-turn");
    let key = format!("{}:{session}", agent.name());
    format!("{}.json", Uuid::new_v5(&namespace, key.as_bytes()))
}

fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("read the system clock")?
        .as_secs())
}

fn existing_turns(project: &Project) -> Result<Option<Directory>> {
    let Some(state) = project.root.child(STATE_DIRECTORY, false)? else {
        return Ok(None);
    };
    state.child(TURN_DIRECTORY, false)
}

fn read_turn(turns: &Directory, name: &str) -> Result<Option<(Vec<u8>, Turn)>> {
    let Some(snapshot) = turns.read(name)? else {
        return Ok(None);
    };
    let turn = serde_json::from_slice(&snapshot.contents)
        .with_context(|| format!("parse {}", turns.path().join(name).display()))?;
    Ok(Some((snapshot.contents, turn)))
}

/// Records that a turn started now. With `after_end`, an existing record is kept
/// unless its turn ended, so a turn that resumes without user input keeps its start.
pub fn start(project: &Project, agent: Agent, session: &str, after_end: bool) -> Result<()> {
    let turns = project
        .root
        .create_child(STATE_DIRECTORY)?
        .create_child(TURN_DIRECTORY)?;
    let _lock = turns.lock()?;
    let name = record_name(agent, session);
    let existing = turns.read(&name)?;
    let original = existing.as_ref().map(|file| file.contents.as_slice());
    if after_end
        && let Some(contents) = original
        && serde_json::from_slice::<Turn>(contents).is_ok_and(|turn| !turn.ended)
    {
        return Ok(());
    }
    let turn = Turn {
        agent: agent.name().to_owned(),
        session: session.to_owned(),
        started_at: now()?,
        ended: false,
    };
    turns.replace(&name, original, &serde_json::to_vec(&turn)?)
}

/// Marks the session's recorded turn as ended. Does nothing without a record.
pub fn end(project: &Project, agent: Agent, session: &str) -> Result<()> {
    let Some(turns) = existing_turns(project)? else {
        return Ok(());
    };
    let _lock = turns.lock()?;
    let name = record_name(agent, session);
    let Some((original, mut turn)) = read_turn(&turns, &name)? else {
        return Ok(());
    };
    if turn.ended {
        return Ok(());
    }
    turn.ended = true;
    turns.replace(&name, Some(&original), &serde_json::to_vec(&turn)?)
}

/// Reports whether the session's turn took at least the saved threshold.
/// Without a usable start record (missing or in the future) the turn counts as long.
pub fn long_enough(project: &Project, agent: Agent, session: &str) -> Result<bool> {
    let state = project.root.child(STATE_DIRECTORY, false)?;
    let minutes = min_minutes(state.as_ref())?;
    if minutes == 0 {
        return Ok(true);
    }
    let Some(turns) = existing_turns(project)? else {
        return Ok(true);
    };
    let Some((_, turn)) = read_turn(&turns, &record_name(agent, session))? else {
        return Ok(true);
    };
    let now = now()?;
    if turn.started_at > now {
        // A start in the future is as unreliable as a missing record.
        return Ok(true);
    }
    Ok(now - turn.started_at >= minutes.saturating_mul(60))
}
