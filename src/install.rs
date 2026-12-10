use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::diagnostics;
use crate::files::{Directory, Snapshot};
use crate::project::Project;
use crate::proposals::STATE_DIRECTORY;
use crate::turn;

const AGY_GROUP: &str = "ark-retrospective";
const STATUS_MESSAGE: &str = "ark retrospective";

pub const ALL_AGENTS: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Agy];

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Agent {
    Claude,
    Codex,
    Agy,
}

/// The ark hook roles. Each agent maps them to its own native event names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum HookEvent {
    /// Records when the user's turn started.
    TurnStart,
    /// Decides whether the finished turn gets a retrospective.
    Stop,
}

/// Returns the native events where ark registers a hook for `agent`, in installation order.
pub fn ark_events(agent: Agent) -> [(&'static str, HookEvent); 2] {
    let start = match agent {
        Agent::Claude | Agent::Codex => "UserPromptSubmit",
        Agent::Agy => "PreInvocation",
    };
    [(start, HookEvent::TurnStart), ("Stop", HookEvent::Stop)]
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }

    fn config(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => (".claude", "settings.json"),
            Self::Codex => (".codex", "hooks.json"),
            Self::Agy => (".agents", "hooks.json"),
        }
    }

    pub fn config_path(self) -> PathBuf {
        let (dir_name, filename) = self.config();
        PathBuf::from(dir_name).join(filename)
    }

    pub fn init_command(self) -> &'static str {
        match self {
            Self::Claude => "ark init",
            Self::Codex => "ark init --agent codex",
            Self::Agy => "ark init --agent agy",
        }
    }

    pub fn uninstall_command(self) -> &'static str {
        match self {
            Self::Claude => "ark uninstall",
            Self::Codex => "ark uninstall --agent codex",
            Self::Agy => "ark uninstall --agent agy",
        }
    }

    fn handler(self, executable: &str, event: HookEvent) -> Value {
        let quoted = shell_quote(executable);
        match (self, event) {
            (Self::Claude, HookEvent::Stop) => json!({
                "type": "command", "command": executable, "args": ["hook"],
                "statusMessage": STATUS_MESSAGE,
            }),
            (Self::Claude, HookEvent::TurnStart) => json!({
                "type": "command", "command": executable,
                "args": ["hook", "--event", "turn-start"],
            }),
            (Self::Codex, HookEvent::Stop) => json!({
                "type": "command", "command": format!("{quoted} hook --agent codex"),
                "statusMessage": STATUS_MESSAGE,
            }),
            (Self::Agy, HookEvent::Stop) => json!({
                "type": "command", "command": format!("{quoted} hook --agent agy"),
            }),
            (Self::Codex | Self::Agy, HookEvent::TurnStart) => json!({
                "type": "command",
                "command": format!("{quoted} hook --agent {} --event turn-start", self.name()),
            }),
        }
    }
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub fn launcher() -> Result<PathBuf> {
    let Some(path) = std::env::var_os("ARK_LAUNCHER").map(PathBuf::from) else {
        return std::env::current_exe().context("find the ark executable");
    };
    ensure!(path.is_absolute(), "ARK_LAUNCHER must be an absolute path");
    Ok(path)
}

/// An ark hook handler expected in a native event.
struct Expected {
    event: &'static str,
    role: HookEvent,
    handler: Value,
}

#[derive(Default, Deserialize, Serialize)]
struct CreatedContainers {
    file: bool,
    hooks: bool,
    events: Vec<String>,
    #[serde(default)]
    directory: Option<(u64, u64)>,
}

fn ownership_name(agent: Agent) -> String {
    format!("{}-hook-installation.json", agent.name())
}

fn read_ownership(
    state: Option<&Directory>,
    name: &str,
) -> Result<(Option<Snapshot>, CreatedContainers)> {
    let snapshot = match state {
        Some(state) => state.read(name)?,
        None => None,
    };
    let created = match &snapshot {
        Some(file) => serde_json::from_slice(&file.contents)
            .with_context(|| format!("parse {STATE_DIRECTORY}/{name}"))?,
        None => CreatedContainers::default(),
    };
    Ok((snapshot, created))
}

fn read_config(root: &Directory, agent: Agent) -> Result<Option<Snapshot>> {
    let (dir_name, filename) = agent.config();
    let Some(directory) = root.child(dir_name, false)? else {
        return Ok(None);
    };
    directory.read(filename)
}

