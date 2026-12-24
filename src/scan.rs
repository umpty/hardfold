//! Lists the regular files below the named paths.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, DirEntry, Metadata};
use std::io;
use std::num::NonZeroUsize;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::file::{FilePath, Stamp};
use crate::leftover::is_temporary;
use crate::parallel;
use crate::pattern::Pattern;
use crate::problem::{Note, Problem};
use crate::progress::Progress;

/// Which files to list.
#[derive(Debug, Clone)]
pub struct Filter {
    /// Smaller files are left out.
    pub min_size: u64,
    /// Files and directories with a matching name are left out. A named path
    /// itself is always included.
    pub exclude: Vec<Pattern>,
}

/// One name of one file.
#[derive(Debug, Clone)]
pub struct Entry {
    pub path: FilePath,
    pub stamp: Stamp,
    pub links: u64,
    /// How many of the links are temporary ones that the scan found.
    pub(crate) temporary: u64,
    /// The space it takes on the disk, and no more than its size.
    pub space: u64,
}

/// What a scan found, in no particular order.
#[derive(Debug, Default)]
pub struct Scan {
    pub entries: Vec<Entry>,
    /// Temporary links, by path.
    pub leftovers: Vec<Entry>,
    pub problems: Vec<Problem>,
    pub notes: Vec<Note>,
}

type DirectoryId = (u64, u64);

struct Directory {
    path: Arc<Path>,
    id: DirectoryId,
}

#[derive(Default)]
struct Listing {
    scan: Scan,
    directories: Vec<Directory>,
}

/// Lists every regular file in `roots` and below that passes `filter`.
///
/// Symbolic links are followed for the named paths only. File systems mounted
/// below a named path are not entered. A directory that is reached twice is
/// listed once.
///
/// # Errors
///
/// When one of `roots` itself cannot be read. Problems below them are in the
/// result.
pub fn scan(
    roots: &[PathBuf],
    filter: &Filter,
    threads: NonZeroUsize,
    progress: &Progress,
) -> Result<Scan, Problem> {
    let mut scan = Scan::default();
    let mut level = Vec::new();
    let mut files = Vec::new();
    for root in roots {
        let read_error = |source| Problem::Read {
            path: root.clone(),
            source,
        };
        let metadata = fs::metadata(root).map_err(read_error)?;
        if metadata.is_dir() {
            fs::read_dir(root).map_err(read_error)?;
            level.push(Directory {
                path: root.as_path().into(),
                id: (metadata.dev(), metadata.ino()),
            });
        } else {
            files.push(named_file(root).map_err(read_error)?);
        }
    }

    let mut visited = HashSet::new();
    while !level.is_empty() {
        level.retain(|directory| visited.insert(directory.id));
        let listings = parallel::map(
            threads,
            &level,
            || (),
            |(), directory| list(directory, filter, progress),
        );
        level.clear();
        for listing in listings {
            level.extend(listing.directories);
            scan.entries.extend(listing.scan.entries);
            scan.leftovers.extend(listing.scan.leftovers);
            scan.problems.extend(listing.scan.problems);
            scan.notes.extend(listing.scan.notes);
        }
    }

    let mut named = HashSet::new();
    for (parent, path, metadata) in files {
        let is_new = !visited.contains(&parent) && named.insert((parent, path.name.clone()));
        if is_new && metadata.size() >= filter.min_size {
            progress.add_files(1);
            scan.add(path, &metadata);
        }
    }
    scan.count_links_of_leftovers();
    Ok(scan)
}

impl Scan {
    fn add(&mut self, path: FilePath, metadata: &Metadata) {
        if is_only_in_cloud(metadata) {
            self.notes.push(Note::NotOnDisk(path.to_path_buf()));
        } else if is_temporary(&path.name) {
            self.leftovers.push(entry(path, metadata));
        } else {
            self.entries.push(entry(path, metadata));
        }
    }

