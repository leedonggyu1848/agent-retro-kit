use std::fmt::Arguments;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::diagnostics;
use crate::install::{
    ALL_AGENTS, Agent, AgentInspection, AgentInstallStatus, HookEvent, HookSlotStatus, inspect,
    launcher,
};
use crate::project::Project;
use crate::proposals::{STATE_DIRECTORY, inspect_proposals};
use crate::turn::{ConfigStatus, DEFAULT_MIN_MINUTES, inspect_config, inspect_turns};

const CLI_TIMEOUT: Duration = Duration::from_secs(2);
const CLI_POLL_INTERVAL: Duration = Duration::from_millis(20);
const CLI_OUTPUT_LIMIT: u64 = 4096;
const MIN_CLAUDE_VERSION: (u64, u64, u64) = (2, 1, 196);

#[derive(Debug, Clone, PartialEq, Eq)]
enum CliVersion {
    Detected(String),
    NotFound,
    Failed(String),
    TimedOut(Duration),
}

pub fn run(project: &Project) -> Result<ExitCode> {
    let executable = launcher()?;
    let inspections = ALL_AGENTS
        .into_iter()
        .map(|agent| inspect(project, agent))
        .collect::<Result<Vec<_>>>()?;
    let cli_versions = probe_all_clis(CLI_TIMEOUT);

    let mut out = io::stdout().lock();
    let mut problems = 0usize;
    let mut warnings = 0usize;

    writeln!(out, "Project: {}", project.root.path().display())?;
    writeln!(
        out,
        "ark: {} ({})",
        executable.display(),
        env!("CARGO_PKG_VERSION")
    )?;
    writeln!(out)?;
    writeln!(out, "Agents:")?;

    for (inspection, version) in inspections.iter().zip(&cli_versions) {
        report_agent(&mut out, inspection, version, &mut problems, &mut warnings)?;
    }

    if inspections
        .iter()
        .all(|item| matches!(item.status, AgentInstallStatus::NotInstalled { .. }))
    {
        problems += 1;
        finding(
            &mut out,
            "hooks",
            format_args!("  problem: no agent hooks are installed in this project"),
        )?;
        let claude_blocked = inspections.iter().any(|item| {
            item.agent == Agent::Claude
                && matches!(
                    item.status,
                    AgentInstallStatus::NotInstalled { blocker: Some(_) }
                )
        });
        if claude_blocked {
            writeln!(
                out,
                "  fix: set \"disableAllHooks\": false (or remove it) in .claude/settings.json before running `ark init`, or run `ark init --agent codex` or `ark init --agent agy`"
            )?;
        } else {
            writeln!(
                out,
                "  fix: run `ark init`, `ark init --agent codex`, or `ark init --agent agy`"
            )?;
        }
    }

    let preferred_init = inspections
        .iter()
        .find(|item| !matches!(item.status, AgentInstallStatus::NotInstalled { .. }))
        .map_or_else(
            || Agent::Claude.init_command(),
            |item| item.agent.init_command(),
        );

    writeln!(out)?;
    writeln!(out, "State ({STATE_DIRECTORY}/):")?;
    report_state(&mut out, project, preferred_init, &mut problems)?;

    writeln!(out)?;
    report_summary(&mut out, problems, warnings)?;

    Ok(if problems == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn report_agent(
    out: &mut impl Write,
    inspection: &AgentInspection,
    version: &CliVersion,
    problems: &mut usize,
    warnings: &mut usize,
) -> Result<()> {
    let name = inspection.agent.name();
    let config = inspection.config_path.display();
    let init_cmd = inspection.agent.init_command();
    let uninstall_cmd = inspection.agent.uninstall_command();

    match &inspection.status {
        AgentInstallStatus::NotInstalled { blocker: None } => {
            writeln!(out, "  {name} ({config}): not installed")?;
            report_uninstalled_cli(out, name, version)?;
        }
        AgentInstallStatus::NotInstalled {
            blocker: Some(reason),
        } => {
            writeln!(out, "  {name} ({config}): not installed")?;
            finding(out, name, format_args!("    note: {reason}"))?;
            report_uninstalled_cli(out, name, version)?;
        }
        AgentInstallStatus::InvalidConfig(message) => {
            *problems += 1;
            writeln!(out, "  {name} ({config}): problem")?;
            finding(out, name, format_args!("    problem: {message}"))?;
            writeln!(out, "    fix: fix {config} and run `{init_cmd}`")?;
            report_installed_cli(out, inspection.agent, version, problems, warnings)?;
        }
        AgentInstallStatus::Installed {
            disabled_reason,
            can_uninstall_cleanly,
            events,
        } => {
            let hook_problems = usize::from(disabled_reason.is_some())
                + events
                    .iter()
                    .filter(|event| event.status != HookSlotStatus::Current)
                    .count();
            let claude_outdated = claude_version_problem(inspection.agent, version).is_some();
            let agent_problems = hook_problems + usize::from(claude_outdated);
            let cli_warning = matches!(
                version,
                CliVersion::NotFound | CliVersion::Failed(_) | CliVersion::TimedOut(_)
            );

            *problems += hook_problems;

            if agent_problems > 0 {
                writeln!(out, "  {name} ({config}): problem")?;
            } else if cli_warning {
                writeln!(out, "  {name} ({config}): ok (1 warning)")?;
            } else {
                writeln!(out, "  {name} ({config}): ok")?;
            }

            if let Some(reason) = disabled_reason {
                finding(out, name, format_args!("    problem: {reason}"))?;
            }

            let turn_start_missing = events
                .iter()
                .any(|e| e.role == HookEvent::TurnStart && e.status == HookSlotStatus::Missing);
            let stop_registered = events.iter().any(|e| {
                e.role == HookEvent::Stop
                    && matches!(
                        e.status,
                        HookSlotStatus::Current | HookSlotStatus::LauncherMismatch { .. }
                    )
            });
            let legacy_stop_only = turn_start_missing && stop_registered;

            if events
                .iter()
                .all(|event| event.status == HookSlotStatus::Current)
            {
                let names = events
                    .iter()
                    .map(|event| event.event)
                    .collect::<Vec<_>>()
                    .join(", ");
                writeln!(out, "    hooks: {names}")?;
            } else {
                writeln!(out, "    hooks:")?;
                for event in events {
                    match &event.status {
                        HookSlotStatus::Current => {
                            writeln!(out, "      {}: ok", event.event)?;
                        }
                        HookSlotStatus::LauncherMismatch { registered } => {
                            finding(
                                out,
                                name,
                                format_args!(
                                    "      {}: launcher mismatch (registered: {registered})",
                                    event.event
                                ),
                            )?;
                        }
                        HookSlotStatus::Missing
                            if legacy_stop_only && event.role == HookEvent::TurnStart =>
                        {
                            finding(
                                out,
                                name,
                                format_args!(
                                    "      {}: missing (0.1.x Stop-only installation)",
                                    event.event
                                ),
                            )?;
                        }
                        HookSlotStatus::Missing => {
                            finding(out, name, format_args!("      {}: missing", event.event))?;
                        }
                        HookSlotStatus::Invalid(reason) => {
                            finding(
                                out,
                                name,
                                format_args!("      {}: invalid ({reason})", event.event),
                            )?;
                        }
                    }
                }
            }

            if hook_problems > 0 {
                let has_invalid = events
                    .iter()
                    .any(|event| matches!(event.status, HookSlotStatus::Invalid(_)));
                let has_event_problem = events
                    .iter()
                    .any(|event| event.status != HookSlotStatus::Current);
                if disabled_reason.is_some() {
                    match inspection.agent {
                        Agent::Agy if has_invalid => {
                            writeln!(
                                out,
                                "    fix: move custom handlers out of the ark-retrospective group into another group and set \"enabled\": true (or remove \"enabled\") in {config}, then run `{init_cmd}`"
                            )?;
                        }
                        Agent::Agy if *can_uninstall_cleanly && has_event_problem => {
                            writeln!(
                                out,
                                "    fix: set \"enabled\": true (or remove \"enabled\") in {config} and run `{init_cmd}`, or run `{uninstall_cmd}` then `{init_cmd}`"
                            )?;
                        }
                        Agent::Agy if *can_uninstall_cleanly => {
                            writeln!(
                                out,
                                "    fix: set \"enabled\": true (or remove \"enabled\") in {config}, or run `{uninstall_cmd}` then `{init_cmd}`"
                            )?;
                        }
                        Agent::Agy if has_event_problem => {
                            writeln!(
                                out,
                                "    fix: set \"enabled\": true (or remove \"enabled\") in {config} and run `{init_cmd}`"
                            )?;
                        }
                        Agent::Agy => {
                            writeln!(
                                out,
                                "    fix: set \"enabled\": true (or remove \"enabled\") in {config}"
                            )?;
                        }
                        Agent::Claude => {
                            writeln!(
                                out,
                                "    fix: set \"disableAllHooks\": false (or remove it) in {config}"
                            )?;
                            if has_event_problem {
                                writeln!(out, "    fix: run `{init_cmd}`")?;
                            }
                        }
                        Agent::Codex => {
                            writeln!(out, "    fix: run `{init_cmd}`")?;
                        }
                    }
                } else if has_invalid {
                    writeln!(
                        out,
                        "    fix: move custom handlers out of the ark-retrospective group into another group in {config}, then run `{init_cmd}`"
                    )?;
                } else {
                    writeln!(out, "    fix: run `{init_cmd}`")?;
                }
            }

            report_installed_cli(out, inspection.agent, version, problems, warnings)?;
        }
    }
    Ok(())
}

fn report_uninstalled_cli(out: &mut impl Write, name: &str, version: &CliVersion) -> Result<()> {
    match version {
        CliVersion::Detected(text) => writeln!(out, "    cli: {text}")?,
        CliVersion::NotFound => writeln!(out, "    cli: not found")?,
        CliVersion::Failed(reason) => {
            finding(out, name, format_args!("    cli: unavailable ({reason})"))?
        }
        CliVersion::TimedOut(timeout) => finding(
            out,
            name,
            format_args!(
                "    cli: unavailable (`{name} --version` timed out after {}s)",
                timeout.as_secs()
            ),
        )?,
    }
    Ok(())
}

fn report_installed_cli(
    out: &mut impl Write,
    agent: Agent,
    version: &CliVersion,
    problems: &mut usize,
    warnings: &mut usize,
) -> Result<()> {
    let name = agent.name();
    match version {
        CliVersion::Detected(text) => {
            if let Some(requirement) = claude_version_problem(agent, version) {
                *problems += 1;
                finding(
                    out,
                    name,
                    format_args!("    cli: {text} (problem: {requirement})"),
                )?;
                writeln!(
                    out,
                    "    fix: update Claude Code to {}.{}.{} or later",
                    MIN_CLAUDE_VERSION.0, MIN_CLAUDE_VERSION.1, MIN_CLAUDE_VERSION.2
                )?;
            } else {
                writeln!(out, "    cli: {text}")?;
            }
        }
        CliVersion::NotFound => {
            *warnings += 1;
            finding(
                out,
                name,
                format_args!("    cli: warning: `{name}` was not found in PATH"),
            )?;
        }
        CliVersion::Failed(reason) => {
            *warnings += 1;
            finding(out, name, format_args!("    cli: warning: {reason}"))?;
        }
        CliVersion::TimedOut(timeout) => {
            *warnings += 1;
            finding(
                out,
                name,
                format_args!(
                    "    cli: warning: `{name} --version` timed out after {}s",
                    timeout.as_secs()
                ),
            )?;
        }
    }
    Ok(())
}

fn claude_version_problem(agent: Agent, version: &CliVersion) -> Option<String> {
    if agent != Agent::Claude {
        return None;
    }
    let CliVersion::Detected(text) = version else {
        return None;
    };
    let parsed = parse_semver(text)?;
    (parsed < MIN_CLAUDE_VERSION).then(|| {
        format!(
            "requires Claude Code {}.{}.{} or later",
            MIN_CLAUDE_VERSION.0, MIN_CLAUDE_VERSION.1, MIN_CLAUDE_VERSION.2
        )
    })
}

fn report_state(
    out: &mut impl Write,
    project: &Project,
    preferred_init: &str,
    problems: &mut usize,
) -> Result<()> {
    let state = match project.root.child(STATE_DIRECTORY, false) {
        Ok(state) => state,
        Err(error) => {
            *problems += 1;
            finding(out, "state", format_args!("  problem: {error:#}"))?;
            writeln!(out, "  fix: inspect and repair {STATE_DIRECTORY}/")?;
            return Ok(());
        }
    };

    match inspect_config(state.as_ref()) {
        ConfigStatus::Default { minutes } => {
            writeln!(
                out,
                "  config: default (min_minutes: {minutes}, {STATE_DIRECTORY}/config.json not created)"
            )?;
        }
        ConfigStatus::Valid {
            minutes: 0,
            explicit: true,
        } => {
            writeln!(out, "  config: ok (min_minutes: 0, every turn)")?;
        }
        ConfigStatus::Valid {
            minutes,
            explicit: true,
        } => {
            writeln!(out, "  config: ok (min_minutes: {minutes})")?;
        }
        ConfigStatus::Valid {
            minutes,
            explicit: false,
        } => {
            writeln!(out, "  config: ok (min_minutes: {minutes}, default)")?;
        }
        ConfigStatus::Corrupted(reason) => {
            *problems += 1;
            writeln!(out, "  config: problem")?;
            finding(out, "state", format_args!("    problem: {reason}"))?;
            writeln!(
                out,
                "    fix: fix {STATE_DIRECTORY}/config.json or run `{preferred_init} --min-minutes {DEFAULT_MIN_MINUTES}`"
            )?;
        }
    }

    match inspect_turns(state.as_ref()) {
        Ok(0) => {}
        Ok(count) => writeln!(out, "  turns: ok ({count} recorded)")?,
        Err(error) => {
            *problems += 1;
            writeln!(out, "  turns: problem")?;
            finding(out, "state", format_args!("    problem: {error:#}"))?;
            writeln!(out, "    fix: inspect and repair {STATE_DIRECTORY}/turns/")?;
        }
    }

    match inspect_proposals(project, state.as_ref()) {
        Ok(summary) => {
            if summary.applying.is_empty() && summary.errors.is_empty() {
                writeln!(
                    out,
                    "  proposals: ok ({} pending, 0 applying)",
                    summary.pending
                )?;
            } else {
                *problems += summary.applying.len() + summary.errors.len();
                let unreadable = if summary.errors.is_empty() {
                    String::new()
                } else {
                    format!(", {} unreadable", summary.errors.len())
                };
                writeln!(
                    out,
                    "  proposals: problem ({} pending, {} applying{unreadable})",
                    summary.pending,
                    summary.applying.len()
                )?;
                for item in &summary.applying {
                    finding(
                        out,
                        "state",
                        format_args!(
                            "    applying: {} ({}) - {}",
                            item.id,
                            item.path.display(),
                            item.title
                        ),
                    )?;
                    if let Some(recovery) = &item.recovery_conflict {
                        finding(out, "state", format_args!("      recovery: {recovery}"))?;
                        writeln!(
                            out,
                            "      fix: compare {} with the recovery file, move the recovery file aside, then run `ark merge {}` or `ark reject {}`",
                            item.path.display(),
                            item.id,
                            item.id
                        )?;
                    } else {
                        writeln!(
                            out,
                            "      fix: inspect with `ark show {}`, then run `ark merge {}` or `ark reject {}`",
                            item.id, item.id, item.id
                        )?;
                    }
                }
                for error in &summary.errors {
                    finding(out, "state", format_args!("    problem: {error}"))?;
                    writeln!(
                        out,
                        "    fix: inspect or remove the corrupted proposal under {STATE_DIRECTORY}/proposals/"
                    )?;
                }
            }
        }
        Err(error) => {
            *problems += 1;
            writeln!(out, "  proposals: problem")?;
            finding(out, "state", format_args!("    problem: {error:#}"))?;
            writeln!(
                out,
                "    fix: inspect and repair {STATE_DIRECTORY}/proposals/"
            )?;
        }
    }

    Ok(())
}

fn finding(out: &mut impl Write, scope: &str, message: Arguments<'_>) -> io::Result<()> {
    let message = message.to_string();
    diagnostics::error(format_args!("doctor ({scope}): {}", message.trim_start()));
    writeln!(out, "{message}")
}

fn report_summary(out: &mut impl Write, problems: usize, warnings: usize) -> Result<()> {
    let plural = |n: usize, word: &str| {
        if n == 1 {
            format!("1 {word}")
        } else {
            format!("{n} {word}s")
        }
    };
    match (problems, warnings) {
        (0, 0) => writeln!(out, "No problems found.")?,
        (0, w) => writeln!(out, "No problems found ({}).", plural(w, "warning"))?,
        (p, 0) => writeln!(out, "Found {}.", plural(p, "problem"))?,
        (p, w) => writeln!(
            out,
            "Found {} and {}.",
            plural(p, "problem"),
            plural(w, "warning")
        )?,
    }
    Ok(())
}

fn probe_all_clis(timeout: Duration) -> Vec<CliVersion> {
    std::thread::scope(|scope| {
        let handles = ALL_AGENTS
            .into_iter()
            .map(|agent| scope.spawn(move || probe_cli_version(agent.name(), timeout)))
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| CliVersion::Failed("version check panicked".to_owned()))
            })
            .collect()
    })
}

