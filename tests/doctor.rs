use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::tempdir;

const AGENT_SPECS: [(&str, &str, &str, &str); 3] = [
    (
        "claude",
        ".claude/settings.json",
        "UserPromptSubmit",
        "ark init",
    ),
    (
        "codex",
        ".codex/hooks.json",
        "UserPromptSubmit",
        "ark init --agent codex",
    ),
    (
        "agy",
        ".agents/hooks.json",
        "PreInvocation",
        "ark init --agent agy",
    ),
];

fn run_ark(
    root: &Path,
    args: &[&str],
    launcher: &Path,
    path_env: &Path,
    stdin_data: &str,
) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(args)
        .current_dir(root)
        .env("ARK_LAUNCHER", launcher)
        .env("PATH", path_env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !stdin_data.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin_data.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

fn init_agent(root: &Path, agent: &str, launcher: &Path, path_env: &Path) {
    let output = run_ark(root, &["init", "--agent", agent], launcher, path_env, "y\n");
    assert!(
        output.status.success(),
        "init {agent} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_stub_cli(bin_dir: &Path, name: &str, body: &str) {
    let path = bin_dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn make_healthy_bin_dir() -> tempfile::TempDir {
    let bin = tempdir().unwrap();
    write_stub_cli(bin.path(), "claude", "echo '2.1.339 (Claude Code)'");
    write_stub_cli(bin.path(), "codex", "echo 'codex-cli 0.174.0'");
    write_stub_cli(bin.path(), "agy", "echo '1.5.28'");
    bin
}

/// Captures every relative path under `root`: `None` for directories, `Some(bytes)` for files.
fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(base: &Path, dir: &Path, entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                entries.insert(rel, None);
                visit(base, &path, entries);
            } else {
                entries.insert(rel, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries);
    entries
}

fn legacy_stop_config(agent: &str, launcher: &Path) -> Value {
    let launcher_str = launcher.to_str().unwrap();
    let quoted = format!("'{}'", launcher_str.replace('\'', "'\"'\"'"));
    match agent {
        "claude" => json!({
            "hooks": {
                "Stop": [{
                    "hooks": [{
                        "type": "command",
                        "command": launcher_str,
                        "args": ["hook"],
                        "statusMessage": "ark retrospective"
                    }]
                }]
            }
        }),
        "codex" => json!({
            "hooks": {
                "Stop": [{
                    "hooks": [{
                        "type": "command",
                        "command": format!("{quoted} hook --agent codex"),
                        "statusMessage": "ark retrospective"
                    }]
                }]
            }
        }),
        "agy" => json!({
            "ark-retrospective": {
                "Stop": [{
                    "type": "command",
                    "command": format!("{quoted} hook --agent agy")
                }]
            }
        }),
        _ => unreachable!(),
    }
}

#[test]
fn doctor_succeeds_for_healthy_installation_of_each_agent() {
    let bin = make_healthy_bin_dir();
    for (agent, config_path, start_event, _) in AGENT_SPECS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, agent, &launcher, bin.path());

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();

        assert!(output.status.success(), "{agent}:\n{stdout}\n{stderr}");
        assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
        assert!(
            stdout.contains(&format!("{agent} ({config_path}): ok")),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!("hooks: {start_event}, Stop")),
            "{stdout}"
        );
        assert!(stdout.contains("config: ok (min_minutes: 5)"), "{stdout}");
        assert!(
            stdout.contains("proposals: ok (0 pending, 0 applying)"),
            "{stdout}"
        );
        assert!(stdout.contains("No problems found."), "{stdout}");
        for (other, other_config, _, _) in AGENT_SPECS {
            if other != agent {
                assert!(
                    stdout.contains(&format!("{other} ({other_config}): not installed")),
                    "{stdout}"
                );
            }
        }
        assert_eq!(snapshot_tree(root), before, "doctor must be read-only");
    }
}