fn parse_config(contents: &[u8], path: &Path) -> Result<Map<String, Value>> {
    serde_json::from_slice(contents)
        .with_context(|| format!("parse {} as a JSON object", path.display()))
}

fn expected_handlers(agent: Agent) -> Result<Vec<Expected>> {
    let executable = launcher()?;
    let executable = executable
        .to_str()
        .context("the ark executable path is not UTF-8")?;
    Ok(ark_events(agent)
        .into_iter()
        .map(|(event, role)| Expected {
            event,
            role,
            handler: agent.handler(executable, role),
        })
        .collect())
}

fn stop_index(agent: Agent) -> usize {
    ark_events(agent)
        .iter()
        .position(|(_, role)| *role == HookEvent::Stop)
        .expect("every agent has a Stop hook")
}

/// Status of a single expected ark hook slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookSlotStatus {
    Current,
    LauncherMismatch { registered: String },
    Missing,
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct EventHookStatus {
    pub event: &'static str,
    pub role: HookEvent,
    pub status: HookSlotStatus,
}

#[derive(Debug, Clone)]
pub enum AgentInstallStatus {
    NotInstalled {
        blocker: Option<String>,
    },
    InvalidConfig(String),
    Installed {
        disabled_reason: Option<String>,
        can_uninstall_cleanly: bool,
        events: Vec<EventHookStatus>,
    },
}

pub struct AgentInspection {
    pub agent: Agent,
    pub config_path: PathBuf,
    pub status: AgentInstallStatus,
}

/// Inspects an agent's hook configuration without modifying any files.
pub fn inspect(project: &Project, agent: Agent) -> Result<AgentInspection> {
    let config_path = agent.config_path();
    let full_path = project.root.path().join(&config_path);
    let expected = expected_handlers(agent)?;
    let status = inspect_status(&project.root, agent, &full_path, &expected);
    Ok(AgentInspection {
        agent,
        config_path,
        status,
    })
}

fn inspect_status(
    root: &Directory,
    agent: Agent,
    full_path: &Path,
    expected: &[Expected],
) -> AgentInstallStatus {
    let snapshot = match read_config(root, agent) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return AgentInstallStatus::NotInstalled { blocker: None },
        Err(error) => return AgentInstallStatus::InvalidConfig(format!("{error:#}")),
    };
    let object = match parse_config(&snapshot.contents, full_path) {
        Ok(object) => object,
        Err(error) => return AgentInstallStatus::InvalidConfig(format!("{error:#}")),
    };
    if agent == Agent::Agy {
        let Some(group) = object.get(AGY_GROUP) else {
            return AgentInstallStatus::NotInstalled { blocker: None };
        };
        let Some(group_map) = group.as_object() else {
            return AgentInstallStatus::InvalidConfig(format!(
                "the {AGY_GROUP} hook group must be an object"
            ));
        };
        let disabled_reason = match group.get("enabled") {
            None | Some(Value::Bool(true)) => None,
            Some(Value::Bool(false)) => Some(format!(
                "the {AGY_GROUP} hook group is disabled (enabled: false)"
            )),
            Some(_) => Some(format!(
                "the {AGY_GROUP} hook group has an invalid enabled flag"
            )),
        };
        let events: Vec<EventHookStatus> = expected
            .iter()
            .map(|entry| {
                let status = match agy_event_handler(group, entry) {
                    Ok(None) => HookSlotStatus::Missing,
                    Ok(Some(handler)) => classify_matched_handler(handler, entry, Agent::Agy),
                    Err(error) => {
                        let message = format!("{error:#}");
                        let detail = message
                            .split_once("; ")
                            .map_or(message.as_str(), |(reason, _)| reason);
                        HookSlotStatus::Invalid(detail.to_owned())
                    }
                };
                EventHookStatus {
                    event: entry.event,
                    role: entry.role,
                    status,
                }
            })
            .collect();
        let has_ark_hook = events.iter().any(|event| {
            matches!(
                event.status,
                HookSlotStatus::Current | HookSlotStatus::LauncherMismatch { .. }
            )
        });
        let has_invalid = events
            .iter()
            .any(|event| matches!(event.status, HookSlotStatus::Invalid(_)));
        let only_ark_keys = group_map
            .keys()
            .all(|key| key == "enabled" || expected.iter().any(|entry| entry.event == key));
        return AgentInstallStatus::Installed {
            disabled_reason,
            can_uninstall_cleanly: has_ark_hook && !has_invalid && only_ark_keys,
            events,
        };
    }

    let disabled_reason = if agent == Agent::Claude {
        check_claude_disable_all_hooks(&object, full_path)
            .err()
            .map(|error| format!("{error:#}"))
    } else {
        None
    };
    let Some(hooks) = object.get("hooks") else {
        return AgentInstallStatus::NotInstalled {
            blocker: disabled_reason,
        };
    };
    let found = match find_installed(hooks, expected, full_path, agent) {
        Ok(found) => found,
        Err(error) => return AgentInstallStatus::InvalidConfig(format!("{error:#}")),
    };
    if found.iter().all(Option::is_none) {
        return AgentInstallStatus::NotInstalled {
            blocker: disabled_reason,
        };
    }
    let events = expected
        .iter()
        .zip(found)
        .map(|(entry, slot)| {
            let status = match slot {
                None => HookSlotStatus::Missing,
                Some((group, handler)) => {
                    let actual = &hooks[entry.event][group]["hooks"][handler];
                    classify_matched_handler(actual, entry, agent)
                }
            };
            EventHookStatus {
                event: entry.event,
                role: entry.role,
                status,
            }
        })
        .collect();
    AgentInstallStatus::Installed {
        disabled_reason,
        can_uninstall_cleanly: true,
        events,
    }
}

