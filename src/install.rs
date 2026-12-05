use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde_json::{Map, Value, json};

use crate::files::{Directory, Snapshot};
use crate::project::Project;

const AGY_GROUP: &str = "ark-retrospective";
const STATUS_MESSAGE: &str = "ark retrospective";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Agent {
    Claude,
    Codex,
    Agy,
}

impl Agent {
    fn config(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => (".claude", "settings.json"),
            Self::Codex => (".codex", "hooks.json"),
            Self::Agy => (".agents", "hooks.json"),
        }
    }

    fn handler(self, executable: &str) -> Value {
        let quoted = shell_quote(executable);
        match self {
            Self::Claude => json!({
                "type": "command", "command": executable, "args": ["hook"],
                "statusMessage": STATUS_MESSAGE,
            }),
            Self::Codex => json!({
                "type": "command", "command": format!("{quoted} hook --agent codex"),
                "statusMessage": STATUS_MESSAGE,
            }),
            Self::Agy => json!({
                "type": "command", "command": format!("{quoted} hook --agent agy"),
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

fn expected_handler(agent: Agent) -> Result<Value> {
    let executable = launcher()?;
    Ok(agent.handler(
        executable
            .to_str()
            .context("the ark executable path is not UTF-8")?,
    ))
}

pub fn is_configured(root: &Path, agent: Agent) -> Result<bool> {
    let root = Directory::open(root)?;
    let Some(snapshot) = read_config(&root, agent)? else {
        return Ok(false);
    };
    let (dir_name, filename) = agent.config();
    let path = root.path().join(dir_name).join(filename);
    let object = parse_config(&snapshot.contents, &path)?;
    let expected = expected_handler(agent)?;
    if agent == Agent::Agy {
        let Some(group) = object.get(AGY_GROUP) else {
            return Ok(false);
        };
        if group.get("enabled").and_then(Value::as_bool) == Some(false) {
            return Ok(false);
        }
        return Ok(agy_handler(group, &expected)
            .with_context(|| format!("inspect {}", path.display()))?
            == &expected);
    }
    let Some(hooks) = object.get("hooks") else {
        return Ok(false);
    };
    let Some((group, handler)) = find_installed(hooks, &expected, &path, agent)? else {
        return Ok(false);
    };
    Ok(hooks["Stop"][group]["hooks"][handler] == expected)
}

pub fn install(project: &Project, agent: Agent) -> Result<()> {
    let (dir_name, filename) = agent.config();
    let settings_path = project.root.path().join(dir_name).join(filename);
    let existing = read_config(&project.root, agent)?;
    let original = existing.as_ref().map(|file| file.contents.as_slice());
    let mut settings = match original {
        Some(contents) => parse_config(contents, &settings_path)?,
        None => Map::new(),
    };
    let expected = expected_handler(agent)?;
    let previous = match agent {
        Agent::Agy => prepare_agy(&mut settings, &expected)?,
        Agent::Claude | Agent::Codex => {
            prepare_grouped(&mut settings, &expected, &settings_path, agent)?
        }
    };

    if previous.as_ref() == Some(&expected) {
        print_configured(agent, &settings_path);
        return Ok(());
    }
    if let Some(previous) = &previous {
        println!("Update the ark Stop hook in {}?", settings_path.display());
        println!("From: {}\nTo: {}", previous["command"], expected["command"]);
    } else {
        println!("Add this Stop hook to {}?", settings_path.display());
        println!("{}", serde_json::to_string_pretty(&expected)?);
    }
    print!("Save the Stop hook? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        if previous.is_some() {
            println!("Kept the existing Stop hook.");
        } else {
            println!("Retrospectives are inactive.");
        }
        return Ok(());
    }

    let contents = format!("{}\n", serde_json::to_string_pretty(&settings)?);
    let directory = project.root.create_child(dir_name)?;
    directory.replace(filename, original, contents.as_bytes())?;
    print_configured(agent, &settings_path);
    Ok(())
}

fn print_configured(agent: Agent, path: &Path) {
    match agent {
        Agent::Claude => println!("Retrospectives are active in {}.", path.display()),
        Agent::Codex => println!(
            "Stop hook configured in {}. Trust the project and review the hook in Codex /hooks.",
            path.display()
        ),
        Agent::Agy => println!(
            "Stop hook configured in {}. Check /hooks in Antigravity.",
            path.display()
        ),
    }
}

fn prepare_grouped(
    object: &mut Map<String, Value>,
    expected: &Value,
    path: &Path,
    agent: Agent,
) -> Result<Option<Value>> {
    if agent == Agent::Claude
        && let Some(disabled) = object.get("disableAllHooks")
    {
        let disabled = disabled
            .as_bool()
            .with_context(|| format!("{}: disableAllHooks must be a boolean", path.display()))?;
        ensure!(!disabled, "{}: disableAllHooks is true", path.display());
    }
    let hooks = object.entry("hooks").or_insert_with(|| json!({}));
    if let Some((group, handler)) = find_installed(hooks, expected, path, agent)? {
        let entry = &mut hooks["Stop"][group]["hooks"][handler];
        return Ok(Some(std::mem::replace(entry, expected.clone())));
    }
    hooks
        .as_object_mut()
        .expect("validated hooks")
        .entry("Stop")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .expect("validated Stop hook groups")
        .push(json!({ "hooks": [expected] }));
    Ok(None)
}

fn prepare_agy(object: &mut Map<String, Value>, expected: &Value) -> Result<Option<Value>> {
    let Some(group) = object.get_mut(AGY_GROUP) else {
        object.insert(AGY_GROUP.to_owned(), json!({"Stop": [expected]}));
        return Ok(None);
    };
    let previous = agy_handler(group, expected)?.clone();
    group["Stop"][0] = expected.clone();
    Ok(Some(previous))
}

fn agy_handler<'a>(group: &'a Value, expected: &Value) -> Result<&'a Value> {
    ensure!(
        group
            .get("enabled")
            .is_none_or(|v| v.as_bool() == Some(true)),
        "the {AGY_GROUP} hook group is disabled or has an invalid enabled flag"
    );
    let entries = group
        .get("Stop")
        .and_then(Value::as_array)
        .with_context(|| format!("existing {AGY_GROUP} group has no Stop handlers"))?;
    let [entry] = entries.as_slice() else {
        bail!("expected exactly one Stop handler in the existing {AGY_GROUP} group");
    };
    ensure!(
        matches_except_launcher(entry, expected, Agent::Agy),
        "unexpected Stop handler in existing {AGY_GROUP} group"
    );
    Ok(entry)
}

fn find_installed(
    hooks: &Value,
    expected: &Value,
    path: &Path,
    agent: Agent,
) -> Result<Option<(usize, usize)>> {
    let hooks = hooks
        .as_object()
        .with_context(|| format!("{}: hooks must be an object", path.display()))?;
    let mut found = None;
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
                if !is_ark(entry, expected) {
                    if agent == Agent::Claude {
                        validate_handler(entry).with_context(|| {
                            format!("{}: invalid hooks.{event} handler {entry}", path.display())
                        })?;
                    }
                    continue;
                }

                let matches_stop =
                    matcher.is_none_or(|value| matches!(value.as_str(), Some("" | "*")));
                if found.is_some()
                    || event != "Stop"
                    || !matches_stop
                    || !matches_except_launcher(entry, expected, agent)
                {
                    bail!(
                        "{}: unexpected ark hook in {event} (matcher: {})\nFound: {}\nExpected in Stop: {}",
                        path.display(),
                        matcher.unwrap_or(&Value::Null),
                        serde_json::to_string_pretty(entry)?,
                        serde_json::to_string_pretty(expected)?,
                    );
                }
                found = Some((group_index, handler_index));
            }
        }
    }
    Ok(found)
}

