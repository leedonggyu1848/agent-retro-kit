use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::project::Project;

const DIRECTORY: &str = ".claude";
const SETTINGS: &str = "settings.json";
const STATUS_MESSAGE: &str = "ark retrospective";

pub fn launcher() -> Result<PathBuf> {
    let Some(path) = std::env::var_os("ARK_LAUNCHER").map(PathBuf::from) else {
        return std::env::current_exe().context("find the ark executable");
    };
    ensure!(path.is_absolute(), "ARK_LAUNCHER must be an absolute path");
    Ok(path)
}

pub fn install(project: &Project) -> Result<()> {
    let settings_path = project.root.path().join(DIRECTORY).join(SETTINGS);
    let existing = project
        .root
        .child(DIRECTORY, false)?
        .map(|directory| directory.read(SETTINGS))
        .transpose()?
        .flatten();
    let original = existing.as_ref().map(|file| file.contents.as_slice());
    let mut settings: Value = match original {
        Some(contents) => serde_json::from_slice(contents)
            .with_context(|| format!("parse {}", settings_path.display()))?,
        None => json!({}),
    };
    let object = settings
        .as_object_mut()
        .with_context(|| format!("{} must contain a JSON object", settings_path.display()))?;

    if let Some(disabled) = object.get("disableAllHooks") {
        let disabled = disabled.as_bool().with_context(|| {
            format!(
                "{}: disableAllHooks must be a boolean",
                settings_path.display()
            )
        })?;
        ensure!(
            !disabled,
            "{}: disableAllHooks is true",
            settings_path.display()
        );
    }

    let executable = launcher()?;
    let executable = executable
        .to_str()
        .context("the ark executable path is not UTF-8")?;
    let expected = json!({
        "type": "command",
        "command": executable,
        "args": ["hook"],
        "statusMessage": STATUS_MESSAGE,
    });

    let hooks = object.entry("hooks").or_insert_with(|| json!({}));
    let location = find_installed(hooks, &expected, &settings_path)?;
    if let Some((group, handler)) = location {
        let entry = &mut hooks["Stop"][group]["hooks"][handler];
        if *entry == expected {
            println!("Retrospectives are active in {}.", settings_path.display());
            return Ok(());
        }

        println!("Update the ark Stop hook in {}?", settings_path.display());
        println!("From: {}\nTo: {}", entry["command"], expected["command"]);
        *entry = expected;
    } else {
        let group = json!({ "hooks": [expected] });
        println!("Add this Stop hook to {}?", settings_path.display());
        println!("{}", serde_json::to_string_pretty(&group)?);
        hooks
            .as_object_mut()
            .expect("validated hooks")
            .entry("Stop")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .expect("validated Stop hook groups")
            .push(group);
    }
    print!("Save the Stop hook? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        if location.is_some() {
            println!("Kept the existing Stop hook.");
        } else {
            println!("Retrospectives are inactive.");
        }
        return Ok(());
    }

    let contents = format!("{}\n", serde_json::to_string_pretty(&settings)?);
    let directory = project.root.create_child(DIRECTORY)?;
    directory.replace(SETTINGS, original, contents.as_bytes())?;
    println!("Retrospectives are active in {}.", settings_path.display());
    Ok(())
}

fn find_installed(hooks: &Value, expected: &Value, path: &Path) -> Result<Option<(usize, usize)>> {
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
                    validate_handler(entry).with_context(|| {
                        format!("{}: invalid hooks.{event} handler {entry}", path.display())
                    })?;
                    continue;
                }

                let matches_stop =
                    matcher.is_none_or(|value| matches!(value.as_str(), Some("" | "*")));
                if found.is_some()
                    || event != "Stop"
                    || !matches_stop
                    || !matches_except_launcher(entry, expected)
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

fn matches_except_launcher(entry: &Value, expected: &Value) -> bool {
    let Some(command) = entry["command"].as_str() else {
        return false;
    };
    if !Path::new(command).is_absolute() {
        return false;
    }
    let mut relocated = entry.clone();
    relocated["command"] = expected["command"].clone();
    relocated == *expected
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
