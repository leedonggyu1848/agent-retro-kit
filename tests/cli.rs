mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Project(TempDir);

impl Project {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.path().join(file)
    }

    fn write(&self, file: &str, contents: &str) {
        let path = self.path(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.path(file)).unwrap()
    }

    fn run(&self, args: &[&str], input: &str) -> Output {
        self.run_in(self.0.path(), args, input, false)
    }

    fn run_in(&self, cwd: &Path, args: &[&str], input: &str, claude: bool) -> Output {
        self.run_with(
            Path::new(env!("CARGO_BIN_EXE_ark")),
            cwd,
            args,
            input,
            claude,
        )
    }

    fn run_with(
        &self,
        executable: &Path,
        cwd: &Path,
        args: &[&str],
        input: &str,
        claude: bool,
    ) -> Output {
        let mut command = Command::new(executable);
        command
            .args(args)
            .current_dir(cwd)
            .env_remove("ARK_LAUNCHER")
            .env_remove("CLAUDE_PROJECT_DIR")
            .stdin(common::scripted_stdin(input));
        if claude {
            command.env("CLAUDE_PROJECT_DIR", self.0.path());
        }
        command.output().unwrap()
    }

    fn stop(&self, prompt_id: &str, active: bool) -> String {
        let cwd = self.path("src");
        fs::create_dir_all(&cwd).unwrap();
        stdout(self.run_in(&cwd, &["hook"], &stop_input(&cwd, prompt_id, active), true))
    }

    fn task(&self, prompt_id: &str) -> String {
        task_id(&self.stop(prompt_id, false))
    }

    fn proposal(&self, id: &str, path: &str, edit: &str, title: &str) {
        let copy = stdout(self.run(&["draft", "--task", id, path], ""));
        let copy = PathBuf::from(copy.trim_end());
        assert_eq!(copy.parent().unwrap().file_name().unwrap(), id);
        fs::write(copy, edit).unwrap();
        let output = self.submit(id, title);
        assert!(output.contains("pending review"));
    }

    fn submit(&self, id: &str, title: &str) -> String {
        stdout(self.run(
            &[
                "submit",
                id,
                "--title",
                title,
                "--reason",
                "Observed a missing test command during the task.",
            ],
            "",
        ))
    }
}

fn stop_input(cwd: &Path, prompt_id: &str, active: bool) -> String {
    json!({
        "cwd": cwd,
        "session_id": "session-1",
        "prompt_id": prompt_id,
        "stop_hook_active": active,
        "hook_event_name": "Stop",
    })
    .to_string()
}

fn task_id(response: &str) -> String {
    let response: Value = serde_json::from_str(response).unwrap();
    let hook = &response["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], "Stop");
    let context = hook["additionalContext"].as_str().unwrap();
    context_task_id(context)
}

fn context_task_id(context: &str) -> String {
    context
        .split_once("draft --task ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned()
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn stderr(output: Output) -> String {
    assert!(
        !output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn init_preserves_hooks_and_waits_for_approval() {
    let project = Project::new();
    let original = json!({
        "permissions": {"allow": ["Bash(echo *)"]},
        "hooks": {
            "Stop": [{"hooks": [{"type": "command", "command": "echo original"}]}],
            "PostToolUse": [{"matcher": "Write", "hooks": [{"type": "command", "command": "true"}]}],
        }
    });
    const SETTINGS: &str = ".claude/settings.json";
    project.write(SETTINGS, &original.to_string());

    let declined = stdout(project.run(&["init"], "n\n"));
    assert!(declined.contains("Retrospectives are inactive"));
    assert_eq!(project.read(SETTINGS), original.to_string());
    assert!(!project.path(".ark").exists());

    let accepted = stdout(project.run(&["init"], "y\n"));
    assert!(accepted.contains("Retrospectives are active"));
    let installed = project.read(SETTINGS);
    let settings: Value = serde_json::from_str(&installed).unwrap();
    assert_eq!(settings["permissions"], original["permissions"]);
    assert_eq!(
        settings["hooks"]["PostToolUse"],
        original["hooks"]["PostToolUse"]
    );
    let stop = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop.len(), 2);
    assert_eq!(stop[0], original["hooks"]["Stop"][0]);
    assert_eq!(stop[1]["hooks"][0]["args"], json!(["hook"]));

    let repeated = stdout(project.run(&["init"], ""));
    assert!(repeated.contains("Retrospectives are active"));
    assert_eq!(project.read(SETTINGS), installed);

    let mut changed = settings;
    changed["hooks"]["Stop"][1]["hooks"][0]["args"] = json!(["different"]);
    project.write(SETTINGS, &changed.to_string());
    let error = stderr(project.run(&["init"], "y\n"));
    assert!(
        error.contains(".claude/settings.json")
            && error.contains("different")
            && error.contains("Expected")
    );
    assert_eq!(project.read(SETTINGS), changed.to_string());

    project.write(SETTINGS, "broken json");
    let error = stderr(project.run(&["init"], "y\n"));
    assert!(error.contains(".claude/settings.json"));
    assert_eq!(project.read(SETTINGS), "broken json");
}

#[test]
fn init_rejects_disabled_hooks_and_malformed_handlers_without_writing() {
    let project = Project::new();
    const SETTINGS: &str = ".claude/settings.json";
    for (settings, error) in [
        (
            json!({ "disableAllHooks": true }),
            "disableAllHooks is true",
        ),
        (
            json!({ "disableAllHooks": "false" }),
            "disableAllHooks must be a boolean",
        ),
        (
            json!({ "hooks": { "Stop": [{ "hooks": [{}] }] } }),
            "type must be a non-empty string",
        ),
        (
            json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command" }] }] } }),
            "command must be a non-empty string",
        ),
    ] {
        let original = settings.to_string();
        project.write(SETTINGS, &original);
        let message = stderr(project.run(&["init"], "y\n"));
        assert!(
            message.contains(SETTINGS) && message.contains(error),
            "{message}"
        );
        assert_eq!(project.read(SETTINGS), original);
    }
}

#[test]
fn init_updates_only_the_launcher_after_approval() {
    let project = Project::new();
    let cwd = project.0.path();
    let old = project.path("old prefix/ark");
    let new = project.path("new prefix/ark");
    for executable in [&old, &new] {
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_ark"), executable).unwrap();
    }
    let old = old.canonicalize().unwrap();
    let new = new.canonicalize().unwrap();

    const SETTINGS: &str = ".claude/settings.json";
    project.write(SETTINGS, r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"true"}]}]},"env":{"KEY":"value"}}"#);
    stdout(project.run_with(&old, cwd, &["init"], "y\n", false));
    let original = project.read(SETTINGS);
    fs::remove_file(&old).unwrap();
    let preview = stdout(project.run_with(&new, cwd, &["init"], "n\n", false));
    assert!(preview.contains("old prefix/ark") && preview.contains("new prefix/ark"));
    assert_eq!(project.read(SETTINGS), original);

    stdout(project.run_with(&new, cwd, &["init"], "y\n", false));
    let updated = project.read(SETTINGS);
    let mut expected: Value = serde_json::from_str(&original).unwrap();
    expected["hooks"]["Stop"][1]["hooks"][0]["command"] = json!(new);
    expected["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"] = json!(new);
    assert_eq!(serde_json::from_str::<Value>(&updated).unwrap(), expected);
    stdout(project.run_with(&new, cwd, &["init"], "", false));
    assert_eq!(project.read(SETTINGS), updated);

    let handler = &expected["hooks"]["Stop"][1]["hooks"][0];
    let executable = Path::new(handler["command"].as_str().unwrap());
    let input = stop_input(cwd, "after-move", false);
    let run_hook = || {
        stdout(project.run_with(
            executable,
            cwd,
            &[handler["args"][0].as_str().unwrap()],
            &input,
            true,
        ))
    };
    task_id(&run_hook());
    assert_eq!(run_hook(), "");
}

#[test]
fn a_stop_requests_one_retrospective_per_prompt() {
    let project = Project::new();
    project.write("src/.git", "fixture, not a Git checkout");
    let first = project.task("first");
    assert_eq!(project.stop("first", false), "");
    assert_eq!(project.stop("first", true), "");
    assert_eq!(project.stop("second", true), "");
    let second = project.task("second");
    assert_ne!(first, second);
    assert_eq!(project.stop("second", false), "");
    assert_eq!(
        stdout(project.run(&["list"], "")),
        "No pending proposals.\n"
    );
    assert!(!project.path("src/.ark").exists());
}

#[test]
fn stop_and_proposal_use_the_active_worktree() {
    let project = Project::new();
    let main = project.0.path();
    let git = |args: &[&str]| run_git(main, args);
    git(&["init", "--quiet"]);
    project.write("AGENTS.md", "Main instructions\n");
    git(&["add", "AGENTS.md"]);
    git(&[
        "-c",
        "user.name=Ark Test",
        "-c",
        "user.email=ark@example.invalid",
        "commit",
        "--quiet",
        "-m",
        "fixture",
    ]);
    let sibling = Project::new();
    for (branch, worktree) in [
        ("nested", project.path(".claude/worktrees/topic")),
        ("sibling", sibling.path("topic")),
    ] {
        git(&[
            "worktree",
            "add",
            "--quiet",
            "-b",
            branch,
            worktree.to_str().unwrap(),
        ]);
        let cwd = worktree.join("src");
        fs::create_dir(&cwd).unwrap();
        fs::write(worktree.join("AGENTS.md"), "Worktree instructions\n").unwrap();

        let input = stop_input(&cwd, "same-prompt", false);
        let response = stdout(project.run_in(&cwd, &["hook"], &input, true));
        let id = task_id(&response);
        assert!(!project.path(".ark").exists());
        assert_eq!(stdout(project.run_in(&cwd, &["hook"], &input, true)), "");

        let edit =
            stdout(project.run_in(&worktree, &["draft", "--task", &id, "AGENTS.md"], "", false));
        let edit = Path::new(edit.trim_end());
        assert_eq!(fs::read_to_string(edit).unwrap(), "Worktree instructions\n");
        fs::write(edit, "Worktree with verified check\n").unwrap();
        stdout(project.run_in(
            &worktree,
            &[
                "submit",
                &id,
                "--title",
                "Run the check",
                "--reason",
                "The task exposed a missing check",
            ],
            "",
            false,
        ));
        stdout(project.run_in(&worktree, &["merge", &id], "", false));
        assert_eq!(
            fs::read_to_string(worktree.join("AGENTS.md")).unwrap(),
            "Worktree with verified check\n"
        );
        assert_eq!(project.read("AGENTS.md"), "Main instructions\n");
    }
}

#[test]
fn stop_uses_the_session_project_from_an_unrelated_directory() {
    let session = Project::new();
    run_git(session.0.path(), &["init", "--quiet"]);
    session.write("AGENTS.md", "Session instructions\n");
    let scratch = Project::new();
    let unrelated = Project::new();
    run_git(unrelated.0.path(), &["init", "--quiet"]);
    unrelated.write("AGENTS.md", "Unrelated instructions\n");
    let impostor = Project::new();
    impostor.write(
        ".git",
        &format!("gitdir: {}\n", session.path(".git").display()),
    );
    for (prompt, outside) in [
        ("scratch", &scratch),
        ("unrelated", &unrelated),
        ("impostor", &impostor),
    ] {
        let cwd = outside.0.path();
        let response =
            stdout(session.run_in(cwd, &["hook"], &stop_input(cwd, prompt, false), true));
        let id = task_id(&response);
        let copy = stdout(session.run(&["draft", "--task", &id, "AGENTS.md"], ""));
        assert_eq!(
            fs::read_to_string(copy.trim_end()).unwrap(),
            "Session instructions\n"
        );
        assert!(!outside.path(".ark").exists());
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> String {
    stdout(
        Command::new("git")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap(),
    )
}

#[test]
fn concurrent_stop_events_claim_one_retrospective() {
    const WORKERS: usize = 8;
    let project = Project::new();
    let start = std::sync::Barrier::new(WORKERS);
    let responses = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    project.stop("concurrent", false)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|response| !response.is_empty())
            .count()
    });
    assert_eq!(responses, 1);
}

#[test]
fn proposals_show_the_diff_and_only_apply_the_selected_edit() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks before submitting.\n");
    project.write(".agents/skills/review/SKILL.md", "Review the changes.\n");

    let a = project.task("a");
    let b = project.task("b");
    project.proposal(
        &a,
        "AGENTS.md",
        "Run cargo test before submitting.\n",
        "Document cargo test",
    );
    project.proposal(
        &b,
        ".agents/skills/review/SKILL.md",
        "Review the changes with git diff.\n",
        "Document git diff",
    );
    let original = project.read("AGENTS.md");
    assert_eq!(
        project.read(".agents/skills/review/SKILL.md"),
        "Review the changes.\n"
    );

    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&a) && list.contains(&b));
    let show = stdout(project.run(&["show", &b], ""));
    assert!(show.contains("Observed a missing test command during the task."));
    assert!(show.contains("-Review the changes.\n+Review the changes with git diff.\n"));

    stdout(project.run(&["merge", &b], ""));
    assert_eq!(project.read("AGENTS.md"), original);
    assert_eq!(
        project.read(".agents/skills/review/SKILL.md"),
        "Review the changes with git diff.\n"
    );
    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&a) && !list.contains(&b));
    assert!(stdout(project.run(&["show", &b], "")).contains("[merged]"));

    stdout(project.run(&["reject", &a], ""));
    assert_eq!(project.read("AGENTS.md"), original);
    assert_eq!(
        stdout(project.run(&["list"], "")),
        "No pending proposals.\n"
    );
    assert!(stdout(project.run(&["show", &a], "")).contains("[rejected]"));
    assert!(stdout(project.run(&["show", &b], "")).contains("[merged]"));
}

#[test]
fn same_file_proposals_compare_their_own_base() {
    let project = Project::new();
    project.write("AGENTS.md", "Run tests.\n");
    let a = project.task("a");
    let b = project.task("b");
    let c = project.task("c");
    project.proposal(&a, "AGENTS.md", "Run cargo test.\n", "Document cargo test");
    project.proposal(
        &b,
        "AGENTS.md",
        "Run cargo test --locked.\n",
        "Document locked tests",
    );
    project.proposal(
        &c,
        "AGENTS.md",
        "Run cargo test --release.\n",
        "Document release tests",
    );

    stdout(project.run(&["merge", &b], ""));
    let stale = stderr(project.run(&["merge", &a], ""));
    assert!(stale.contains("AGENTS.md") && stale.contains("changed"));
    assert_eq!(project.read("AGENTS.md"), "Run cargo test --locked.\n");

    project.write("AGENTS.md", "The user edited this.");
    let stale = stderr(project.run(&["merge", &c], ""));
    assert!(stale.contains("AGENTS.md") && stale.contains("changed"));
    assert_eq!(project.read("AGENTS.md"), "The user edited this.");

    fs::remove_file(project.path("AGENTS.md")).unwrap();
    let deleted = stderr(project.run(&["merge", &c], ""));
    assert!(deleted.contains("AGENTS.md") && deleted.contains("deleted"));
    assert!(!project.path("AGENTS.md").exists());
    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&a) && list.contains(&c) && !list.contains(&b));
    stdout(project.run(&["reject", &c], ""));
    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&a) && !list.contains(&c));
}

#[test]
fn drafts_reject_unsupported_paths_and_do_not_submit_empty_changes() {
    let project = Project::new();
    let id = project.task("a");
    project.write("AGENTS.md", "Run checks.\n");
    for path in [
        "README.md",
        "CLAUDE.md",
        "GEMINI.md",
        ".claude/skills/review/SKILL.md",
    ] {
        project.write(path, "Outside the supported targets.\n");
        assert!(
            stderr(project.run(&["draft", "--task", &id, path], ""))
                .contains("not a supported instruction file path")
        );
    }
    stderr(project.run(&["draft", "--task", &id, "../AGENTS.md"], ""));

    stdout(project.run(&["draft", "--task", &id, "AGENTS.md"], ""));
    assert_eq!(project.submit(&id, "No-op"), "No changes to submit.\n");
    assert_eq!(
        stdout(project.run(&["list"], "")),
        "No pending proposals.\n"
    );
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
}

#[test]
fn target_symlinks_are_rejected_at_draft_and_merge() {
    let project = Project::new();
    let outside = Project::new();
    outside.write("SKILL.md", "Outside.\n");
    let id = project.task("a");
    project.write(".agents/skills/local/SKILL.md", "Inside.\n");
    symlink(outside.path("SKILL.md"), project.path("AGENTS.md")).unwrap();
    symlink(outside.0.path(), project.path(".agents/skills/remote")).unwrap();

    for path in ["AGENTS.md", ".agents/skills/remote/SKILL.md"] {
        assert!(
            stderr(project.run(&["draft", "--task", &id, path], ""))
                .contains("without following symlinks")
        );
    }

    project.proposal(
        &id,
        ".agents/skills/local/SKILL.md",
        "Edited.\n",
        "Edit the local skill",
    );
    fs::remove_dir_all(project.path(".agents/skills/local")).unwrap();
    symlink(outside.0.path(), project.path(".agents/skills/local")).unwrap();
    assert!(stderr(project.run(&["merge", &id], "")).contains("without following symlinks"));
    assert_eq!(outside.read("SKILL.md"), "Outside.\n");
    assert!(stdout(project.run(&["list"], "")).contains(&id));
}

