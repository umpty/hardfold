//! Replaces a file by a hard link without a moment in which its name is missing
//! or its content is at risk.
//!
//! For every duplicate:
//!
//! 1. Both files are opened and compared byte by byte.
//! 2. A second name for the kept file is made next to the duplicate.
//! 3. The two names are exchanged in one step.
//! 4. The replaced file is checked again. It is removed when it is still what
//!    was compared, and put back when it is not.

use std::io;
use std::num::NonZeroUsize;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::thread;

use rustix::fs::{AtFlags, RenameFlags, linkat, renameat, renameat_with, statat, unlinkat};
use rustix::io::Errno;

use crate::file::{FilePath, Stamp};
use crate::leftover;
use crate::opened::{Comparer, Opened};
use crate::plan::Class;
use crate::problem::Problem;
use crate::progress::Progress;

/// Events that may wait for the reporter before the workers pause.
const QUEUE: usize = 1024;

/// What a file system without support for exchanging two names answers.
const CANNOT_EXCHANGE: [Errno; 4] = [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP];

/// Something that happened to one file.
#[derive(Debug)]
pub enum Event<'a> {
    Linked {
        path: &'a FilePath,
        target: &'a FilePath,
        /// The space this freed, which is nothing while the file has other names.
        freed: u64,
    },
    Failed(Problem),
}

/// Why linking ended before the last file.
#[derive(Debug)]
pub enum Stopped {
    /// `should_stop` said so.
    Asked,
    /// The caller could not take an event.
    Report(io::Error),
}

/// Links every duplicate in `classes` to the file it is a duplicate of, several
/// classes at a time.
///
/// `should_stop` is asked often. Whatever files are being handled then are
/// either replaced completely or not at all. Problems with single files are
/// reported as events, and the rest goes on. `report` runs on the calling
/// thread.
pub fn link<'a>(
    classes: &'a [Class],
    threads: NonZeroUsize,
    progress: &Progress,
    should_stop: &(impl Fn() -> bool + Sync),
    mut report: impl FnMut(Event<'a>) -> io::Result<()>,
) -> Result<(), Stopped> {
    let is_report_broken = AtomicBool::new(false);
    let should_stop = || is_report_broken.load(Ordering::Relaxed) || should_stop();
    let (sender, receiver) = mpsc::sync_channel(QUEUE);
    let next = AtomicUsize::new(0);
    let mut result = Ok(());
    thread::scope(|scope| {
        for _ in 0..threads.get().min(classes.len()) {
            let worker = Worker {
                comparer: Comparer::new(),
                progress,
                should_stop: &should_stop,
                events: sender.clone(),
            };
            scope.spawn(|| worker.run(classes, &next));
        }
        drop(sender);
        for event in receiver {
            if result.is_ok()
                && let Err(error) = report(event)
            {
                result = Err(Stopped::Report(error));
                is_report_broken.store(true, Ordering::Relaxed);
            }
        }
    });
    if result.is_ok() && should_stop() {
        return Err(Stopped::Asked);
    }
    result
}

/// Links one class after the other.
struct Worker<'a, 'r, S> {
    comparer: Comparer,
    progress: &'r Progress,
    should_stop: &'r S,
    events: SyncSender<Event<'a>>,
}

impl<'a, S: Fn() -> bool> Worker<'a, '_, S> {
    fn run(mut self, classes: &'a [Class], next: &AtomicUsize) {
        while let Some(class) = classes.get(next.fetch_add(1, Ordering::Relaxed)) {
            if (self.should_stop)() {
                return;
            }
            self.link_class(class);
        }
    }

    /// The receiver lives as long as any worker, so sending cannot fail.
    fn send(&self, event: Event<'a>) {
        let _ = self.events.send(event);
    }

    fn link_class(&mut self, class: &'a Class) {
        let mut keep = match Opened::new(&class.keep).and_then(Opened::synced) {
            Ok(keep) => keep,
            Err(problem) => return self.send(Event::Failed(problem)),
        };
        for copy in &class.duplicates {
            if !keep.is_untouched() {
                return self.send(Event::Failed(keep.copy.changed()));
            }
            let duplicate = Opened::new(copy).and_then(|duplicate| {
                let is_equal =
                    self.comparer
                        .is_equal(&keep, &duplicate, self.progress, self.should_stop)?;
                Ok((duplicate, is_equal))
            });
            match duplicate {
                Ok((duplicate, Some(true))) => {
                    if let Some(next) = self.link_copy(&mut keep, duplicate) {
                        keep = next;
                    }
                }
                Ok((_, Some(false))) => self.send(Event::Failed(copy.changed())),
                Ok((_, None)) => return,
                Err(problem) => self.send(Event::Failed(problem)),
            }
        }
    }

    /// Replaces every name of `duplicate`. Returns the duplicate as the file to
    /// link to from now on when `keep` cannot have more links.
    fn link_copy(&self, keep: &mut Opened<'a>, mut duplicate: Opened<'a>) -> Option<Opened<'a>> {
        let copy = duplicate.copy;
        for (index, path) in copy.paths.iter().enumerate() {
            if (self.should_stop)() {
                break;
            }
            match replace(keep, &mut duplicate, path, |_| ()) {
                Ok(Replaced::Yes) => self.send(Event::Linked {
                    path,
                    target: &keep.copy.paths[0],
                    freed: copy.freed_by(index),
                }),
                Ok(Replaced::KeepIsFull) => return Some(duplicate),
                Err(problem) => self.send(Event::Failed(problem)),
            }
        }
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Replaced {
    Yes,
    /// The file system allows no further link to the kept file.
    KeepIsFull,
}

/// The moments between two system calls, for tests that interfere there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    BeforeLink,
    BeforeExchange,
    AfterExchange,
}

