use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::tempdir;

fn init(root: &Path, agent: &str, launcher: &Path, answer: &str) -> Output {
    run(root, &["init", "--agent", agent], launcher, answer)
}

fn run(root: &Path, args: &[&str], launcher: &Path, answer: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(args)
        .current_dir(root)
        .env("ARK_LAUNCHER", launcher)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !answer.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answer.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

const AGENT_CONFIGS: [(&str, &str); 3] = [
    ("claude", ".claude/settings.json"),
    ("codex", ".codex/hooks.json"),
    ("agy", ".agents/hooks.json"),
];

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn uninstall_restores_the_original_settings_and_preserves_ark_state() {
    let custom = json!({"type":"command", "command":"echo custom"});
    for (agent, config_name) in AGENT_CONFIGS {
        let user_hooks = if agent == "agy" {
            json!({"user-group":{"Stop":[custom],"PreInvocation":[]}, "setting":true})
        } else {
            json!({"hooks":{"Stop":[{"hooks":[custom]}],"UserPromptSubmit":[]}, "setting":true})
        };
        for original in [
            None,
            Some(json!({})),
            Some(json!({"hooks":{}})),
            Some(user_hooks),
        ] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let config = root.join(config_name);
            if let Some(original) = &original {
                fs::create_dir_all(config.parent().unwrap()).unwrap();
                fs::write(&config, original.to_string()).unwrap();
            }
            let first = root.join("old launcher's executable");
            let second = root.join("new executable");
            assert_success(&init(root, agent, &first, "y\n"));
            let state = root.join(".ark");
            let threshold = fs::read(state.join("config.json")).unwrap();
            fs::create_dir_all(state.join("proposals")).unwrap();
            fs::write(state.join("proposals/record"), "pending").unwrap();

            let args: &[&str] = if agent == "claude" {
                &["uninstall"]
            } else {
                &["uninstall", "--agent", agent]
            };
            let installed = fs::read(&config).unwrap();
            let declined = run(root, args, &second, "n\n");
            assert_success(&declined);
            let preview = String::from_utf8(declined.stdout).unwrap();
            assert!(preview.contains("Stop hook") && preview.contains("Kept the existing hooks"));
            let start_event = if agent == "agy" {
                "PreInvocation"
            } else {
                "UserPromptSubmit"
            };
            assert!(preview.contains(start_event));
            assert_eq!(fs::read(&config).unwrap(), installed);

            let removed = run(root, args, &second, "yes\n");
            assert_success(&removed);
            assert!(String::from_utf8(removed.stdout).unwrap().contains(".ark/"));
            match original {
                Some(original) => assert_eq!(
                    serde_json::from_slice::<Value>(&fs::read(&config).unwrap()).unwrap(),
                    original,
                    "{agent}"
                ),
                None => assert!(!config.parent().unwrap().exists(), "{agent}"),
            }
            assert_eq!(fs::read(state.join("config.json")).unwrap(), threshold);
            assert_eq!(
                fs::read_to_string(state.join("proposals/record")).unwrap(),
                "pending"
            );
            let before = fs::read(&config).ok();
            let absent = run(root, args, &second, "");
            assert_success(&absent);
            assert!(
                String::from_utf8(absent.stdout)
                    .unwrap()
                    .contains("No ark hooks")
            );
            assert_eq!(fs::read(&config).ok(), before);
        }
    }
}

#[test]
fn uninstall_removes_a_disabled_ark_only_agy_group_and_allows_reinstall() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("ark");
    let config = root.join(".agents/hooks.json");
    assert_success(&init(root, "agy", &launcher, "y\n"));
    let mut installed: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    installed["ark-retrospective"]["enabled"] = json!(false);
    fs::write(&config, installed.to_string()).unwrap();

    assert_success(&run(
        root,
        &["uninstall", "--agent", "agy"],
        &launcher,
        "y\n",
    ));
    assert!(!config.exists());
    assert_success(&init(root, "agy", &launcher, "y\n"));
    assert!(config.exists());
}