fn classify_matched_handler(actual: &Value, expected: &Expected, agent: Agent) -> HookSlotStatus {
    if *actual == expected.handler {
        HookSlotStatus::Current
    } else {
        let registered = installed_launcher(actual, expected, agent)
            .unwrap_or_else(|| actual["command"].as_str().unwrap_or("<unknown>").to_owned());
        HookSlotStatus::LauncherMismatch { registered }
    }
}

/// Reports whether the project's Stop hook runs this ark executable.
pub fn is_configured(root: &Path, agent: Agent) -> Result<bool> {
    let root = Directory::open(root)?;
    let Some(snapshot) = read_config(&root, agent)? else {
        return Ok(false);
    };
    let (dir_name, filename) = agent.config();
    let path = root.path().join(dir_name).join(filename);
    let object = parse_config(&snapshot.contents, &path)?;
    let expected = expected_handlers(agent)?;
    let stop = stop_index(agent);
    if agent == Agent::Agy {
        let Some(group) = object.get(AGY_GROUP) else {
            return Ok(false);
        };
        if group.get("enabled").and_then(Value::as_bool) == Some(false) {
            return Ok(false);
        }
        // At hook time only the Stop handler decides; the user may have removed the
        // turn start handler to stop recording start times.
        return Ok(group.get("Stop") == Some(&json!([expected[stop].handler])));
    }
    let Some(hooks) = object.get("hooks") else {
        return Ok(false);
    };
    let found = find_installed(hooks, &expected, &path, agent)?;
    let Some((group, handler)) = found[stop] else {
        return Ok(false);
    };
    Ok(hooks["Stop"][group]["hooks"][handler] == expected[stop].handler)
}