#[test]
fn legacy_proposals_can_be_reviewed_but_cannot_apply_new_edits() {
    let project = Project::new();
    let base = "Run tests.\n";
    let edit = "Run cargo test.\n";
    project.write("AGENTS.md", base);

    let id = project.task("legacy-draft");
    stdout(project.run(&["draft", "--task", &id, "AGENTS.md"], ""));
    let record = format!(".ark/proposals/{id}/proposal.json");
    let mut draft: Value = serde_json::from_str(&project.read(&record)).unwrap();
    draft["path"] = json!("CLAUDE.md");
    project.write(&record, &draft.to_string());
    project.write(&format!(".ark/proposals/{id}/edit.md"), edit);
    project.write("CLAUDE.md", base);
    assert!(
        stderr(project.run(
            &[
                "submit",
                &id,
                "--title",
                "Tests",
                "--reason",
                "Missing command"
            ],
            "",
        ))
        .contains("not a supported instruction file path")
    );
    assert_eq!(project.read(&record), draft.to_string());

    for (legacy, applied, finish) in [
        ("CLAUDE.md", false, "reject"),
        ("GEMINI.md", true, "merge"),
        (".claude/skills/review/SKILL.md", true, "reject"),
    ] {
        let id = project.task(legacy);
        project.proposal(&id, "AGENTS.md", edit, "Document cargo test");
        let record = format!(".ark/proposals/{id}/proposal.json");
        let mut state: Value = serde_json::from_str(&project.read(&record)).unwrap();
        state["path"] = json!(legacy);
        if applied {
            state["status"] = json!("applying");
        }
        project.write(&record, &state.to_string());
        project.write(legacy, if applied { edit } else { base });
        assert!(stdout(project.run(&["list"], "")).contains(&id));
        assert!(stdout(project.run(&["show", &id], "")).contains(legacy));

        if !applied {
            for status in ["pending", "applying"] {
                state["status"] = json!(status);
                project.write(&record, &state.to_string());
                assert!(
                    stderr(project.run(&["merge", &id], ""))
                        .contains("not a supported instruction file path")
                );
                assert_eq!(project.read(&record), state.to_string());
                assert_eq!(project.read(legacy), base);
            }
        }
        if applied && finish == "reject" {
            let recovery = format!(".claude/skills/review/.ark-{id}.tmp");
            project.write(&recovery, "user edit");
            assert!(stderr(project.run(&["reject", &id], "")).contains(&recovery));
            assert_eq!(project.read(&recovery), "user edit");
            assert_eq!(project.read(&record), state.to_string());
            fs::remove_file(project.path(&recovery)).unwrap();
            assert!(stderr(project.run(&["reject", &id], "")).contains("already merged"));
        } else {
            stdout(project.run(&[finish, &id], ""));
        }
        let status = if applied { "[merged]" } else { "[rejected]" };
        assert!(stdout(project.run(&["show", &id], "")).contains(status));
        assert_eq!(project.read(legacy), if applied { edit } else { base });
        assert_eq!(project.read("AGENTS.md"), base);
    }
}

#[test]
fn merge_recovers_after_the_target_was_replaced() {
    let project = Project::new();
    project.write("AGENTS.md", "Run tests.\n");
    let id = project.task("a");
    let edit = "Run cargo test.\n";
    project.proposal(&id, "AGENTS.md", edit, "Document cargo test");

    let record = format!(".ark/proposals/{id}/proposal.json");
    let mut state: Value = serde_json::from_str(&project.read(&record)).unwrap();
    state["status"] = json!("applying");
    project.write(&record, &state.to_string());
    project.write("AGENTS.md", edit);

    stdout(project.run(&["merge", &id], ""));
    assert_eq!(project.read("AGENTS.md"), edit);
    assert!(stdout(project.run(&["show", &id], "")).contains("[merged]"));
}

#[test]
fn interrupted_disjoint_merge_recovers_from_the_saved_target_and_result() {
    let project = Project::new();
    let base = "Build.\r\nTest.";
    let current = "Build locally.\r\nTest.";
    let proposed = "Build.\r\nTest locally.";
    let combined = "Build locally.\r\nTest locally.";
    project.write("AGENTS.md", base);
    let id = project.task("recover-disjoint");
    project.proposal(&id, "AGENTS.md", proposed, "Document testing");
    project.write("AGENTS.md", current);
    stdout(project.run(&["merge", &id], ""));
    assert_eq!(project.read("AGENTS.md"), combined);

    let record = format!(".ark/proposals/{id}/proposal.json");
    let mut saved = read_record(&project.path(&record));
    assert_eq!(saved["base"], current);
    assert_eq!(saved["contents"], combined);
    assert_eq!(saved["submitted_contents"], proposed);
    saved["status"] = json!("applying");
    saved.as_object_mut().unwrap().remove("processed_at");
    for (target, action, expected_target, expected_status) in [
        (current, "merge", combined, "merged"),
        (combined, "merge", combined, "merged"),
        (current, "reject", current, "rejected"),
        (combined, "reject", combined, "merged"),
    ] {
        project.write(&record, &saved.to_string());
        project.write("AGENTS.md", target);
        let output = project.run(&[action, &id], "");
        if action == "reject" && target == combined {
            assert!(stderr(output).contains("already merged"));
        } else {
            stdout(output);
        }
        assert_eq!(project.read("AGENTS.md"), expected_target);
        assert_eq!(
            read_record(&project.path(&record))["status"],
            expected_status
        );
    }

    // A retry may use only the saved pair, even if the next change is disjoint.
    let later = format!("Preface.\r\n{current}");
    project.write("AGENTS.md", &later);
    project.write(&record, &saved.to_string());
    assert!(stderr(project.run(&["merge", &id], "")).contains("changed since"));
    assert_eq!(project.read("AGENTS.md"), later);
    assert_eq!(project.read(&record), saved.to_string());
}

#[test]
fn portable_retro_creates_a_reviewable_proposal_without_installation() {
    let project = Project::new();
    let path = ".agents/skills/release/SKILL.md";
    project.write(path, "Before release\n");
    let context = stdout(project.run(&["retro", "--task-key", "build-7"], ""));
    assert!(context.contains("AGENTS.md"));
    assert!(context.contains(".agents/skills/<name>/SKILL.md"));
    assert!(context.contains("Create a new .agents/skills/<name>/SKILL.md only if"));
    for path in ["CLAUDE.md", "GEMINI.md", ".claude/skills/"] {
        assert!(!context.contains(path));
    }
    let id = context_task_id(&context);
    assert_eq!(
        stdout(project.run(&["retro", "--task-key", "build-7"], "")),
        ""
    );
    assert_ne!(context_task_id(&stdout(project.run(&["retro"], ""))), id);
    project.proposal(&id, path, "Run the release check\n", "Release check");
    assert_eq!(project.read(path), "Before release\n");
    assert!(stdout(project.run(&["list"], "")).contains(&id));
    assert!(stdout(project.run(&["show", &id], "")).contains("+Run the release check"));
    stdout(project.run(&["merge", &id], ""));
    assert_eq!(project.read(path), "Run the release check\n");
    assert!(!project.path(".claude/settings.json").exists());
}

#[test]
fn codex_stops_claim_one_task_per_turn_and_continue_once() {
    let project = Project::new();
    let claude_id = project.task("turn-1");
    let stop = |turn: &str, active: bool| -> Value {
        let input = json!({"cwd":project.0.path(),"session_id":"session-1",
            "hook_event_name":"Stop", "turn_id":turn, "stop_hook_active":active});
        serde_json::from_str(&stdout(
            project.run(&["hook", "--agent", "codex"], &input.to_string()),
        ))
        .unwrap()
    };
    let first = stop("turn-1", false);
    assert_eq!(first["decision"], "block");
    let id = context_task_id(first["reason"].as_str().unwrap());
    assert_ne!(id, claude_id);
    assert_eq!(stop("turn-1", false), json!({}));
    assert_eq!(stop("turn-2", true), json!({}));
    assert_eq!(stop("turn-2", false)["decision"], "block");

    let submit = json!({"cwd":project.0.path(),"session_id":"session-1","turn_id":"turn-3",
        "hook_event_name":"UserPromptSubmit","prompt":"next"});
    let args = ["hook", "--agent", "codex", "--event", "turn-start"];
    assert_eq!(stdout(project.run(&args, &submit.to_string())), "");
    assert_eq!(stop("turn-3", false), json!({}));
}

#[test]
fn agy_continues_each_completed_turn_once_in_its_workspace() {
    let project = Project::new();
    let other = Project::new();
    let cwd = other.path("src");
    fs::create_dir(&cwd).unwrap();
    let mut input = json!({"conversationId":"session-1","cwd":cwd,
        "workspacePaths":[project.0.path(), other.0.path()], "executionNum":0,
        "hookEventName":"Stop", "continuationActive":false, "fullyIdle":true,
        "lastUserInput":"run the checks","terminationReason":"NO_TOOL_CALL"});
    let stop = |value: &Value| -> Value {
        serde_json::from_str(&stdout(
            project.run(&["hook", "--agent", "agy"], &value.to_string()),
        ))
        .unwrap()
    };
    for (field, skip) in [
        ("fullyIdle", json!(false)),
        ("continuationActive", json!(true)),
        ("executionNum", json!(1)),
        ("terminationReason", json!("ERROR")),
    ] {
        let mut skipped = input.clone();
        skipped[field] = skip;
        assert_eq!(stop(&skipped)["decision"], "allow");
    }
    assert!(!other.path(".ark").exists());
    let first = stop(&input);
    assert_eq!(first["decision"], "continue");
    let first_id = context_task_id(first["reason"].as_str().unwrap());
    let second = stop(&input);
    assert_ne!(
        first_id,
        context_task_id(second["reason"].as_str().unwrap())
    );
    let mut subagent = input.clone();
    subagent["conversationId"] = json!("subagent-1");
    subagent["rootConversationId"] = json!("session-1");
    assert_eq!(stop(&subagent)["decision"], "allow");
    let mut root = input.clone();
    root["rootConversationId"] = json!("session-1");
    assert_eq!(stop(&root)["decision"], "continue");
    input["continuationActive"] = json!(true);
    assert_eq!(stop(&input)["decision"], "allow");
    assert!(!project.path(".ark").exists());
    other.write("AGENTS.md", "Rules\n");
    other.proposal(&first_id, "AGENTS.md", "Updated rules\n", "Add a check");
    stdout(other.run(&["reject", &first_id], ""));
    assert_eq!(other.read("AGENTS.md"), "Rules\n");
}

#[test]
fn native_hooks_use_the_configured_project_inside_a_checkout() {
    let project = Project::new();
    let root = project.0.path();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap()
            .success()
    );
    let module = project.path("module");
    let cwd = module.join("src");
    fs::create_dir_all(&cwd).unwrap();
    for agent in ["codex", "agy"] {
        stdout(project.run_in(&module, &["init", "--agent", agent], "y\n", false));
        let input = if agent == "codex" {
            json!({"cwd":cwd,"session_id":"session","turn_id":"turn","stop_hook_active":false})
        } else {
            json!({"cwd":cwd,"workspacePaths":[cwd],"conversationId":"session",
                "executionNum":0,"fullyIdle":true,"terminationReason":"NO_TOOL_CALL"})
        };
        let response: Value = serde_json::from_str(&stdout(project.run_in(
            &cwd,
            &["hook", "--agent", agent],
            &input.to_string(),
            false,
        )))
        .unwrap();
        let id = context_task_id(response["reason"].as_str().unwrap());
        assert!(module.join(".ark/tasks").join(id).exists());
        assert!(!cwd.join(".ark").exists());
        assert!(!root.join(".ark").exists());
    }
}