#[test]
fn uninstall_keeps_existing_directories_and_directories_with_user_files() {
    for (agent, config_name) in AGENT_CONFIGS {
        for existing in [true, false] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let launcher = root.join("ark");
            let config = root.join(config_name);
            let directory = config.parent().unwrap();
            let user_file = directory.join("user-file");
            if existing {
                fs::create_dir(directory).unwrap();
            }
            assert_success(&init(root, agent, &launcher, "y\n"));
            if !existing {
                fs::write(&user_file, "keep").unwrap();
            }
            assert_success(&run(
                root,
                &["uninstall", "--agent", agent],
                &launcher,
                "y\n",
            ));
            assert!(!config.exists());
            assert!(directory.is_dir());
            if !existing {
                assert_eq!(fs::read_to_string(user_file).unwrap(), "keep");
            }
        }
    }
}

#[test]
fn uninstall_removes_legacy_stop_hooks_from_shared_groups() {
    let launcher = Path::new("/new/ark");
    let user_hook = json!({"type":"command","command":"echo user"});
    for (agent, config_name) in AGENT_CONFIGS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let config = root.join(config_name);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let stop = match agent {
            "claude" => json!({"type":"command","command":"/old/launcher","args":["hook"],
                "statusMessage":"ark retrospective"}),
            "codex" => json!({"type":"command","command":"'/old/launcher' hook --agent codex",
                "statusMessage":"ark retrospective"}),
            _ => json!({"type":"command","command":"'/old/launcher' hook --agent agy"}),
        };
        let (installed, expected) = if agent == "agy" {
            (
                json!({"ark-retrospective":{"enabled":false,"Stop":[stop,user_hook]}}),
                json!({"ark-retrospective":{"enabled":false,"Stop":[user_hook]}}),
            )
        } else {
            (
                json!({"hooks":{"Stop":[{"matcher":"*","hooks":[stop,user_hook]}],"Other":[]}}),
                json!({"hooks":{"Stop":[{"matcher":"*","hooks":[user_hook]}],"Other":[]}}),
            )
        };
        fs::write(&config, installed.to_string()).unwrap();
        assert_success(&run(
            root,
            &["uninstall", "--agent", agent],
            launcher,
            "y\n",
        ));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(config).unwrap()).unwrap(),
            expected
        );
        assert!(!root.join(".ark").exists());
    }
}

#[test]
fn uninstall_keeps_settings_added_after_installing_into_a_new_file() {
    for (agent, config_name) in AGENT_CONFIGS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let launcher = root.join("ark");
        let config = root.join(config_name);
        assert_success(&init(root, agent, &launcher, "y\n"));
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["customSetting"] = json!({"enabled":true});
        fs::write(&config, settings.to_string()).unwrap();
        assert_success(&run(
            root,
            &["uninstall", "--agent", agent],
            &launcher,
            "y\n",
        ));
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&config).unwrap()).unwrap(),
            json!({"customSetting":{"enabled":true}})
        );
    }
}

#[test]
fn uninstall_without_ark_hooks_never_rewrites_user_configuration() {
    for (agent, config_name) in AGENT_CONFIGS {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let config = root.join(config_name);
        let args = ["uninstall", "--agent", agent];
        let launcher = root.join("ark");
        assert_success(&run(root, &args, &launcher, ""));
        assert!(!config.parent().unwrap().exists());

        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let original = "{ \"otherSetting\" : true }\n";
        fs::write(&config, original).unwrap();
        let result = run(root, &args, &launcher, "");
        assert_success(&result);
        assert!(
            String::from_utf8(result.stdout)
                .unwrap()
                .contains("No ark hooks")
        );
        assert_eq!(fs::read_to_string(config).unwrap(), original);
        assert!(!root.join(".ark").exists());
    }
}

