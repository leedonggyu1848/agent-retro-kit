use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{Mode, OFlags, open};

use crate::diagnostics;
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

    /// Opens the directory that holds `path`, or returns `None` when one of its directories
    /// does not exist. Symlinked directories are refused, as in [`Project::target`].
    pub fn locate(&self, path: &Path) -> Result<Option<(Directory, &'static str)>> {
        let (parents, name) = Self::target_parts(path, false)?;
        let mut directory = self.root.try_clone()?;
        for parent in parents {
            match directory.child(parent, false)? {
                Some(child) => directory = child,
                None => return Ok(None),
            }
        }
        Ok(Some((directory, name)))
    }

    /// Reads `path`, or returns `None` when it names a new skill whose `SKILL.md` does not
    /// exist yet. Any other missing file is an error.
    pub fn read_target_or_new(&self, path: &Path) -> Result<Option<String>> {
        if let Some((directory, name)) = self.locate(path)?
            && directory.read(name)?.is_some()
        {
            return self.read_target(path).map(Some);
        }
        if Self::new_skill_name(path).is_none() {
            return self.read_target(path).map(Some);
        }
        Self::validate_new_skill(path)?;
        Ok(None)
    }

    /// Checks that `path` is `.agents/skills/<name>/SKILL.md` with a name that a new skill may
    /// use: 1 to 64 lowercase ASCII letters, digits, and single hyphens between them.
    pub fn validate_new_skill(path: &Path) -> Result<&str> {
        let name = Self::new_skill_name(path).with_context(|| {
            format!(
                "{} cannot be created. Only a new .agents/skills/<name>/SKILL.md can be proposed.",
                path.display()
            )
        })?;
        ensure!(
            is_skill_name(name),
            "{name} is not a valid new skill name. Use 1 to 64 lowercase letters, digits, and \
             hyphens, without a hyphen at the start, at the end, or twice in a row."
        );
        Ok(name)
    }

    fn new_skill_name(path: &Path) -> Option<&str> {
        match path.components().collect::<Vec<_>>().as_slice() {
            [
                Component::Normal(config),
                Component::Normal(skills),
                Component::Normal(skill),
                Component::Normal(file),
            ] if *config == ".agents" && *skills == "skills" && *file == "SKILL.md" => {
                skill.to_str()
            }
            _ => None,
        }
    }

    /// Creates the directories of the new skill at `path` that do not exist yet and runs
    /// `create` in the skill directory with the file name. When `create` fails, the
    /// directories this call created are removed again if they are still empty.
    pub fn create_target(
        &self,
        path: &Path,
        create: impl FnOnce(&Directory, &str) -> Result<()>,
    ) -> Result<()> {
        Self::validate_new_skill(path)?;
        let (parents, name) = Self::target_parts(path, false)?;
        let mut created = Vec::new();
        let mut directory = self.root.try_clone()?;
        let result = (|| {
            for parent in parents {
                let (child, new) = directory.create_child_tracked(parent)?;
                if new {
                    created.push((directory.try_clone()?, parent, child.identity()?));
                }
                directory = child;
            }
            create(&directory, name)
        })();
        if result.is_err() {
            for (parent, name, identity) in created.iter().rev() {
                if let Some(name) = name.to_str()
                    && let Err(error) = parent.remove_empty_child(name, *identity)
                {
                    diagnostics::warning(format_args!(
                        "clean up {}: {error:#}",
                        parent.path().join(name).display()
                    ));
                }
            }
        }
        result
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
        let metadata = git_lookup(&marker, marker.symlink_metadata(), true)?;
        let git_dir = if metadata.is_dir() {
            marker.clone()
        } else {
            root.join(read_git_path(&marker, b"gitdir: ")?)
        };
        let head = git_dir.join("HEAD");
        if !git_lookup(&head, head.metadata(), false)?.is_file() {
            diagnostics::warning(format_args!(
                "inspect Git checkout: {} is not a file",
                head.display()
            ));
            return None;
        }
        let (common_dir, linked) = match read_git_path(&git_dir.join("commondir"), b"") {
            Some(common) => {
                let backlink = git_dir.join(read_git_path(&git_dir.join("gitdir"), b"")?);
                if git_lookup(&backlink, backlink.canonicalize(), false)?
                    != git_lookup(&marker, marker.canonicalize(), false)?
                {
                    diagnostics::warning(format_args!(
                        "inspect Git checkout: {} does not point back to {}",
                        backlink.display(),
                        marker.display()
                    ));
                    return None;
                }
                (git_dir.join(common), true)
            }
            None => (git_dir, false),
        };
        Some(Self {
            root,
            common_dir: git_lookup(&common_dir, common_dir.canonicalize(), false)?,
            linked,
        })
    }
}