/// Installs the ark hooks after approval and saves the turn duration threshold.
pub fn install(project: &Project, agent: Agent, min_minutes: Option<u64>) -> Result<()> {
    let (dir_name, filename) = agent.config();
    let settings_path = project.root.path().join(dir_name).join(filename);
    let existing = read_config(&project.root, agent)?;
    let original = existing.as_ref().map(|file| file.contents.as_slice());
    let mut settings = match original {
        Some(contents) => parse_config(contents, &settings_path)?,
        None => Map::new(),
    };
    let expected = expected_handlers(agent)?;
    let existing_hooks = settings.get("hooks");
    let created_hooks = agent != Agent::Agy && existing_hooks.is_none();
    let created_events = expected
        .iter()
        .filter_map(|expected| {
            (agent != Agent::Agy
                && existing_hooks
                    .and_then(|hooks| hooks.get(expected.event))
                    .is_none())
            .then_some(expected.event.to_owned())
        })
        .collect::<Vec<_>>();
    let previous = match agent {
        Agent::Agy => prepare_agy(&mut settings, &expected)?,
        Agent::Claude | Agent::Codex => {
            prepare_grouped(&mut settings, &expected, &settings_path, agent)?
        }
    };

    let changes = expected
        .iter()
        .zip(&previous)
        .filter(|(expected, previous)| previous.as_ref() != Some(&expected.handler))
        .collect::<Vec<_>>();
    if changes.is_empty() {
        let _lock = project.root.lock_directory()?;
        let threshold = turn::prepare_min_minutes(project, min_minutes)?;
        threshold.save()?;
        report_installation(agent, &settings_path, threshold.minutes());
        return Ok(());
    }
    for (expected, previous) in &changes {
        let event = expected.event;
        if let Some(previous) = previous {
            println!(
                "Update the ark {event} hook in {}?",
                settings_path.display()
            );
            println!(
                "From: {}\nTo: {}",
                previous["command"], expected.handler["command"]
            );
        } else {
            println!("Add this {event} hook to {}?", settings_path.display());
            println!("{}", serde_json::to_string_pretty(&expected.handler)?);
        }
    }
    if !approved("Save the hooks?")? {
        if previous.iter().any(Option::is_some) {
            println!("Kept the existing hooks.");
        } else {
            println!("Retrospectives are inactive.");
        }
        return Ok(());
    }

    let contents = format!("{}\n", serde_json::to_string_pretty(&settings)?);
    let _lock = project.root.lock_directory()?;
    let threshold = turn::prepare_min_minutes(project, min_minutes)?;
    let state = project.root.create_child(STATE_DIRECTORY)?;
    let name = ownership_name(agent);
    let (ownership, mut created) = read_ownership(Some(&state), &name)?;
    if previous.iter().all(Option::is_none) {
        created = CreatedContainers::default();
    }
    created.file |= original.is_none();
    created.hooks |= created_hooks;
    for event in created_events {
        if !created.events.contains(&event) {
            created.events.push(event);
        }
    }
    let (directory, made_directory) = project.root.create_child_tracked(dir_name)?;
    if made_directory {
        created.directory = Some(directory.identity()?);
    }
    let ownership_contents = serde_json::to_vec(&created)?;
    directory.replace_then(filename, original, contents.as_bytes(), || {
        let old = ownership.as_ref().map(|file| file.contents.as_slice());
        if old == Some(&ownership_contents) {
            return threshold.save();
        }
        state.replace_then(&name, old, &ownership_contents, || threshold.save())
    })?;
    report_installation(agent, &settings_path, threshold.minutes());
    Ok(())
}

pub fn approved(prompt: &str) -> Result<bool> {
    print!("{prompt} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// Removes the installed ark handlers after displaying them for approval.
pub fn uninstall(project: &Project, agent: Agent) -> Result<()> {
    let (dir_name, filename) = agent.config();
    let path = project.root.path().join(dir_name).join(filename);
    let report_absent = || println!("No ark hooks are installed in {}.", path.display());
    let Some(snapshot) = read_config(&project.root, agent)? else {
        report_absent();
        return Ok(());
    };
    let mut settings = parse_config(&snapshot.contents, &path)?;
    let expected = expected_handlers(agent)?;
    let mut removed = Vec::new();
    if agent == Agent::Agy {
        remove_agy(&mut settings, &expected, &mut removed);
    } else if let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
        remove_grouped(hooks, &expected, agent, &mut removed);
    }
    if removed.is_empty() {
        report_absent();
        return Ok(());
    }

    let state = project.root.child(STATE_DIRECTORY, false)?;
    let name = ownership_name(agent);
    let (ownership, created) = read_ownership(state.as_ref(), &name)?;
    if agent != Agent::Agy
        && let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut)
    {
        for event in &created.events {
            if hooks
                .get(event)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                hooks.remove(event);
            }
        }
        if created.hooks && hooks.is_empty() {
            settings.remove("hooks");
        }
    }
    for (event, handler) in removed {
        println!("Remove this {event} hook from {}?", path.display());
        println!("{}", serde_json::to_string_pretty(&handler)?);
    }
    let delete_file = created.file && settings.is_empty();
    if delete_file {
        println!("Remove the empty settings file at {}?", path.display());
    }
    if !approved("Remove the hooks?")? {
        println!("Kept the existing hooks.");
        return Ok(());
    }

    let _lock = project.root.lock_directory()?;
    let directory = project
        .root
        .child(dir_name, false)?
        .context("the hook directory was deleted")?;
    directory.verify_snapshot(filename, &snapshot)?;
    let clear_ownership = || {
        if let (Some(state), Some(ownership)) = (&state, &ownership) {
            state.remove_then(&name, &ownership.contents, || Ok(()))?;
        }
        Ok(())
    };
    if delete_file {
        directory.remove_then(filename, &snapshot.contents, clear_ownership)?;
        if let Some(identity) = created.directory
            && let Err(error) = project.root.remove_empty_child(dir_name, identity)
        {
            diagnostics::warning(format_args!(
                "clean up {}: {error:#}",
                project.root.path().join(dir_name).display()
            ));
        }
    } else {
        let contents = format!("{}\n", serde_json::to_string_pretty(&settings)?);
        directory.replace_then(
            filename,
            Some(&snapshot.contents),
            contents.as_bytes(),
            clear_ownership,
        )?;
    }
    println!(
        "Removed ark hooks from {}. The .ark/ directory is kept.",
        path.display()
    );
    Ok(())
}