fn turn_records(project: &Project) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(project.path(".ark/turns")) else {
        return Vec::new();
    };
    let mut records: Vec<_> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    records.sort();
    records
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn read_record(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Moves the recorded turn start `seconds` into the past.
fn backdate(path: &Path, seconds: u64) {
    let mut record = read_record(path);
    record["started_at"] = json!(unix_now() - seconds);
    fs::write(path, record.to_string()).unwrap();
}

fn task_count(project: &Project) -> usize {
    fs::read_dir(project.path(".ark/tasks")).map_or(0, |entries| entries.count())
}

#[test]
fn hooks_recover_from_corrupt_turn_state_for_each_agent() {
    for (agent, skip_output) in [
        ("claude", ""),
        ("codex", "{}\n"),
        ("agy", "{\"decision\":\"allow\"}\n"),
    ] {
        let project = Project::new();
        let root = project.0.path();
        let init = |minutes: &str| {
            stdout(project.run(&["init", "--agent", agent, "--min-minutes", minutes], "y\n"))
        };
        let submit = if agent == "agy" {
            json!({"workspacePaths": [root], "conversationId": "session-1", "invocationNum": 0})
        } else {
            json!({"cwd": root, "session_id": "session-1"})
        };
        let start = || {
            stdout(project.run(
                &["hook", "--agent", agent, "--event", "turn-start"],
                &submit.to_string(),
            ))
        };
        let stop = |turn: &str| {
            let input = match agent {
                "agy" => json!({"workspacePaths": [root], "conversationId": "session-1",
                    "fullyIdle": true, "executionNum": 0, "terminationReason": "NO_TOOL_CALL"}),
                "codex" => json!({"cwd": root, "session_id": "session-1",
                    "turn_id": turn, "stop_hook_active": false}),
                _ => {
                    return project
                        .run(&["hook", "--agent", agent], &stop_input(root, turn, false));
                }
            };
            project.run(&["hook", "--agent", agent], &input.to_string())
        };

        init("5");
        start();
        let [record] = turn_records(&project).try_into().unwrap();
        fs::write(&record, "{").unwrap();
        let output = stop("corrupt-record");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(log.contains("ark: warning:"), "{agent}: {log}");
        assert!(log.contains("parse turn record"), "{agent}: {log}");
        assert!(
            log.contains(record.file_name().unwrap().to_str().unwrap()),
            "{agent}: {log}"
        );
        assert_ne!(stdout(output), skip_output, "{agent}");
        assert_eq!(task_count(&project), 1, "{agent}");

        init("0");
        fs::write(&record, "{").unwrap();
        assert_ne!(stdout(stop("zero-threshold")), skip_output, "{agent}");
        assert_eq!(task_count(&project), 2, "{agent}");

        start();
        assert_eq!(read_record(&record)["session"], "session-1");
        project.write(".ark/config.json", "{");
        let output = stop("corrupt-config-short");
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(
            log.contains("use the default turn threshold"),
            "{agent}: {log}"
        );
        assert!(log.contains(".ark/config.json"), "{agent}: {log}");
        assert_eq!(stdout(output), skip_output, "{agent}");
        assert_eq!(task_count(&project), 2, "{agent}");
        start();
        backdate(&record, 5 * 60);
        assert_ne!(stdout(stop("corrupt-config-long")), skip_output, "{agent}");
        assert_eq!(task_count(&project), 3, "{agent}");
    }
}

#[test]
fn init_preserves_hooks_on_config_failure_and_repairs_corrupt_json() {
    let project = Project::new();
    const SETTINGS: &str = ".claude/settings.json";
    const CONFIG: &str = ".ark/config.json";
    let original = "{\"hooks\":{}}\n";
    project.write(SETTINGS, original);
    fs::create_dir_all(project.path(CONFIG)).unwrap();

    let init = || project.run(&["init", "--agent", "claude", "--min-minutes", "0"], "y\n");
    assert!(!init().status.success());
    assert_eq!(project.read(SETTINGS), original);

    fs::remove_dir(project.path(CONFIG)).unwrap();
    project.write(CONFIG, "{");
    assert!(stdout(init()).contains("after every turn"));
    let hooks: Value = serde_json::from_str(&project.read(SETTINGS)).unwrap();
    assert_eq!(hooks["hooks"]["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(
        hooks["hooks"]["UserPromptSubmit"].as_array().unwrap().len(),
        1
    );
    let config: Value = serde_json::from_str(&project.read(CONFIG)).unwrap();
    assert_eq!(config, json!({"min_minutes": 0}));
}

#[test]
fn init_preserves_the_threshold_when_hooks_change_before_approval() {
    let project = Project::new();
    const SETTINGS: &str = ".claude/settings.json";
    const CONFIG: &str = ".ark/config.json";
    stdout(project.run(&["init", "--agent", "claude"], "y\n"));
    let config = project.read(CONFIG);
    let mut settings: Value = serde_json::from_str(&project.read(SETTINGS)).unwrap();
    settings["hooks"]
        .as_object_mut()
        .unwrap()
        .remove("UserPromptSubmit");
    project.write(SETTINGS, &settings.to_string());

    let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(["init", "--agent", "claude", "--min-minutes", "0"])
        .current_dir(project.0.path())
        .env_remove("ARK_LAUNCHER")
        .env_remove("CLAUDE_PROJECT_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut preview = Vec::new();
    while !preview.ends_with(b"[y/N] ") {
        assert_ne!(reader.read_until(b' ', &mut preview).unwrap(), 0);
    }
    settings["userModifiedWhileWaiting"] = json!(true);
    let edited = settings.to_string();
    project.write(SETTINGS, &edited);
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("the file changed or was deleted"));
    assert_eq!(project.read(SETTINGS), edited);
    assert_eq!(project.read(CONFIG), config);
}

#[test]
fn uninstall_preserves_edits_made_during_approval() {
    const SETTINGS: &str = ".claude/settings.json";
    for existing in [false, true] {
        let project = Project::new();
        if existing {
            project.write(SETTINGS, r#"{"hooks":{}}"#);
        }
        stdout(project.run(&["init"], "y\n"));
        let ownership = ".ark/claude-hook-installation.json";
        let saved_ownership = project.read(ownership);

        let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
            .arg("uninstall")
            .current_dir(project.0.path())
            .env_remove("ARK_LAUNCHER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut preview = Vec::new();
        while !preview.ends_with(b"[y/N] ") {
            assert_ne!(reader.read_until(b' ', &mut preview).unwrap(), 0);
        }
        let mut settings: Value = serde_json::from_str(&project.read(SETTINGS)).unwrap();
        settings["userModifiedWhileWaiting"] = json!(true);
        let edited = settings.to_string();
        project.write(SETTINGS, &edited);
        child.stdin.take().unwrap().write_all(b"y\n").unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("changed or was deleted"));
        assert_eq!(project.read(SETTINGS), edited);
        assert_eq!(project.read(ownership), saved_ownership);
    }
}

#[test]
fn claude_retrospects_only_turns_that_reach_the_threshold() {
    let project = Project::new();
    let root = project.0.path();
    let installed = stdout(project.run(&["init"], "y\n"));
    assert!(installed.contains("UserPromptSubmit") && installed.contains("at least 5 minute"));
    assert!(installed.contains("permission approval"));
    let config: Value = serde_json::from_str(&project.read(".ark/config.json")).unwrap();
    assert_eq!(config, json!({"min_minutes": 5}));

    let submit = json!({"cwd": root, "session_id": "session-1", "prompt": "fix it",
        "hook_event_name": "UserPromptSubmit"})
    .to_string();
    let start = || stdout(project.run_in(root, &["hook", "--event", "turn-start"], &submit, true));
    let stop = |prompt: &str| {
        stdout(project.run_in(root, &["hook"], &stop_input(root, prompt, false), true))
    };

    assert_eq!(start(), "");
    let [record] = turn_records(&project).try_into().unwrap();
    let started = read_record(&record)["started_at"].as_u64().unwrap();
    assert!(unix_now().abs_diff(started) < 60);
    assert_eq!(stop("one-minute"), "");
    assert_eq!(task_count(&project), 0);

    assert_eq!(start(), "");
    backdate(&record, 5 * 60);
    task_id(&stop("five-minutes"));
    assert_eq!(task_count(&project), 1);

    let other = stop_input(root, "no-record", false).replace("session-1", "session-2");
    task_id(&stdout(project.run_in(root, &["hook"], &other, true)));

    let every = stdout(project.run(&["init", "--min-minutes", "0"], ""));
    assert!(every.contains("after every turn"));
    assert_eq!(
        project.read(".ark/config.json"),
        "{\n  \"min_minutes\": 0\n}\n"
    );
    assert_eq!(start(), "");
    task_id(&stop("zero-threshold"));
    stdout(project.run(&["init"], ""));
    assert_eq!(
        project.read(".ark/config.json"),
        "{\n  \"min_minutes\": 0\n}\n"
    );
}

#[test]
fn reinit_adds_the_turn_start_hook_to_a_stop_only_installation() {
    let project = Project::new();
    const SETTINGS: &str = ".claude/settings.json";
    let executable = Path::new(env!("CARGO_BIN_EXE_ark")).canonicalize().unwrap();
    let stop = json!({"type": "command", "command": executable, "args": ["hook"],
        "statusMessage": "ark retrospective"});
    project.write(
        SETTINGS,
        &json!({"hooks": {"Stop": [{"hooks": [stop]}]}}).to_string(),
    );

    let preview = stdout(project.run(&["init"], "n\n"));
    assert!(preview.contains("Add this UserPromptSubmit hook") && !preview.contains("Stop hook"));
    assert!(preview.contains("Kept the existing hooks"));
    assert!(!project.path(".ark").exists());

    stdout(project.run(&["init"], "y\n"));
    let installed = project.read(SETTINGS);
    let settings: Value = serde_json::from_str(&installed).unwrap();
    assert_eq!(settings["hooks"]["Stop"], json!([{"hooks": [stop]}]));
    assert_eq!(
        settings["hooks"]["UserPromptSubmit"][0]["hooks"][0]["args"],
        json!(["hook", "--event", "turn-start"])
    );
    stdout(project.run(&["init"], ""));
    assert_eq!(project.read(SETTINGS), installed);
}

#[test]
fn agy_keeps_the_user_turn_start_across_subagent_runs() {
    let project = Project::new();
    let root = project.0.path();
    stdout(project.run(&["init", "--agent", "agy"], "y\n"));
    let event = |value: Value, args: &[&str]| -> Value {
        serde_json::from_str(&stdout(project.run(args, &value.to_string()))).unwrap()
    };
    let invoke = |conversation: &str, number: u64| {
        let input = json!({"hookEventName": "PreInvocation", "conversationId": conversation,
            "rootConversationId": "main", "invocationNum": number, "workspacePaths": [root]});
        let args = ["hook", "--agent", "agy", "--event", "turn-start"];
        assert_eq!(event(input, &args), json!({}));
    };
    let stop = |conversation: &str, idle: bool| {
        let input = json!({"hookEventName": "Stop", "conversationId": conversation,
            "rootConversationId": "main", "workspacePaths": [root], "executionNum": 0,
            "fullyIdle": idle, "terminationReason": "NO_TOOL_CALL"});
        event(input, &["hook", "--agent", "agy"])["decision"].clone()
    };

    invoke("main", 0);
    let [record] = turn_records(&project).try_into().unwrap();
    backdate(&record, 10 * 60);
    let started = read_record(&record)["started_at"].clone();
    invoke("main", 1);
    invoke("sub", 0);
    assert_eq!(stop("main", false), "allow");
    invoke("sub", 1);
    invoke("main", 0);
    invoke("sub", 2);
    assert_eq!(stop("main", false), "allow");
    assert_eq!(stop("sub", true), "allow");
    assert_eq!(turn_records(&project), std::slice::from_ref(&record));
    assert_eq!(read_record(&record)["started_at"], started);
    assert_eq!(task_count(&project), 0);

    assert_eq!(stop("main", true), "continue");
    assert_eq!(read_record(&record)["ended"], true);
    assert_eq!(task_count(&project), 1);

    invoke("main", 0);
    let next = read_record(&record);
    assert_eq!(next["ended"], false);
    assert!(next["started_at"].as_u64().unwrap() > started.as_u64().unwrap());
    assert_eq!(stop("main", true), "allow");
    assert_eq!(task_count(&project), 1);
}

#[test]
fn user_hooks_that_mention_ark_hook_are_not_ark_hooks() {
    let project = Project::new();
    let root = project.0.path();
    const HOOKS: &str = ".codex/hooks.json";
    let user = json!([{"hooks": [
        {"type": "command", "command": "/x/ark hook pre-commit"},
        {"type": "command", "command": "/opt/ark hook --agent codex 2>/dev/null || true"},
    ]}]);
    project.write(HOOKS, &json!({"hooks": {"PreToolUse": user}}).to_string());
    stdout(project.run(&["init", "--agent", "codex"], "y\n"));
    let installed: Value = serde_json::from_str(&project.read(HOOKS)).unwrap();
    assert_eq!(installed["hooks"]["PreToolUse"], user);

    let submit = json!({"cwd": root, "session_id": "session-1", "turn_id": "turn-1",
        "hook_event_name": "UserPromptSubmit", "prompt": "next"});
    let args = ["hook", "--agent", "codex", "--event", "turn-start"];
    assert_eq!(stdout(project.run(&args, &submit.to_string())), "");
    let stop = json!({"cwd": root, "session_id": "session-1", "turn_id": "turn-1",
        "hook_event_name": "Stop", "stop_hook_active": false});
    let output = stdout(project.run(&["hook", "--agent", "codex"], &stop.to_string()));
    assert_eq!(serde_json::from_str::<Value>(&output).unwrap(), json!({}));
}

#[test]
fn agy_stop_runs_without_the_turn_start_handler() {
    let project = Project::new();
    let root = project.0.path();
    stdout(project.run(&["init", "--agent", "agy"], "y\n"));
    let mut config: Value = serde_json::from_str(&project.read(".agents/hooks.json")).unwrap();
    config["ark-retrospective"]["PreInvocation"] = json!([]);
    project.write(".agents/hooks.json", &config.to_string());
    let input = json!({"hookEventName": "Stop", "conversationId": "main",
        "workspacePaths": [root], "executionNum": 0, "fullyIdle": true,
        "terminationReason": "NO_TOOL_CALL"});
    let output = stdout(project.run(&["hook", "--agent", "agy"], &input.to_string()));
    let output: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["decision"], "continue");
}

#[test]
fn a_turn_start_in_the_future_counts_as_long() {
    let project = Project::new();
    let root = project.0.path();
    stdout(project.run(&["init"], "y\n"));
    let submit = json!({"cwd": root, "session_id": "session-1", "prompt": "fix it",
        "hook_event_name": "UserPromptSubmit"});
    stdout(project.run_in(
        root,
        &["hook", "--event", "turn-start"],
        &submit.to_string(),
        true,
    ));
    let [record] = turn_records(&project).try_into().unwrap();
    let mut turn = read_record(&record);
    turn["started_at"] = json!(unix_now() + 3600);
    fs::write(&record, turn.to_string()).unwrap();
    let stop = stop_input(root, "future", false);
    task_id(&stdout(project.run_in(root, &["hook"], &stop, true)));
}

#[test]
fn proposal_commands_print_the_exact_review_text() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("exact");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Document cargo test");

    assert_eq!(
        stdout(project.run(&["list"], "")),
        format!("{id}\tDocument cargo test\tAGENTS.md\n")
    );
    assert_eq!(
        stdout(project.run(&["show", &id], "")),
        "Document cargo test [pending]\nAGENTS.md\n\n\
         Observed a missing test command during the task.\n\
         --- a/AGENTS.md\n+++ b/AGENTS.md\n@@ -1 +1 @@\n-Run checks.\n+Run cargo test.\n"
    );
    assert_eq!(
        stdout(project.run(&["merge", &id], "")),
        format!("Merged {id} into AGENTS.md.\n")
    );

    let rejected = project.task("rejected");
    project.proposal(&rejected, "AGENTS.md", "Run cargo test twice.\n", "Twice");
    assert_eq!(
        stdout(project.run(&["reject", &rejected], "")),
        format!("Rejected {rejected}.\n")
    );
}

#[test]
fn proposal_commands_accept_a_unique_id_prefix() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let a = project.task("prefix-a");
    let b = project.task("prefix-b");
    project.proposal(&a, "AGENTS.md", "Run cargo test.\n", "Root");
    project.proposal(
        &b,
        ".agents/skills/docs/SKILL.md",
        "Read the docs twice.\n",
        "Docs",
    );

    // A sibling that differs from `a` only in its last character shares every shorter prefix.
    let last = if a.ends_with('0') { "1" } else { "0" };
    let twin = format!("{}{last}", &a[..a.len() - 1]);
    let proposals = project.path(".ark/proposals");
    fs::create_dir(proposals.join(&twin)).unwrap();
    fs::copy(
        proposals.join(&a).join("proposal.json"),
        proposals.join(&twin).join("proposal.json"),
    )
    .unwrap();

    let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
    let prefix_b = b[..(common + 1).max(4)].to_uppercase();
    assert!(stdout(project.run(&["show", &prefix_b], "")).contains("Docs [pending]"));

    for command in ["show", "merge", "reject"] {
        let ambiguous = stderr(project.run(&[command, &a[..8]], ""));
        assert!(
            ambiguous.contains("matches several proposals"),
            "{ambiguous}"
        );
        assert!(ambiguous.contains(&a) && ambiguous.contains(&twin));
        assert!(stderr(project.run(&[command, &a[..3]], "")).contains("at least 4 characters"));
        assert!(
            stderr(project.run(&[command, "zzzz"], "")).contains("proposal zzzz does not exist")
        );
    }
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert_eq!(stdout(project.run(&["list"], "")).lines().count(), 3);

    assert_eq!(
        stdout(project.run(&["merge", &prefix_b], "")),
        format!("Merged {b} into .agents/skills/docs/SKILL.md.\n")
    );
    assert_eq!(
        project.read(".agents/skills/docs/SKILL.md"),
        "Read the docs twice.\n"
    );
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert!(stdout(project.run(&["show", &a], "")).contains("Root [pending]"));
    assert_eq!(
        stdout(project.run(&["reject", &twin], "")),
        format!("Rejected {twin}.\n")
    );
    assert!(stdout(project.run(&["show", &a], "")).contains("Root [pending]"));
}

struct Ui {
    child: std::process::Child,
    // Keep the pipe open so later output from `ark ui` cannot fail with EPIPE.
    _stdout: BufReader<std::process::ChildStdout>,
    port: u16,
    token: String,
}

impl Ui {
    fn start(project: &Project) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
            .arg("ui")
            .current_dir(project.0.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let url = line.split_whitespace().last().unwrap();
        let (address, token) = url
            .strip_prefix("http://127.0.0.1:")
            .unwrap()
            .split_once("/?token=")
            .unwrap();
        Self {
            child,
            port: address.parse().unwrap(),
            token: token.to_owned(),
            _stdout: stdout,
        }
    }

    fn get(&self, target: &str, headers: &[(&str, String)]) -> (u16, String) {
        self.request("GET", target, headers, "")
    }

    fn request(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, String)],
        body: &str,
    ) -> (u16, String) {
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let mut request = format!("{method} {target} HTTP/1.1\r\nConnection: close\r\n");
        if !headers.iter().any(|(name, _)| *name == "Host") {
            request.push_str(&format!("Host: 127.0.0.1:{}\r\n", self.port));
        }
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        if !body.is_empty() {
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        request.push_str(body);
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        std::io::Read::read_to_string(&mut stream, &mut response).unwrap();
        let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
        let body = response.split_once("\r\n\r\n").unwrap().1.to_owned();
        (status, body)
    }

    fn api(&self, headers: &[(&str, String)]) -> (u16, String) {
        self.get("/api/proposals", headers)
    }

    fn token_header(&self) -> (&'static str, String) {
        ("X-Ark-Token", self.token.clone())
    }

    fn origin_header(&self) -> (&'static str, String) {
        ("Origin", format!("http://127.0.0.1:{}", self.port))
    }

    fn post(&self, action: &str, id: &str) -> (u16, Value) {
        let (status, body) = self.request(
            "POST",
            &format!("/api/proposals/{action}"),
            &[
                self.token_header(),
                self.origin_header(),
                ("Content-Type", "application/json".to_owned()),
            ],
            &json!({"id": id}).to_string(),
        );
        (status, serde_json::from_str(&body).unwrap())
    }

    fn get_json(&self, path: &str) -> Value {
        let (status, body) = self.get(path, &[self.token_header()]);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    fn skills(&self) -> Vec<Value> {
        let (status, body) = self.get("/api/skills", &[("X-Ark-Token", self.token.clone())]);
        assert_eq!(status, 200, "{body}");
        let data: Value = serde_json::from_str(&body).unwrap();
        data["skills"].as_array().unwrap().clone()
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn ui_serves_pending_proposals_only_to_its_own_page() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    stdout(project.run(&["init"], "y\n"));
    let ui = Ui::start(&project);
    let token = || ("X-Ark-Token", ui.token.clone());

    let (status, page) = ui.get(&format!("/?token={}", ui.token), &[]);
    assert_eq!(status, 200);
    assert!(page.contains("/app.js"));
    assert_eq!(ui.get("/", &[]).0, 403);
    assert_eq!(ui.get("/?token=wrong", &[]).0, 403);
    assert_eq!(ui.get("/app.js", &[]).0, 200);

    let (status, body) = ui.api(&[token()]);
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"proposals": []})
    );

    // Hooks finish while the UI keeps running, and the next request sees their proposal.
    let id = project.task("ui");
    let start = unix_now();
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Document cargo test");
    let record = read_record(&project.path(&format!(".ark/proposals/{id}/proposal.json")));
    let submitted = record["submitted_at"].as_u64().unwrap();
    assert!((start..=unix_now()).contains(&submitted));
    let (status, body) = ui.api(&[token()]);
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"proposals": [{"id": id, "title": "Document cargo test", "path": "AGENTS.md", "submitted_at": submitted}]})
    );

    assert_eq!(ui.api(&[]).0, 403);
    assert_eq!(ui.api(&[("X-Ark-Token", "wrong".to_owned())]).0, 403);
    assert_eq!(
        ui.api(&[token(), ("Origin", "http://evil.example".to_owned())])
            .0,
        403
    );
    let rebound = ("Host", format!("evil.example:{}", ui.port));
    assert_eq!(ui.api(&[token(), rebound]).0, 403);
    let own_origin = ("Origin", format!("http://127.0.0.1:{}", ui.port));
    assert_eq!(ui.api(&[token(), own_origin]).0, 200);
}