/// Puts a hard link to `keep` in the place of `path`, which is a name of
/// `duplicate`.
fn replace(
    keep: &mut Opened,
    duplicate: &mut Opened,
    path: &FilePath,
    mut at: impl FnMut(Moment),
) -> Result<Replaced, Problem> {
    let changed = || Problem::Changed {
        path: path.to_path_buf(),
    };
    let error = |error: Errno| Problem::Link {
        path: path.to_path_buf(),
        source: error.into(),
    };
    let directory = path.open_directory().map_err(|source| Problem::Link {
        path: path.to_path_buf(),
        source,
    })?;

    at(Moment::BeforeLink);
    if !keep.is_untouched() {
        return Err(keep.copy.changed());
    }
    if !duplicate.is_untouched() || !duplicate.is_named(&directory, &path.name) {
        return Err(changed());
    }
    let spare = match Spare::new(keep, &directory, path) {
        Ok(spare) => spare,
        Err(Errno::MLINK) => return Ok(Replaced::KeepIsFull),
        Err(cause) => return Err(error(cause)),
    };
    if !keep.is_named(&directory, spare.name.as_ref()) {
        spare.remove()?;
        return Err(keep.copy.changed());
    }

    at(Moment::BeforeExchange);
    let exchanged = exchange(&directory, path, &spare);
    at(Moment::AfterExchange);
    match exchanged {
        Ok(()) => {}
        Err(cause) if CANNOT_EXCHANGE.contains(&cause) => {
            return overwrite(keep, duplicate, path, spare);
        }
        Err(cause) => {
            spare.remove()?;
            return Err(error(cause));
        }
    }

    let is_expected = duplicate.is_named(&directory, spare.name.as_ref())
        && duplicate.is_untouched_except_links()
        && keep.is_untouched_except_links();
    let removed = if is_expected {
        unlinkat(&directory, &spare.name, AtFlags::empty())
    } else {
        Err(Errno::CANCELED)
    };
    if let Err(cause) = removed {
        put_back(&directory, keep, path, spare)?;
        return Err(if is_expected { error(cause) } else { changed() });
    }
    keep.accept_links();
    duplicate.accept_links();
    Ok(Replaced::Yes)
}

/// For file systems that cannot exchange two names: checks, then renames over
/// the duplicate. The time between the two is a few microseconds.
fn overwrite(
    keep: &mut Opened,
    duplicate: &mut Opened,
    path: &FilePath,
    spare: Spare,
) -> Result<Replaced, Problem> {
    let is_expected = duplicate.is_named(spare.directory, &path.name)
        && duplicate.is_untouched()
        && keep.is_untouched_except_links();
    if !is_expected {
        spare.remove()?;
        return Err(Problem::Changed {
            path: path.to_path_buf(),
        });
    }
    if let Err(error) = renameat(spare.directory, &spare.name, spare.directory, &path.name) {
        spare.remove()?;
        return Err(Problem::Link {
            path: path.to_path_buf(),
            source: error.into(),
        });
    }
    keep.accept_links();
    duplicate.accept_links();
    Ok(Replaced::Yes)
}

/// Undoes an exchange, so that the name holds what was there before or what
/// someone saved under it since.
///
/// Every exchange brings out what the name held. When that is not what was put
/// there last, it is a newer save, and goes back in the next round.
fn put_back(
    directory: &OwnedFd,
    keep: &Opened,
    path: &FilePath,
    spare: Spare,
) -> Result<(), Problem> {
    const ROUNDS: usize = 100;
    if !keep.is_named(directory, &path.name) {
        return spare.remove();
    }
    let mut put_last = keep.stamp;
    for _ in 0..ROUNDS {
        let held = spare.stamp().map_err(|error| spare.leftover(error))?;
        exchange(directory, path, &spare).map_err(|error| spare.leftover(error))?;
        let brought_out = spare.stamp().map_err(|error| spare.leftover(error))?;
        if brought_out.is_same_file(&put_last) {
            return spare.remove();
        }
        put_last = held;
    }
    Err(spare.leftover(Errno::AGAIN))
}

fn exchange(directory: &OwnedFd, path: &FilePath, spare: &Spare) -> Result<(), Errno> {
    renameat_with(
        directory,
        &spare.name,
        directory,
        &path.name,
        RenameFlags::EXCHANGE,
    )
}

/// A temporary second name of the kept file.
struct Spare<'a> {
    directory: &'a OwnedFd,
    path: &'a FilePath,
    name: String,
}

impl<'a> Spare<'a> {
    fn new(keep: &Opened, directory: &'a OwnedFd, path: &'a FilePath) -> Result<Self, Errno> {
        const ATTEMPTS: u32 = 1000;
        for attempt in 0..ATTEMPTS {
            let name = leftover::name(attempt);
            match linkat(
                &keep.directory,
                &keep.copy.paths[0].name,
                directory,
                &name,
                AtFlags::empty(),
            ) {
                Ok(()) => {
                    return Ok(Self {
                        directory,
                        path,
                        name,
                    });
                }
                Err(Errno::EXIST) => {}
                Err(error) => return Err(error),
            }
        }
        Err(Errno::EXIST)
    }

    fn stamp(&self) -> Result<Stamp, Errno> {
        let stat = statat(self.directory, &self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(Stamp::from(&stat))
    }

    fn remove(self) -> Result<(), Problem> {
        unlinkat(self.directory, &self.name, AtFlags::empty()).map_err(|error| self.leftover(error))
    }

    fn leftover(&self, error: Errno) -> Problem {
        Problem::Leftover {
            path: self.path.directory.join(&self.name),
            source: error.into(),
        }
    }
}

#[cfg(test)]
mod tests;