#[test]
fn doctor_fails_when_no_agent_hooks_are_installed() {
    let bin = make_healthy_bin_dir();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("bin/ark");

    // Even when a user has unrelated hooks, ark is still not installed.
    fs::create_dir_all(root.join(".claude")).unwrap();
    fs::write(
        root.join(".claude/settings.json"),
        json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo hi"}]}]}})
            .to_string(),
    )
    .unwrap();

    let before = snapshot_tree(root);
    let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(!output.status.success(), "{stdout}");
    for (agent, config_path, _, init_cmd) in AGENT_SPECS {
        assert!(
            stdout.contains(&format!("{agent} ({config_path}): not installed")),
            "{stdout}"
        );
        assert!(stdout.contains(init_cmd), "{stdout}");
    }
    assert!(stdout.contains("no agent hooks are installed"), "{stdout}");
    assert!(stdout.contains("Found 1 problem."), "{stdout}");
    assert!(!root.join(".ark").exists(), "doctor must not create .ark/");
    assert_eq!(snapshot_tree(root), before);
}

#[test]
fn doctor_detects_launcher_path_mismatch_for_all_agents() {
    let bin = make_healthy_bin_dir();
    for (agent, config_path, start_event, init_cmd) in AGENT_SPECS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let old_launcher = root.join("old prefix's/ark");
        let new_launcher = root.join("new prefix/ark");
        init_agent(root, agent, &old_launcher, bin.path());

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &new_launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{agent}:\n{stdout}");
        assert!(
            stdout.contains(&format!("{agent} ({config_path}): problem")),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!(
                "{start_event}: launcher mismatch (registered: {})",
                old_launcher.display()
            )),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!(
                "Stop: launcher mismatch (registered: {})",
                old_launcher.display()
            )),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!("fix: run `{init_cmd}`")),
            "{stdout}"
        );
        assert_eq!(snapshot_tree(root), before);

        // Following the suggested fix resolves the mismatch.
        init_agent(root, agent, &new_launcher, bin.path());
        let fixed = run_ark(root, &["doctor"], &new_launcher, bin.path(), "");
        assert!(
            fixed.status.success(),
            "{}",
            String::from_utf8_lossy(&fixed.stdout)
        );
    }
}

#[test]
fn doctor_detects_legacy_stop_only_installations() {
    let bin = make_healthy_bin_dir();
    for (agent, config_path, start_event, init_cmd) in AGENT_SPECS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        let file = root.join(config_path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, legacy_stop_config(agent, &launcher).to_string()).unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{agent}:\n{stdout}");
        assert!(
            stdout.contains(&format!(
                "{start_event}: missing (0.1.x Stop-only installation)"
            )),
            "{stdout}"
        );
        assert!(stdout.contains("Stop: ok"), "{stdout}");
        assert!(
            stdout.contains(&format!("fix: run `{init_cmd}`")),
            "{stdout}"
        );
        assert!(stdout.contains("Found 1 problem."), "{stdout}");
        assert_eq!(snapshot_tree(root), before);
    }
}

#[test]
fn doctor_detects_disabled_agy_group_and_claude_disable_all_hooks() {
    let bin = make_healthy_bin_dir();

    // Agy disabled group (enabled: false)
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "agy", &launcher, bin.path());
        let config = root.join(".agents/hooks.json");
        let mut parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        parsed["ark-retrospective"]["enabled"] = json!(false);
        fs::write(&config, parsed.to_string()).unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{stdout}");
        assert!(stdout.contains("enabled: false"), "{stdout}");
        assert!(stdout.contains("ark uninstall --agent agy"), "{stdout}");
        assert!(stdout.contains("ark init --agent agy"), "{stdout}");
        assert_eq!(snapshot_tree(root), before);
    }

    // Claude disableAllHooks: true
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "claude", &launcher, bin.path());
        let config = root.join(".claude/settings.json");
        let mut parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        parsed["disableAllHooks"] = json!(true);
        fs::write(&config, parsed.to_string()).unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{stdout}");
        assert!(stdout.contains("disableAllHooks is true"), "{stdout}");
        assert!(stdout.contains("disableAllHooks"), "{stdout}");
        assert_eq!(snapshot_tree(root), before);
    }
}