fn probe_cli_version(program: &str, timeout: Duration) -> CliVersion {
    let mut child = match Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return CliVersion::NotFound,
        Err(error) => {
            return CliVersion::Failed(format!("failed to run `{program} --version`: {error}"));
        }
    };

    let stdout_rx = child
        .stdout
        .take()
        .map(|pipe| spawn_pipe_reader(program.to_owned(), pipe));
    let stderr_rx = child
        .stderr
        .take()
        .map(|pipe| spawn_pipe_reader(program.to_owned(), pipe));
    let deadline = Instant::now() + timeout;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let stdout = recv_pipe(stdout_rx, program, "stdout");
                let stderr = recv_pipe(stderr_rx, program, "stderr");
                if status.success() {
                    let text = first_line(&stdout)
                        .or_else(|| first_line(&stderr))
                        .unwrap_or("unknown");
                    return CliVersion::Detected(text.to_owned());
                }
                let detail = first_line(&stderr).or_else(|| first_line(&stdout));
                return match detail {
                    Some(detail) => CliVersion::Failed(format!(
                        "`{program} --version` exited with {status}: {detail}"
                    )),
                    None => {
                        CliVersion::Failed(format!("`{program} --version` exited with {status}"))
                    }
                };
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    stop_probe(&mut child, program);
                    return CliVersion::TimedOut(timeout);
                }
                std::thread::sleep(CLI_POLL_INTERVAL.min(deadline - now));
            }
            Err(error) => {
                stop_probe(&mut child, program);
                return CliVersion::Failed(format!(
                    "failed waiting for `{program} --version`: {error}"
                ));
            }
        }
    }
}

