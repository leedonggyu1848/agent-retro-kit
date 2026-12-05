use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::files::{Directory, Snapshot};

pub struct Project {
    pub root: Directory,
}

impl Project {
    pub fn current() -> Result<Self> {
        let cwd = std::env::current_dir().context("find the current directory")?;
        Self::open(&cwd)
    }

    pub fn for_claude(cwd: &Path) -> Result<Self> {
        let root = std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from);
        Self::open(root.as_deref().unwrap_or(cwd))
    }

    fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            root: Directory::open(path)?,
        })
    }

    pub fn target(&self, path: &Path) -> Result<(Directory, &'static str)> {
        let parts = path.components().collect::<Vec<_>>();
        match parts.as_slice() {
            [Component::Normal(name)] if *name == "CLAUDE.md" => {
                Ok((self.root.try_clone()?, "CLAUDE.md"))
            }
            [Component::Normal(name)] if *name == "AGENTS.md" => {
                Ok((self.root.try_clone()?, "AGENTS.md"))
            }
            [
                Component::Normal(claude),
                Component::Normal(skills),
                Component::Normal(skill),
                Component::Normal(name),
            ] if *claude == ".claude" && *skills == "skills" && *name == "SKILL.md" => {
                let mut directory = self.root.try_clone()?;
                for name in [claude, skills, skill] {
                    directory = directory.child(name, false)?.with_context(|| {
                        format!(
                            "directory {} does not exist",
                            directory.path().join(name).display()
                        )
                    })?;
                }
                Ok((directory, "SKILL.md"))
            }
            _ => bail!(
                "{} is not a supported instruction file path",
                path.display()
            ),
        }
    }

    pub fn read_target(&self, path: &Path) -> Result<String> {
        let (directory, name) = self.target(path)?;
        text_file(&directory, name)
            .with_context(|| format!("read instruction file {}", path.display()))
    }
}

pub fn text_file(directory: &Directory, name: impl AsRef<OsStr>) -> Result<String> {
    let name = name.as_ref();
    let path = directory.path().join(name);
    let Snapshot { contents, .. } = directory
        .read(name)?
        .with_context(|| format!("{} does not exist", path.display()))?;
    String::from_utf8(contents).with_context(|| format!("{} is not UTF-8", path.display()))
}
