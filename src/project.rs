use std::ffi::OsStr;
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use rustix::fs::{Mode, OFlags, open};

use crate::files::{Directory, Snapshot};
use crate::install::{Agent, is_configured};

pub struct Project {
    pub root: Directory,
}

impl Project {
    pub fn current() -> Result<Self> {
        let cwd = std::env::current_dir().context("find the current directory")?;
        Self::open(&cwd)
    }

    pub fn for_session(cwd: &Path, session_root: Option<&Path>) -> Result<Self> {
        let cwd = cwd
            .canonicalize()
            .context("resolve hook working directory")?;
        let Some(session_root) = session_root else {
            let checkout = Checkout::find(&cwd);
            return Self::open(checkout.map_or(&cwd, |checkout| checkout.root));
        };
        let session_root = session_root
            .canonicalize()
            .context("resolve hook project directory")?;
        let root = match (Checkout::find(&session_root), Checkout::find(&cwd)) {
            (Some(session), Some(active))
                if session.root != active.root
                    && session.common_dir == active.common_dir
                    && (session.linked || active.linked) =>
            {
                active.root
            }
            _ => &session_root,
        };
        Self::open(root)
    }

    pub fn for_native_hook(cwd: &Path, workspace: Option<&Path>, agent: Agent) -> Result<Self> {
        let fallback = Self::for_session(cwd, workspace)?;
        let cwd = cwd
            .canonicalize()
            .context("resolve hook working directory")?;
        // Antigravity discovers hooks from its workspace; Codex reports its turn's cwd.
        let start = if workspace.is_some() {
            fallback.root.path()
        } else {
            &cwd
        };
        let boundary = Checkout::find(start).map_or(fallback.root.path(), |checkout| checkout.root);
        for ancestor in start.ancestors() {
            if is_configured(ancestor, agent)? {
                return Self::open(ancestor);
            }
            if ancestor == boundary {
                break;
            }
        }
        Ok(fallback)
    }

    fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            root: Directory::open(path)?,
        })
    }

    pub fn validate_target(path: &Path) -> Result<()> {
        Self::target_parts(path, false).map(|_| ())
    }

    /// Whether `path` names an instruction file, including the legacy paths.
    pub fn is_target_path(path: &Path) -> bool {
        Self::target_parts(path, true).is_ok()
    }

    pub fn target(&self, path: &Path) -> Result<(Directory, &'static str)> {
        self.open_target(path, false)
    }

    pub fn recovery_target(&self, path: &Path) -> Result<(Directory, &'static str)> {
        self.open_target(path, true)
    }

    fn open_target(&self, path: &Path, allow_legacy: bool) -> Result<(Directory, &'static str)> {
        let (parents, name) = Self::target_parts(path, allow_legacy)?;
        let mut directory = self.root.try_clone()?;
        for parent in parents {
            directory = directory.child(parent, false)?.with_context(|| {
                format!(
                    "directory {} does not exist",
                    directory.path().join(parent).display()
                )
            })?;
        }
        Ok((directory, name))
    }

    fn target_parts(path: &Path, allow_legacy: bool) -> Result<(Vec<&OsStr>, &'static str)> {
        let parts = path.components().collect::<Vec<_>>();
        match parts.as_slice() {
            [Component::Normal(name)] if *name == "AGENTS.md" => Ok((vec![], "AGENTS.md")),
            [Component::Normal(name)] if allow_legacy && *name == "CLAUDE.md" => {
                Ok((vec![], "CLAUDE.md"))
            }
            [Component::Normal(name)] if allow_legacy && *name == "GEMINI.md" => {
                Ok((vec![], "GEMINI.md"))
            }
            [
                Component::Normal(config),
                Component::Normal(skills),
                Component::Normal(skill),
                Component::Normal(name),
            ] if (*config == ".agents" || (allow_legacy && *config == ".claude"))
                && *skills == "skills"
                && *name == "SKILL.md" =>
            {
                Ok((vec![config, skills, skill], "SKILL.md"))
            }
            _ => bail!(
                "{} is not a supported instruction file path. Use AGENTS.md or .agents/skills/<name>/SKILL.md.",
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

struct Checkout<'a> {
    root: &'a Path,
    common_dir: PathBuf,
    linked: bool,
}

impl<'a> Checkout<'a> {
    fn find(cwd: &'a Path) -> Option<Self> {
        cwd.ancestors().find_map(Self::at)
    }

    fn at(root: &'a Path) -> Option<Self> {
        let marker = root.join(".git");
        let metadata = marker.symlink_metadata().ok()?;
        let git_dir = if metadata.is_dir() {
            marker.clone()
        } else {
            root.join(read_git_path(&marker, b"gitdir: ")?)
        };
        if !git_dir.join("HEAD").is_file() {
            return None;
        }
        let (common_dir, linked) = match read_git_path(&git_dir.join("commondir"), b"") {
            Some(common) => {
                let backlink = git_dir.join(read_git_path(&git_dir.join("gitdir"), b"")?);
                if backlink.canonicalize().ok()? != marker.canonicalize().ok()? {
                    return None;
                }
                (git_dir.join(common), true)
            }
            None => (git_dir, false),
        };
        Some(Self {
            root,
            common_dir: common_dir.canonicalize().ok()?,
            linked,
        })
    }
}

fn read_git_path(file: &Path, prefix: &[u8]) -> Option<PathBuf> {
    let fd = open(
        file,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let file = File::from(fd);
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 8192 {
        return None;
    }
    let mut contents = Vec::new();
    file.take(8193).read_to_end(&mut contents).ok()?;
    let path = contents.strip_prefix(prefix)?;
    let path = path
        .strip_suffix(b"\r\n")
        .or_else(|| path.strip_suffix(b"\n"))
        .unwrap_or(path);
    (!path.is_empty() && contents.len() <= 8192).then(|| PathBuf::from(OsStr::from_bytes(path)))
}

pub fn text_file(directory: &Directory, name: impl AsRef<OsStr>) -> Result<String> {
    let name = name.as_ref();
    let path = directory.path().join(name);
    let Snapshot { contents, .. } = directory
        .read(name)?
        .with_context(|| format!("{} does not exist", path.display()))?;
    String::from_utf8(contents).with_context(|| format!("{} is not UTF-8", path.display()))
}
