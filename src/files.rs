use std::ffi::OsStr;
use std::fs::{File, Metadata, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, open, openat, renameat_with};
use rustix::io::Errno;
use uuid::Uuid;

use crate::diagnostics;

pub struct Directory {
    fd: OwnedFd,
    path: PathBuf,
}

pub struct Snapshot {
    pub contents: Vec<u8>,
    metadata: Metadata,
}

#[derive(Debug)]
pub struct FileChanged(&'static str);

impl std::fmt::Display for FileChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for FileChanged {}

impl Snapshot {
    fn is_staged_file(&self, metadata: &Metadata, contents: &[u8]) -> bool {
        self.metadata.dev() == metadata.dev()
            && self.metadata.ino() == metadata.ino()
            && self.contents == contents
            && self.metadata.permissions().mode() == metadata.permissions().mode()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameStep {
    Publish,
    Restore,
}

impl Directory {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("open {}", path.display()))?;
        let fd = open(&path, directory_flags(), Mode::empty())
            .with_context(|| format!("open {}", path.display()))?;
        Ok(Self { fd, path })
    }

    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            fd: self
                .fd
                .try_clone()
                .with_context(|| format!("open {}", self.path.display()))?,
            path: self.path.clone(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn child(&self, name: impl AsRef<OsStr>, create: bool) -> Result<Option<Self>> {
        self.open_child(name.as_ref(), create)
            .map(|child| child.map(|(dir, _)| dir))
    }

    fn open_child(&self, name: &OsStr, create: bool) -> Result<Option<(Self, bool)>> {
        let path = self.path.join(name);
        let mut created = false;
        let fd = match openat(&self.fd, name, directory_flags(), Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                match rustix::fs::mkdirat(&self.fd, name, Mode::from_raw_mode(0o755)) {
                    Ok(()) => {
                        created = true;
                        rustix::fs::fsync(&self.fd)
                            .with_context(|| format!("sync {}", self.path.display()))?;
                    }
                    Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => {
                        return Err(error).with_context(|| format!("create {}", path.display()));
                    }
                }
                openat(&self.fd, name, directory_flags(), Mode::empty())
            }
            result => result,
        };
        match fd {
            Ok(fd) => Ok(Some((Self { fd, path }, created))),
            Err(rustix::io::Errno::NOENT) if !create => Ok(None),
            Err(error) => Err(error).with_context(|| {
                format!(
                    "open {} as a directory without following symlinks",
                    path.display()
                )
            }),
        }
    }

    pub fn create_child(&self, name: impl AsRef<OsStr>) -> Result<Self> {
        self.create_child_tracked(name)
            .map(|(directory, _)| directory)
    }

    pub fn create_child_tracked(&self, name: impl AsRef<OsStr>) -> Result<(Self, bool)> {
        let name = name.as_ref();
        self.open_child(name, true)?
            .with_context(|| format!("create {}", self.path.join(name).display()))
    }

    pub fn identity(&self) -> Result<(u64, u64)> {
        let metadata = File::from(self.fd.try_clone()?).metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    pub fn remove_empty_child(&self, name: &str, identity: (u64, u64)) -> Result<()> {
        let Some(child) = self.child(name, false)? else {
            return Ok(());
        };
        if child.identity()? != identity {
            return Ok(());
        }
        match rustix::fs::unlinkat(&self.fd, name, AtFlags::REMOVEDIR) {
            Ok(()) => rustix::fs::fsync(&self.fd)?,
            Err(Errno::NOENT | Errno::NOTEMPTY | Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    pub fn read(&self, name: impl AsRef<OsStr>) -> Result<Option<Snapshot>> {
        let name = name.as_ref();
        let path = self.path.join(name);
        let fd = openat(&self.fd, name, file_flags() | OFlags::RDONLY, Mode::empty());
        let mut file = match fd {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("open {} without following symlinks", path.display())
                });
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect {}", path.display()))?;
        ensure!(
            metadata.is_file(),
            "{} is not a regular file",
            path.display()
        );

        let mut contents = Vec::new();
        file.read_to_end(&mut contents)
            .with_context(|| format!("read {}", path.display()))?;
        Ok(Some(Snapshot { contents, metadata }))
    }

    pub fn verify_snapshot(&self, name: &str, snapshot: &Snapshot) -> Result<()> {
        ensure!(
            self.read(name)?.is_some_and(|current| {
                current.is_staged_file(&snapshot.metadata, &snapshot.contents)
            }),
            "{} changed or was deleted",
            self.path.join(name).display()
        );
        Ok(())
    }

    pub fn replace(
        &self,
        name: impl AsRef<OsStr>,
        expected: Option<&[u8]>,
        contents: &[u8],
    ) -> Result<()> {
        self.replace_tracked(name, expected, contents, Uuid::new_v4())
    }

    /// Runs a follow-up after publishing the file and restores it if that step fails.
    pub fn replace_then(
        &self,
        name: &str,
        expected: Option<&[u8]>,
        contents: &[u8],
        after_publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        self.replace_file(
            OsStr::new(name),
            expected,
            contents,
            &replacement_name(Uuid::new_v4()),
            None,
            after_publish,
            |_| {},
        )
        .with_context(|| format!("update {}", self.path.join(name).display()))
    }

    pub fn remove_then(
        &self,
        name: &str,
        expected: &[u8],
        after_remove: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let path = self.path.join(name);
        let backup = replacement_name(Uuid::new_v4());
        let result = (|| {
            ensure!(
                self.read(name)?
                    .is_some_and(|file| file.contents == expected),
                "the file changed or was deleted"
            );
            renameat_with(&self.fd, name, &self.fd, &backup, RenameFlags::NOREPLACE)?;
            let removal = (|| {
                ensure!(
                    self.read(&backup)?
                        .is_some_and(|file| file.contents == expected),
                    "the file changed while the update was in progress"
                );
                rustix::fs::fsync(&self.fd)?;
                after_remove()
            })();
            if let Err(error) = removal {
                renameat_with(&self.fd, &backup, &self.fd, name, RenameFlags::NOREPLACE)
                    .with_context(|| {
                        format!(
                            "{error:#}; inspect the recovery file at {}",
                            self.path.join(&backup).display()
                        )
                    })?;
                rustix::fs::fsync(&self.fd)?;
                return Err(error);
            }
            self.clean_committed_backup(&backup);
            Ok(())
        })();
        result.with_context(|| format!("remove {}", path.display()))
    }

    fn clean_committed_backup(&self, backup: &str) {
        if let Err(error) = rustix::fs::unlinkat(&self.fd, backup, AtFlags::empty())
            .and_then(|()| rustix::fs::fsync(&self.fd))
        {
            diagnostics::warning(format_args!(
                "clean up {}: {error}",
                self.path.join(backup).display()
            ));
        }
    }

    pub fn replace_tracked(
        &self,
        name: impl AsRef<OsStr>,
        expected: Option<&[u8]>,
        contents: &[u8],
        operation: Uuid,
    ) -> Result<()> {
        let name = name.as_ref();
        self.replace_file(
            name,
            expected,
            contents,
            &replacement_name(operation),
            None,
            || Ok(()),
            |_| {},
        )
        .with_context(|| format!("update {}", self.path.join(name).display()))
    }

    /// Creates `name` with `contents`, readable by everyone like a file a person would add, and
    /// fails without writing when `name` already exists. A crash leaves the staged file under
    /// the name that [`Directory::ensure_no_recovery`] reports for `operation`.
    pub fn create_tracked(&self, name: &str, contents: &[u8], operation: Uuid) -> Result<()> {
        self.replace_file(
            OsStr::new(name),
            None,
            contents,
            &replacement_name(operation),
            Some(0o644),
            || Ok(()),
            |_| {},
        )
        .with_context(|| format!("create {}", self.path.join(name).display()))
    }

    pub fn ensure_no_recovery(&self, operation: Uuid) -> Result<()> {
        let temporary = replacement_name(operation);
        let path = self.path.join(&temporary);
        match rustix::fs::statat(&self.fd, temporary.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(error).with_context(|| format!("inspect {}", path.display())),
            Ok(_) => Err(anyhow!(
                "an interrupted replacement left {}; inspect and move that file before retrying",
                path.display()
            )),
        }
    }

    // The test hooks and the mode for a new file keep this one private routine shared.
    #[allow(clippy::too_many_arguments)]
    fn replace_file(
        &self,
        name: &OsStr,
        expected: Option<&[u8]>,
        contents: &[u8],
        temporary: &str,
        new_mode: Option<u32>,
        after_publish: impl FnOnce() -> Result<()>,
        mut before_rename: impl FnMut(RenameStep),
    ) -> Result<()> {
        let mut file = File::from(openat(
            &self.fd,
            temporary,
            file_flags() | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::RUSR | Mode::WUSR,
        )?);
        let mut remove_temporary = true;

        let result = (|| {
            file.write_all(contents)?;
            let current = self.read(name)?;
            let current_contents = current
                .as_ref()
                .map(|snapshot| snapshot.contents.as_slice());
            ensure!(
                current_contents == expected,
                FileChanged("the file changed or was deleted")
            );
            match (&current, new_mode) {
                (Some(current), _) => file.set_permissions(current.metadata.permissions())?,
                (None, Some(mode)) => file.set_permissions(Permissions::from_mode(mode))?,
                (None, None) => {}
            }
            file.sync_all()?;

            before_rename(RenameStep::Publish);
            let staged = file.metadata()?;
            let Some(current) = current else {
                renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::NOREPLACE)
                    .map_err(|error| -> anyhow::Error {
                        match error {
                            Errno::EXIST => {
                                FileChanged("the file was created while the update was in progress")
                                    .into()
                            }
                            other => other.into(),
                        }
                    })?;
                remove_temporary = false;
                if let Err(error) = rustix::fs::fsync(&self.fd)
                    .map_err(Into::into)
                    .and_then(|()| after_publish())
                {
                    self.verify_staged_file(name, &staged, contents)
                        .and_then(|()| {
                            renameat_with(
                                &self.fd,
                                name,
                                &self.fd,
                                temporary,
                                RenameFlags::NOREPLACE,
                            )?;
                            Ok(())
                        })
                        .with_context(|| {
                            format!(
                                "restore absence of {} after {error:#}",
                                self.path.join(name).display()
                            )
                        })?;
                    if let Err(conflict) = self.verify_staged_file(temporary, &staged, contents) {
                        renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::NOREPLACE)
                            .with_context(|| {
                                format!(
                                    "{conflict}; inspect the recovery file at {}",
                                    self.path.join(temporary).display()
                                )
                            })?;
                        return Err(error.context(conflict));
                    }
                    remove_temporary = true;
                    return Err(error);
                }
                return Ok(());
            };

            renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::EXCHANGE).map_err(
                |error| -> anyhow::Error {
                    match error {
                        Errno::NOENT => {
                            FileChanged("the file was deleted while the update was in progress")
                                .into()
                        }
                        other => other.into(),
                    }
                },
            )?;
            remove_temporary = false;

            let recovery_path = self.path.join(temporary);
            let displaced = self.read(temporary);
            let failure = if displaced.as_ref().is_ok_and(|snapshot| {
                snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.contents == current.contents
                        && snapshot.metadata.permissions().mode()
                            == current.metadata.permissions().mode()
                })
            }) {
                match rustix::fs::fsync(&self.fd)
                    .map_err(Into::into)
                    .and_then(|()| after_publish())
                {
                    Ok(()) => {
                        remove_temporary = true;
                        return Ok(());
                    }
                    Err(error) => error,
                }
            } else {
                match displaced {
                    Ok(_) => {
                        FileChanged("the file changed while the update was in progress").into()
                    }
                    Err(error) => {
                        error.context("the file changed while the update was in progress")
                    }
                }
            };
            (|| {
                self.verify_staged_file(name, &staged, contents)?;
                before_rename(RenameStep::Restore);
                renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::EXCHANGE)?;
                rustix::fs::fsync(&self.fd)?;
                self.verify_staged_file(temporary, &staged, contents)
            })()
            .with_context(|| {
                format!(
                    "{failure:#}; inspect the recovery file at {}",
                    recovery_path.display()
                )
            })?;
            remove_temporary = true;
            Err(failure)
        })();

        if remove_temporary {
            self.clean_committed_backup(temporary);
        }
        result
    }

    fn verify_staged_file(
        &self,
        name: impl AsRef<OsStr>,
        metadata: &Metadata,
        contents: &[u8],
    ) -> Result<()> {
        ensure!(
            self.read(name)?
                .is_some_and(|file| file.is_staged_file(metadata, contents)),
            "the replacement was edited or replaced"
        );
        Ok(())
    }

    pub fn lock(&self) -> Result<File> {
        const NAME: &str = "lock";
        let path = self.path.join(NAME);
        let flags = file_flags() | OFlags::RDWR;
        let open_existing = || openat(&self.fd, NAME, flags, Mode::empty());
        let fd = match open_existing() {
            // On macOS, concurrent creation without EXCL can return ENOENT.
            Err(rustix::io::Errno::NOENT) => match openat(
                &self.fd,
                NAME,
                flags | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            ) {
                Err(rustix::io::Errno::EXIST) => open_existing(),
                result => result,
            },
            result => result,
        };
        let lock = fd
            .map(File::from)
            .with_context(|| format!("open {}", path.display()))?;

        ensure!(
            lock.metadata()?.is_file(),
            "{} is not a regular file",
            path.display()
        );
        lock.lock()
            .with_context(|| format!("lock {}", path.display()))?;
        Ok(lock)
    }

    pub fn lock_directory(&self) -> Result<File> {
        // Open a separate description so dropping this guard releases the lock.
        let lock = File::from(openat(&self.fd, ".", directory_flags(), Mode::empty())?);
        lock.lock()
            .with_context(|| format!("lock {}", self.path.display()))?;
        Ok(lock)
    }

    pub fn entry_type(&self, name: &str) -> Result<FileType> {
        let stat = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
            .with_context(|| format!("inspect {}", self.path.join(name).display()))?;
        Ok(FileType::from_raw_mode(stat.st_mode))
    }

    pub fn names(&self) -> Result<Vec<String>> {
        let names = Dir::read_from(&self.fd)?
            .filter_map(|entry| match entry {
                Ok(entry) => entry
                    .file_name()
                    .to_str()
                    .ok()
                    .map(|name| Ok(name.to_owned())),
                Err(error) => Some(Err(io::Error::from(error))),
            })
            .collect::<io::Result<_>>()
            .with_context(|| format!("list {}", self.path.display()))?;
        Ok(names)
    }
}

fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn file_flags() -> OFlags {
    OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC
}

fn replacement_name(operation: Uuid) -> String {
    format!(".ark-{operation}.tmp")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;

    fn editor_save(root: &Path, contents: &[u8]) {
        let staged = root.join("editor-staged");
        fs::write(&staged, contents).unwrap();
        fs::rename(staged, root.join("target")).unwrap();
    }

    #[test]
    fn a_save_after_the_final_comparison_is_restored() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        editor_save(root, b"basis");
        let directory = Directory::open(root).unwrap();
        let error = directory
            .replace_file(
                OsStr::new("target"),
                Some(b"basis"),
                b"proposal",
                "staged",
                None,
                || Ok(()),
                |step| {
                    if step == RenameStep::Publish {
                        editor_save(root, b"user edit");
                    }
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("changed"));
        assert_eq!(fs::read(root.join("target")).unwrap(), b"user edit");
        assert!(!root.join("staged").exists());
    }

    #[test]
    fn a_save_after_the_absence_check_is_preserved() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let directory = Directory::open(root).unwrap();
        let error = directory
            .replace_file(
                OsStr::new("target"),
                None,
                b"proposal",
                "staged",
                None,
                || Ok(()),
                |_| editor_save(root, b"user edit"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("created"));
        assert!(error.is::<FileChanged>());
        assert_eq!(fs::read(root.join("target")).unwrap(), b"user edit");
        assert!(!root.join("staged").exists());
    }

    #[test]
    fn the_recovery_file_preserves_a_save_during_rollback() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        editor_save(&root, b"basis");
        let directory = Directory::open(&root).unwrap();
        let operation = Uuid::new_v4();
        let staged = replacement_name(operation);
        let error = directory
            .replace_file(
                OsStr::new("target"),
                Some(b"basis"),
                b"proposal",
                &staged,
                None,
                || Ok(()),
                |step| {
                    let contents: &[u8] = match step {
                        RenameStep::Publish => b"first editor save",
                        RenameStep::Restore => b"second editor save",
                    };
                    editor_save(&root, contents);
                },
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(root.join(&staged).to_str().unwrap())
        );
        assert_eq!(fs::read(root.join("target")).unwrap(), b"first editor save");
        assert_eq!(fs::read(root.join(&staged)).unwrap(), b"second editor save");
        assert!(directory.ensure_no_recovery(operation).is_err());
    }

    #[test]
    fn a_symlink_created_during_publication_is_restored_without_following_it() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        editor_save(root, b"basis");
        fs::write(root.join("external"), b"external").unwrap();
        let directory = Directory::open(root).unwrap();
        let error = directory
            .replace_file(
                OsStr::new("target"),
                Some(b"basis"),
                b"proposal",
                "staged",
                None,
                || Ok(()),
                |step| {
                    if step == RenameStep::Publish {
                        symlink("external", root.join("editor-staged")).unwrap();
                        fs::rename(root.join("editor-staged"), root.join("target")).unwrap();
                    }
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("changed"));
        assert_eq!(
            fs::read_link(root.join("target")).unwrap(),
            Path::new("external")
        );
        assert_eq!(fs::read(root.join("external")).unwrap(), b"external");
        assert!(!root.join("staged").exists());
    }

    #[test]
    fn a_failed_follow_up_restores_the_original_file_or_its_absence() {
        for original in [None, Some(b"original".as_slice())] {
            let project = tempfile::tempdir().unwrap();
            let root = project.path();
            if let Some(original) = original {
                editor_save(root, original);
            }
            let directory = Directory::open(root).unwrap();
            let error = directory
                .replace_then("target", original, b"new", || {
                    assert_eq!(fs::read(root.join("target")).unwrap(), b"new");
                    Err(anyhow!("follow-up failed"))
                })
                .unwrap_err();
            assert!(format!("{error:#}").contains("follow-up failed"));
            assert_eq!(
                directory.read("target").unwrap().map(|file| file.contents),
                original.map(<[u8]>::to_vec),
            );
        }
    }

    #[test]
    fn a_failed_follow_up_restores_a_removed_file() {
        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        editor_save(root, b"original");
        let directory = Directory::open(root).unwrap();
        let error = directory
            .remove_then("target", b"original", || {
                assert!(!root.join("target").exists());
                Err(anyhow!("follow-up failed"))
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("follow-up failed"));
        assert_eq!(fs::read(root.join("target")).unwrap(), b"original");
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }
}