fn remove_agy(
    settings: &mut Map<String, Value>,
    expected: &[Expected],
    removed: &mut Vec<(&'static str, Value)>,
) {
    let Some(group) = settings.get_mut(AGY_GROUP).and_then(Value::as_object_mut) else {
        return;
    };
    for entry in expected {
        if let Some(handlers) = group.get_mut(entry.event).and_then(Value::as_array_mut)
            && remove_handlers(handlers, entry, Agent::Agy, removed)
            && handlers.is_empty()
        {
            group.remove(entry.event);
        }
    }
    if !removed.is_empty()
        && group
            .iter()
            .all(|(key, value)| key == "enabled" || value.as_array().is_some_and(Vec::is_empty))
    {
        settings.remove(AGY_GROUP);
    }
}

fn remove_grouped(
    hooks: &mut Map<String, Value>,
    expected: &[Expected],
    agent: Agent,
    removed: &mut Vec<(&'static str, Value)>,
) {
    for entry in expected {
        let Some(groups) = hooks.get_mut(entry.event).and_then(Value::as_array_mut) else {
            continue;
        };
        groups.retain_mut(|group| {
            let Some(group) = group.as_object_mut() else {
                return true;
            };
            if !matches_all(group.get("matcher")) {
                return true;
            }
            let has_only_hooks = group.len() == 1;
            let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let changed = remove_handlers(handlers, entry, agent, removed);
            !changed || !handlers.is_empty() || !has_only_hooks
        });
    }
}

fn remove_handlers(
    handlers: &mut Vec<Value>,
    expected: &Expected,
    agent: Agent,
    removed: &mut Vec<(&'static str, Value)>,
) -> bool {
    let before = handlers.len();
    handlers.retain(|handler| {
        if matches_except_launcher(handler, expected, agent) {
            removed.push((expected.event, handler.clone()));
            return false;
        }
        true
    });
    handlers.len() != before
}

fn matches_all(matcher: Option<&Value>) -> bool {
    matcher.is_none_or(|value| matches!(value.as_str(), Some("" | "*")))
}

fn report_installation(agent: Agent, path: &Path, minutes: u64) {
    match agent {
        Agent::Claude => println!("Retrospectives are active in {}.", path.display()),
        Agent::Codex => println!(
            "Hooks configured in {}. Trust the project and review the hooks in Codex /hooks.",
            path.display()
        ),
        Agent::Agy => println!(
            "Hooks configured in {}. Check /hooks in Antigravity.",
            path.display()
        ),
    }
    if minutes == 0 {
        println!("A retrospective runs after every turn.");
    } else {
        println!(
            "A retrospective runs when a turn takes at least {minutes} minute(s), \
             measured from the prompt to the end of the turn, including time spent waiting for permission approval."
        );
    }
}

fn check_claude_disable_all_hooks(object: &Map<String, Value>, path: &Path) -> Result<()> {
    if let Some(disabled) = object.get("disableAllHooks") {
        let disabled = disabled
            .as_bool()
            .with_context(|| format!("{}: disableAllHooks must be a boolean", path.display()))?;
        ensure!(!disabled, "{}: disableAllHooks is true", path.display());
    }
    Ok(())
}

fn prepare_grouped(
    object: &mut Map<String, Value>,
    expected: &[Expected],
    path: &Path,
    agent: Agent,
) -> Result<Vec<Option<Value>>> {
    if agent == Agent::Claude {
        check_claude_disable_all_hooks(object, path)?;
    }
    let hooks = object.entry("hooks").or_insert_with(|| json!({}));
    let found = find_installed(hooks, expected, path, agent)?;
    let mut previous = Vec::with_capacity(expected.len());
    for (expected, found) in expected.iter().zip(found) {
        let Some((group, handler)) = found else {
            previous.push(None);
            continue;
        };
        let entry = &mut hooks[expected.event][group]["hooks"][handler];
        previous.push(Some(std::mem::replace(entry, expected.handler.clone())));
    }
    for (expected, previous) in expected.iter().zip(&previous) {
        if previous.is_some() {
            continue;
        }
        hooks
            .as_object_mut()
            .expect("validated hooks")
            .entry(expected.event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("validated hook groups")
            .push(json!({ "hooks": [expected.handler] }));
    }
    Ok(previous)
}

fn prepare_agy(
    object: &mut Map<String, Value>,
    expected: &[Expected],
) -> Result<Vec<Option<Value>>> {
    let Some(group) = object.get_mut(AGY_GROUP) else {
        let group = expected
            .iter()
            .map(|expected| (expected.event.to_owned(), json!([expected.handler])))
            .collect::<Map<_, _>>();
        object.insert(AGY_GROUP.to_owned(), Value::Object(group));
        return Ok(vec![None; expected.len()]);
    };
    let previous = agy_handlers(group, expected)?
        .into_iter()
        .map(|handler| handler.cloned())
        .collect();
    for expected in expected {
        group[expected.event] = json!([expected.handler]);
    }
    Ok(previous)
}

/// Returns the existing ark handler for each expected event in the Antigravity group.
/// Missing events (such as a removed Stop or turn-start handler) are returned as `None`
/// so `init` can restore them while preserving other keys in the group.
fn agy_handlers<'a>(group: &'a Value, expected: &[Expected]) -> Result<Vec<Option<&'a Value>>> {
    ensure!(
        group.is_object(),
        "the {AGY_GROUP} hook group must be an object"
    );
    ensure!(
        group
            .get("enabled")
            .is_none_or(|v| v.as_bool() == Some(true)),
        "the {AGY_GROUP} hook group is disabled or has an invalid enabled flag"
    );
    expected
        .iter()
        .map(|expected| agy_event_handler(group, expected))
        .collect()
}

fn agy_event_handler<'a>(group: &'a Value, expected: &Expected) -> Result<Option<&'a Value>> {
    let event = expected.event;
    let Some(entries) = group.get(event) else {
        return Ok(None);
    };
    let entries = entries.as_array().with_context(|| {
        format!(
            "existing {AGY_GROUP} group has invalid {event} handlers; move custom handlers to another group outside {AGY_GROUP} and run `ark init --agent agy`"
        )
    })?;
    if entries.is_empty() {
        return Ok(None);
    }
    let [entry] = entries.as_slice() else {
        bail!(
            "expected at most one {event} handler in the existing {AGY_GROUP} group; move custom handlers to another group outside {AGY_GROUP} and run `ark init --agent agy`"
        );
    };
    ensure!(
        matches_except_launcher(entry, expected, Agent::Agy),
        "unexpected {event} handler in existing {AGY_GROUP} group; move custom handlers to another group outside {AGY_GROUP} and run `ark init --agent agy`"
    );
    Ok(Some(entry))
}