#[test]
fn native_installers_preserve_existing_hooks_and_relocate_after_approval() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let first = root.join("first prefix's ark");
    let second = root.join("second prefix's ark");
    let custom = json!({"type":"command", "command":"echo custom"});
    for (agent, config_dir, original, pointer) in [
        (
            "codex",
            ".codex",
            json!({"description":"custom","hooks":{"Stop":[{"hooks":[custom]}]}}),
            "/hooks/Stop/1/hooks/0",
        ),
        (
            "agy",
            ".agents",
            json!({"local-check":{"Stop":[custom]}}),
            "/ark-retrospective/Stop/0",
        ),
    ] {
        let dir = root.join(config_dir);
        fs::create_dir(&dir).unwrap();
        let config = dir.join("hooks.json");
        let before = original.to_string();
        fs::write(&config, &before).unwrap();
        assert!(init(root, agent, &first, "n\n").status.success());
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
        assert!(init(root, agent, &first, "y\n").status.success());
        let installed = fs::read_to_string(&config).unwrap();
        assert!(init(root, agent, &first, "").status.success());
        assert!(init(root, agent, &second, "n\n").status.success());
        assert_eq!(fs::read_to_string(&config).unwrap(), installed);
        let update = init(root, agent, &second, "y\n");
        assert!(
            update.status.success(),
            "{}",
            String::from_utf8_lossy(&update.stderr)
        );
        let mut updated: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        let handler = updated.pointer(pointer).unwrap();
        let command = handler["command"].as_str().unwrap();
        let quoted = format!("'{}'", second.to_str().unwrap().replace('\'', "'\"'\"'"));
        assert_eq!(command, format!("{quoted} hook --agent {agent}"));
        if agent == "codex" {
            updated["hooks"]["Stop"].as_array_mut().unwrap().pop();
            let start = updated["hooks"].as_object_mut().unwrap();
            let start = start.remove("UserPromptSubmit").unwrap();
            assert_eq!(
                start[0]["hooks"][0]["command"],
                format!("{quoted} hook --agent codex --event turn-start")
            );
        } else {
            let group = updated.as_object_mut().unwrap();
            let group = group.remove("ark-retrospective").unwrap();
            assert_eq!(
                group["PreInvocation"][0]["command"],
                format!("{quoted} hook --agent agy --event turn-start")
            );
        }
        assert_eq!(updated, original);
    }
}

#[test]
fn preserves_a_disabled_antigravity_group_and_codex_settings_symlinks() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("ark");
    let agy = root.join(".agents");
    fs::create_dir(&agy).unwrap();
    let config = agy.join("hooks.json");
    let disabled = r#"{"ark-retrospective":{"enabled":false,"Stop":[]}}"#;
    fs::write(&config, disabled).unwrap();
    assert!(!init(root, "agy", &launcher, "").status.success());
    assert_eq!(fs::read_to_string(config).unwrap(), disabled);
    let external = tempdir().unwrap();
    std::os::unix::fs::symlink(external.path(), root.join(".codex")).unwrap();
    assert!(!init(root, "codex", &launcher, "").status.success());
    assert!(!external.path().join("hooks.json").exists());
}

#[test]
fn reinit_adds_the_antigravity_turn_start_hook_without_duplicating_stop() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let launcher = root.join("ark");
    let agy = root.join(".agents");
    fs::create_dir(&agy).unwrap();
    let config = agy.join("hooks.json");
    let stop =
        json!({"type": "command", "command": format!("'{}' hook --agent agy", launcher.display())});
    fs::write(
        &config,
        json!({"ark-retrospective": {"Stop": [stop]}}).to_string(),
    )
    .unwrap();

    let output = init(root, "agy", &launcher, "y\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Add this PreInvocation hook") && !stdout.contains("Stop hook"));
    let installed = fs::read_to_string(&config).unwrap();
    let group: Value = serde_json::from_str(&installed).unwrap();
    assert_eq!(group["ark-retrospective"]["Stop"], json!([stop]));
    assert_eq!(
        group["ark-retrospective"]["PreInvocation"][0]["command"],
        format!(
            "'{}' hook --agent agy --event turn-start",
            launcher.display()
        )
    );
    assert!(init(root, "agy", &launcher, "").status.success());
    assert_eq!(fs::read_to_string(&config).unwrap(), installed);
}