#[test]
fn doctor_detects_corrupted_json_in_settings_and_ark_config() {
    let bin = make_healthy_bin_dir();

    // Corrupted agent settings JSON
    for (agent, config_path, _, init_cmd) in AGENT_SPECS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        let file = root.join(config_path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{ not valid json").unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{agent}:\n{stdout}");
        assert!(
            stdout.contains(&format!("{agent} ({config_path}): problem")),
            "{stdout}"
        );
        assert!(stdout.contains("as a JSON object"), "{stdout}");
        assert!(
            stdout.contains(&format!("fix: fix {config_path} and run `{init_cmd}`")),
            "{stdout}"
        );
        assert_eq!(snapshot_tree(root), before);
    }

    // Corrupted .ark/config.json and invalid min_minutes type
    for bad_config in ["{ broken json", r#"{"min_minutes": "five"}"#] {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "codex", &launcher, bin.path());
        fs::write(root.join(".ark/config.json"), bad_config).unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{bad_config}:\n{stdout}");
        assert!(stdout.contains("config: problem"), "{stdout}");
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("ark: doctor (state): problem:"), "{log}");
        assert!(log.contains(".ark/config.json"), "{log}");
        assert!(
            stdout.contains("ark init --agent codex --min-minutes 5"),
            "{stdout}"
        );
        assert_eq!(snapshot_tree(root), before);
    }
}

#[test]
fn doctor_detects_applying_proposals_with_and_without_recovery_file() {
    let bin = make_healthy_bin_dir();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("bin/ark");
    init_agent(root, "claude", &launcher, bin.path());
    fs::write(root.join("AGENTS.md"), "# Rules\n").unwrap();

    let id = "11111111-2222-3333-4444-555555555555";
    let proposal_dir = root.join(".ark/proposals").join(id);
    fs::create_dir_all(&proposal_dir).unwrap();
    fs::write(
        proposal_dir.join("proposal.json"),
        json!({
            "task": {"session_id": "s1", "prompt_id": "p1"},
            "path": "AGENTS.md",
            "base": "# Rules\n",
            "phase": "submitted",
            "status": "applying",
            "title": "Add test command",
            "reason": "Avoid repeated failures",
            "contents": "# Rules\n- Run cargo test\n"
        })
        .to_string(),
    )
    .unwrap();

    // Without recovery file
    let before = snapshot_tree(root);
    let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(!output.status.success(), "{stdout}");
    assert!(
        stdout.contains("proposals: problem (0 pending, 1 applying)"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("applying: {id} (AGENTS.md) - Add test command")),
        "{stdout}"
    );
    assert!(stdout.contains(&format!("ark show {id}")), "{stdout}");
    assert!(stdout.contains(&format!("ark merge {id}")), "{stdout}");
    assert!(stdout.contains(&format!("ark reject {id}")), "{stdout}");
    assert_eq!(snapshot_tree(root), before);

    // With interrupted recovery file .ark-<id>.tmp
    let recovery = root.join(format!(".ark-{id}.tmp"));
    fs::write(&recovery, "user edit").unwrap();

    let before_with_recovery = snapshot_tree(root);
    let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    let stdout = String::from_utf8(output.stdout).unwrap();

    assert!(!output.status.success(), "{stdout}");
    assert!(stdout.contains(&format!(".ark-{id}.tmp")), "{stdout}");
    assert!(stdout.contains("recovery:"), "{stdout}");
    assert!(stdout.contains(&format!("ark merge {id}")), "{stdout}");
    assert_eq!(snapshot_tree(root), before_with_recovery);
}

#[test]
fn doctor_reports_uninstalled_cli_failures_only_on_stdout() {
    let bin = make_healthy_bin_dir();
    write_stub_cli(bin.path(), "claude", "echo 'boom' >&2; exit 2");
    write_stub_cli(bin.path(), "agy", "PATH=/bin:/usr/bin exec sleep 30");

    let project = tempdir().unwrap();
    let root = project.path();
    let launcher = root.join("bin/ark");
    init_agent(root, "codex", &launcher, bin.path());

    let before = snapshot_tree(root);
    let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stdout}");
    assert!(
        stdout.contains("cli: unavailable (`claude --version` exited with"),
        "{stdout}"
    );
    assert!(
        stdout.contains("cli: unavailable (`agy --version` timed out"),
        "{stdout}"
    );
    assert!(stdout.contains("No problems found."), "{stdout}");
    assert!(stderr.is_empty(), "unexpected stderr: {stderr}");
    assert_eq!(snapshot_tree(root), before);
}

