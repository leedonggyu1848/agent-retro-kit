use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::tempdir;

fn init(root: &Path, agent: &str, launcher: &Path, answer: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ark"))
        .args(["init", "--agent", agent])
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
        } else {
            updated.as_object_mut().unwrap().remove("ark-retrospective");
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