#[test]
fn ui_shows_proposal_details_and_uses_the_same_diff_as_the_cli() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("review-detail");
    let title = "<em>Document cargo test</em>";
    let proposed = "Run cargo test.\n<script>example</script>\n";
    project.proposal(&id, "AGENTS.md", proposed, title);
    set_record(&project, &id, |record| record["status"] = json!("applying"));
    let record = format!(".ark/proposals/{id}/proposal.json");
    let before = project.read(&record);
    let ui = Ui::start(&project);
    let path = format!("/api/proposals/{}", &id[..8]);
    assert_eq!(ui.get(&path, &[]).0, 403);

    let (status, body) = ui.get(&path, &[ui.token_header()]);
    assert_eq!(status, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).unwrap();
    let cli = stdout(project.run(&["show", &id], ""));
    let diff_start = cli.find("--- a/AGENTS.md").unwrap();
    assert!(cli.starts_with(&format!("{title} [pending]\n")));
    assert_eq!(
        detail,
        json!({
            "id": id,
            "title": title,
            "path": "AGENTS.md",
            "reason": "Observed a missing test command during the task.",
            "status": "pending",
            "edited": false,
            "submitted_at": read_record(&project.path(&record))["submitted_at"],
            "new_file": false,
            "diff": &cli[diff_start..],
        })
    );
    assert!(detail["diff"].as_str().unwrap().contains("+<script>"));
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert_eq!(project.read(&record), before);
}

#[test]
fn ui_reports_unknown_submission_times_without_rewriting_legacy_records() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let pending = project.task("legacy-pending");
    let rejected = project.task("legacy-rejected");
    project.proposal(&pending, "AGENTS.md", "Run cargo test.\n", "Test");
    project.proposal(&rejected, "AGENTS.md", "Run cargo fmt.\n", "Format");
    stdout(project.run(&["reject", &rejected], ""));
    let read_cli = || {
        [
            ["list"].as_slice(),
            &["show", &pending],
            &["history"],
            &["stats"],
        ]
        .map(|args| stdout(project.run(args, "")))
    };
    let cli_before = read_cli();
    let records = [&pending, &rejected].map(|id| {
        set_record(&project, id, |record| {
            assert!(
                record
                    .as_object_mut()
                    .unwrap()
                    .remove("submitted_at")
                    .is_some()
            );
        });
        let path = format!(".ark/proposals/{id}/proposal.json");
        let before = project.read(&path);
        (path, before)
    });

    let ui = Ui::start(&project);
    let (status, body) = ui.api(&[ui.token_header()]);
    assert_eq!(status, 200, "{body}");
    let list: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list["proposals"][0]["id"], pending);
    assert_eq!(list["proposals"][0].get("submitted_at"), Some(&Value::Null));
    for id in [&pending, &rejected] {
        let (status, body) = ui.get(&format!("/api/proposals/{id}"), &[ui.token_header()]);
        assert_eq!(status, 200, "{body}");
        let detail: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(detail.get("submitted_at"), Some(&Value::Null));
    }
    assert_eq!(read_cli(), cli_before);
    for (path, before) in records {
        assert_eq!(project.read(&path), before);
    }
}

#[test]
fn ui_merges_one_proposal_refuses_a_stale_merge_and_rejects_the_other() {
    let project = Project::new();
    let base = "Run checks.\n";
    let applied = "Run cargo test.\n";
    project.write("AGENTS.md", base);
    let first = project.task("review-merge");
    let second = project.task("review-other");
    project.proposal(&first, "AGENTS.md", applied, "Document cargo test");
    project.proposal(
        &second,
        "AGENTS.md",
        "Run cargo fmt.\n",
        "Document cargo fmt",
    );
    let first_record = project.path(&format!(".ark/proposals/{first}/proposal.json"));
    let second_record = project.path(&format!(".ark/proposals/{second}/proposal.json"));
    let second_before = fs::read(&second_record).unwrap();
    let ui = Ui::start(&project);
    assert_eq!(project.read("AGENTS.md"), base);
    assert_eq!(read_record(&first_record)["status"], "pending");
    assert_eq!(read_record(&second_record)["status"], "pending");
    let (status, body) = ui.post("merge", &first);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["message"], format!("Merged {first} into AGENTS.md."));
    assert_eq!(project.read("AGENTS.md"), applied);
    let merged = read_record(&first_record);
    assert_eq!(merged["status"], "merged");
    assert!(merged["processed_at"].is_u64());
    assert_eq!(fs::read(&second_record).unwrap(), second_before);
    let (_, body) = ui.api(&[ui.token_header()]);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"proposals": [{"id": second, "title": "Document cargo fmt", "path": "AGENTS.md", "submitted_at": read_record(&second_record)["submitted_at"]}]})
    );

    let (status, body) = ui.post("merge", &second);
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        format!("ark: {}\n", body["error"].as_str().unwrap()),
        stderr(project.run(&["merge", &second], ""))
    );
    assert_eq!(
        body["hint"],
        format!("Run `ark rebase {second}` to update it, then merge it again.")
    );
    assert_eq!(project.read("AGENTS.md"), applied);
    assert_eq!(fs::read(&second_record).unwrap(), second_before);

    let (status, body) = ui.post("reject", &second);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["message"], format!("Rejected {second}."));
    assert_eq!(project.read("AGENTS.md"), applied);
    assert_eq!(read_record(&first_record), merged);
    let rejected = read_record(&second_record);
    assert_eq!(rejected["status"], "rejected");
    assert!(rejected["processed_at"].is_u64());
    let (status, body) = ui.api(&[ui.token_header()]);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"proposals": []})
    );
}

#[test]
fn ui_classifies_action_errors_and_requires_full_ids() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let pending = project.task("review-pending");
    let rejected = project.task("review-rejected");
    let missing = project.task("review-missing");
    for id in [&pending, &rejected] {
        project.proposal(id, "AGENTS.md", "Run cargo test.\n", "Test");
    }
    stdout(project.run(&["reject", &rejected], ""));
    let record = project.path(&format!(".ark/proposals/{pending}/proposal.json"));
    let before = fs::read(&record).unwrap();
    let ui = Ui::start(&project);
    let check_error = |command: &str, id: &str, response: (u16, Value), status| {
        let (code, body) = response;
        assert_eq!(code, status, "{command} {id}: {body}");
        assert_eq!(
            format!("ark: {}\n", body["error"].as_str().unwrap()),
            stderr(project.run(&[command, id], ""))
        );
    };
    for action in ["merge", "reject"] {
        assert_eq!(ui.post(action, &pending[..8]).0, 400);
        check_error(action, &missing, ui.post(action, &missing), 404);
        check_error(action, &rejected, ui.post(action, &rejected), 409);
        assert_eq!(fs::read(&record).unwrap(), before);
    }
    for id in [missing.as_str(), &missing[..8]] {
        let (status, body) = ui.get(&format!("/api/proposals/{id}"), &[ui.token_header()]);
        check_error(
            "show",
            id,
            (status, serde_json::from_str(&body).unwrap()),
            404,
        );
    }
    fs::write(&record, "invalid JSON").unwrap();
    check_error("merge", &pending, ui.post("merge", &pending), 500);
    assert_eq!(fs::read_to_string(&record).unwrap(), "invalid JSON");
    fs::remove_file(&record).unwrap();
    symlink(project.path("AGENTS.md"), &record).unwrap();
    check_error("reject", &pending, ui.post("reject", &pending), 500);
    assert!(record.is_symlink());
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
}

#[test]
fn ui_reviews_and_creates_a_new_skill_and_refuses_to_overwrite_it() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let first = project.task("review-new-skill");
    let second = project.task("review-same-skill");
    project.proposal(&first, NEW_SKILL, NEW_SKILL_TEXT, "Create release skill");
    project.proposal(
        &second,
        NEW_SKILL,
        NEW_SKILL_TEXT,
        "Create another release skill",
    );
    let other = project.path(&format!(".ark/proposals/{second}/proposal.json"));
    let before = fs::read(&other).unwrap();
    let ui = Ui::start(&project);
    let (status, body) = ui.get(&format!("/api/proposals/{first}"), &[ui.token_header()]);
    assert_eq!(status, 200, "{body}");
    let detail: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(detail["new_file"], true);
    assert_eq!(detail["new_file_source"], NEW_SKILL_TEXT);
    assert!(
        detail["diff"]
            .as_str()
            .unwrap()
            .starts_with("--- /dev/null\n")
    );
    let target = || ui.get_json(&format!("/api/targets/{NEW_SKILL}"));
    let pending = target();
    assert_eq!(pending["body"], "");
    assert_eq!(
        pending["proposals"][0]["ranges"],
        json!([{"start": 0, "length": 0}])
    );
    assert_eq!(pending["proposals"][0]["stale"], false);
    assert!(!project.path(NEW_SKILL).exists());

    assert_eq!(ui.post("merge", &first).0, 200);
    let created = target();
    assert_eq!(created["body"], NEW_SKILL_TEXT);
    assert_eq!(created["proposals"][0]["id"], second);
    assert_eq!(created["proposals"][0]["stale"], false);
    assert_eq!(ui.get_json("/api/targets")["targets"][0]["kind"], "skill");
    let (status, body) = ui.post("merge", &second);
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        format!("ark: {}\n", body["error"].as_str().unwrap()),
        stderr(project.run(&["merge", &second], ""))
    );
    assert_eq!(project.read(NEW_SKILL), NEW_SKILL_TEXT);
    assert_eq!(fs::read(&other).unwrap(), before);
}

#[test]
fn ui_refuses_mutations_without_a_same_origin_json_post_and_token() {
    let project = Project::new();
    let base = "Run checks.\n";
    project.write("AGENTS.md", base);
    let id = project.task("review-untrusted");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Document cargo test");
    let record = format!(".ark/proposals/{id}/proposal.json");
    let before = project.read(&record);
    let ui = Ui::start(&project);
    let json_type = || ("Content-Type", "application/json".to_owned());
    let body = json!({"id": id}).to_string();
    let extra_path = json!({"id": id, "path": "AGENTS.md"}).to_string();
    let foreign = ("Origin", "http://evil.example".to_owned());
    let other_loopback = ("Origin", format!("http://localhost:{}", ui.port));
    let rebound = ("Host", format!("evil.example:{}", ui.port));

    for action in ["merge", "reject"] {
        let path = format!("/api/proposals/{action}");
        let check = |method, headers: &[(&str, String)], body, expected| {
            let (status, response) = ui.request(method, &path, headers, body);
            assert_eq!(status, expected, "{method} {path}: {response}");
            assert_eq!(project.read("AGENTS.md"), base);
            assert_eq!(project.read(&record), before);
        };
        check("POST", &[ui.origin_header(), json_type()], &body, 403);
        check("POST", &[ui.token_header(), json_type()], &body, 403);
        for origin in [foreign.clone(), other_loopback.clone()] {
            check(
                "POST",
                &[ui.token_header(), origin, json_type()],
                &body,
                403,
            );
        }
        check(
            "POST",
            &[
                ui.token_header(),
                ui.origin_header(),
                foreign.clone(),
                json_type(),
            ],
            &body,
            403,
        );
        check(
            "POST",
            &[
                ui.token_header(),
                ui.origin_header(),
                rebound.clone(),
                json_type(),
            ],
            &body,
            403,
        );
        check(
            "POST",
            &[
                ("X-Ark-Token", "wrong".to_owned()),
                ui.origin_header(),
                json_type(),
            ],
            &body,
            403,
        );
        check("POST", &[ui.token_header(), ui.origin_header()], &body, 415);
        check(
            "POST",
            &[
                ui.token_header(),
                ui.origin_header(),
                ("Content-Type", "text/plain".to_owned()),
            ],
            &body,
            415,
        );
        let valid_headers = [ui.token_header(), ui.origin_header(), json_type()];
        check("POST", &valid_headers, "{", 400);
        check("POST", &valid_headers, &extra_path, 400);
        check("GET", &valid_headers, &body, 405);
        check("OPTIONS", &[ui.origin_header()], "", 405);
    }
}

#[test]
fn ui_lists_project_skills_and_reports_frontmatter_errors() {
    let project = Project::new();
    stdout(project.run(&["init"], "y\n"));
    let ui = Ui::start(&project);
    assert!(ui.skills().is_empty());

    let script_like_body = "# Review\r\n\r\n<script>example</script>\r\n";
    project.write(
        ".agents/skills/review/SKILL.md",
        &format!(
            "\u{feff}---\r\nname: review\r\ndescription: \"Review code: check tests.\"\r\n---\r\n{script_like_body}"
        ),
    );
    project.write(
        ".claude/skills/review/SKILL.md",
        "---\nname: 'old-review'\ndescription: 'Review a teammate''s code.'\n---\nLegacy notes.\n",
    );
    project.write(".agents/skills/missing/SKILL.md", "# Missing frontmatter\n");
    project.write(
        ".agents/skills/malformed/SKILL.md",
        "---\nname broken\ndescription: Test.\n---\n# Still readable\n",
    );
    project.write(
        ".agents/skills/unclosed/SKILL.md",
        "---\nname: unclosed\ndescription: Closing delimiter missing.\n",
    );
    project.write(".agents/skills/ignore/notes.md", "Not a skill.\n");

    let skills = ui.skills();
    assert_eq!(skills.len(), 5);
    assert_eq!(skills[0]["path"], ".agents/skills/malformed/SKILL.md");
    assert_eq!(
        skills[0]["error"],
        "Expected key: value on frontmatter line 2"
    );
    assert_eq!(skills[0]["body"], "# Still readable\n");
    assert_eq!(skills[0]["error_line"], 2);
    assert_eq!(skills[1]["path"], ".agents/skills/missing/SKILL.md");
    assert_eq!(skills[1]["error"], "Missing frontmatter");
    assert_eq!(skills[1]["body"], "# Missing frontmatter\n");
    assert_eq!(
        skills[2],
        json!({
            "path": ".agents/skills/review/SKILL.md",
            "name": "review",
            "description": "Review code: check tests.",
            "body": script_like_body,
            "error": null,
        })
    );
    assert_eq!(skills[3]["path"], ".agents/skills/unclosed/SKILL.md");
    assert_eq!(skills[3]["error"], "Frontmatter has no closing ---");
    assert_eq!(
        skills[4],
        json!({
            "path": ".claude/skills/review/SKILL.md",
            "name": "old-review",
            "description": "Review a teammate's code.",
            "body": "Legacy notes.\n",
            "error": null,
        })
    );
}

#[test]
fn ui_reports_a_symlinked_skills_root_alongside_readable_skills() {
    let project = Project::new();
    stdout(project.run(&["init"], "y\n"));
    project.write(
        ".agents/skills/review/SKILL.md",
        "---\nname: review\ndescription: Review code.\n---\nReview notes.\n",
    );
    symlink("../.agents/skills", project.path(".claude/skills")).unwrap();

    let skills = Ui::start(&project).skills();
    assert_eq!(skills.len(), 2, "{skills:?}");
    assert_eq!(skills[0]["path"], ".agents/skills/review/SKILL.md");
    assert_eq!(skills[0]["name"], "review");
    assert_eq!(skills[1]["path"], ".claude/skills");
    assert!(skills[1]["error"].is_string());
    assert_eq!(skills[1]["body"], "");
}

#[test]
fn ui_reports_a_symlinked_skill_folder_without_reading_its_target() {
    let project = Project::new();
    stdout(project.run(&["init"], "y\n"));
    project.write(".agents/skills/.gitkeep", "");

    let external = Project::new();
    external.write("SKILL.md", "External contents.\n");
    symlink(external.0.path(), project.path(".agents/skills/link")).unwrap();

    let skills = Ui::start(&project).skills();
    assert_eq!(skills.len(), 1, "{skills:?}");
    assert_eq!(skills[0]["path"], ".agents/skills/link/SKILL.md");
    assert!(skills[0]["error"].is_string());
    assert_eq!(skills[0]["body"], "");
}