fn git_lookup<T>(path: &Path, result: io::Result<T>, allow_missing: bool) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            diagnostics::warning(format_args!(
                "inspect Git checkout {}: {error}",
                path.display()
            ));
            None
        }
    }
}

fn read_git_path(path: &Path, prefix: &[u8]) -> Option<PathBuf> {
    let fd = git_lookup(
        path,
        open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from),
        path.ends_with("commondir"),
    )?;
    let file = File::from(fd);
    let metadata = git_lookup(path, file.metadata(), false)?;
    if !metadata.is_file() || metadata.len() > 8192 {
        diagnostics::warning(format_args!(
            "inspect Git checkout: invalid path file {}",
            path.display()
        ));
        return None;
    }
    let mut contents = Vec::new();
    git_lookup(path, file.take(8193).read_to_end(&mut contents), false)?;
    let git_path = contents.strip_prefix(prefix).and_then(|contents| {
        let value = contents
            .strip_suffix(b"\r\n")
            .or_else(|| contents.strip_suffix(b"\n"))
            .unwrap_or(contents);
        (!value.is_empty()).then_some(value)
    });
    match git_path {
        Some(value) if contents.len() <= 8192 => Some(PathBuf::from(OsStr::from_bytes(value))),
        _ => {
            diagnostics::warning(format_args!(
                "inspect Git checkout: invalid path file {}",
                path.display()
            ));
            None
        }
    }
}

/// Whether `name` follows the Agent Skills naming rule that new skills must use.
pub fn is_skill_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Checks that the contents proposed for a new skill start with frontmatter whose `name`
/// matches the skill directory and whose `description` has text.
pub fn check_new_skill(name: &str, contents: &str) -> Result<()> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut lines = contents.lines();
    ensure!(
        lines.next().is_some_and(|line| line.trim_end() == "---"),
        "a new skill must start with --- frontmatter that has name and description"
    );
    let mut fields = (None, None);
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        // Only top-level `key: value` lines count. Nested values belong to other keys.
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|value| value.strip_suffix('\''))
            })
            .unwrap_or(value)
            .trim();
        match key.trim_end() {
            "name" => fields.0 = Some(value),
            "description" => fields.1 = Some(value),
            _ => {}
        }
    }
    ensure!(closed, "the frontmatter of a new skill needs a closing ---");
    ensure!(
        fields.0 == Some(name),
        "the frontmatter of a new skill needs `name: {name}`, matching its directory"
    );
    ensure!(
        fields.1.is_some_and(|description| !description.is_empty()),
        "the frontmatter of a new skill needs a description of when to use it"
    );
    Ok(())
}

/// The first contents of a new skill draft, which the agent completes before submitting.
pub fn new_skill_template(name: &str) -> String {
    format!("---\nname: {name}\ndescription: \n---\n\n")
}

pub fn text_file(directory: &Directory, name: impl AsRef<OsStr>) -> Result<String> {
    let name = name.as_ref();
    let path = directory.path().join(name);
    let Snapshot { contents, .. } = directory
        .read(name)?
        .with_context(|| format!("{} does not exist", path.display()))?;
    String::from_utf8(contents).with_context(|| format!("{} is not UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_skill_frontmatter_needs_the_directory_name_and_a_description() {
        for valid in [
            "---\nname: review\ndescription: Use when reviewing.\n---\n",
            "\u{feff}---\nname: \"review\"\ndescription: 'Use it.'\n---\nBody\n",
            "---\nmetadata:\n  name: other\nname: review\ndescription: Use it.\n---\n",
        ] {
            assert!(check_new_skill("review", valid).is_ok(), "{valid}");
        }
        for invalid in [
            "name: review\ndescription: Use it.\n",
            "---\nname: review\ndescription: Use it.\n",
            "---\nname: reviews\ndescription: Use it.\n---\n",
            "---\nmetadata:\n  name: review\ndescription: Use it.\n---\n",
            "---\nname: review\ndescription: ''\n---\n",
        ] {
            assert!(check_new_skill("review", invalid).is_err(), "{invalid}");
        }
        for (name, valid) in [
            ("a", true),
            ("release-check-2", true),
            ("", false),
            ("Review", false),
            ("a--b", false),
            ("-a", false),
            ("a-", false),
            ("a.b", false),
        ] {
            assert_eq!(is_skill_name(name), valid, "{name}");
        }
        assert!(is_skill_name(&"a".repeat(64)) && !is_skill_name(&"a".repeat(65)));
    }
}
