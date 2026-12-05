use std::ffi::OsStr;
use std::fs::{File, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Dir, Mode, OFlags, open, openat};
use uuid::Uuid;

pub struct Directory {
    fd: OwnedFd,
    path: PathBuf,
}

pub struct Snapshot {
    pub contents: Vec<u8>,
    permissions: Permissions,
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
        Ok(Some(Snapshot {
            contents,
            permissions: metadata.permissions(),
        }))
    }

    pub fn replace(
        &self,
        name: impl AsRef<OsStr>,
        expected: Option<&[u8]>,
        contents: &[u8],
    ) -> Result<()> {
        let name = name.as_ref();
        self.replace_file(name, expected, contents)
            .with_context(|| format!("update {}", self.path.join(name).display()))
    }

    fn replace_file(&self, name: &OsStr, expected: Option<&[u8]>, contents: &[u8]) -> Result<()> {
        let temporary = format!(".ark-{}.tmp", Uuid::new_v4());
        let file = openat(
            &self.fd,
            temporary.as_str(),
            file_flags() | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::RUSR | Mode::WUSR,
        )?;

        let result = (|| {
            let mut file = File::from(file);
            file.write_all(contents)?;
            file.sync_all()?;

            let current = self.read(name)?;
            let current_contents = current
                .as_ref()
                .map(|snapshot| snapshot.contents.as_slice());
            ensure!(
                current_contents == expected,
                "the file changed or was deleted"
            );
            if let Some(current) = current {
                file.set_permissions(current.permissions)?;
            }

            rustix::fs::renameat(&self.fd, temporary.as_str(), &self.fd, name)?;
            Ok(rustix::fs::fsync(&self.fd)?)
        })();

        if result.is_err() {
            let _ =
                rustix::fs::unlinkat(&self.fd, temporary.as_str(), rustix::fs::AtFlags::empty());
        }
        result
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