#[test]
fn ui_ignores_continuation_lines_for_other_frontmatter_keys() {
    let project = Project::new();
    stdout(project.run(&["init"], "y\n"));
    project.write(
        ".agents/skills/review/SKILL.md",
        "---\nname: review\nallowed-tools:\n  - Bash\nmetadata:\n  name: nested name\n  description: nested description\ndescription: Review code.\n---\nReview notes.\n",
    );

    let skills = Ui::start(&project).skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["error"], Value::Null);
    assert_eq!(skills[0]["name"], "review");
    assert_eq!(skills[0]["description"], "Review code.");
    assert_eq!(skills[0]["body"], "Review notes.\n");
}

#[test]
fn ui_protects_the_skill_api_and_checks_the_project_root() {
    let project = Project::new();
    stdout(project.run(&["init"], "y\n"));
    let ui = Ui::start(&project);
    let token = || ("X-Ark-Token", ui.token.clone());
    let get_skills = |headers: &[(&str, String)]| ui.get("/api/skills", headers).0;
    assert_eq!(get_skills(&[]), 403);
    assert_eq!(get_skills(&[("X-Ark-Token", "wrong".to_owned())]), 403);
    let other_origin = ("Origin", "http://other.example".to_owned());
    assert_eq!(get_skills(&[token(), other_origin]), 403);
    let other_host = ("Host", format!("other.example:{}", ui.port));
    assert_eq!(get_skills(&[token(), other_host]), 403);
    let own_origin = ("Origin", format!("http://127.0.0.1:{}", ui.port));
    assert_eq!(get_skills(&[token(), own_origin]), 200);

    let subdir = project.path("src");
    fs::create_dir(&subdir).unwrap();
    // The occupied port guarantees startup fails even if the directory check regresses.
    let error = stderr(project.run_in(&subdir, &["ui", "--port", &ui.port.to_string()], "", false));
    assert!(
        error.contains("Run ark ui from the project root"),
        "{error}"
    );
    assert!(!subdir.join(".ark").exists());
}

fn set_record(project: &Project, id: &str, change: impl FnOnce(&mut Value)) {
    let record = format!(".ark/proposals/{id}/proposal.json");
    let mut state: Value = serde_json::from_str(&project.read(&record)).unwrap();
    change(&mut state);
    project.write(&record, &state.to_string());
}

#[test]
fn ui_targets_count_submissions_and_recent_decisions_like_the_cli() {
    const DOCS: &str = ".agents/skills/docs/SKILL.md";
    const UNUSED: &str = ".claude/skills/unused/SKILL.md";
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(DOCS, "Read the docs.\n");
    project.write(UNUSED, "Legacy skill without frontmatter.\n");
    let [root, docs, old, legacy, new] =
        ["root", "docs", "old", "legacy", "new"].map(|key| project.task(key));
    let ui = Ui::start(&project);
    let targets = || {
        ui.get_json("/api/targets")["targets"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert_eq!(targets().len(), 2);
    project.proposal(&root, "AGENTS.md", "Run all checks.\n", "All checks");
    project.proposal(&docs, DOCS, "Read the API docs.\n", "API docs");
    project.proposal(&old, DOCS, "Read the CLI docs.\n", "CLI docs");
    project.proposal(&legacy, DOCS, "Read the guide.\n", "Guide");
    project.proposal(&new, NEW_SKILL, NEW_SKILL_TEXT, "Release check");
    assert_eq!(ui.post("merge", &docs).0, 200);
    assert_eq!(ui.post("reject", &old).0, 200);
    assert_eq!(ui.post("reject", &legacy).0, 200);
    let now = unix_now();
    set_record(&project, &docs, |record| {
        record["submitted_at"] = json!(now - 500)
    });
    set_record(&project, &old, |record| {
        record["submitted_at"] = json!(now - 32 * 86400);
        record["processed_at"] = json!(now - 31 * 86400);
    });
    set_record(&project, &legacy, |record| {
        record["submitted_at"] = json!(now - 30);
        record.as_object_mut().unwrap().remove("processed_at");
    });
    let legacy_record = format!(".ark/proposals/{legacy}/proposal.json");
    let before = project.read(&legacy_record);
    let rows = targets();
    assert_eq!(rows.len(), 4);
    let row = |path| rows.iter().find(|row| row["path"] == path).unwrap();
    let cli = stdout(project.run(&["stats"], ""));
    for path in ["AGENTS.md", DOCS, NEW_SKILL] {
        let counts = row(json!(path));
        let [pending, merged, rejected] =
            ["pending", "merged", "rejected"].map(|key| counts[key].as_u64().unwrap());
        let total = pending + merged + rejected;
        assert!(
            cli.contains(&format!(
                "{path}\t{total}\t{pending}\t{merged}\t{rejected}\t"
            )),
            "{cli}"
        );
    }
    let docs = row(json!(DOCS));
    assert_eq!(docs["latest_submitted_at"], now - 30);
    assert_eq!(docs["merged_30d"], 1);
    assert_eq!(docs["rejected_30d"], 0);
    assert_eq!(docs["rejected"], 2);
    assert_eq!(docs["kind"], "skill");
    let root = row(json!("AGENTS.md"));
    assert_eq!(root["kind"], "instruction");
    assert_eq!(root["pending_titles"], json!(["All checks"]));
    assert_eq!(row(json!(NEW_SKILL))["kind"], "new_skill");
    assert_eq!(
        row(json!(UNUSED)),
        &json!({
            "path": UNUSED, "kind": "skill", "pending": 0, "merged": 0, "rejected": 0,
            "merged_30d": 0, "rejected_30d": 0, "pending_titles": [], "latest_submitted_at": null,
        })
    );
    assert_eq!(project.read(&legacy_record), before);
    let history = stdout(project.run(&["history", "--target", DOCS], ""));
    assert_eq!(history.lines().count(), 3);
    assert!(history.starts_with(&format!("unknown\trejected\t{legacy}")));
    assert_eq!(project.read(DOCS), "Read the API docs.\n");
    assert_eq!(ui.post("reject", &new).0, 200);
    assert_eq!(
        targets()
            .iter()
            .find(|row| row["path"] == NEW_SKILL)
            .unwrap()["rejected_30d"],
        1
    );
    assert_eq!(
        ui.get_json(&format!("/api/targets/{NEW_SKILL}"))["body"],
        ""
    );
    assert!(!project.path(NEW_SKILL).exists());
}

#[test]
fn ui_target_detail_identifies_conflicts_and_merges_disjoint_edits() {
    let project = Project::new();
    let base = "one\ntwo\nthree\nfour\nfive\nsix\n";
    let first_edit = base.replace("one", "ONE");
    let overlap_edit = format!("{first_edit}seven\n");
    let other_edit = base.replace("four", "FOUR");
    project.write("AGENTS.md", base);
    let [first, overlap, disjoint] = ["first", "overlap", "disjoint"].map(|key| project.task(key));
    let ui = Ui::start(&project);
    project.proposal(&first, "AGENTS.md", &first_edit, "First line");
    project.proposal(
        &overlap,
        "AGENTS.md",
        &overlap_edit,
        "First line and append",
    );
    project.proposal(&disjoint, "AGENTS.md", &other_edit, "Last line");
    set_record(&project, &overlap, |r| {
        r.as_object_mut().unwrap().remove("submitted_at");
    });
    set_record(&project, &first, |r| r["submitted_at"] = json!(1));
    set_record(&project, &disjoint, |r| r["submitted_at"] = json!(2));
    let detail = || ui.get_json("/api/targets/AGENTS.md");
    let before = detail();
    assert_eq!(before["body"], base);
    let pending = before["proposals"].as_array().unwrap();
    assert_eq!(pending.len(), 3);
    for (entry, id) in pending.iter().zip([&overlap, &first, &disjoint]) {
        assert_eq!(entry["id"], *id);
        assert_eq!(entry["stale"], false);
    }
    assert_eq!(pending[0]["submitted_at"], Value::Null);
    assert_eq!(
        pending[0]["ranges"],
        json!([{"start":1,"length":1},{"start":6,"length":0}])
    );
    assert_eq!(pending[1]["ranges"], json!([{"start": 1, "length": 1}]));
    assert_eq!(pending[2]["ranges"], json!([{"start": 4, "length": 1}]));
    assert_eq!(ui.post("merge", &first).0, 200);
    let after = detail();
    assert_eq!(after["body"], first_edit);
    assert_eq!(project.read("AGENTS.md"), first_edit);
    assert_eq!(after["proposals"].as_array().unwrap().len(), 2);
    assert_eq!(after["proposals"][0]["id"], overlap);
    assert_eq!(after["proposals"][0]["stale"], true);
    assert_eq!(after["proposals"][1]["id"], disjoint);
    assert_eq!(after["proposals"][1]["stale"], false);
    let overlap_record = format!(".ark/proposals/{overlap}/proposal.json");
    let pending_record = project.read(&overlap_record);
    let (status, error) = ui.post("merge", &overlap);
    assert_eq!(status, 409);
    assert!(
        error["hint"]
            .as_str()
            .unwrap()
            .contains(&format!("ark rebase {overlap}"))
    );
    assert_eq!(detail(), after);
    assert_eq!(project.read(&overlap_record), pending_record);

    assert_eq!(ui.post("merge", &disjoint).0, 200);
    assert_eq!(detail()["body"], first_edit.replace("four", "FOUR"));
    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&overlap) && !list.contains(&disjoint));
    assert!(stdout(project.run(&["stats"], "")).contains("AGENTS.md\t3\t1\t2\t0\t"));
    stdout(project.run(&["rebase", &overlap], ""));
    assert_eq!(detail()["proposals"][0]["stale"], false);
    assert_eq!(ui.post("merge", &overlap).0, 200);
    let final_body = overlap_edit.replace("four", "FOUR");
    assert_eq!(project.read("AGENTS.md"), final_body);
    assert_eq!(
        detail(),
        json!({"path": "AGENTS.md", "exists": true, "body": final_body, "proposals": []})
    );
    assert!(stdout(project.run(&["stats"], "")).contains("AGENTS.md\t3\t0\t3\t0\t"));
    let history = stdout(project.run(&["history"], ""));
    for id in [first, overlap, disjoint] {
        assert!(history.contains(&format!("\tmerged\t{id}\t")));
    }
}

#[test]
fn ui_maps_proposal_ranges_to_current_lines_and_keeps_a_deleted_target_reviewable() {
    let project = Project::new();
    let path = "AGENTS.md";
    project.write(path, "header\nold\nkeep\nremove\n");
    let id = project.task("shift");
    project.proposal(&id, path, "header\nproposed\nkeep\n", "Review two lines");
    project.write(path, "intro\nheader\ncurrent\nkeep\n");
    let ui = Ui::start(&project);
    let target = || ui.get_json("/api/targets/AGENTS.md");
    let detail = target();
    let entry = &detail["proposals"][0];
    assert_eq!(entry["stale"], true);
    assert_eq!(
        entry["ranges"],
        json!([{"start": 2, "length": 1}, {"start": 4, "length": 1}])
    );
    assert_eq!(entry["current_ranges"], json!([{"start": 3, "length": 1}]));

    fs::remove_file(project.path(path)).unwrap();
    let missing = target();
    assert_eq!(missing["exists"], false);
    assert_eq!(missing["proposals"][0]["id"], id);
    let (status, error) = ui.post("merge", &id);
    assert_eq!(status, 409);
    assert!(error.get("hint").is_none());
    assert_eq!(target(), missing);
    assert_eq!(ui.post("reject", &id).0, 200);
    assert_eq!(target()["proposals"], json!([]));
    assert!(!project.path(path).exists());
}

#[test]
fn ui_target_stale_matches_interrupted_and_legacy_merge_checks() {
    let project = Project::new();
    project.write("AGENTS.md", "base");
    let id = project.task("interrupted");
    project.proposal(&id, "AGENTS.md", "applied", "Recover");
    set_record(&project, &id, |r| r["status"] = json!("applying"));
    let ui = Ui::start(&project);
    let stale =
        |path| ui.get_json(&format!("/api/targets/{path}"))["proposals"][0]["stale"].clone();

    project.write("AGENTS.md", "external edit");
    assert_eq!(stale("AGENTS.md"), true);
    let marker = format!(".ark-{id}.tmp");
    project.write(&marker, "saved version");
    assert_eq!(stale("AGENTS.md"), false);
    assert!(
        ui.post("merge", &id).1["error"]
            .as_str()
            .unwrap()
            .contains(&marker)
    );
    assert_eq!(project.read(&marker), "saved version");

    // An interrupted legacy merge can finish only when the edit has already landed.
    fs::remove_file(project.path(&marker)).unwrap();
    set_record(&project, &id, |r| r["path"] = json!("CLAUDE.md"));
    project.write("CLAUDE.md", "external edit");
    assert_eq!(stale("CLAUDE.md"), false);
    assert!(
        ui.post("merge", &id).1["error"]
            .as_str()
            .unwrap()
            .contains("supported instruction file path")
    );
    project.write("CLAUDE.md", "applied");
    assert_eq!(stale("CLAUDE.md"), false);
    assert_eq!(ui.post("merge", &id).0, 200);
    assert_eq!(
        ui.get_json("/api/targets/CLAUDE.md")["proposals"],
        json!([])
    );
}

#[test]
fn ui_targets_validate_decoded_paths_and_enforce_the_api_guard() {
    let project = Project::new();
    project.task("guard");
    let path = ".claude/skills/리 뷰/SKILL.md";
    let raw = "---\nname: review\ndescription: Review.\n---\nBody.\n";
    project.write(path, raw);
    project.write("CLAUDE.md", "Legacy instructions.\n");
    let ui = Ui::start(&project);
    for route in ["/api/targets", "/api/targets/CLAUDE.md"] {
        assert_eq!(ui.get(route, &[]).0, 403);
        assert_eq!(
            ui.get(
                route,
                &[
                    ui.token_header(),
                    ("Origin", "http://foreign.example".into())
                ]
            )
            .0,
            403
        );
        assert_eq!(
            ui.request("POST", route, &[ui.origin_header(), ui.token_header()], "")
                .0,
            405
        );
    }
    for path in [
        "README.md",
        "../AGENTS.md",
        "%2FAGENTS.md",
        ".agents/skills/%2e%2e/SKILL.md",
        ".agents/skills/%00/SKILL.md",
        "%FF",
    ] {
        assert_eq!(
            ui.get(&format!("/api/targets/{path}"), &[ui.token_header()])
                .0,
            400,
            "{path}"
        );
    }
    let encoded = ".claude%2Fskills%2F%EB%A6%AC%20%EB%B7%B0%2FSKILL.md";
    assert_eq!(
        ui.get_json(&format!("/api/targets/{encoded}")),
        json!({"path": path, "exists": true, "body": raw, "proposals": []})
    );
    assert_eq!(
        ui.get_json("/api/targets/CLAUDE.md")["body"],
        project.read("CLAUDE.md")
    );
    assert_eq!(
        ui.get("/api/targets/AGENTS.md", &[ui.token_header()]).0,
        404
    );
    let outside = Project::new();
    outside.write("secret", "outside project");
    symlink(outside.path("secret"), project.path("AGENTS.md")).unwrap();
    let (status, body) = ui.get("/api/targets/AGENTS.md", &[ui.token_header()]);
    assert_ne!(status, 200);
    assert!(!body.contains("outside project"));
}

#[test]
fn history_and_stats_report_an_empty_project() {
    let project = Project::new();
    assert_eq!(
        stdout(project.run(&["history"], "")),
        "No processed proposals.\n"
    );
    assert_eq!(
        stdout(project.run(&["stats"], "")),
        "No submitted proposals.\n"
    );
    assert!(!project.path(".ark").exists());

    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("pending");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Pending");
    assert_eq!(
        stdout(project.run(&["history"], "")),
        "No processed proposals.\n"
    );
    assert_eq!(
        stdout(project.run(&["history", "--target", "AGENTS.md"], "")),
        "No processed proposals for AGENTS.md.\n"
    );
    assert_eq!(
        stdout(project.run(&["stats", "--target", ".agents/skills/x/SKILL.md"], "")),
        "No submitted proposals for .agents/skills/x/SKILL.md.\n"
    );
}

