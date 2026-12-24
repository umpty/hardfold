//! Finds and removes the temporary links that a killed run left behind.
//!
//! While a run replaces a file, a second name stands next to it. When the run is
//! killed at that moment, the name remains, and holds either the kept file or the
//! replaced one. Its content is then also in a file next to it, unless somebody
//! wrote to one of the two just then. So a leftover is removed only after its
//! content was found under another name.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;

use rustix::fs::{AtFlags, unlinkat};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};

use crate::attributes::Attributes;
use crate::file::{Copy, FilePath, Stamp};
use crate::opened::{Comparer, Opened};
use crate::problem::Problem;
use crate::progress::Progress;
use crate::scan::{Entry, entry};

const PREFIX: &str = ".hardfold-";

/// The name of a temporary link that this process makes.
pub(crate) fn name(attempt: u32) -> String {
    format!("{PREFIX}{}-{attempt}", std::process::id())
}

/// Who made a file with a name like that of a temporary link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Maker {
    Running,
    Gone,
}

/// Returns nothing when `name` is not that of a temporary link.
pub(crate) fn maker(name: &OsStr) -> Option<Maker> {
    let numbers = name.as_bytes().strip_prefix(PREFIX.as_bytes())?;
    let (process, attempt) = std::str::from_utf8(numbers).ok()?.split_once('-')?;
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number(process) || !is_number(attempt) || attempt.is_empty() {
        return None;
    }
    let process = Pid::from_raw(process.parse().ok()?)?;
    // This process has made none yet, so its own number was used before.
    let is_gone =
        process == rustix::process::getpid() || test_kill_process(process) == Err(Errno::SRCH);
    Some(if is_gone { Maker::Gone } else { Maker::Running })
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

/// Looks for another name of the content of every leftover. One without is a
/// problem, because it may be the only place that holds what somebody wrote.
pub fn redundant(
    leftovers: &[Entry],
    entries: &[Entry],
    progress: &Progress,
) -> (Vec<Redundant>, Vec<Problem>) {
    let mut names: HashMap<_, _> = leftovers
        .iter()
        .map(|leftover| (leftover.stamp.id(), None))
        .collect();
    for entry in entries {
        if let Some(name) = names.get_mut(&entry.stamp.id()) {
            name.get_or_insert(&entry.path);
        }
    }
    let mut comparer = Comparer::new();
    let (mut redundant, mut problems) = (Vec::new(), Vec::new());
    for leftover in leftovers {
        let found = match names.get(&leftover.stamp.id()) {
            Some(Some(path)) => Ok(Some(((*path).clone(), 0))),
            _ => same_content_beside(leftover, &mut comparer, progress).map(|path| {
                let freed = if leftover.links == 1 {
                    leftover.stamp.size
                } else {
                    0
                };
                path.map(|path| (path, freed))
            }),
        };
        match found {
            Ok(Some((target, freed))) => redundant.push(Redundant {
                path: leftover.path.clone(),
                target,
                freed,
                stamp: leftover.stamp,
            }),
            Ok(None) => problems.push(Problem::Unique {
                path: leftover.path.to_path_buf(),
            }),
            Err(problem) => problems.push(problem),
        }
    }
    (redundant, problems)
}

/// A file in the same directory that a hard link could replace the leftover by.
fn same_content_beside(
    leftover: &Entry,
    comparer: &mut Comparer,
    progress: &Progress,
) -> Result<Option<FilePath>, Problem> {
    let read_error = |source| Problem::Read {
        path: leftover.path.to_path_buf(),
        source,
    };
    let copy = Copy::from(leftover.clone());
    let opened = Opened::new(&copy)?;
    let attributes = Attributes::read(&opened.file).map_err(read_error)?;
    for beside in beside(leftover).map_err(read_error)? {
        let beside = Copy::from(beside);
        // What cannot be read is not known to have the content.
        let Ok(other) = Opened::new(&beside) else {
            continue;
        };
        if Attributes::read(&other.file).is_ok_and(|other| other == attributes)
            && comparer.is_equal(&opened, &other, progress, &|| false)? == Some(true)
        {
            return Ok(beside.paths.into_iter().next());
        }
    }
    Ok(None)
}

/// The files in the directory of the leftover that have its size, by name.
fn beside(leftover: &Entry) -> io::Result<Vec<Entry>> {
    let directory = &leftover.path.directory;
    let mut found = Vec::new();
    for child in fs::read_dir(leftover.path.directory_or_current())? {
        let child = child?;
        let name = child.file_name();
        if maker(&name).is_some() {
            continue;
        }
        let Ok(metadata) = child.metadata() else {
            continue;
        };
        if metadata.is_file() && metadata.len() == leftover.stamp.size {
            let path = FilePath::new(Arc::clone(directory), name);
            found.push(entry(path, &metadata));
        }
    }
    found.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

impl Redundant {
    /// Removes the leftover when its content is still in the target. Returns
    /// whether it did, which it did not when it was asked to stop.
    pub(crate) fn remove(
        &self,
        progress: &Progress,
        should_stop: &impl Fn() -> bool,
    ) -> Result<bool, Problem> {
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
        if !leftover.stamp.is_same_file(&target.stamp) {
            match Comparer::new().is_equal(&leftover, &target, progress, should_stop)? {
                Some(true) => {}
                Some(false) => return Err(changed()),
                None => return Ok(false),
            }
        }
        let is_expected = leftover.is_untouched()
            && target.is_untouched()
            && leftover.is_named(&leftover.directory, &self.path.name)
            && target.is_named(&target.directory, &self.target.name);
        if !is_expected {
            return Err(changed());
        }
        match unlinkat(&leftover.directory, &self.path.name, AtFlags::empty()) {
            Ok(()) => Ok(true),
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
    fn knows_its_own_names_only() {
        for other in [
            "file",
            ".hardfold",
            ".hardfold-",
            ".hardfold-notes",
            ".hardfold-1",
            ".hardfold-1-",
            ".hardfold--1",
            ".hardfold-0-1",
            ".hardfold-1-2.txt",
            ".hardfold-99999999999-1",
        ] {
            assert_eq!(maker(OsStr::new(other)), None, "{other}");
        }
    }

    #[test]
    fn tells_a_running_maker_from_one_that_is_gone() {
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let of_child = format!("{PREFIX}{}-0", child.id());
        assert_eq!(maker(OsStr::new(&of_child)), Some(Maker::Running));
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(maker(OsStr::new(&of_child)), Some(Maker::Gone));
        assert_eq!(maker(OsStr::new(&name(3))), Some(Maker::Gone));
        assert_eq!(maker(OsStr::new(".hardfold-1-0")), Some(Maker::Running));
    }
}