/// Finds the ark handler for each expected event, as (group, handler) indexes.
/// Any other ark handler, in any event, is an error.
fn find_installed(
    hooks: &Value,
    expected: &[Expected],
    path: &Path,
    agent: Agent,
) -> Result<Vec<Option<(usize, usize)>>> {
    let hooks = hooks
        .as_object()
        .with_context(|| format!("{}: hooks must be an object", path.display()))?;
    let mut found = vec![None; expected.len()];
    for (event, groups) in hooks {
        let groups = groups
            .as_array()
            .with_context(|| format!("{}: hooks.{event} must be an array", path.display()))?;
        for (group_index, group) in groups.iter().enumerate() {
            let matcher = group.get("matcher");
            ensure!(
                matcher.is_none_or(Value::is_string),
                "{}: a hooks.{event} matcher must be a string",
                path.display(),
            );
            let entries = group
                .get("hooks")
                .and_then(Value::as_array)
                .with_context(|| {
                    format!(
                        "{}: a hooks.{event} group has no hooks array",
                        path.display()
                    )
                })?;
            for (handler_index, entry) in entries.iter().enumerate() {
                if !is_ark(entry, expected, agent) {
                    if agent == Agent::Claude {
                        validate_handler(entry).with_context(|| {
                            format!("{}: invalid hooks.{event} handler {entry}", path.display())
                        })?;
                    }
                    continue;
                }

                let slot = expected.iter().position(|expected| {
                    expected.event == event && matches_except_launcher(entry, expected, agent)
                });
                match slot {
                    Some(slot) if matches_all(matcher) && found[slot].is_none() => {
                        found[slot] = Some((group_index, handler_index));
                    }
                    _ => {
                        let mut message = format!(
                            "{}: unexpected ark hook in {event} (matcher: {})\nFound: {}",
                            path.display(),
                            matcher.unwrap_or(&Value::Null),
                            serde_json::to_string_pretty(entry)?,
                        );
                        for expected in expected {
                            message.push_str(&format!(
                                "\nExpected in {}: {}",
                                expected.event,
                                serde_json::to_string_pretty(&expected.handler)?
                            ));
                        }
                        bail!(message);
                    }
                }
            }
        }
    }
    Ok(found)
}

