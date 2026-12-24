//! Temporary links, and what remains of them after a run that was killed.
//!
//! While a run replaces a file, a second name stands next to it. When the run is
//! killed at that moment the name remains, and holds one of three files: the kept
//! one, the replaced one, or a version that somebody saved in that instant. The
//! last one belongs back in its place, so the name of a temporary link tells the
//! three apart, and which file it was made for.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, FlockOperation, flock, unlinkat};
use rustix::io::Errno;

use crate::file::{Copy, FilePath, Stamp};
use crate::opened::{Comparer, Opened};
use crate::problem::{Note, Problem};
use crate::progress::Progress;
use crate::scan::Entry;

const PREFIX: &str = ".hardfold-";

/// Makes names for temporary links. No run uses a name twice, and no two runs use
/// the same.
#[derive(Debug)]
pub(crate) struct Names {
    run: u64,
    next: AtomicU64,
}

impl Names {
    pub(crate) fn new() -> Self {
        Self {
            run: RandomState::new().hash_one(()),
            next: AtomicU64::new(0),
        }
    }

    /// A name for a link to `kept`, made to replace `replaced`, which is called
    /// `name`.
    pub(crate) fn next(&self, kept: &Stamp, replaced: &Stamp, name: &OsStr) -> String {
        let (run, number) = (self.run, self.next.fetch_add(1, Ordering::Relaxed));
        let (kept, replaced, name) = (kept.inode, replaced.inode, fingerprint(name));
        format!("{PREFIX}{run:016x}-{number:x}-{kept:x}-{replaced:x}-{name:016x}")
    }
}

/// What the name of a temporary link tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Label {
    kept: u64,
    replaced: u64,
    name: u64,
}

impl Label {
    fn read(name: &OsStr) -> Option<Self> {
        let name = name.to_str()?.strip_prefix(PREFIX)?;
        let mut numbers = name.split('-').map(|part| {
            let is_number = part.bytes().all(|byte| byte.is_ascii_hexdigit());
            is_number.then(|| u64::from_str_radix(part, 16).ok())?
        });
        let [_run, _number, kept, replaced, name] = std::array::from_fn(|_| numbers.next()?);
        numbers.next().is_none().then_some(Self {
            kept: kept?,
            replaced: replaced?,
            name: name?,
        })
    }
}

pub(crate) fn is_temporary(name: &OsStr) -> bool {
    Label::read(name).is_some()
}

fn fingerprint(name: &OsStr) -> u64 {
    let hash = blake3::hash(name.as_bytes());
    hash.as_bytes()[..8]
        .iter()
        .fold(0, |number, byte| number << 8 | u64::from(*byte))
}

/// A leftover whose content is also in `target`.
#[derive(Debug, Clone)]
pub struct Redundant {
    pub path: FilePath,
    pub target: FilePath,
    /// The space that removing it frees.
    pub freed: u64,
    stamp: Stamp,
}

/// What is known about the temporary links that a scan found.
#[derive(Debug, Default)]
pub struct Checked {
    pub redundant: Vec<Redundant>,
    pub notes: Vec<Note>,
    pub problems: Vec<Problem>,
}

/// Finds out which of `leftovers` can go. One whose content is not where it
/// belongs is a problem, because it may be the only place that holds what somebody
/// saved.
pub fn check(leftovers: &[Entry], entries: &[Entry], progress: &Progress) -> Checked {
    let mut checked = Checked::default();
    let mut kept: HashMap<(u64, u64), Option<&FilePath>> = leftovers
        .iter()
        .filter_map(|leftover| {
            let label = Label::read(&leftover.path.name)?;
            Some(((leftover.stamp.device, label.kept), None))
        })
        .collect();
    for entry in entries {
        if let Some(name) = kept.get_mut(&entry.stamp.id()) {
            name.get_or_insert(&entry.path);
        }
    }
    let mut comparer = Comparer::new();
    for leftover in leftovers {
        let path = || leftover.path.to_path_buf();
        match is_in_use(&leftover.path) {
            Ok(false) => {}
            Ok(true) => {
                checked.notes.push(Note::InUse(path()));
                continue;
            }
            Err(source) => {
                let path = path();
                checked.problems.push(Problem::Remove { path, source });
                continue;
            }
        }
        match find_target(leftover, &kept, &mut comparer, progress) {
            Ok(Found::Redundant(redundant)) => checked.redundant.push(redundant),
            Ok(Found::Unique { replaced }) => checked.problems.push(Problem::Unique {
                path: path(),
                replaced: replaced.map(|path| path.to_path_buf()),
            }),
            // Another run was faster.
            Err(_) if is_gone(&leftover.path) => {}
            Err(problem) => checked.problems.push(problem),
        }
    }
    checked
}