#[test]
fn doctor_handles_cli_warnings_timeouts_and_claude_min_version() {
    // Missing CLI is only a warning and exits 0.
    {
        let empty_bin = tempdir().unwrap();
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "claude", &launcher, empty_bin.path());

        let output = run_ark(root, &["doctor"], &launcher, empty_bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(output.status.success(), "{stdout}");
        assert!(
            stdout.contains("warning: `claude` was not found in PATH"),
            "{stdout}"
        );
        assert!(
            stdout.contains("No problems found (1 warning)."),
            "{stdout}"
        );
    }

    // Failing CLI and hanging CLI are only warnings, do not block indefinitely, and exit 0.
    {
        let bin = tempdir().unwrap();
        write_stub_cli(bin.path(), "claude", "echo 'boom' >&2; exit 2");
        write_stub_cli(bin.path(), "codex", "PATH=/bin:/usr/bin exec sleep 30");
        write_stub_cli(bin.path(), "agy", "echo '1.5.28'");

        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "claude", &launcher, bin.path());
        init_agent(root, "codex", &launcher, bin.path());

        let started = Instant::now();
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let elapsed = started.elapsed();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();

        assert!(output.status.success(), "{stdout}");
        assert!(elapsed < Duration::from_secs(6), "doctor took {elapsed:?}");
        assert!(
            stdout.contains("cli: warning: `claude --version` exited with"),
            "{stdout}"
        );
        assert!(
            stdout.contains("cli: warning: `codex --version` timed out"),
            "{stdout}"
        );
        assert!(
            stderr.contains("cli: warning: `claude --version` exited with"),
            "{stderr}"
        );
        assert!(
            stderr.contains("cli: warning: `codex --version` timed out"),
            "{stderr}"
        );
        assert!(
            stdout.contains("No problems found (2 warnings)."),
            "{stdout}"
        );
    }

    // Outdated Claude Code (< 2.1.196) fails when Claude is installed, but not when only Codex is installed.
    {
        let bin = tempdir().unwrap();
        write_stub_cli(bin.path(), "claude", "echo '2.1.195 (Claude Code)'");
        write_stub_cli(bin.path(), "codex", "echo 'codex-cli 0.174.0'");
        write_stub_cli(bin.path(), "agy", "echo '1.5.28'");

        let tmp_codex = tempdir().unwrap();
        let launcher_codex = tmp_codex.path().join("bin/ark");
        init_agent(tmp_codex.path(), "codex", &launcher_codex, bin.path());
        let codex_only = run_ark(
            tmp_codex.path(),
            &["doctor"],
            &launcher_codex,
            bin.path(),
            "",
        );
        assert!(
            codex_only.status.success(),
            "{}",
            String::from_utf8_lossy(&codex_only.stdout)
        );

        let tmp_claude = tempdir().unwrap();
        let launcher_claude = tmp_claude.path().join("bin/ark");
        init_agent(tmp_claude.path(), "claude", &launcher_claude, bin.path());
        let claude_installed = run_ark(
            tmp_claude.path(),
            &["doctor"],
            &launcher_claude,
            bin.path(),
            "",
        );
        let stdout = String::from_utf8(claude_installed.stdout).unwrap();
        assert!(!claude_installed.status.success(), "{stdout}");
        assert!(
            stdout.contains("requires Claude Code 2.1.196 or later"),
            "{stdout}"
        );
        assert!(
            stdout.contains("update Claude Code to 2.1.196 or later"),
            "{stdout}"
        );
    }
}

