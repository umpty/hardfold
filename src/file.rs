use std::ffi::OsString;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustix::fs::{CWD, Mode, OFlags, Stat, fstat, openat};
use rustix::io::Errno;

use crate::problem::Problem;
use crate::scan::{Entry, entry};

/// A file name in a directory. Files of one directory share its path.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FilePath {
    pub(crate) directory: Arc<Path>,
    pub(crate) name: OsString,
}

impl FilePath {
    pub fn new(directory: Arc<Path>, name: OsString) -> Self {
        Self { directory, name }
    }

    pub fn to_path_buf(&self) -> PathBuf {
        self.directory.join(&self.name)
    }

    /// Opens the directory, so that later calls cannot be led elsewhere.
    pub(crate) fn open_directory(&self) -> io::Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(openat(
            CWD,
            self.directory_or_current(),
            flags,
            Mode::empty(),
        )?)
    }

    pub(crate) fn directory_or_current(&self) -> &Path {
        if self.directory.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &self.directory
        }
    }

    /// The file that has this name now.
    pub(crate) fn copy(&self) -> io::Result<Copy> {
        let metadata = std::fs::symlink_metadata(self.to_path_buf())?;
        Ok(entry(self.clone(), &metadata).into())
    }
}

/// What identifies one state of one file. Two equal stamps mean that neither
/// the content nor the metadata was touched in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified: (i64, i64),
    pub(crate) changed: (i64, i64),
    pub(crate) mode: u32,
    pub(crate) owner: (u32, u32),
}

impl Stamp {
    /// Tells files apart. Names of the same file have the same.
    pub(crate) fn id(&self) -> (u64, u64) {
        (self.device, self.inode)
    }

    pub(crate) fn is_same_file(&self, other: &Self) -> bool {
        self.id() == other.id()
    }

    /// Like equality, but accepts the new change time that adding or removing
    /// a link causes.
    pub(crate) fn is_same_except_links(&self, other: &Self) -> bool {
        *self
            == Self {
                changed: self.changed,
                ..*other
            }
    }
}

impl From<&std::fs::Metadata> for Stamp {
    fn from(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
            owner: (metadata.uid(), metadata.gid()),
        }
    }
}

impl From<&Stat> for Stamp {
    fn from(stat: &Stat) -> Self {
        Self {
            device: device(stat),
            inode: stat.st_ino,
            size: stat.st_size.cast_unsigned(),
            modified: (stat.st_mtime, nanoseconds(stat.st_mtime_nsec)),
            changed: (stat.st_ctime, nanoseconds(stat.st_ctime_nsec)),
            mode: widen(stat.st_mode),
            owner: (stat.st_uid, stat.st_gid),
        }
    }
}

/// The type of the mode differs per platform.
fn widen(mode: impl Into<u32>) -> u32 {
    mode.into()
}

/// The same widening as in the standard library, so that both compare equal.
#[cfg(target_os = "macos")]
fn device(stat: &Stat) -> u64 {
    i64::from(stat.st_dev).cast_unsigned()
}

#[cfg(target_os = "linux")]
fn device(stat: &Stat) -> u64 {
    stat.st_dev
}

#[cfg(target_os = "macos")]
fn nanoseconds(value: i64) -> i64 {
    value
}

#[cfg(target_os = "linux")]
fn nanoseconds(value: u64) -> i64 {
    value.cast_signed()
}

/// One file on disk with every name it was found under.
#[derive(Debug, Clone)]
pub struct Copy {
    pub paths: Vec<FilePath>,
    pub stamp: Stamp,
    /// How many names the file has in total, also outside the scanned paths.
    pub links: u64,
    /// How many of the links are temporary ones that the scan found.
    pub(crate) temporary: u64,
    /// The space it takes on the disk, and no more than its size.
    pub space: u64,
}

impl From<Entry> for Copy {
    fn from(entry: Entry) -> Self {
        Self {
            paths: vec![entry.path],
            stamp: entry.stamp,
            links: entry.links,
            temporary: entry.temporary,
            space: entry.space,
        }
    }
}

impl Copy {
    pub(crate) fn has_names_elsewhere(&self) -> bool {
        self.lasting_links() > self.paths.len() as u64
    }

    pub(crate) fn lasting_links(&self) -> u64 {
        self.links.saturating_sub(self.temporary)
    }

    /// The space that replacing every known name frees.
    pub(crate) fn freed(&self) -> u64 {
        if self.has_names_elsewhere() {
            0
        } else {
            self.space
        }
    }

    /// The space that replacing the name at `index` frees when the names are
    /// replaced in order.
    pub(crate) fn freed_by(&self, index: usize) -> u64 {
        if index + 1 == self.paths.len() {
            self.freed()
        } else {
            0
        }
    }

    /// Opens the file and makes sure it is still the one that was scanned. Another
    /// run may have added or removed a link since.
    pub(crate) fn open(&self) -> Result<OwnedFd, Problem> {
        let path = self.paths[0].to_path_buf();
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match openat(CWD, &path, flags, Mode::empty()) {
            Ok(file) => file,
            Err(Errno::NOENT | Errno::LOOP) => return Err(self.changed()),
            Err(error) => {
                let source = error.into();
                return Err(Problem::Read { path, source });
            }
        };
        match current_stamp(&file) {
            Ok(stamp) if stamp.is_same_except_links(&self.stamp) => Ok(file),
            Ok(_) => Err(self.changed()),
            Err(source) => Err(Problem::Read { path, source }),
        }
    }

    pub(crate) fn changed(&self) -> Problem {
        Problem::Changed {
            path: self.paths[0].to_path_buf(),
        }
    }
}

pub(crate) fn current_stamp(file: &OwnedFd) -> io::Result<Stamp> {
    Ok(Stamp::from(&fstat(file)?))
}
