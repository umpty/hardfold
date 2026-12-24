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
//!
//! The first time in a directory, the exchange is tried on two names of its own.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::num::NonZeroUsize;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, Builder};
use std::time::{Duration, Instant};

use rustix::fs::{
    AtFlags, FlockOperation, RenameFlags, flock, linkat, renameat_with, statat, unlinkat,
};
use rustix::io::Errno;

use crate::file::{Copy, FilePath, Stamp};
use crate::leftover::Names;
use crate::opened::{Comparer, Opened};
use crate::plan::Class;
use crate::problem::{Note, Problem};
use crate::progress::Progress;

/// Events that may wait for the reporter before the workers pause.
const QUEUE: usize = 1024;

/// How long to wait for another run that cleans up in the same directory.
const PATIENCE: Duration = Duration::from_secs(1);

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
    Noted(Note),
    Failed(Problem),
}

/// Why linking ended before the last file.
#[derive(Debug)]
pub enum Stopped {
    /// `should_stop` said so.
    Asked,
    /// The caller could not take an event.
    Report(io::Error),
    /// The system started no thread.
    Threads(io::Error),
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
    let run = Run::new();
    let mut result = Ok(());
    thread::scope(|scope| {
        let mut has_worker = false;
        for _ in 0..threads.get().min(classes.len()) {
            let worker = Worker {
                comparer: Comparer::new(),
                progress,
                should_stop: &should_stop,
                events: sender.clone(),
                run: &run,
            };
            let next = &next;
            match Builder::new().spawn_scoped(scope, move || worker.run(classes, next)) {
                Ok(_) => has_worker = true,
                Err(error) if !has_worker => {
                    result = Err(Stopped::Threads(error));
                    break;
                }
                // Fewer threads do the work.
                Err(_) => break,
            }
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

/// What the workers of one run share.
struct Run {
    names: Names,
    /// Whether files can be replaced in a directory, once that is known.
    directories: Mutex<HashMap<Arc<Path>, bool>>,
    /// The directories that were reported.
    reported: Mutex<HashSet<PathBuf>>,
}

impl Run {
    fn new() -> Self {
        Self {
            names: Names::new(),
            directories: Mutex::default(),
            reported: Mutex::default(),
        }
    }

    fn is_open(&self, path: &FilePath) -> Option<bool> {
        let directories = self.directories.lock();
        let directories = directories.unwrap_or_else(PoisonError::into_inner);
        directories.get(&path.directory).copied()
    }

    /// Remembers it when `result` tells that nothing can be replaced next to `path`.
    fn noted<T>(&self, path: &FilePath, result: Result<T, Problem>) -> Result<T, Problem> {
        if let Err(Problem::Locked { .. } | Problem::NoExchange { .. } | Problem::Leftover { .. }) =
            result
        {
            self.set_open(path, false);
        }
        result
    }

    /// Several workers can find out the same about one directory.
    fn is_new(&self, problem: &Problem) -> bool {
        let (Problem::Locked { directory } | Problem::NoExchange { directory }) = problem else {
            return true;
        };
        let reported = self.reported.lock();
        let mut reported = reported.unwrap_or_else(PoisonError::into_inner);
        reported.insert(directory.clone())
    }

    fn set_open(&self, path: &FilePath, is_open: bool) {
        let directories = self.directories.lock();
        let mut directories = directories.unwrap_or_else(PoisonError::into_inner);
        let known = directories.entry(Arc::clone(&path.directory));
        *known.or_insert(is_open) &= is_open;
    }
}

/// Links one class after the other.
struct Worker<'a, 'r, S> {
    comparer: Comparer,
    progress: &'r Progress,
    should_stop: &'r S,
    events: SyncSender<Event<'a>>,
    run: &'r Run,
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
        let open = |copy: &'a Copy| Opened::new(copy).and_then(Opened::synced);
        let mut keep = match open(&class.keep) {
            Ok(keep) => keep,
            Err(problem) => return self.send(Event::Failed(problem)),
        };
        for copy in &class.duplicates {
            let mut paths = copy.paths.iter();
            if paths.any(|path| self.run.is_open(path) == Some(false)) {
                continue;
            }
            if !keep.is_untouched() {
                keep = match open(keep.copy) {
                    Ok(new) if new.attributes == keep.attributes => new,
                    Ok(_) => return self.send(Event::Failed(keep.copy.changed())),
                    Err(problem) => return self.send(Event::Failed(problem)),
                };
            }
            let duplicate = Opened::new(copy).and_then(|duplicate| {
                let is_equal =
                    self.comparer
                        .is_equal(&keep, &duplicate, self.progress, self.should_stop)?;
                Ok((duplicate, is_equal))
            });
            match duplicate {
                Ok((duplicate, Some(true))) => match self.link_copy(&mut keep, duplicate) {
                    Ok(Some(next)) => keep = next,
                    Ok(None) => {}
                    Err(problem) => {
                        if self.run.is_new(&problem) {
                            self.send(Event::Failed(problem));
                        }
                        // That was reported just now.
                        if !keep.is_untouched_except_links() {
                            return;
                        }
                    }
                },
                Ok((_, Some(false))) => self.send(Event::Failed(copy.changed())),
                Ok((_, None)) => return,
                Err(problem) => self.send(Event::Failed(problem)),
            }
        }
    }

    /// Replaces every name of `duplicate`, which has just been compared. Returns it
    /// as the file to link to from now on when `keep` cannot have more links.
    ///
    /// After an error nothing is known about the content, and the names that are left
    /// stay as they are.
    fn link_copy(
        &self,
        keep: &mut Opened<'a>,
        mut duplicate: Opened<'a>,
    ) -> Result<Option<Opened<'a>>, Problem> {
        let copy = duplicate.copy;
        for path in &copy.paths {
            if self.run.is_open(path).is_none() {
                let result = try_exchange(keep, &mut duplicate, path, &self.run.names);
                if self.run.noted(path, result)? == Replaced::FileIsFull {
                    return self.full(keep, duplicate, path);
                }
                self.run.set_open(path, true);
            }
        }
        for (index, path) in copy.paths.iter().enumerate() {
            if (self.should_stop)() {
                break;
            }
            let names = (copy.paths.len() - index) as u64 + copy.temporary;
            let result = replace(keep, &mut duplicate, path, names, &self.run.names, |_| ());
            match self.run.noted(path, result)? {
                Replaced::Yes => self.send(Event::Linked {
                    path,
                    target: &keep.copy.paths[0],
                    freed: copy.freed_by(index),
                }),
                Replaced::FileIsFull => return self.full(keep, duplicate, path),
            }
        }
        Ok(None)
    }

    fn full(
        &self,
        keep: &Opened,
        duplicate: Opened<'a>,
        path: &FilePath,
    ) -> Result<Option<Opened<'a>>, Problem> {
        self.send(Event::Noted(Note::Full {
            path: path.to_path_buf(),
            keep: keep.copy.paths[0].to_path_buf(),
        }));
        duplicate.synced().map(Some)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Replaced {
    Yes,
    /// The file system allows no further link to one of the two files.
    FileIsFull,
}

/// The moments between two system calls, for tests that interfere there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moment {
    BeforeLink,
    BeforeExchange,
    AfterExchange,
}

/// Puts a hard link to `keep` in the place of `path`, which is one of the `names`
/// that are known of `duplicate`.
fn replace(
    keep: &mut Opened,
    duplicate: &mut Opened,
    path: &FilePath,
    names: u64,
    maker: &Names,
    mut at: impl FnMut(Moment),
) -> Result<Replaced, Problem> {
    let changed = || Problem::Changed {
        path: path.to_path_buf(),
    };
    let directory = open_and_lock(path)?;

    at(Moment::BeforeLink);
    if !keep.is_untouched() {
        return Err(keep.copy.changed());
    }
    if !duplicate.is_untouched() || !duplicate.is_named(&directory, &path.name) {
        return Err(changed());
    }
    let name = maker.next(&keep.stamp, &duplicate.stamp, &path.name);
    let Some(spare) = Spare::of_kept(keep, &directory, path, name)? else {
        return Ok(Replaced::FileIsFull);
    };
    if !keep.is_named(&directory, spare.name.as_ref()) {
        spare.remove()?;
        return Err(keep.copy.changed());
    }

    at(Moment::BeforeExchange);
    let exchanged = exchange(&directory, &spare.name, &path.name);
    at(Moment::AfterExchange);
    if let Err(cause) = exchanged {
        spare.remove()?;
        return Err(exchange_error(path, cause));
    }

    // A name that was added since the scan would lose its file.
    let is_duplicate_untouched = duplicate.is_named(&directory, spare.name.as_ref())
        && duplicate.is_untouched_except_links()
        && duplicate.links().is_ok_and(|links| links <= names);
    let is_expected = is_duplicate_untouched && keep.is_untouched_except_links();
    let removed = if is_expected {
        unlinkat(&directory, &spare.name, AtFlags::empty())
    } else {
        Err(Errno::CANCELED)
    };
    if let Err(cause) = removed {
        put_back(&directory, keep, path, spare)?;
        return Err(if is_expected {
            link_error(path, cause)
        } else if !is_duplicate_untouched {
            changed()
        } else if keep.has_same_content() {
            keep.copy.changed()
        } else {
            Problem::KeptChanged {
                path: path.to_path_buf(),
                keep: keep.copy.paths[0].to_path_buf(),
            }
        });
    }
    keep.accept_links();
    duplicate.accept_links();
    Ok(Replaced::Yes)
}

/// Tries in the directory of `path` whether names can be exchanged and removed, on
/// a second name of each file.
///
/// The answer of the system is not enough: file systems that a virtual machine
/// shares with its host are known to report success and to rename the one over the
/// other. And in some directories a file can be linked but not removed.
fn try_exchange(
    keep: &mut Opened,
    duplicate: &mut Opened,
    path: &FilePath,
    maker: &Names,
) -> Result<Replaced, Problem> {
    let directory = &open_and_lock(path)?;
    // Later checks cannot see a change before this moment.
    if !keep.is_untouched() {
        return Err(keep.copy.changed());
    }
    if !duplicate.is_untouched() {
        return Err(duplicate.copy.changed());
    }
    let name = || maker.next(&keep.stamp, &duplicate.stamp, &path.name);
    let Some(first) = Spare::of_kept(keep, directory, path, name())? else {
        return Ok(Replaced::FileIsFull);
    };
    first.remove()?;
    let Some(first) = Spare::of_kept(keep, directory, path, name())? else {
        return Ok(Replaced::FileIsFull);
    };
    let second = match Spare::new((directory, path.name.as_os_str()), directory, path, name()) {
        Ok(Some(second)) => second,
        result => {
            first.remove()?;
            return result.map(|_| Replaced::FileIsFull);
        }
    };
    let are = |a: &Opened, b: &Opened| {
        a.is_named(directory, first.name.as_ref()) && b.is_named(directory, second.name.as_ref())
    };
    let are_named = are(keep, duplicate);
    let exchanged = if are_named {
        exchange(directory, &first.name, second.name.as_ref())
    } else {
        Ok(())
    };
    let are_exchanged = are(duplicate, keep);
    first.remove()?;
    second.remove()?;
    exchanged.map_err(|cause| exchange_error(path, cause))?;
    if !keep.accept_links() {
        return Err(keep.copy.changed());
    }
    if !are_named || !duplicate.accept_links() {
        return Err(Problem::Changed {
            path: path.to_path_buf(),
        });
    }
    if !are_exchanged {
        return Err(exchange_error(path, Errno::NOTSUP));
    }
    Ok(Replaced::Yes)
}

fn link_error(path: &FilePath, error: Errno) -> Problem {
    Problem::Link {
        path: path.to_path_buf(),
        source: error.into(),
    }
}

fn exchange_error(path: &FilePath, error: Errno) -> Problem {
    if CANNOT_EXCHANGE.contains(&error) {
        Problem::NoExchange {
            directory: path.directory_or_current().to_owned(),
        }
    } else {
        link_error(path, error)
    }
}

fn open_and_lock(path: &FilePath) -> Result<OwnedFd, Problem> {
    let directory = path.open_directory().map_err(|source| Problem::Link {
        path: path.to_path_buf(),
        source,
    })?;
    lock(&directory, path)?;
    Ok(directory)
}

/// Shows other runs that a temporary link in this directory is in use, until the
/// directory is closed. A file system without locks has none to respect.
fn lock(directory: &OwnedFd, path: &FilePath) -> Result<(), Problem> {
    let start = Instant::now();
    loop {
        match flock(directory, FlockOperation::NonBlockingLockShared) {
            Err(Errno::INTR) => {}
            Err(Errno::WOULDBLOCK) if start.elapsed() < PATIENCE => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(Errno::WOULDBLOCK) => {
                return Err(Problem::Locked {
                    directory: path.directory_or_current().to_owned(),
                });
            }
            _ => return Ok(()),
        }
    }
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
        exchange(directory, &spare.name, &path.name).map_err(|error| spare.leftover(error))?;
        let brought_out = spare.stamp().map_err(|error| spare.leftover(error))?;
        if brought_out.is_same_file(&put_last) {
            return spare.remove();
        }
        put_last = held;
    }
    Err(spare.leftover(Errno::AGAIN))
}

fn exchange(directory: &OwnedFd, a: &str, b: &OsStr) -> Result<(), Errno> {
    renameat_with(directory, a, directory, b, RenameFlags::EXCHANGE)
}

/// A temporary second name of one of the two files.
struct Spare<'a> {
    directory: &'a OwnedFd,
    path: &'a FilePath,
    name: String,
}

impl<'a> Spare<'a> {
    /// Returns nothing when the file cannot have more names.
    fn new(
        (from, file): (&OwnedFd, &OsStr),
        directory: &'a OwnedFd,
        path: &'a FilePath,
        name: String,
    ) -> Result<Option<Self>, Problem> {
        match linkat(from, file, directory, &name, AtFlags::empty()) {
            Ok(()) => Ok(Some(Self {
                directory,
                path,
                name,
            })),
            Err(Errno::MLINK) => Ok(None),
            Err(cause) => Err(link_error(path, cause)),
        }
    }

    fn of_kept(
        keep: &Opened,
        directory: &'a OwnedFd,
        path: &'a FilePath,
        name: String,
    ) -> Result<Option<Self>, Problem> {
        let file = (&keep.directory, keep.copy.paths[0].name.as_os_str());
        Self::new(file, directory, path, name)
    }

    fn stamp(&self) -> Result<Stamp, Errno> {
        let stat = statat(self.directory, &self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok(Stamp::from(&stat))
    }

    fn remove(self) -> Result<(), Problem> {
        match unlinkat(self.directory, &self.name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(self.leftover(error)),
        }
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