fn matches_except_launcher(entry: &Value, expected: &Value, agent: Agent) -> bool {
    if entry == expected {
        return true;
    }
    let Some(command) = entry["command"].as_str() else {
        return false;
    };
    let path = match agent {
        Agent::Claude => command.to_owned(),
        Agent::Codex | Agent::Agy => {
            let Some((quoted, _args)) = command.rsplit_once(" hook --agent ") else {
                return false;
            };
            let Some(inner) = quoted.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) else {
                return false;
            };
            inner.replace("'\"'\"'", "'")
        }
    };
    Path::new(&path).is_absolute() && agent.handler(&path) == *entry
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

fn is_ark(entry: &Value, expected: &Value) -> bool {
    if entry.get("statusMessage").and_then(Value::as_str) == Some(STATUS_MESSAGE) {
        return true;
    }
    let Some(command) = entry.get("command").and_then(Value::as_str) else {
        return false;
    };
    let arguments = entry.get("args").and_then(Value::as_array);
    let is_ark_path = |path: &str| {
        expected["command"].as_str() == Some(path)
            || Path::new(path).file_name().and_then(|name| name.to_str()) == Some("ark")
    };
    if is_ark_path(command) {
        return arguments
            .is_some_and(|arguments| arguments.first().and_then(Value::as_str) == Some("hook"));
    }

    command
        .rsplit_once(char::is_whitespace)
        .is_some_and(|(path, argument)| {
            argument == "hook" && is_ark_path(path.trim_end().trim_matches(['\'', '"']))
        })
}