#[test]
fn doctor_leaves_all_project_file_bytes_unchanged() {
    let bin = make_healthy_bin_dir();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("bin/ark");

    init_agent(root, "claude", &launcher, bin.path());
    init_agent(root, "codex", &launcher, bin.path());
    init_agent(root, "agy", &launcher, bin.path());
    fs::write(root.join("AGENTS.md"), "# Project instructions\n").unwrap();
    fs::create_dir_all(root.join(".ark/turns")).unwrap();
    fs::write(
        root.join(".ark/turns/sample.json"),
        r#"{"agent":"claude","session":"s1","started_at":1,"ended":false}"#,
    )
    .unwrap();
    // Corrupt one proposal and leave another applying, to exercise every code path.
    let bad_dir = root.join(".ark/proposals/aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    fs::create_dir_all(&bad_dir).unwrap();
    fs::write(bad_dir.join("proposal.json"), "{corrupt").unwrap();

    // Ensure .ark/lock does not exist beforehand and is not created by doctor.
    assert!(!root.join(".ark/lock").exists());
    let before = snapshot_tree(root);

    let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    assert!(!output.status.success());
    let after = snapshot_tree(root);

    assert!(
        !root.join(".ark/lock").exists(),
        "doctor must not create .ark/lock"
    );
    assert_eq!(after, before, "every file path and byte content must match");
}

#[test]
fn doctor_and_init_recover_when_only_one_hook_remains_for_all_agents() {
    let bin = make_healthy_bin_dir();
    let user_hook = json!({"type": "command", "command": "echo user"});

    for (agent, config_path, start_event, init_cmd) in AGENT_SPECS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        let file = root.join(config_path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();

        if agent == "agy" {
            fs::write(
                &file,
                json!({
                    "company": {"Stop": [user_hook]},
                    "ark-retrospective": {"PreToolUse": [user_hook]}
                })
                .to_string(),
            )
            .unwrap();
        } else {
            fs::write(
                &file,
                json!({
                    "hooks": {
                        "PreToolUse": [{"hooks": [user_hook]}],
                        "Stop": [{"hooks": [user_hook]}]
                    }
                })
                .to_string(),
            )
            .unwrap();
        }

        init_agent(root, agent, &launcher, bin.path());

        // 1) Remove only Stop, leaving TurnStart + user hooks.
        let mut parsed: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if agent == "agy" {
            parsed["ark-retrospective"]
                .as_object_mut()
                .unwrap()
                .remove("Stop");
        } else {
            parsed["hooks"]["Stop"] = json!([{"hooks": [user_hook]}]);
        }
        fs::write(&file, parsed.to_string()).unwrap();

        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success(), "{agent}:\n{stdout}");
        assert!(stdout.contains(&format!("{start_event}: ok")), "{stdout}");
        assert!(stdout.contains("Stop: missing"), "{stdout}");
        assert!(
            stdout.contains(&format!("fix: run `{init_cmd}`")),
            "{stdout}"
        );

        // Follow the suggested fix command -> doctor returns 0 and user hooks stay intact.
        init_agent(root, agent, &launcher, bin.path());
        let recovered = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        assert!(
            recovered.status.success(),
            "{agent}:\n{}",
            String::from_utf8_lossy(&recovered.stdout)
        );
        let after_stop_recovery: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if agent == "agy" {
            assert_eq!(after_stop_recovery["company"]["Stop"], json!([user_hook]));
            assert_eq!(
                after_stop_recovery["ark-retrospective"]["PreToolUse"],
                json!([user_hook])
            );
        } else {
            assert_eq!(
                after_stop_recovery["hooks"]["PreToolUse"],
                json!([{"hooks": [user_hook]}])
            );
            assert_eq!(
                after_stop_recovery["hooks"]["Stop"][0]["hooks"][0],
                user_hook
            );
        }

        // Re-running init is a no-op with identical bytes.
        let bytes_before_reinit = fs::read(&file).unwrap();
        init_agent(root, agent, &launcher, bin.path());
        assert_eq!(fs::read(&file).unwrap(), bytes_before_reinit);

        // 2) Remove only TurnStart (for agy, also verify empty array `[]` recovers).
        let mut parsed: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if agent == "agy" {
            parsed["ark-retrospective"]["PreInvocation"] = json!([]);
        } else {
            parsed["hooks"].as_object_mut().unwrap().remove(start_event);
        }
        fs::write(&file, parsed.to_string()).unwrap();

        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success(), "{agent}:\n{stdout}");
        assert!(
            stdout.contains(&format!(
                "{start_event}: missing (0.1.x Stop-only installation)"
            )),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!("fix: run `{init_cmd}`")),
            "{stdout}"
        );

        init_agent(root, agent, &launcher, bin.path());
        let recovered = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        assert!(
            recovered.status.success(),
            "{agent}:\n{}",
            String::from_utf8_lossy(&recovered.stdout)
        );
        let after_start_recovery: Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        if agent == "agy" {
            assert_eq!(after_start_recovery["company"]["Stop"], json!([user_hook]));
            assert_eq!(
                after_start_recovery["ark-retrospective"]["PreToolUse"],
                json!([user_hook])
            );
        } else {
            assert_eq!(
                after_start_recovery["hooks"]["PreToolUse"],
                json!([{"hooks": [user_hook]}])
            );
            assert_eq!(
                after_start_recovery["hooks"]["Stop"][0]["hooks"][0],
                user_hook
            );
        }
    }
}