#[test]
fn history_lists_processed_proposals_in_processing_order() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let ids =
        ["first", "second", "third", "legacy", "pending", "draft"].map(|key| project.task(key));
    let [first, second, third, legacy, pending, draft] = &ids;
    project.proposal(first, "AGENTS.md", "Run cargo test.\n", "First");
    project.proposal(
        second,
        ".agents/skills/docs/SKILL.md",
        "Read the docs twice.\n",
        "Second",
    );
    project.proposal(third, "AGENTS.md", "Run cargo test twice.\n", "Third");
    project.proposal(legacy, "AGENTS.md", "Run cargo test thrice.\n", "Legacy");
    project.proposal(pending, "AGENTS.md", "Run cargo check.\n", "Pending");
    stdout(project.run(&["draft", "--task", draft, "AGENTS.md"], ""));

    stdout(project.run(&["merge", first], ""));
    stdout(project.run(&["merge", second], ""));
    stdout(project.run(&["reject", third], ""));
    stdout(project.run(&["reject", legacy], ""));
    let record: Value =
        serde_json::from_str(&project.read(&format!(".ark/proposals/{first}/proposal.json")))
            .unwrap();
    let now = record["processed_at"].as_u64().unwrap();
    assert!(now.abs_diff(unix_now()) < 60);

    // Processing order differs from ID order, and the legacy record has no time.
    for (id, time) in [
        (first, 1_796_871_845u64),
        (second, 1_796_871_900),
        (third, 1_796_871_800),
    ] {
        set_record(&project, id, |state| state["processed_at"] = json!(time));
    }
    set_record(&project, legacy, |state| {
        state.as_object_mut().unwrap().remove("processed_at");
    });
    let legacy_record = project.read(&format!(".ark/proposals/{legacy}/proposal.json"));
    let agents = project.read("AGENTS.md");
    let pending_list = stdout(project.run(&["list"], ""));

    assert_eq!(
        stdout(project.run(&["history"], "")),
        format!(
            "unknown\trejected\t{legacy}\tLegacy\tAGENTS.md\n\
             2026-12-10T03:03:20Z\trejected\t{third}\tThird\tAGENTS.md\n\
             2026-12-10T03:04:05Z\tmerged\t{first}\tFirst\tAGENTS.md\n\
             2026-12-10T03:05:00Z\tmerged\t{second}\tSecond\t.agents/skills/docs/SKILL.md\n"
        )
    );
    assert_eq!(
        stdout(project.run(
            &["history", "--target", "./.agents/skills/docs/SKILL.md"],
            ""
        )),
        format!("2026-12-10T03:05:00Z\tmerged\t{second}\tSecond\t.agents/skills/docs/SKILL.md\n")
    );
    assert!(stdout(project.run(&["show", legacy], "")).contains("[rejected]"));

    // Read commands leave records, targets, and the pending list unchanged.
    stdout(project.run(&["stats"], ""));
    assert_eq!(
        project.read(&format!(".ark/proposals/{legacy}/proposal.json")),
        legacy_record
    );
    assert_eq!(project.read("AGENTS.md"), agents);
    assert_eq!(stdout(project.run(&["list"], "")), pending_list);
    assert_eq!(pending_list, format!("{pending}\tPending\tAGENTS.md\n"));
}

#[test]
fn stats_count_proposals_per_target() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let ids = ["a", "b", "c", "d", "e"].map(|key| project.task(key));
    let [a, b, c, d, e] = &ids;
    project.proposal(a, "AGENTS.md", "Run cargo test.\n", "A");
    project.proposal(b, "AGENTS.md", "Run cargo test twice.\n", "B");
    project.proposal(c, "AGENTS.md", "Run cargo check.\n", "C");
    project.proposal(d, "AGENTS.md", "Run cargo fmt.\n", "D");
    project.proposal(
        e,
        ".agents/skills/docs/SKILL.md",
        "Read the docs twice.\n",
        "E",
    );
    stdout(project.run(&["merge", a], ""));
    stdout(project.run(&["reject", b], ""));
    stdout(project.run(&["reject", c], ""));
    stdout(project.run(
        &["draft", "--task", &project.task("draft"), "AGENTS.md"],
        "",
    ));

    const HEADER: &str = "target\ttotal\tpending\tmerged\trejected\tmerge rate\treject rate\n";
    assert_eq!(
        stdout(project.run(&["stats"], "")),
        format!(
            "{HEADER}\
             .agents/skills/docs/SKILL.md\t1\t1\t0\t0\t-\t-\n\
             AGENTS.md\t4\t1\t1\t2\t33%\t67%\n"
        )
    );
    assert_eq!(
        stdout(project.run(&["stats", "--target", "AGENTS.md"], "")),
        format!("{HEADER}AGENTS.md\t4\t1\t1\t2\t33%\t67%\n")
    );
}

impl Project {
    /// Runs `ark edit` with `script` as `$EDITOR` and a private `TMPDIR` under the project.
    fn edit(&self, id: &str, script: &str, envs: &[(&str, &str)]) -> Output {
        let editor = self.path("editor.sh");
        fs::write(&editor, format!("set -e\n{script}\n")).unwrap();
        let tmp = self.path("tmp");
        fs::create_dir_all(&tmp).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_ark"));
        command
            .args(["edit", id])
            .current_dir(self.0.path())
            .env_remove("VISUAL")
            .env("EDITOR", format!("sh {}", editor.display()))
            .env("TMPDIR", &tmp)
            .env("ARK", env!("CARGO_BIN_EXE_ark"))
            .stdin(Stdio::null());
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().unwrap()
    }

    fn temporary_files(&self) -> usize {
        fs::read_dir(self.path("tmp")).unwrap().count()
    }
}

#[test]
fn edit_updates_one_pending_proposal_and_merge_applies_the_edit() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let edited = project.task("edit-a");
    let other = project.task("edit-b");
    let during = project.task("edit-during");
    project.proposal(&edited, "AGENTS.md", "Run cargo test.\n", "Root");
    project.proposal(&other, "AGENTS.md", "Run cargo clippy.\n", "Other");

    // The editor receives a file named like the target that holds the proposed contents.
    // While it is open, an agent drafts and submits another proposal without blocking.
    let script = r#"
case "$1" in */AGENTS.md) ;; *) exit 9 ;; esac
test "$(cat "$1")" = "Run cargo test."
draft=$("$ARK" draft --task "$DURING" .agents/skills/docs/SKILL.md)
printf 'Read the docs twice.\n' > "$draft"
"$ARK" submit "$DURING" --title During --reason "Observed during edit." >/dev/null
printf 'Run cargo test --locked.\n' > "$1"
"#;
    let output = stdout(project.edit(&edited[..8], script, &[("DURING", &during)]));
    assert_eq!(
        output,
        format!("Updated {edited}. Review it with `ark show {edited}`.\n")
    );
    assert_eq!(project.temporary_files(), 0);
    assert!(stdout(project.run(&["show", &during], "")).contains("During [pending]"));

    assert_eq!(
        stdout(project.run(&["show", &edited], "")),
        "Root [pending, edited]\nAGENTS.md\n\n\
         Observed a missing test command during the task.\n\
         --- a/AGENTS.md\n+++ b/AGENTS.md\n@@ -1 +1 @@\n-Run checks.\n+Run cargo test --locked.\n"
    );
    let record = read_record(&project.path(&format!(".ark/proposals/{edited}/proposal.json")));
    assert_eq!(record["contents"], "Run cargo test --locked.\n");
    assert_eq!(record["submitted_contents"], "Run cargo test.\n");
    assert!(record["edited_at"].as_u64().unwrap() >= unix_now() - 60);
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");

    assert_eq!(
        stdout(project.run(&["merge", &edited], "")),
        format!("Merged {edited} into AGENTS.md.\n")
    );
    assert_eq!(project.read("AGENTS.md"), "Run cargo test --locked.\n");
    assert!(stdout(project.run(&["show", &other], "")).contains("Other [pending]\n"));
    assert!(
        stderr(project.run(&["merge", &other], ""))
            .contains("changed since the proposal was drafted")
    );
    assert!(stdout(project.run(&["list"], "")).contains(&other));

    // A second edit keeps the contents the agent first submitted.
    let again = project.task("edit-again");
    project.proposal(&again, "AGENTS.md", "Run cargo fmt.\n", "Again");
    for text in ["one", "two"] {
        stdout(project.edit(&again, &format!("printf '{text}\\n' > \"$1\""), &[]));
    }
    let record = read_record(&project.path(&format!(".ark/proposals/{again}/proposal.json")));
    assert_eq!(record["contents"], "two\n");
    assert_eq!(record["submitted_contents"], "Run cargo fmt.\n");
}

#[test]
fn edit_prefers_visual_and_requires_an_editor() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("visual");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Root");
    let visual = project.path("visual.sh");
    fs::write(&visual, "printf 'From visual.\\n' > \"$1\"\n").unwrap();

    let visual = format!("sh {}", visual.display());
    stdout(project.edit(&id, "exit 1", &[("VISUAL", &visual)]));
    assert_eq!(
        read_record(&project.path(&format!(".ark/proposals/{id}/proposal.json")))["contents"],
        "From visual.\n"
    );

    let record = project.read(&format!(".ark/proposals/{id}/proposal.json"));
    let output = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(["edit", &id])
        .current_dir(project.0.path())
        .env_remove("VISUAL")
        .env_remove("EDITOR")
        .output()
        .unwrap();
    assert!(stderr(output).contains("set VISUAL or EDITOR"));
    assert_eq!(
        project.read(&format!(".ark/proposals/{id}/proposal.json")),
        record
    );
}

#[test]
fn edit_leaves_the_proposal_when_the_editor_fails_or_changes_nothing() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("abort");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Root");
    let path = format!(".ark/proposals/{id}/proposal.json");
    let record = project.read(&path);

    let error = stderr(project.edit(&id, "printf 'Half done.\\n' > \"$1\"\nexit 1", &[]));
    assert!(
        error.contains(&format!("proposal {id} is unchanged")),
        "{error}"
    );
    assert!(error.contains("exited with"), "{error}");
    assert_eq!(
        stdout(project.edit(&id, "touch \"$1\"", &[])),
        format!("No changes. Proposal {id} is unchanged.\n")
    );
    assert!(
        stderr(project.edit(&id, "printf 'Run checks.\\n' > \"$1\"", &[]))
            .contains(&format!("Reject proposal {id} instead"))
    );
    assert_eq!(project.read(&path), record);
    // Only the rejected edit that matches the original file is kept for the person.
    assert_eq!(project.temporary_files(), 1);
}

#[test]
fn edit_refuses_proposals_that_are_not_pending() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let marker = project.path("editor-ran");
    let script = format!("touch {}", marker.display());

    let merged = project.task("merged");
    project.proposal(&merged, "AGENTS.md", "Run cargo test.\n", "Merged");
    stdout(project.run(&["merge", &merged], ""));
    let rejected = project.task("rejected");
    project.proposal(&rejected, "AGENTS.md", "Run cargo fmt.\n", "Rejected");
    stdout(project.run(&["reject", &rejected], ""));
    let applying = project.task("applying");
    project.proposal(&applying, "AGENTS.md", "Run cargo clippy.\n", "Applying");
    set_record(&project, &applying, |record| {
        record["status"] = json!("applying")
    });
    let legacy = project.task("legacy");
    project.proposal(&legacy, "AGENTS.md", "Run cargo doc.\n", "Legacy");
    set_record(&project, &legacy, |record| {
        record["path"] = json!("CLAUDE.md")
    });
    let draft = project.task("draft");
    stdout(project.run(&["draft", "--task", &draft, "AGENTS.md"], ""));

    for (id, message) in [
        (&merged, "is not pending"),
        (&rejected, "is not pending"),
        (&applying, "is being applied and cannot be edited"),
        (&legacy, "cannot be applied, so it cannot be edited"),
        (&draft, "is not pending"),
    ] {
        let path = format!(".ark/proposals/{id}/proposal.json");
        let record = project.read(&path);
        let error = stderr(project.edit(id, &script, &[]));
        assert!(error.contains(message), "{error}");
        assert_eq!(project.read(&path), record);
    }
    assert!(!marker.exists());
    assert_eq!(project.read("AGENTS.md"), "Run cargo test.\n");
}

#[test]
fn edit_keeps_the_text_when_the_proposal_changes_during_editing() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("race");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Root");

    let script = format!("\"$ARK\" reject {id} >/dev/null\nprintf 'Mine.\\n' > \"$1\"");
    let error = stderr(project.edit(&id, &script, &[]));
    assert!(
        error.contains("changed while it was being edited"),
        "{error}"
    );
    let kept = error
        .split_once("your edit is kept in ")
        .unwrap()
        .1
        .split(": ")
        .next()
        .unwrap();
    assert_eq!(fs::read_to_string(kept).unwrap(), "Mine.\n");
    let record = read_record(&project.path(&format!(".ark/proposals/{id}/proposal.json")));
    assert_eq!(record["status"], "rejected");
    assert_eq!(record["contents"], "Run cargo test.\n");
    assert!(record.get("edited_at").is_none());
}

#[test]
fn edit_cleans_up_a_removed_file_and_keeps_text_that_is_not_utf8() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("unreadable");
    project.proposal(&id, "AGENTS.md", "Run cargo test.\n", "Root");
    let path = format!(".ark/proposals/{id}/proposal.json");
    let record = project.read(&path);

    let error = stderr(project.edit(&id, "rm \"$1\"", &[]));
    assert!(
        error.contains(&format!("proposal {id} is unchanged")),
        "{error}"
    );
    assert_eq!(project.temporary_files(), 0);

    let error = stderr(project.edit(&id, "printf '\\377\\n' > \"$1\"", &[]));
    assert!(
        error.contains("is not UTF-8 text. Your edit is kept there."),
        "{error}"
    );
    let kept = error
        .split_once("unchanged: ")
        .unwrap()
        .1
        .split(" is not UTF-8")
        .next()
        .unwrap();
    assert_eq!(fs::read(kept).unwrap(), b"\xff\n");
    assert_eq!(project.read(&path), record);
}

#[test]
fn rebase_resolves_a_disjoint_edit_with_ambiguous_repeated_lines() {
    let project = Project::new();
    project.write("AGENTS.md", "Build.\nBuild.\n\nTest.\n");
    let first = project.task("first");
    let second = project.task("second");
    let first_contents = "Build.\n\nTest.\n";
    let submitted = "Build.\nBuild.\n\nTest with cargo.\n";
    let merged = "Build.\n\nTest with cargo.\n";
    project.proposal(&first, "AGENTS.md", first_contents, "Remove duplicate");
    project.proposal(&second, "AGENTS.md", submitted, "Test with cargo");

    stdout(project.run(&["merge", &first], ""));
    assert!(stderr(project.run(&["merge", &second], "")).contains("changed since"));
    assert_eq!(project.read("AGENTS.md"), first_contents);

    assert_eq!(
        stdout(project.run(&["rebase", &second[..8]], "")),
        format!("Rebased {second}. Review it with `ark show {second}`.\n")
    );
    assert_eq!(project.read("AGENTS.md"), first_contents);
    let record = project.path(&format!(".ark/proposals/{second}/proposal.json"));
    let pending = read_record(&record);
    assert_eq!(pending["base"], first_contents);
    assert_eq!(pending["contents"], merged);
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["submitted_contents"], submitted);
    assert!(pending.get("edited_at").is_none());
    assert!(pending.get("processed_at").is_none());
    let show = stdout(project.run(&["show", &second], ""));
    assert!(show.contains("[pending]") && show.contains("+Test with cargo."));

    let before = fs::read(&record).unwrap();
    assert!(stdout(project.run(&["rebase", &second], "")).starts_with("No changes."));
    assert_eq!(fs::read(&record).unwrap(), before);

    stdout(project.run(&["merge", &second], ""));
    assert_eq!(project.read("AGENTS.md"), merged);
    assert_eq!(read_record(&record)["status"], "merged");
}

#[test]
fn rebase_matches_git_on_repeated_lines() {
    let cases = [
        (
            "keep insertions in order",
            "HEAD\nc\nb\nANCHOR\n",
            "HEAD\nb\nb\nz\nANCHOR\n",
            "HEAD\nc\nb\nANCHOR\nEND\n",
            "HEAD\nb\nb\nz\nANCHOR\nEND\n",
        ),
        (
            "keep change ranges in order",
            "HEAD\nc\nc\na\nb\nANCHOR\n",
            "HEAD\na\na\ny\nb\nANCHOR\n",
            "HEAD\nc\nc\na\nb\nANCHOR\nEND\n",
            "HEAD\na\na\ny\nb\nANCHOR\nEND\n",
        ),
        (
            "apply a shared insertion once",
            "a\na\nd\n",
            "z\na\na\nd\n",
            "z\na\ny\nd\n",
            "z\na\ny\nd\n",
        ),
        (
            "delete only one repeated line",
            "c\nd\nd\nb\nc\n",
            "z\nc\nd\nb\nc\n",
            "c\nd\nb\nb\ny\nc",
            "z\nc\nd\nb\nb\ny\nc",
        ),
        (
            "keep the existing repeated list item",
            "- a\n- b\n",
            "# H\n- a\n- b\n- b\n",
            "- a\n- b\n- b\n",
            "# H\n- a\n- b\n- b\n",
        ),
        (
            "keep the existing repeated line",
            "d\nb\n",
            "x\nd\nb\nb\n",
            "d\nb\nb\n",
            "x\nd\nb\nb\n",
        ),
        (
            "keep the existing single deletion",
            "a\nb\nb\nb\nd\n",
            "x\na\nb\nb\nd\n",
            "a\nb\nb\nd\n",
            "x\na\nb\nb\nd\n",
        ),
    ];
    for (title, base, current, proposed, expected) in cases {
        let project = Project::new();
        project.write("AGENTS.md", base);
        let id = project.task("repeated-lines");
        project.proposal(&id, "AGENTS.md", proposed, title);
        project.write("AGENTS.md", current);
        let record = project.path(&format!(".ark/proposals/{id}/proposal.json"));
        let before = fs::read(&record).unwrap();

        let output = project.run(&["rebase", &id], "");
        assert_eq!(project.read("AGENTS.md"), current, "{title}");
        if expected == current {
            assert_eq!(output.status.code(), Some(1), "{title}: {output:?}");
            let error = stderr(output);
            assert!(
                error.contains(&format!("ark reject {id}")),
                "{title}: {error}"
            );
            assert_eq!(fs::read(&record).unwrap(), before, "{title}");
        } else {
            stdout(output);
            let rebased = read_record(&record);
            assert_eq!(rebased["status"], "pending", "{title}");
            assert_eq!(rebased["base"], current, "{title}");
            assert_eq!(rebased["contents"], expected, "{title}");
            stdout(project.run(&["merge", &id], ""));
            assert_eq!(project.read("AGENTS.md"), expected, "{title}");
        }
    }
}