fn stop_probe(child: &mut Child, program: &str) {
    if let Err(error) = child.kill() {
        diagnostics::warning(format_args!("stop `{program} --version`: {error}"));
    }
    if let Err(error) = child.wait() {
        diagnostics::warning(format_args!("reap `{program} --version`: {error}"));
    }
}

fn spawn_pipe_reader(
    program: String,
    mut pipe: impl Read + Send + 'static,
) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Err(error) = (&mut pipe).take(CLI_OUTPUT_LIMIT).read_to_end(&mut buffer) {
            diagnostics::warning(format_args!("read `{program} --version` output: {error}"));
        }
        let _ = tx.send(String::from_utf8_lossy(&buffer).into_owned());
    });
    rx
}

fn recv_pipe(rx: Option<mpsc::Receiver<String>>, program: &str, stream: &str) -> String {
    rx.and_then(|rx| {
        rx.recv_timeout(Duration::from_millis(200))
            .inspect_err(|error| {
                diagnostics::warning(format_args!(
                    "collect `{program} --version` {stream}: {error}"
                ));
            })
            .ok()
    })
    .unwrap_or_default()
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

fn parse_semver(text: &str) -> Option<(u64, u64, u64)> {
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';'));
        let trimmed = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let core = trimmed.split(['-', '+']).next()?;
        let mut parts = core.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if let (Ok(major), Ok(minor), Ok(patch)) = (
            major.parse::<u64>(),
            minor.parse::<u64>(),
            patch.parse::<u64>(),
        ) {
            return Some((major, minor, patch));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn parses_semver_from_agent_version_outputs() {
        assert_eq!(parse_semver("2.1.339 (Claude Code)"), Some((2, 1, 339)));
        assert_eq!(parse_semver("codex-cli 0.174.0"), Some((0, 174, 0)));
        assert_eq!(parse_semver("1.5.28"), Some((1, 5, 28)));
        assert_eq!(parse_semver("v2.1.196-beta.1"), Some((2, 1, 196)));
        assert_eq!(parse_semver("custom build"), None);
    }

    #[test]
    fn cli_version_probe_enforces_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("slow-cli");
        fs::write(&script, "#!/bin/sh\nPATH=/bin:/usr/bin exec sleep 30\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let timeout = Duration::from_millis(150);
        let started = Instant::now();
        let result = probe_cli_version(script.to_str().unwrap(), timeout);
        assert_eq!(result, CliVersion::TimedOut(timeout));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn claude_minimum_version_check() {
        let old = CliVersion::Detected("2.1.195 (Claude Code)".to_owned());
        let min = CliVersion::Detected("2.1.196 (Claude Code)".to_owned());
        let newer = CliVersion::Detected("2.1.339 (Claude Code)".to_owned());
        assert!(claude_version_problem(Agent::Claude, &old).is_some());
        assert!(claude_version_problem(Agent::Claude, &min).is_none());
        assert!(claude_version_problem(Agent::Claude, &newer).is_none());
        assert!(claude_version_problem(Agent::Codex, &old).is_none());
    }
}