#[test]
fn doctor_and_init_guide_moving_custom_handlers_out_of_agy_group() {
    let bin = make_healthy_bin_dir();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("bin/ark");
    let config = root.join(".agents/hooks.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let original = json!({
        "ark-retrospective": {
            "Stop": [{"type": "command", "command": "echo user"}]
        }
    })
    .to_string();
    fs::write(&config, &original).unwrap();

    let before = snapshot_tree(root);
    let doctor = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    let stdout = String::from_utf8(doctor.stdout).unwrap();
    assert!(!doctor.status.success(), "{stdout}");
    assert!(stdout.contains("Stop: invalid"), "{stdout}");
    assert!(
        stdout
            .contains("move custom handlers out of the ark-retrospective group into another group"),
        "{stdout}"
    );
    assert!(stdout.contains("ark init --agent agy"), "{stdout}");
    assert!(
        !stdout.contains("ark uninstall --agent agy"),
        "must not suggest uninstall when only a user handler exists:\n{stdout}"
    );
    assert_eq!(snapshot_tree(root), before);

    // init fails with the same actionable guidance and does not modify the file.
    let init_fail = run_ark(
        root,
        &["init", "--agent", "agy"],
        &launcher,
        bin.path(),
        "y\n",
    );
    let stderr = String::from_utf8(init_fail.stderr).unwrap();
    assert!(!init_fail.status.success());
    assert!(
        stderr.contains("move custom handlers to another group outside ark-retrospective"),
        "{stderr}"
    );
    assert!(stderr.contains("ark init --agent agy"), "{stderr}");
    assert_eq!(fs::read_to_string(&config).unwrap(), original);

    // Following the guidance: move user handler to another group, then run init -> doctor 0.
    fs::write(
        &config,
        json!({
            "user-hooks": {
                "Stop": [{"type": "command", "command": "echo user"}]
            }
        })
        .to_string(),
    )
    .unwrap();
    init_agent(root, "agy", &launcher, bin.path());
    let fixed = run_ark(root, &["doctor"], &launcher, bin.path(), "");
    assert!(
        fixed.status.success(),
        "{}",
        String::from_utf8_lossy(&fixed.stdout)
    );
    let parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    assert_eq!(
        parsed["user-hooks"]["Stop"],
        json!([{"type": "command", "command": "echo user"}])
    );
}