/// A run holds a lock on the directory for as long as its temporary link is there.
/// The lock is gone when the run is, also when that ran in another container.
pub(crate) fn is_in_use(path: &FilePath) -> io::Result<bool> {
    let directory = path.open_directory()?;
    match flock(&directory, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(false),
        Err(Errno::WOULDBLOCK) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn is_gone(path: &FilePath) -> bool {
    path.copy()
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

enum Found {
    Redundant(Redundant),
    Unique { replaced: Option<FilePath> },
}

fn find_target(
    leftover: &Entry,
    kept: &HashMap<(u64, u64), Option<&FilePath>>,
    comparer: &mut Comparer,
    progress: &Progress,
) -> Result<Found, Problem> {
    let Some(label) = Label::read(&leftover.path.name) else {
        return Ok(Found::Unique { replaced: None });
    };
    let replaced = made_for(leftover, label).map_err(|source| Problem::Read {
        path: leftover.path.to_path_buf(),
        source,
    })?;
    // A version that somebody saved is neither of the two files that the run knew.
    // Only the file it was made for may stand in for it.
    let is_known = [label.kept, label.replaced].contains(&leftover.stamp.inode);
    let kept = kept.get(&(leftover.stamp.device, label.kept)).copied();
    let kept = kept.flatten().filter(|_| is_known);
    for target in replaced.iter().chain(kept) {
        if has_content_of(target, leftover, comparer, progress)? {
            let is_last_name =
                leftover.links == 1 && target.copy().is_ok_and(|target| target.links > 0);
            return Ok(Found::Redundant(Redundant {
                path: leftover.path.clone(),
                target: target.clone(),
                freed: if is_last_name { leftover.space } else { 0 },
                stamp: leftover.stamp,
            }));
        }
    }
    Ok(Found::Unique { replaced })
}

/// The file whose place the temporary link was made to take.
fn made_for(leftover: &Entry, label: Label) -> io::Result<Option<FilePath>> {
    for child in fs::read_dir(leftover.path.directory_or_current())? {
        let name: OsString = child?.file_name();
        if fingerprint(&name) == label.name {
            let directory = Arc::clone(&leftover.path.directory);
            return Ok(Some(FilePath::new(directory, name)));
        }
    }
    Ok(None)
}

fn has_content_of(
    target: &FilePath,
    leftover: &Entry,
    comparer: &mut Comparer,
    progress: &Progress,
) -> Result<bool, Problem> {
    let leftover = Copy::from(leftover.clone());
    let leftover = Opened::new(&leftover)?;
    // What cannot be read is not known to have the content.
    let Ok(target) = target.copy() else {
        return Ok(false);
    };
    let Ok(target) = Opened::new(&target) else {
        return Ok(false);
    };
    if leftover.stamp.is_same_file(&target.stamp) {
        return Ok(true);
    }
    Ok(comparer.is_equal(&leftover, &target, progress, &|| false)? == Some(true))
}

pub(crate) enum Removed {
    Yes,
    /// Another run was faster.
    Before,
    /// It was asked to stop.
    No,
}

impl Redundant {
    /// Removes the leftover when its content is still in the target.
    pub(crate) fn remove(
        &self,
        progress: &Progress,
        should_stop: &impl Fn() -> bool,
    ) -> Result<Removed, Problem> {
        match self.remove_checked(progress, should_stop) {
            Err(_) if is_gone(&self.path) => Ok(Removed::Before),
            result => result,
        }
    }

    fn remove_checked(
        &self,
        progress: &Progress,
        should_stop: &impl Fn() -> bool,
    ) -> Result<Removed, Problem> {
        let changed = || Problem::Changed {
            path: self.path.to_path_buf(),
        };
        // Linking the other files may have added or removed a link to either.
        let leftover = self.path.copy().map_err(|_| changed())?;
        if !leftover.stamp.is_same_except_links(&self.stamp) {
            return Err(changed());
        }
        let target = self.target.copy().map_err(|_| changed())?;
        let leftover = Opened::new(&leftover)?;
        let target = Opened::new(&target)?.synced()?;
        let is_same_file = leftover.stamp.is_same_file(&target.stamp);
        if !is_same_file {
            match Comparer::new().is_equal(&leftover, &target, progress, should_stop)? {
                Some(true) => {}
                Some(false) => return Err(changed()),
                None => return Ok(Removed::No),
            }
        }
        let is_expected = (is_same_file || leftover.is_untouched() && target.is_untouched())
            && leftover.is_named(&leftover.directory, &self.path.name)
            && target.is_named(&target.directory, &self.target.name);
        if !is_expected {
            return Err(changed());
        }
        match unlinkat(&leftover.directory, &self.path.name, AtFlags::empty()) {
            Ok(()) => Ok(Removed::Yes),
            Err(error) => Err(Problem::Remove {
                path: self.path.to_path_buf(),
                source: error.into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_wrote() {
        let directory = tempfile::TempDir::new().unwrap();
        let stamp = |name: &str| {
            let path = directory.path().join(name);
            fs::write(&path, name).unwrap();
            Stamp::from(&fs::metadata(path).unwrap())
        };
        let (kept, replaced) = (stamp("kept"), stamp("replaced"));
        let names = Names::new();
        let name = names.next(&kept, &replaced, OsStr::new("replaced"));
        let label = Label {
            kept: kept.inode,
            replaced: replaced.inode,
            name: fingerprint(OsStr::new("replaced")),
        };
        assert_eq!(Label::read(OsStr::new(&name)), Some(label));
        assert_ne!(name, names.next(&kept, &replaced, OsStr::new("replaced")));
    }

    #[test]
    fn knows_its_own_names_only() {
        for other in [
            "file",
            ".hardfold",
            ".hardfold-",
            ".hardfold-notes",
            ".hardfold-1-2",
            ".hardfold-1-2-3-4",
            ".hardfold-1-2-3-4-",
            ".hardfold-1-2-3-4-5-6",
            ".hardfold-1-2-3-4-5.txt",
            ".hardfold-1-2-3-+4-5",
            ".hardfold-1-2-3-4-11111111111111111",
        ] {
            assert!(!is_temporary(OsStr::new(other)), "{other}");
        }
        assert!(is_temporary(OsStr::new(".hardfold-1-2-3-4-5")));
    }
}
