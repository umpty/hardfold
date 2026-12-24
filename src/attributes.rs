use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::os::fd::OwnedFd;

use rustix::fs::{Stat, fgetxattr, flistxattr, fstat};
use rustix::io::Errno;

use crate::acl;
use crate::file::Stamp;

/// The longest list of names and the longest value of an extended attribute
/// that is read.
const MAX_ATTRIBUTE: usize = 64 * 1024 * 1024;

/// Extended attributes that the system writes by itself and that say nothing
/// about the file: which program made it, and when it was last opened.
const IGNORED: [&[u8]; 2] = [b"com.apple.provenance", b"com.apple.lastuseddate#PS"];

/// Everything besides content, name and dates that a file has and that hard
/// links share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attributes {
    owner: (u32, u32),
    mode: u32,
    flags: u32,
    access: Option<Vec<u8>>,
    extended: BTreeMap<Vec<u8>, blake3::Hash>,
}

/// The first attribute in which two files differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Difference {
    FileSystem,
    Owner,
    Permissions,
    Flags,
    AccessControlList,
    ExtendedAttributes,
    ModificationTime,
}

impl fmt::Display for Difference {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::FileSystem => "file system",
            Self::Owner => "owner",
            Self::Permissions => "permissions",
            Self::Flags => "flags",
            Self::AccessControlList => "access control list",
            Self::ExtendedAttributes => "extended attributes",
            Self::ModificationTime => "modification time",
        })
    }
}

impl Attributes {
    pub(crate) fn read(file: &OwnedFd) -> io::Result<Self> {
        let stat = fstat(file)?;
        let stamp = Stamp::from(&stat);
        Ok(Self {
            owner: stamp.owner,
            mode: stamp.mode,
            flags: flags(&stat),
            access: acl::read(file)?,
            extended: extended(file)?,
        })
    }

    pub(crate) fn difference(&self, other: &Self) -> Option<Difference> {
        [
            (self.owner == other.owner, Difference::Owner),
            (self.mode == other.mode, Difference::Permissions),
            (self.flags == other.flags, Difference::Flags),
            (self.access == other.access, Difference::AccessControlList),
            (
                self.extended == other.extended,
                Difference::ExtendedAttributes,
            ),
        ]
        .into_iter()
        .find_map(|(is_equal, difference)| (!is_equal).then_some(difference))
    }
}

/// Without `UF_COMPRESSED` and `UF_TRACKED`, which describe how the file is
/// stored and not what the user asked for.
#[cfg(target_os = "macos")]
fn flags(stat: &Stat) -> u32 {
    stat.st_flags & !0x60
}

/// Linux keeps flags such as immutable outside the file status. A file that has
/// one of them cannot be linked or replaced, and the kernel reports that.
#[cfg(target_os = "linux")]
fn flags(_: &Stat) -> u32 {
    0
}

fn extended(file: &OwnedFd) -> io::Result<BTreeMap<Vec<u8>, blake3::Hash>> {
    let names = read_growing(|buffer| flistxattr(file, buffer))?.unwrap_or_default();
    let mut attributes = BTreeMap::new();
    for name in names.split(|byte| *byte == 0) {
        if name.is_empty() || IGNORED.contains(&name) {
            continue;
        }
        // An attribute that was removed since the list was read does not count.
        if let Some(value) = read_growing(|buffer| fgetxattr(file, name, buffer))? {
            attributes.insert(name.to_vec(), blake3::hash(&value));
        }
    }
    Ok(attributes)
}

/// Calls `read` with a larger buffer until the result fits. Returns nothing
/// when the file system has no such attribute.
fn read_growing(
    read: impl Fn(&mut [u8]) -> rustix::io::Result<usize>,
) -> io::Result<Option<Vec<u8>>> {
    let mut buffer = vec![0; 256];
    loop {
        match read(&mut buffer) {
            Ok(length) => {
                buffer.truncate(length);
                return Ok(Some(buffer));
            }
            Err(Errno::RANGE) if buffer.len() < MAX_ATTRIBUTE => {
                buffer = vec![0; buffer.len() * 4];
            }
            Err(Errno::NODATA | Errno::NOTSUP) => return Ok(None),
            #[cfg(target_os = "macos")]
            Err(Errno::NOATTR) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
}
