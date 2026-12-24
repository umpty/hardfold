//! Decides which files may share one hard link.

use std::collections::HashMap;
use std::io;
use std::num::NonZeroUsize;

use rustix::fs::{Access, AtFlags, CWD, accessat};
use rustix::io::Errno;

use crate::attributes::{Attributes, Difference};
use crate::file::{Copy, FilePath};
use crate::group::Group;
use crate::parallel;
use crate::problem::Problem;

/// Whether files with different modification times may be linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Times {
    MayDiffer,
    MustMatch,
}

/// Files that are equal in everything a hard link shares.
#[derive(Debug, Clone)]
pub struct Class {
    pub keep: Copy,
    pub duplicates: Vec<Copy>,
}

/// A file that has the content of `other` and still cannot share a link with it.
#[derive(Debug, Clone)]
pub struct Distinct {
    pub path: FilePath,
    pub other: FilePath,
    pub difference: Difference,
}

/// What linking would do.
#[derive(Debug, Default)]
pub struct Plan {
    /// Classes with at least one duplicate.
    pub classes: Vec<Class>,
    pub distinct: Vec<Distinct>,
    pub problems: Vec<Problem>,
}

impl Class {
    /// The space that linking frees. A duplicate that keeps a name outside the
    /// scanned paths frees nothing.
    pub fn reclaimable(&self) -> u64 {
        self.duplicates.iter().map(Copy::freed).sum()
    }
}

/// Splits every group into classes. Files that changed since the scan are left
/// out and reported.
pub fn plan(groups: &[Group], times: Times, threads: NonZeroUsize) -> Plan {
    let parts = parallel::map(threads, groups, || (), |(), group| split(group, times));
    let mut plan = Plan::default();
    for part in parts {
        plan.classes.extend(part.classes);
        plan.distinct.extend(part.distinct);
        plan.problems.extend(part.problems);
    }
    plan
}

fn split(group: &Group, times: Times) -> Plan {
    let mut plan = Plan::default();
    let mut classes: Vec<(Attributes, Class)> = Vec::new();
    let mut known: HashMap<_, usize> = HashMap::new();
    for copy in &group.copies {
        let attributes = match attributes(copy) {
            Ok(attributes) => attributes,
            Err(problem) => {
                plan.problems.push(problem);
                continue;
            }
        };
        let modified = (times == Times::MustMatch).then_some(copy.stamp.modified);
        let key = (copy.stamp.device, modified, attributes.clone());
        if let Some(index) = known.get(&key) {
            let class: &mut Class = &mut classes[*index].1;
            if copy.has_names_elsewhere() {
                plan.distinct.push(Distinct {
                    path: copy.paths[0].clone(),
                    other: class.keep.paths[0].clone(),
                    difference: Difference::NamesElsewhere,
                });
            } else {
                class
                    .duplicates
                    .extend(replaceable(copy, &mut plan.problems));
            }
            continue;
        }
        if let Some((existing, first)) = classes.first()
            && let Some(difference) = difference(&first.keep, existing, copy, &attributes, times)
        {
            plan.distinct.push(Distinct {
                path: copy.paths[0].clone(),
                other: first.keep.paths[0].clone(),
                difference,
            });
        }
        known.insert(key, classes.len());
        let class = Class {
            keep: copy.clone(),
            duplicates: Vec::new(),
        };
        classes.push((attributes, class));
    }
    plan.classes = classes.into_iter().map(|(_, class)| class).collect();
    plan.classes.retain(|class| !class.duplicates.is_empty());
    plan
}

/// Leaves out a file with a name that cannot be replaced. Replacing the others
/// would part them from that one.
fn replaceable(copy: &Copy, problems: &mut Vec<Problem>) -> Option<Copy> {
    for path in &copy.paths {
        if let Err(error) = can_replace(path, copy.stamp.owner.0) {
            problems.push(Problem::Link {
                path: path.to_path_buf(),
                source: error.into(),
            });
            return None;
        }
    }
    Some(copy.clone())
}

fn can_replace(path: &FilePath, owner: u32) -> Result<(), Errno> {
    let needed = Access::WRITE_OK | Access::EXEC_OK;
    let directory = path.directory_or_current();
    let result = accessat(CWD, directory, needed, AtFlags::EACCESS);
    match result.and_then(|()| can_remove(path, owner)) {
        Err(error @ (Errno::ACCESS | Errno::PERM | Errno::ROFS)) => Err(error),
        _ => Ok(()),
    }
}

/// In a directory with the sticky bit, only the owner of a file or of the directory
/// may remove it.
#[cfg(target_os = "linux")]
fn can_remove(path: &FilePath, owner: u32) -> Result<(), Errno> {
    use rustix::fs::{Mode, stat};
    let user = rustix::process::geteuid();
    if user.is_root() || user.as_raw() == owner {
        return Ok(());
    }
    let directory = stat(path.directory_or_current())?;
    let is_sticky = Mode::from_raw_mode(directory.st_mode).contains(Mode::SVTX);
    if is_sticky && directory.st_uid != user.as_raw() {
        return Err(Errno::PERM);
    }
    Ok(())
}

/// An access control list can forbid to remove a file that can be linked.
#[cfg(target_os = "macos")]
fn can_remove(path: &FilePath, _: u32) -> Result<(), Errno> {
    /// `_DELETE_OK` in `sys/unistd.h`.
    const DELETE_OK: Access = Access::from_bits_retain(1 << 12);
    accessat(CWD, path.to_path_buf(), DELETE_OK, AtFlags::EACCESS)
}

fn attributes(copy: &Copy) -> Result<Attributes, Problem> {
    let file = copy.open()?;
    let path = || copy.paths[0].to_path_buf();
    let attributes = Attributes::read(&file).map_err(|source: io::Error| Problem::Read {
        path: path(),
        source,
    })?;
    if attributes.is_protected() {
        return Err(Problem::Link {
            path: path(),
            source: Errno::PERM.into(),
        });
    }
    Ok(attributes)
}

fn difference(
    a: &Copy,
    a_has: &Attributes,
    b: &Copy,
    b_has: &Attributes,
    times: Times,
) -> Option<Difference> {
    if a.stamp.device != b.stamp.device {
        return Some(Difference::FileSystem);
    }
    if times == Times::MustMatch && a.stamp.modified != b.stamp.modified {
        return Some(Difference::ModificationTime);
    }
    a_has.difference(b_has)
}