#[test]
fn rebase_conflict_leaves_target_and_proposal_byte_identical() {
    let project = Project::new();
    run_git(project.0.path(), &["init", "-q"]);
    run_git(
        project.0.path(),
        &["config", "merge.conflictStyle", "invalid"],
    );
    let tmp = project.path("tmp");
    fs::create_dir(&tmp).unwrap();
    project.write("gitconfig", "[merge]\n\tconflictStyle = invalid\n");
    project.write("AGENTS.md", "Base.\n");
    let id = project.task("conflict");
    project.proposal(&id, "AGENTS.md", "Agent.\n", "Agent version");
    project.write("AGENTS.md", "Person.\n");
    let paths = [
        project.path("AGENTS.md"),
        project.path(&format!(".ark/proposals/{id}/proposal.json")),
        project.path(&format!(".ark/proposals/{id}/edit.md")),
    ];
    let before = paths.each_ref().map(|path| fs::read(path).unwrap());

    let output = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(["rebase", &id])
        .current_dir(project.0.path())
        .env("TMPDIR", &tmp)
        .env("GIT_CONFIG_GLOBAL", project.path("gitconfig"))
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "merge.conflictStyle")
        .env("GIT_CONFIG_VALUE_0", "invalid")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let error = stderr(output);
    assert!(error.contains(
        "<<<<<<< current target\nPerson.\n||||||| base\nBase.\n=======\nAgent.\n>>>>>>> proposal\n"
    ));
    assert_eq!(paths.map(|path| fs::read(path).unwrap()), before);
    assert!(fs::read_dir(&tmp).unwrap().next().is_none());
    assert!(stdout(project.run(&["show", &id], "")).contains("[pending]"));
}

#[test]
fn rebase_requires_git_and_leaves_the_target_and_proposal_unchanged_when_missing() {
    let project = Project::new();
    project.write("AGENTS.md", "Build.\n\nTest.\n");
    let id = project.task("missing-git");
    project.proposal(
        &id,
        "AGENTS.md",
        "Build.\n\nTest locally.\n",
        "Test locally",
    );
    let current = "Build locally.\n\nTest.\n";
    project.write("AGENTS.md", current);
    let record = project.path(&format!(".ark/proposals/{id}/proposal.json"));
    let before = fs::read(&record).unwrap();
    let tmp = project.path("tmp");
    fs::create_dir(&tmp).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ark"))
            .args(args)
            .current_dir(project.0.path())
            .env("PATH", &tmp)
            .env("TMPDIR", &tmp)
            .output()
            .unwrap()
    };
    let error = stderr(run(&["rebase", &id]));
    assert!(error.contains("ark rebase needs git"), "{error}");
    assert_eq!(fs::read(&record).unwrap(), before);
    assert_eq!(project.read("AGENTS.md"), current);
    assert!(fs::read_dir(&tmp).unwrap().next().is_none());
    assert!(stdout(run(&["show", &id])).contains("[pending]"));
}

#[test]
fn rebase_reports_git_errors_separately_from_conflicts() {
    let project = Project::new();
    project.write("AGENTS.md", "Base.\n");
    let id = project.task("git-error");
    project.proposal(&id, "AGENTS.md", "Agent.\n", "Agent version");
    let current = "Binary\0content\n";
    project.write("AGENTS.md", current);
    let record = project.path(&format!(".ark/proposals/{id}/proposal.json"));
    let before = fs::read(&record).unwrap();

    let error = stderr(project.run(&["rebase", &id], ""));
    assert!(error.contains("git merge-file failed"), "{error}");
    assert!(error.contains("Cannot merge binary files"), "{error}");
    assert_eq!(fs::read(&record).unwrap(), before);
    assert_eq!(project.read("AGENTS.md"), current);
}

#[test]
fn rebase_refuses_a_proposal_already_in_the_target() {
    let project = Project::new();
    project.write("AGENTS.md", "Build.\n\nTest.\n");
    let id = project.task("already-in-target");
    project.proposal(
        &id,
        "AGENTS.md",
        "Build.\n\nTest locally.\n",
        "Test locally",
    );
    let current = "Build locally.\n\nTest locally.\n";
    project.write("AGENTS.md", current);
    let path = project.path(&format!(".ark/proposals/{id}/proposal.json"));
    let before = fs::read(&path).unwrap();

    let error = stderr(project.run(&["rebase", &id], ""));
    assert!(error.contains(&format!("ark reject {id}")), "{error}");
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(project.read("AGENTS.md"), current);
    assert!(stdout(project.run(&["show", &id], "")).contains("[pending]"));
}

#[test]
fn rebase_preserves_an_edit_and_leaves_the_other_proposal_pending() {
    let project = Project::new();
    project.write("AGENTS.md", "Build.\n\nTest.\n");
    let selected = project.task("selected");
    let other = project.task("other");
    project.proposal(&selected, "AGENTS.md", "Build.\n\nTest once.\n", "Test");
    project.proposal(&other, "AGENTS.md", "Build.\n\nTest twice.\n", "Repeat");
    stdout(project.edit(
        &selected,
        "printf 'Build.\n\nTest locally.\n' > \"$1\"",
        &[],
    ));
    let selected_record = project.path(&format!(".ark/proposals/{selected}/proposal.json"));
    let other_record = project.path(&format!(".ark/proposals/{other}/proposal.json"));
    let edited = read_record(&selected_record);
    let other_before = fs::read(&other_record).unwrap();
    let current = "Build locally.\n\nTest.\n";
    project.write("AGENTS.md", current);

    stdout(project.run(&["rebase", &selected], ""));
    let rebased = read_record(&selected_record);
    assert_eq!(rebased["base"], current);
    assert_eq!(rebased["status"], "pending");
    assert_eq!(rebased["edited_at"], edited["edited_at"]);
    assert_eq!(rebased["submitted_contents"], edited["submitted_contents"]);
    assert_eq!(project.read("AGENTS.md"), current);

    stdout(project.run(&["merge", &selected], ""));
    assert_eq!(
        project.read("AGENTS.md"),
        "Build locally.\n\nTest locally.\n"
    );
    assert_eq!(fs::read(&other_record).unwrap(), other_before);
    let list = stdout(project.run(&["list"], ""));
    assert!(list.contains(&other) && !list.contains(&selected));
}

#[test]
fn rebase_refuses_ineligible_proposals_and_missing_targets() {
    let project = Project::new();
    project.write("AGENTS.md", "Base.\n");
    let draft = project.task("draft");
    stdout(project.run(&["draft", "--task", &draft, "AGENTS.md"], ""));
    let submitted = project.task("submitted");
    project.proposal(&submitted, "AGENTS.md", "Agent.\n", "Agent version");
    let legacy = project.task("legacy");
    project.proposal(&legacy, "AGENTS.md", "Agent.\n", "Legacy");
    set_record(&project, &legacy, |record| {
        record["path"] = json!("CLAUDE.md")
    });
    project.write("CLAUDE.md", "Legacy target.\n");
    let applying_error = "is being applied and cannot be rebased";
    for (status, error) in [
        ("applying", applying_error),
        ("merged", "is not pending"),
        ("rejected", "is not pending"),
    ] {
        set_record(&project, &submitted, |record| {
            record["status"] = json!(status)
        });
        let path = project.path(&format!(".ark/proposals/{submitted}/proposal.json"));
        let before = fs::read(&path).unwrap();
        assert!(stderr(project.run(&["rebase", &submitted], "")).contains(error));
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    for (id, error) in [
        (&draft, "is not pending"),
        (&legacy, "is not a supported instruction file path"),
    ] {
        let path = project.path(&format!(".ark/proposals/{id}/proposal.json"));
        let before = fs::read(&path).unwrap();
        assert!(stderr(project.run(&["rebase", id], "")).contains(error));
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    assert_eq!(project.read("AGENTS.md"), "Base.\n");
    assert_eq!(project.read("CLAUDE.md"), "Legacy target.\n");

    set_record(&project, &submitted, |record| {
        record["status"] = json!("pending")
    });
    fs::remove_file(project.path("AGENTS.md")).unwrap();
    let path = project.path(&format!(".ark/proposals/{submitted}/proposal.json"));
    let before = fs::read(&path).unwrap();
    assert!(stderr(project.run(&["rebase", &submitted], "")).contains("does not exist"));
    assert!(!project.path("AGENTS.md").exists());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn list_filters_pending_proposals_by_target_or_skill_name() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let a = project.task("filter-a");
    let b = project.task("filter-b");
    project.proposal(&a, "AGENTS.md", "Run cargo test.\n", "A");
    project.proposal(
        &b,
        ".agents/skills/docs/SKILL.md",
        "Read the docs twice.\n",
        "B",
    );
    let skill = format!("{b}\tB\t.agents/skills/docs/SKILL.md\n");

    for target in [
        "docs",
        "./.agents/skills/docs/SKILL.md",
        ".agents/skills/docs/SKILL.md/",
    ] {
        assert_eq!(
            stdout(project.run(&["list", "--target", target], "")),
            skill
        );
    }
    assert_eq!(
        stdout(project.run(&["list", "--target", "AGENTS.md"], "")),
        format!("{a}\tA\tAGENTS.md\n")
    );
    assert_eq!(
        stdout(project.run(&["list", "--target", "review"], "")),
        "No pending proposals for review.\n"
    );
    // A file name that is itself a target does not also select a skill with that name.
    project.write(".agents/skills/AGENTS.md/SKILL.md", "Odd skill.\n");
    let odd = project.task("filter-odd");
    project.proposal(
        &odd,
        ".agents/skills/AGENTS.md/SKILL.md",
        "Odd skill twice.\n",
        "Odd",
    );
    assert_eq!(
        stdout(project.run(&["list", "--target", "AGENTS.md"], "")),
        format!("{a}\tA\tAGENTS.md\n")
    );
    for args in [
        &["list", "--target", "docs/.."][..],
        &["history", "--target", "/AGENTS.md"],
    ] {
        let error = stderr(project.run(args, ""));
        assert!(
            error.contains("is not a path inside the project"),
            "{error}"
        );
    }
    assert_eq!(
        stdout(project.run(&["stats", "--target", "docs"], "")),
        "target\ttotal\tpending\tmerged\trejected\tmerge rate\treject rate\n\
         .agents/skills/docs/SKILL.md\t1\t1\t0\t0\t-\t-\n"
    );
}

#[test]
fn merge_and_reject_take_several_ids_and_report_each() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    project.write(".agents/skills/review/SKILL.md", "Review.\n");
    let ids = ["many-a", "many-b", "many-c", "many-d"].map(|key| project.task(key));
    let [a, b, c, d] = &ids;
    project.proposal(a, "AGENTS.md", "Run cargo test.\n", "A");
    project.proposal(
        b,
        ".agents/skills/docs/SKILL.md",
        "Read the docs twice.\n",
        "B",
    );
    project.proposal(c, ".agents/skills/review/SKILL.md", "Review twice.\n", "C");
    project.proposal(d, "AGENTS.md", "Run cargo check.\n", "D");

    // Prefixes resolve, a repeated ID runs once, and no confirmation is needed.
    let output = project.run(&["merge", &a[..8], b, a], "");
    assert_eq!(
        stdout(output),
        format!("Merged {a} into AGENTS.md.\nMerged {b} into .agents/skills/docs/SKILL.md.\n")
    );
    assert_eq!(project.read("AGENTS.md"), "Run cargo test.\n");

    // Failures are reported and do not stop the remaining proposals.
    let output = project.run(&["reject", a, "zzzz", c, "zzzz", d], "");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("Rejected {c}.\nRejected {d}.\n")
    );
    let errors = stderr(output);
    assert_eq!(
        errors,
        format!(
            "ark: proposal {a} is not pending\n\
             ark: proposal zzzz does not exist\n\
             ark: 2 of 4 proposals were not rejected: {a}, zzzz\n"
        )
    );
    assert!(stdout(project.run(&["show", a], "")).contains("[merged]"));
    assert_eq!(
        stdout(project.run(&["list"], "")),
        "No pending proposals.\n"
    );
    assert_eq!(project.read(".agents/skills/review/SKILL.md"), "Review.\n");
}

#[test]
fn merging_a_target_selection_continues_after_a_conflict_in_the_same_file() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\nBuild.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let ids = ["same-a", "same-b", "same-c", "docs"].map(|key| project.task(key));
    let mut same = [&ids[0], &ids[1], &ids[2]];
    same.sort();
    let [first, second, third] = same;
    project.proposal(first, "AGENTS.md", "Run cargo test.\nBuild.\n", "First");
    project.proposal(second, "AGENTS.md", "Run cargo check.\nBuild.\n", "Second");
    project.proposal(third, "AGENTS.md", "Run checks.\nBuild locally.\n", "Third");
    project.proposal(
        &ids[3],
        ".agents/skills/docs/SKILL.md",
        "Read twice.\n",
        "Docs",
    );

    let output = project.run(&["merge", "--target", "./AGENTS.md", "--yes"], "");
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!(
            "Selected 3 proposals:\n\
             {first}\tFirst\tAGENTS.md\n\
             {second}\tSecond\tAGENTS.md\n\
             {third}\tThird\tAGENTS.md\n\
             3 proposals target AGENTS.md. Merging in order. Overlapping or ambiguous changes stay pending.\n\
             Merged {first} into AGENTS.md.\nMerged {third} into AGENTS.md.\n"
        )
    );
    let root = project.path("").canonicalize().unwrap();
    assert_eq!(
        stderr(output),
        format!(
            "ark: {}/AGENTS.md changed since the proposal was drafted. Proposal {second} is still pending. \
             Run `ark rebase {second}` to update it, then merge it again.\n\
             ark: 1 of 3 proposals was not merged: {second}\n",
            root.display()
        )
    );
    assert_eq!(
        project.read("AGENTS.md"),
        "Run cargo test.\nBuild locally.\n"
    );
    assert!(stdout(project.run(&["show", first], "")).contains("[merged]"));
    let list = stdout(project.run(&["list"], ""));
    assert!(
        list.contains(second.as_str())
            && list.contains(&ids[3])
            && !list.contains(third)
            && !list.contains(first.as_str())
    );
    let record = project.read(&format!(".ark/proposals/{second}/proposal.json"));
    assert!(record.contains("\"status\":\"pending\""));
}

#[test]
fn selections_need_confirmation_and_all_selects_every_pending_proposal() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(".agents/skills/docs/SKILL.md", "Read the docs.\n");
    let a = project.task("all-a");
    let b = project.task("all-b");
    project.proposal(&a, "AGENTS.md", "Run cargo test.\n", "A");
    project.proposal(&b, ".agents/skills/docs/SKILL.md", "Read twice.\n", "B");
    let records = || [&a, &b].map(|id| project.read(&format!(".ark/proposals/{id}/proposal.json")));
    let before = records();

    // Without a terminal, a selection is listed and nothing changes unless --yes is given.
    for args in [&["merge", "--all"][..], &["reject", "--target", "docs"]] {
        let output = project.run(args, "y\n");
        assert!(stderr(output).contains("Pass --yes"));
    }
    assert_eq!(records(), before);
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");

    assert_eq!(
        stdout(project.run(&["reject", "--target", "nothing", "--yes"], "")),
        "No pending proposals for nothing.\n"
    );
    let mut expected = [
        (&a, "A", "AGENTS.md"),
        (&b, "B", ".agents/skills/docs/SKILL.md"),
    ];
    expected.sort();
    let listed = expected
        .iter()
        .map(|(id, title, path)| format!("{id}\t{title}\t{path}\n"))
        .collect::<String>();
    let rejected = expected
        .iter()
        .map(|(id, ..)| format!("Rejected {id}.\n"))
        .collect::<String>();
    assert_eq!(
        stdout(project.run(&["reject", "--all", "-y"], "")),
        format!("Selected 2 proposals:\n{listed}{rejected}")
    );
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert_eq!(
        stdout(project.run(&["list"], "")),
        "No pending proposals.\n"
    );
    assert_eq!(
        stdout(project.run(&["merge", "--all"], "")),
        "No pending proposals.\n"
    );

    let usage = stderr(project.run(&["merge"], ""));
    assert!(usage.contains("<ID>"));
    let usage = stderr(project.run(&["merge", &a, "--all"], ""));
    assert!(usage.contains("cannot be used with"));
}