    /// A temporary link does not stay, so it is not a name that a file has elsewhere.
    fn count_links_of_leftovers(&mut self) {
        self.leftovers.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let mut counts: HashMap<_, u64> = HashMap::new();
        for leftover in &self.leftovers {
            *counts.entry(leftover.stamp.id()).or_default() += 1;
        }
        for entry in &mut self.entries {
            if let Some(count) = counts.get(&entry.stamp.id()) {
                entry.temporary = *count;
            }
        }
    }
}

fn named_file(path: &Path) -> io::Result<(DirectoryId, FilePath, Metadata)> {
    let metadata = fs::symlink_metadata(path)?;
    let (true, Some(name)) = (metadata.is_file(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file or directory",
        ));
    };
    let path = FilePath::new(path.parent().unwrap_or(Path::new("")).into(), name.into());
    let parent = rustix::fs::fstat(path.open_directory()?)?;
    let parent = Stamp::from(&parent);
    Ok((parent.id(), path, metadata))
}

pub(crate) fn entry(path: FilePath, metadata: &Metadata) -> Entry {
    Entry {
        path,
        stamp: Stamp::from(metadata),
        links: metadata.nlink(),
        temporary: 0,
        space: metadata.size().min(metadata.blocks().saturating_mul(512)),
    }
}

fn list(directory: &Directory, filter: &Filter, progress: &Progress) -> Listing {
    let mut listing = Listing::default();
    let children = match fs::read_dir(&directory.path) {
        Ok(children) => children,
        // Removed since its parent was read, so it is no longer part of the tree.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return listing,
        Err(source) => {
            listing.scan.problems.push(Problem::Read {
                path: directory.path.to_path_buf(),
                source,
            });
            return listing;
        }
    };
    for child in children {
        let result = child.and_then(|child| add_child(&mut listing, directory, &child, filter));
        if let Err(source) = result {
            listing.scan.problems.push(Problem::Read {
                path: directory.path.to_path_buf(),
                source,
            });
        }
    }
    progress.add_files(listing.scan.entries.len());
    listing
}

fn add_child(
    listing: &mut Listing,
    directory: &Directory,
    child: &DirEntry,
    filter: &Filter,
) -> io::Result<()> {
    let name = child.file_name();
    let kind = child.file_type()?;
    if !(kind.is_file() || kind.is_dir()) || is_excluded(&name, filter) {
        return Ok(());
    }
    let metadata = match child.metadata() {
        Ok(metadata) => metadata,
        // Removed since the directory was read, so it is no longer part of the tree.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let on_other_file_system = metadata.dev() != directory.id.0;
    if metadata.is_dir() {
        let path = directory.path.join(name);
        if on_other_file_system || is_mount(&path) {
            listing.scan.notes.push(Note::OtherFileSystem(path));
        } else {
            listing.directories.push(Directory {
                path: path.into(),
                id: (metadata.dev(), metadata.ino()),
            });
        }
    } else if metadata.is_file() && metadata.size() >= filter.min_size {
        let path = FilePath::new(Arc::clone(&directory.path), name);
        if on_other_file_system {
            listing
                .scan
                .notes
                .push(Note::OtherFileSystem(path.to_path_buf()));
        } else {
            listing.scan.add(path, &metadata);
        }
    }
    Ok(())
}

/// Tells a directory that is mounted from the same file system, which a hard link
/// cannot leave either.
#[cfg(target_os = "linux")]
fn is_mount(path: &Path) -> bool {
    use rustix::fs::{AtFlags, CWD, StatxAttributes, StatxFlags, statx};
    statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::empty())
        .is_ok_and(|stat| stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT))
}

#[cfg(not(target_os = "linux"))]
fn is_mount(_: &Path) -> bool {
    false
}

fn is_excluded(name: &OsStr, filter: &Filter) -> bool {
    filter.exclude.iter().any(|pattern| pattern.matches(name))
}

#[cfg(target_os = "macos")]
fn is_only_in_cloud(metadata: &Metadata) -> bool {
    /// `SF_DATALESS` in `sys/stat.h`.
    const DATALESS: u32 = 0x4000_0000;
    std::os::macos::fs::MetadataExt::st_flags(metadata) & DATALESS != 0
}

#[cfg(not(target_os = "macos"))]
fn is_only_in_cloud(_: &Metadata) -> bool {
    false
}