fn installed_launcher(entry: &Value, expected: &Expected, agent: Agent) -> Option<String> {
    let command = entry["command"].as_str()?;
    let path = match agent {
        Agent::Claude => command.to_owned(),
        Agent::Codex | Agent::Agy => {
            let (quoted, _args) = command.rsplit_once(" hook --agent ")?;
            let inner = quoted
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))?;
            inner.replace("'\"'\"'", "'")
        }
    };
    (Path::new(&path).is_absolute() && agent.handler(&path, expected.role) == *entry)
        .then_some(path)
}

fn matches_except_launcher(entry: &Value, expected: &Expected, agent: Agent) -> bool {
    *entry == expected.handler || installed_launcher(entry, expected, agent).is_some()
}

fn validate_handler(handler: &Value) -> Result<()> {
    let kind = handler
        .get("type")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty())
        .context("type must be a non-empty string")?;
    let required = match kind {
        "command" => {
            if let Some(args) = handler.get("args") {
                ensure!(
                    args.as_array()
                        .is_some_and(|args| args.iter().all(Value::is_string)),
                    "args must be an array of strings",
                );
            }
            &["command"][..]
        }
        "http" => &["url"],
        "mcp_tool" => &["server", "tool"],
        "prompt" | "agent" => &["prompt"],
        _ => &[],
    };
    for field in required {
        ensure!(
            handler
                .get(*field)
                .and_then(Value::as_str)
                .is_some_and(|value| !value.is_empty()),
            "{field} must be a non-empty string",
        );
    }
    Ok(())
}

fn is_ark(entry: &Value, expected: &[Expected], agent: Agent) -> bool {
    if entry.get("statusMessage").and_then(Value::as_str) == Some(STATUS_MESSAGE) {
        return true;
    }
    if expected
        .iter()
        .any(|expected| matches_except_launcher(entry, expected, agent))
    {
        return true;
    }
    let Some(command) = entry.get("command").and_then(Value::as_str) else {
        return false;
    };
    let arguments = entry.get("args").and_then(Value::as_array);
    let is_ark_path = |path: &str| {
        expected
            .iter()
            .any(|expected| expected.handler["command"].as_str() == Some(path))
            || Path::new(path).file_name().and_then(|name| name.to_str()) == Some("ark")
    };
    if is_ark_path(command) {
        return arguments
            .is_some_and(|arguments| arguments.first().and_then(Value::as_str) == Some("hook"));
    }

    // Only the exact forms ark installs count, so a user hook such as
    // `/x/ark hook pre-commit` or `ark hook --agent codex || true` is left alone.
    command.match_indices(" hook").any(|(index, word)| {
        let arguments = command[index + word.len()..]
            .split_whitespace()
            .collect::<Vec<_>>();
        let is_agent = |name: &str| ["claude", "codex", "agy"].contains(&name);
        let exact = match arguments.as_slice() {
            [] => true,
            ["--agent", agent] => is_agent(agent),
            ["--agent", agent, "--event", "turn-start"] => is_agent(agent),
            _ => false,
        };
        exact && is_ark_path(command[..index].trim_end().trim_matches(['\'', '"']))
    })
}
