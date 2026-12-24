//! Decides which files may share one hard link.

use std::io;
use std::num::NonZeroUsize;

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
    for copy in &group.copies {
        let attributes = match attributes(copy) {
            Ok(attributes) => attributes,
            Err(problem) => {
                plan.problems.push(problem);
                continue;
            }
        };
        let mut first_difference = None;
        let class = classes.iter_mut().find(|(existing, class)| {
            let difference = difference(&class.keep, existing, copy, &attributes, times);
            first_difference = first_difference.or(difference);
            difference.is_none()
        });
        if let Some((_, class)) = class {
            class.duplicates.push(copy.clone());
            continue;
        }
        if let (Some(difference), Some((_, first))) = (first_difference, classes.first()) {
            plan.distinct.push(Distinct {
                path: copy.paths[0].clone(),
                other: first.keep.paths[0].clone(),
                difference,
            });
        }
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

fn attributes(copy: &Copy) -> Result<Attributes, Problem> {
    let file = copy.open()?;
    Attributes::read(&file).map_err(|source: io::Error| Problem::Read {
        path: copy.paths[0].to_path_buf(),
        source,
    })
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
