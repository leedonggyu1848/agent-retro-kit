use std::env;
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use anyhow::{Context, Result, bail};

pub enum Merge {
    Clean(String),
    Conflict(String),
}

pub fn merge(current: &str, base: &str, proposed: &str) -> Result<Merge> {
    let directory = tempfile::Builder::new()
        .prefix("ark-rebase-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .context("create temporary rebase directory")?;
    let current_path = directory.path().join("current");
    let base_path = directory.path().join("base");
    let proposed_path = directory.path().join("proposal");
    for (path, contents) in [
        (&current_path, current),
        (&base_path, base),
        (&proposed_path, proposed),
    ] {
        fs::write(path, contents).with_context(|| format!("write {}", path.display()))?;
    }

    let mut git = Command::new("git");
    git.env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        // Point to a missing .git so Git does not discover a project config.
        .env("GIT_DIR", directory.path().join(".git"))
        .args([
            "merge-file",
            "-p",
            "--diff3",
            "-L",
            "current target",
            "-L",
            "base",
            "-L",
            "proposal",
            "--",
        ])
        .args([current_path, base_path, proposed_path]);
    if let Some(path) = env::var_os("PATH") {
        git.env("PATH", path);
    }

    let output = match git.output() {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("ark rebase needs git. Install git and ensure it is on PATH.");
        }
        result => result.context("run git merge-file")?,
    };
    let conflicted = match output.status.code() {
        Some(0) => false,
        // Git caps the conflict count at 127. Negative codes wrap on Unix.
        Some(1..=127) => true,
        _ => {
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            let diagnostic = diagnostic.trim();
            if diagnostic.is_empty() {
                bail!("git merge-file failed ({})", output.status);
            }
            bail!("git merge-file failed ({}): {diagnostic}", output.status);
        }
    };
    let contents =
        String::from_utf8(output.stdout).context("git merge-file returned invalid UTF-8")?;
    Ok(if conflicted {
        Merge::Conflict(contents)
    } else {
        Merge::Clean(contents)
    })
}