#[test]
fn doctor_handles_claude_disable_all_hooks_before_installation() {
    let bin = make_healthy_bin_dir();

    // Path 1: No agent installed, disableAllHooks: true -> prerequisite shown for Claude init;
    // disabling it and running `ark init` yields doctor exit 0.
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        let config = root.join(".claude/settings.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, json!({"disableAllHooks": true}).to_string()).unwrap();

        let before = snapshot_tree(root);
        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();

        assert!(!output.status.success(), "{stdout}");
        assert!(
            stdout.contains("claude (.claude/settings.json): not installed"),
            "{stdout}"
        );
        assert!(stdout.contains("disableAllHooks is true"), "{stdout}");
        assert!(
            stdout.contains(
                "set \"disableAllHooks\": false (or remove it) in .claude/settings.json before running `ark init`, or run `ark init --agent codex` or `ark init --agent agy`"
            ),
            "{stdout}"
        );
        assert!(stdout.contains("Found 1 problem."), "{stdout}");
        assert_eq!(snapshot_tree(root), before);

        fs::write(&config, json!({"disableAllHooks": false}).to_string()).unwrap();
        init_agent(root, "claude", &launcher, bin.path());
        let fixed = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        assert!(
            fixed.status.success(),
            "{}",
            String::from_utf8_lossy(&fixed.stdout)
        );
    }

    // Path 2: No agent installed, disableAllHooks: true -> following the Codex alternative
    // directly makes the next `ark doctor` succeed (exit 0) without touching Claude settings.
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        let config = root.join(".claude/settings.json");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, json!({"disableAllHooks": true}).to_string()).unwrap();

        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success(), "{stdout}");
        assert!(
            stdout.contains("or run `ark init --agent codex`"),
            "{stdout}"
        );

        init_agent(root, "codex", &launcher, bin.path());
        let fixed = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let fixed_out = String::from_utf8(fixed.stdout).unwrap();
        assert!(fixed.status.success(), "{fixed_out}");
        assert!(fixed_out.contains("No problems found."), "{fixed_out}");
    }
}

#[test]
fn disabled_agy_group_with_empty_hook_array_recovers_via_uninstall_then_init() {
    let bin = make_healthy_bin_dir();
    let user_hook = json!({"type": "command", "command": "echo user"});

    // 1) Disabled ark-retrospective with PreInvocation + empty Stop: [] -> uninstall removes
    // the group cleanly, init succeeds, and next doctor returns 0.
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "agy", &launcher, bin.path());
        let config = root.join(".agents/hooks.json");
        let mut parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        parsed["ark-retrospective"]["enabled"] = json!(false);
        parsed["ark-retrospective"]["Stop"] = json!([]);
        fs::write(&config, parsed.to_string()).unwrap();

        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success(), "{stdout}");
        assert!(
            stdout.contains("or run `ark uninstall --agent agy` then `ark init --agent agy`"),
            "{stdout}"
        );

        let uninstall = run_ark(
            root,
            &["uninstall", "--agent", "agy"],
            &launcher,
            bin.path(),
            "y\n",
        );
        assert!(
            uninstall.status.success(),
            "{}",
            String::from_utf8_lossy(&uninstall.stderr)
        );
        assert!(!config.exists(), "empty settings file should be removed");

        init_agent(root, "agy", &launcher, bin.path());
        let fixed = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        assert!(
            fixed.status.success(),
            "{}",
            String::from_utf8_lossy(&fixed.stdout)
        );
    }

    // 2) Disabled ark-retrospective with a user hook in another event + empty Stop: [] ->
    // uninstall keeps the group and preserves the user hook.
    {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("bin/ark");
        init_agent(root, "agy", &launcher, bin.path());
        let config = root.join(".agents/hooks.json");
        let mut parsed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        parsed["ark-retrospective"]["enabled"] = json!(false);
        parsed["ark-retrospective"]["Stop"] = json!([]);
        parsed["ark-retrospective"]["PreToolUse"] = json!([user_hook]);
        fs::write(&config, parsed.to_string()).unwrap();

        let output = run_ark(root, &["doctor"], &launcher, bin.path(), "");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success(), "{stdout}");
        assert!(
            !stdout.contains("ark uninstall --agent agy"),
            "must not suggest uninstall when user hooks live in ark-retrospective:\n{stdout}"
        );

        let uninstall = run_ark(
            root,
            &["uninstall", "--agent", "agy"],
            &launcher,
            bin.path(),
            "y\n",
        );
        assert!(
            uninstall.status.success(),
            "{}",
            String::from_utf8_lossy(&uninstall.stderr)
        );
        let remaining: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            remaining["ark-retrospective"]["PreToolUse"],
            json!([user_hook])
        );
    }
}
