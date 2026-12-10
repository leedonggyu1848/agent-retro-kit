use std::env;
use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use uuid::Uuid;

/// Text a person saved in the editor, still in its temporary file.
pub struct Edited {
    pub contents: String,
    pub file: PathBuf,
    directory: PathBuf,
}

impl Edited {
    pub fn remove(self) {
        let _ = fs::remove_dir_all(self.directory);
    }
}

/// Opens `contents` in `$VISUAL` or `$EDITOR` under the file name of `target`. Returns
/// `None` when the saved text is unchanged, and fails when the editor exits unsuccessfully.
pub fn edit(target: &Path, contents: &str) -> Result<Option<Edited>> {
    let editor = ["VISUAL", "EDITOR"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|editor| !editor.is_empty())
        .context("set VISUAL or EDITOR to the editor command")?;
    let directory = env::temp_dir().join(format!("ark-edit-{}", Uuid::new_v4().simple()));
    DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let file = directory.join(target.file_name().unwrap_or("proposal.md".as_ref()));
    let edited = Edited {
        contents: String::new(),
        file,
        directory,
    };
    let result = fs::write(&edited.file, contents)
        .with_context(|| format!("write {}", edited.file.display()))
        .and_then(|()| {
            // Run through the shell like git, so the variable may hold arguments such as `code -w`.
            let mut command = Command::new("sh");
            command
                .arg("-c")
                .arg(format!("{} \"$@\"", editor.to_string_lossy()))
                .arg(&editor)
                .arg(&edited.file);
            let status = command
                .status()
                .with_context(|| format!("run editor {}", editor.to_string_lossy()))?;
            if !status.success() {
                bail!("editor {} exited with {status}", editor.to_string_lossy());
            }
            Ok(())
        });
    if let Err(error) = result {
        edited.remove();
        return Err(error);
    }
    let saved = fs::read_to_string(&edited.file)
        .with_context(|| format!("read {}", edited.file.display()))?;
    if saved == contents {
        edited.remove();
        return Ok(None);
    }
    Ok(Some(Edited {
        contents: saved,
        ..edited
    }))
}
