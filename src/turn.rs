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

pub struct MinMinutesUpdate {
    state: Directory,
    minutes: u64,
    original: Option<Vec<u8>>,
    contents: Option<String>,
}

impl MinMinutesUpdate {
    pub fn minutes(&self) -> u64 {
        self.minutes
    }

    pub fn save(&self) -> Result<()> {
        if let Some(contents) = &self.contents {
            self.state
                .replace(CONFIG, self.original.as_deref(), contents.as_bytes())?;
        }
        Ok(())
    }
}

/// Reads and prepares the threshold before any hook files are changed.
pub fn prepare_min_minutes(project: &Project, minutes: Option<u64>) -> Result<MinMinutesUpdate> {
    let state = project.root.create_child(STATE_DIRECTORY)?;
    let existing = state.read(CONFIG)?;
    let mut config: Map<String, Value> = existing
        .as_ref()
        .and_then(|snapshot| serde_json::from_slice(&snapshot.contents).ok())
        .unwrap_or_default();
    let saved = config.get(MIN_MINUTES).and_then(Value::as_u64);
    let minutes = minutes.or(saved).unwrap_or(DEFAULT_MIN_MINUTES);
    let contents = if saved == Some(minutes) {
        None
    } else {
        config.insert(MIN_MINUTES.to_owned(), json!(minutes));
        Some(format!("{}\n", serde_json::to_string_pretty(&config)?))
    };
    Ok(MinMinutesUpdate {
        state,
        minutes,
        original: existing.map(|file| file.contents),
        contents,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigStatus {
    Default { minutes: u64 },
    Valid { minutes: u64, explicit: bool },
    Corrupted(String),
}

/// Inspects `.ark/config.json` without creating or modifying files.
pub fn inspect_config(state: Option<&Directory>) -> ConfigStatus {
    let Some(state) = state else {
        return ConfigStatus::Default {
            minutes: DEFAULT_MIN_MINUTES,
        };
    };
    let path = state.path().join(CONFIG);
    let snapshot = match state.read(CONFIG) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => {
            return ConfigStatus::Default {
                minutes: DEFAULT_MIN_MINUTES,
            };
        }
        Err(error) => return ConfigStatus::Corrupted(format!("{error:#}")),
    };
    let config: Map<String, Value> = match serde_json::from_slice(&snapshot.contents) {
        Ok(config) => config,
        Err(error) => {
            return ConfigStatus::Corrupted(format!(
                "parse {} as a JSON object: {error}",
                path.display()
            ));
        }
    };
    match config.get(MIN_MINUTES) {
        None => ConfigStatus::Valid {
            minutes: DEFAULT_MIN_MINUTES,
            explicit: false,
        },
        Some(value) => match value.as_u64() {
            Some(minutes) => ConfigStatus::Valid {
                minutes,
                explicit: true,
            },
            None => ConfigStatus::Corrupted(format!(
                "{}: {MIN_MINUTES} must be a non-negative integer",
                path.display()
            )),
        },
    }
}

/// Counts recorded turn files in `.ark/turns/` without modifying files.
pub fn inspect_turns(state: Option<&Directory>) -> Result<usize> {
    let Some(state) = state else {
        return Ok(0);
    };
    let Some(turns) = state.child(TURN_DIRECTORY, false)? else {
        return Ok(0);
    };
    Ok(turns
        .names()?
        .into_iter()
        .filter(|name| name.ends_with(".json"))
        .count())
}

fn saved_min_minutes(state: &Directory) -> Option<u64> {
    match inspect_config(Some(state)) {
        ConfigStatus::Valid {
            minutes,
            explicit: true,
        } => Some(minutes),
        _ => None,
    }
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

fn read_turn(turns: &Directory, name: &str) -> Option<(Vec<u8>, Turn)> {
    let snapshot = turns.read(name).ok()??;
    let turn = serde_json::from_slice(&snapshot.contents).ok()?;
    Some((snapshot.contents, turn))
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

/// Marks the session's recorded turn as ended if the record can be read.
pub fn end(project: &Project, agent: Agent, session: &str) -> Result<()> {
    let Some(turns) = existing_turns(project)? else {
        return Ok(());
    };
    let _lock = turns.lock()?;
    let name = record_name(agent, session);
    let Some((original, mut turn)) = read_turn(&turns, &name) else {
        return Ok(());
    };
    if turn.ended {
        return Ok(());
    }
    turn.ended = true;
    turns.replace(&name, Some(&original), &serde_json::to_vec(&turn)?)
}

/// Reports whether the session's turn took at least the saved threshold.
/// Without a usable start record the turn counts as long.
pub fn long_enough(project: &Project, agent: Agent, session: &str) -> Result<bool> {
    let state = project.root.child(STATE_DIRECTORY, false)?;
    let minutes = state
        .as_ref()
        .and_then(saved_min_minutes)
        .unwrap_or(DEFAULT_MIN_MINUTES);
    if minutes == 0 {
        return Ok(true);
    }
    let Some(turns) = existing_turns(project)? else {
        return Ok(true);
    };
    let Some((_, turn)) = read_turn(&turns, &record_name(agent, session)) else {
        return Ok(true);
    };
    let now = now()?;
    if turn.started_at > now {
        // A start in the future is as unreliable as a missing record.
        return Ok(true);
    }
    Ok(now - turn.started_at >= minutes.saturating_mul(60))
}
