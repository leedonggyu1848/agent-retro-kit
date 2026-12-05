use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, ensure};
use rustix::fs::{AtFlags, Dir, Mode, OFlags, RenameFlags, open, openat, renameat_with};
use rustix::io::Errno;
use uuid::Uuid;

pub struct Directory {
    fd: OwnedFd,
    path: PathBuf,
}

pub struct Snapshot {
    pub contents: Vec<u8>,
    metadata: Metadata,
}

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
        let name = name.as_ref();
        let path = self.path.join(name);
        let fd = match openat(&self.fd, name, directory_flags(), Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                match rustix::fs::mkdirat(&self.fd, name, Mode::from_raw_mode(0o755)) {
                    Ok(()) => rustix::fs::fsync(&self.fd)
                        .with_context(|| format!("sync {}", self.path.display()))?,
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
            Ok(fd) => Ok(Some(Self { fd, path })),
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
        let name = name.as_ref();
        self.child(name, true)?
            .with_context(|| format!("create {}", self.path.join(name).display()))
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

    pub fn replace(
        &self,
        name: impl AsRef<OsStr>,
        expected: Option<&[u8]>,
        contents: &[u8],
    ) -> Result<()> {
        self.replace_tracked(name, expected, contents, Uuid::new_v4())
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
            |_| {},
        )
        .with_context(|| format!("update {}", self.path.join(name).display()))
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

    fn replace_file(
        &self,
        name: &OsStr,
        expected: Option<&[u8]>,
        contents: &[u8],
        temporary: &str,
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
                "the file changed or was deleted"
            );
            if let Some(current) = &current {
                file.set_permissions(current.metadata.permissions())?;
            }
            file.sync_all()?;

            before_rename(RenameStep::Publish);
            let Some(current) = current else {
                renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::NOREPLACE)
                    .map_err(|error| match error {
                        Errno::EXIST => {
                            anyhow!("the file was created while the update was in progress")
                        }
                        other => other.into(),
                    })?;
                remove_temporary = false;
                return Ok(rustix::fs::fsync(&self.fd)?);
            };

            let staged = file.metadata()?;
            renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::EXCHANGE).map_err(
                |error| match error {
                    Errno::NOENT => {
                        anyhow!("the file was deleted while the update was in progress")
                    }
                    other => other.into(),
                },
            )?;
            remove_temporary = false;

            let recovery_path = self.path.join(temporary);
            let displaced = self.read(temporary);
            if displaced.as_ref().is_ok_and(|snapshot| {
                snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.contents == current.contents
                        && snapshot.metadata.permissions().mode()
                            == current.metadata.permissions().mode()
                })
            }) {
                rustix::fs::fsync(&self.fd).with_context(|| {
                    format!(
                        "could not sync the update; the previous file remains at {}",
                        recovery_path.display()
                    )
                })?;
                remove_temporary = true;
                return Ok(());
            }

            let conflict = "the file changed while the update was in progress";
            (|| {
                self.verify_staged_file(name, &staged, contents)?;
                before_rename(RenameStep::Restore);
                renameat_with(&self.fd, temporary, &self.fd, name, RenameFlags::EXCHANGE)?;
                rustix::fs::fsync(&self.fd)?;
                self.verify_staged_file(temporary, &staged, contents)
            })()
            .with_context(|| {
                format!(
                    "{conflict}; inspect the recovery file at {}",
                    recovery_path.display()
                )
            })?;
            remove_temporary = true;
            Err(anyhow!(conflict))
        })();

        if remove_temporary {
            let cleanup = rustix::fs::unlinkat(&self.fd, temporary, AtFlags::empty())
                .and_then(|()| rustix::fs::fsync(&self.fd));
            if result.is_ok() {
                cleanup.with_context(|| {
                    format!(
                        "complete replacement at {}",
                        self.path.join(temporary).display()
                    )
                })?;
            }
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
            .replace_file(OsStr::new("target"), None, b"proposal", "staged", |_| {
                editor_save(root, b"user edit");
            })
            .unwrap_err();
        assert!(error.to_string().contains("created"));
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
}