const NEW_SKILL: &str = ".agents/skills/release-check/SKILL.md";
const NEW_SKILL_TEXT: &str = "---\nname: release-check\ndescription: Use before tagging a release.\n---\n\nRun cargo test.\n";

impl Project {
    /// Drafts `path` and returns the copy to edit.
    fn draft(&self, id: &str, path: &str) -> PathBuf {
        PathBuf::from(stdout(self.run(&["draft", "--task", id, path], "")).trim_end())
    }
}

#[test]
fn new_skill_proposals_create_the_skill_directory_and_file() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let id = project.task("new-skill");
    for (path, error) in [
        (
            ".agents/skills/Release/SKILL.md",
            "not a valid new skill name",
        ),
        (
            ".agents/skills/release_check/SKILL.md",
            "not a valid new skill name",
        ),
        (
            ".agents/skills/-release/SKILL.md",
            "not a valid new skill name",
        ),
        (
            ".agents/skills/release-/SKILL.md",
            "not a valid new skill name",
        ),
        (
            ".agents/skills/release--check/SKILL.md",
            "not a valid new skill name",
        ),
        (
            &format!(".agents/skills/{}/SKILL.md", "a".repeat(65)),
            "not a valid new skill name",
        ),
        (
            ".agents/skills/../SKILL.md",
            "not a supported instruction file path",
        ),
        (
            "/tmp/.agents/skills/release/SKILL.md",
            "not a supported instruction file path",
        ),
        (
            ".agents/skills/release/notes.md",
            "not a supported instruction file path",
        ),
        (
            ".claude/skills/release/SKILL.md",
            "not a supported instruction file path",
        ),
        ("docs/SKILL.md", "not a supported instruction file path"),
    ] {
        assert!(
            stderr(project.run(&["draft", "--task", &id, path], "")).contains(error),
            "{path}"
        );
    }
    assert!(!project.path(".agents").exists());
    assert!(!project.path(&format!(".ark/proposals/{id}")).exists());

    // The copy starts from frontmatter that names the skill. Submitting it needs a description.
    let copy = project.draft(&id, NEW_SKILL);
    assert_eq!(
        fs::read_to_string(&copy).unwrap(),
        "---\nname: release-check\ndescription: \n---\n\n"
    );
    assert!(
        stderr(project.run(&["submit", &id, "--title", "T", "--reason", "R"], ""))
            .contains("needs a description")
    );
    fs::write(&copy, "---\nname: release\ndescription: Release.\n---\n").unwrap();
    assert!(
        stderr(project.run(&["submit", &id, "--title", "T", "--reason", "R"], ""))
            .contains("needs `name: release-check`")
    );
    fs::write(&copy, "Run cargo test.\n").unwrap();
    assert!(
        stderr(project.run(&["submit", &id, "--title", "T", "--reason", "R"], ""))
            .contains("must start with --- frontmatter")
    );
    fs::write(&copy, "").unwrap();
    assert_eq!(project.submit(&id, "Empty"), "No changes to submit.\n");
    fs::write(&copy, NEW_SKILL_TEXT).unwrap();
    assert!(
        project
            .submit(&id, "Release check")
            .contains("pending review")
    );
    assert!(!project.path(".agents").exists());

    let record = read_record(&project.path(&format!(".ark/proposals/{id}/proposal.json")));
    assert_eq!(record["new_file"], true);
    assert_eq!(record["base"], "");
    assert_eq!(
        stdout(project.run(&["list"], "")),
        format!("{id}\tRelease check\t{NEW_SKILL}\tnew file\n")
    );
    assert_eq!(
        stdout(project.run(&["list", "--target", "release-check"], "")),
        stdout(project.run(&["list"], ""))
    );
    let show = stdout(project.run(&["show", &id], ""));
    assert!(show.starts_with(&format!("Release check [pending, new file]\n{NEW_SKILL}\n")));
    assert!(show.contains(&format!(
        "--- /dev/null\n+++ b/{NEW_SKILL}\n@@ -0,0 +1,6 @@\n+---\n+name: release-check\n"
    )));

    assert_eq!(
        stdout(project.run(&["merge", &id], "")),
        format!("Merged {id} into {NEW_SKILL}.\n")
    );
    assert_eq!(project.read(NEW_SKILL), NEW_SKILL_TEXT);
    let mode = fs::metadata(project.path(NEW_SKILL))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o644);
    assert_eq!(
        fs::read_dir(project.path(".agents/skills/release-check"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert!(stdout(project.run(&["show", &id], "")).contains("[merged, new file]"));
    assert!(stdout(project.run(&["history"], "")).contains(&format!("merged\t{id}")));
    assert!(stdout(project.run(&["stats"], "")).contains(&format!("{NEW_SKILL}\t1\t0\t1\t0")));

    // The created skill is an existing file now, so the next proposal edits it.
    let next = project.task("edit-new-skill");
    let copy = project.draft(&next, NEW_SKILL);
    assert_eq!(fs::read_to_string(copy).unwrap(), NEW_SKILL_TEXT);
    let record = read_record(&project.path(&format!(".ark/proposals/{next}/proposal.json")));
    assert!(record.get("new_file").is_none());
}

#[test]
fn a_new_skill_created_before_merge_is_never_overwritten() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let first = project.task("first");
    let second = project.task("second");
    let other = project.task("other");
    project.proposal(&first, NEW_SKILL, NEW_SKILL_TEXT, "First");
    project.proposal(
        &second,
        NEW_SKILL,
        &NEW_SKILL_TEXT.replace("Run cargo test.", "Run cargo test --release."),
        "Second",
    );
    project.proposal(
        &other,
        ".agents/skills/docs/SKILL.md",
        "---\nname: docs\ndescription: Use when writing docs.\n---\n",
        "Docs",
    );

    // Rebase has nothing to update while the skill does not exist.
    assert!(stdout(project.run(&["rebase", &first], "")).contains("No changes."));
    // An edit keeps the frontmatter rules and saves like any other edit.
    assert!(
        stderr(project.edit(&first, "printf 'no frontmatter\\n' > \"$1\"", &[]))
            .contains("frontmatter")
    );
    assert!(stderr(project.edit(&first, ": > \"$1\"", &[])).contains("the edit is empty"));
    let edited = NEW_SKILL_TEXT.replace("Run cargo test.", "Run cargo test --locked.");
    stdout(project.edit(&first, &format!("printf '%s' '{edited}' > \"$1\""), &[]));
    assert!(stdout(project.run(&["show", &first], "")).contains("[pending, new file, edited]"));

    stdout(project.run(&["merge", &first], ""));
    assert_eq!(project.read(NEW_SKILL), edited);

    // The second proposal for the same skill stops, and the merged file stays as it is.
    let record = project.path(&format!(".ark/proposals/{second}/proposal.json"));
    let before = fs::read(&record).unwrap();
    for command in ["merge", "rebase"] {
        let error = stderr(project.run(&[command, &second], ""));
        assert!(error.contains("was created after proposal"), "{error}");
        assert!(error.contains(&format!("ark reject {second}")), "{error}");
        assert_eq!(fs::read(&record).unwrap(), before);
    }
    let error = stderr(project.run(&["merge", "--all", "--yes"], ""));
    assert!(error.contains("1 of 2 proposals was not merged"), "{error}");
    assert_eq!(project.read(NEW_SKILL), edited);
    assert_eq!(
        project.read(".agents/skills/docs/SKILL.md").lines().nth(1),
        Some("name: docs")
    );
    assert_eq!(fs::read(&record).unwrap(), before);
    assert!(stdout(project.run(&["list"], "")).contains(&second));
    stdout(project.run(&["reject", &second], ""));
    assert_eq!(project.read(NEW_SKILL), edited);

    // A person creating the skill by hand, even as an empty directory with the file, wins.
    let manual = project.task("manual");
    project.proposal(
        &manual,
        ".agents/skills/manual/SKILL.md",
        "---\nname: manual\ndescription: Agent version.\n---\n",
        "Manual",
    );
    project.write(".agents/skills/manual/SKILL.md", "Written by hand.\n");
    assert!(stderr(project.run(&["merge", &manual], "")).contains("was created after proposal"));
    assert_eq!(
        project.read(".agents/skills/manual/SKILL.md"),
        "Written by hand.\n"
    );
    assert_eq!(
        fs::read_dir(project.path(".agents/skills/manual"))
            .unwrap()
            .count(),
        1
    );
    assert!(stdout(project.run(&["list"], "")).contains(&manual));
}

#[test]
fn new_skills_are_not_created_through_symlinks() {
    let project = Project::new();
    let outside = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    fs::create_dir_all(project.path(".agents")).unwrap();
    symlink(outside.0.path(), project.path(".agents/skills")).unwrap();
    let id = project.task("symlink");
    assert!(
        stderr(project.run(&["draft", "--task", &id, NEW_SKILL], ""))
            .contains("without following symlinks")
    );

    fs::remove_file(project.path(".agents/skills")).unwrap();
    project.proposal(&id, NEW_SKILL, NEW_SKILL_TEXT, "Release check");
    symlink(outside.0.path(), project.path(".agents/skills")).unwrap();
    assert!(stderr(project.run(&["merge", &id], "")).contains("without following symlinks"));
    assert_eq!(fs::read_dir(outside.0.path()).unwrap().count(), 0);
    assert!(stdout(project.run(&["list"], "")).contains(&id));

    // Directories that did not exist are created inside the project only.
    fs::remove_file(project.path(".agents/skills")).unwrap();
    fs::remove_dir(project.path(".agents")).unwrap();
    stdout(project.run(&["merge", &id], ""));
    assert_eq!(project.read(NEW_SKILL), NEW_SKILL_TEXT);
}

#[test]
fn an_interrupted_new_skill_merge_completes_or_creates_the_file() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    let written = project.task("written");
    let missing = project.task("missing");
    let recovered = project.task("recovered");
    for (id, name) in [
        (&written, "written"),
        (&missing, "missing"),
        (&recovered, "recovered"),
    ] {
        project.proposal(
            id,
            &format!(".agents/skills/{name}/SKILL.md"),
            &format!("---\nname: {name}\ndescription: Use it.\n---\n"),
            name,
        );
        set_record(&project, id, |record| record["status"] = json!("applying"));
    }

    // The file was created before the crash, so merge only records the result.
    let text = "---\nname: written\ndescription: Use it.\n---\n";
    project.write(".agents/skills/written/SKILL.md", text);
    stdout(project.run(&["merge", &written], ""));
    assert!(stdout(project.run(&["show", &written], "")).contains("[merged, new file]"));

    // The crash came before the file was created, so merge creates it now.
    stdout(project.run(&["merge", &missing], ""));
    assert_eq!(
        project.read(".agents/skills/missing/SKILL.md"),
        "---\nname: missing\ndescription: Use it.\n---\n"
    );

    // A staged file left by the crash stops both commands until a person moves it.
    let staged = format!(".agents/skills/recovered/.ark-{recovered}.tmp");
    project.write(&staged, "staged");
    for command in ["merge", "reject"] {
        assert!(stderr(project.run(&[command, &recovered], "")).contains(&staged));
    }
    assert!(!project.path(".agents/skills/recovered/SKILL.md").exists());
    fs::remove_file(project.path(&staged)).unwrap();
    stdout(project.run(&["reject", &recovered], ""));
    assert!(!project.path(".agents/skills/recovered/SKILL.md").exists());
}

#[test]
fn submitted_new_skill_with_bom_and_crlf_renders_in_ui_and_protects_pending_state() {
    let project = Project::new();
    project.write("AGENTS.md", "Run checks.\n");
    project.write(
        ".claude/skills/review/SKILL.md",
        "---\nname: 'old-review'\ndescription: 'Legacy skill for teammate''s code.'\n---\nLegacy body.\n",
    );
    project.write(
        ".agents/skills/duplicate/SKILL.md",
        "---\nname: duplicate\nname: other\ndescription: Duplicate name.\n---\nStill readable.\n",
    );

    // Keep an unrelated pending proposal alongside the new-skill workflow.
    let existing = project.task("existing-agents");
    project.proposal(&existing, "AGENTS.md", "Run cargo test.\n", "Update AGENTS");
    let existing_record = project.path(&format!(".ark/proposals/{existing}/proposal.json"));
    let existing_before = fs::read(&existing_record).unwrap();

    let id = project.task("bom-skill");
    let skill_path = ".agents/skills/bom-check/SKILL.md";
    let copy = project.draft(&id, skill_path);

    // Invalid frontmatter cases that old check_new_skill accepted are now rejected before submit.
    for (invalid, expected) in [
        (
            "---\nname: wrong\nname: bom-check\ndescription: Use it.\n---\n",
            "cannot repeat `name`",
        ),
        (
            "---\nname: bom-check\ndescription: First.\ndescription: Second.\n---\n",
            "cannot repeat `description`",
        ),
        (
            "---\nname: bom-check\nbroken line\ndescription: Use it.\n---\n",
            "invalid line 3",
        ),
        (
            "---\nname: bom-check\ndescription: \"unclosed\n---\n",
            "needs a description",
        ),
        (
            "---\nname: \" bom-check \"\ndescription: Use it.\n---\n",
            "needs `name: bom-check`",
        ),
    ] {
        fs::write(&copy, invalid).unwrap();
        let error = stderr(project.run(&["submit", &id, "--title", "BOM", "--reason", "R"], ""));
        assert!(
            error.contains(expected),
            "expected `{expected}` in `{error}` for:\n{invalid}"
        );
    }
    assert!(!project.path(skill_path).exists());
    assert_eq!(fs::read(&existing_record).unwrap(), existing_before);

    // Submit a valid BOM + CRLF skill with quotes and nested metadata.
    let crlf_body = "# BOM Check\r\n\r\nVerify CRLF body stays intact.\r\n";
    let valid_skill = format!(
        "\u{feff}---\r\nmetadata:\r\n  name: ignored\r\nname: \"bom-check\"\r\ndescription: 'Check a teammate''s BOM: CRLF.'\r\n---\r\n{crlf_body}"
    );
    fs::write(&copy, &valid_skill).unwrap();
    assert!(
        project
            .submit(&id, "Create BOM check skill")
            .contains("pending review")
    );
    let skill_record = project.path(&format!(".ark/proposals/{id}/proposal.json"));
    let skill_before = fs::read(&skill_record).unwrap();

    // A rejected edit on the pending new-skill proposal leaves both pending proposals intact.
    let edit_error = stderr(project.edit(
        &id,
        "printf '%s' '---\nname: bom-check\ndescription: A.\ndescription: B.\n---\n' > \"$1\"",
        &[],
    ));
    assert!(
        edit_error.contains("cannot repeat `description`"),
        "{edit_error}"
    );
    assert_eq!(fs::read(&skill_record).unwrap(), skill_before);
    assert_eq!(fs::read(&existing_record).unwrap(), existing_before);

    // Merge only the new-skill proposal; the unrelated proposal remains pending.
    stdout(project.run(&["merge", &id], ""));
    assert_eq!(project.read(skill_path), valid_skill);
    assert_eq!(project.read("AGENTS.md"), "Run checks.\n");
    assert_eq!(fs::read(&existing_record).unwrap(), existing_before);
    assert!(stdout(project.run(&["list"], "")).contains(&existing));

    // UI reads the newly merged skill, the legacy .claude skill, and the broken skill's body + error.
    let skills = Ui::start(&project).skills();
    assert_eq!(skills.len(), 3, "{skills:?}");
    assert_eq!(
        skills[0],
        json!({
            "path": skill_path,
            "name": "bom-check",
            "description": "Check a teammate's BOM: CRLF.",
            "body": crlf_body,
            "error": null,
        })
    );
    assert_eq!(
        skills[1],
        json!({
            "path": ".agents/skills/duplicate/SKILL.md",
            "name": null,
            "description": null,
            "body": "Still readable.\n",
            "error": "Duplicate frontmatter field name",
            "error_line": 3,
        })
    );
    assert_eq!(
        skills[2],
        json!({
            "path": ".claude/skills/review/SKILL.md",
            "name": "old-review",
            "description": "Legacy skill for teammate's code.",
            "body": "Legacy body.\n",
            "error": null,
        })
    );
}
