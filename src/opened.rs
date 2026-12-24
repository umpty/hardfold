//! Files that are held open while they are compared, linked or removed.

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::thread;
use std::time::{Duration, SystemTime};

use rustix::fs::{AtFlags, fstat, statat};
use rustix::io::Errno;

use crate::attributes::Attributes;
use crate::file::{Copy, Stamp, current_stamp};
use crate::group::BLOCK;
use crate::problem::Problem;
use crate::progress::Progress;

/// A file that is held open, with the state it is expected to be in.
pub(crate) struct Opened<'a> {
    pub(crate) copy: &'a Copy,
    pub(crate) directory: OwnedFd,
    pub(crate) file: OwnedFd,
    pub(crate) stamp: Stamp,
    pub(crate) attributes: Attributes,
}

impl<'a> Opened<'a> {
    pub(crate) fn new(copy: &'a Copy) -> Result<Self, Problem> {
        let directory = copy.paths[0]
            .open_directory()
            .map_err(|source| Problem::Read {
                path: copy.paths[0].to_path_buf(),
                source,
            })?;
        let read_error = |source| Problem::Read {
            path: copy.paths[0].to_path_buf(),
            source,
        };
        let file = copy.open()?;
        let stamp = current_stamp(&file).map_err(read_error)?;
        let attributes = Attributes::read(&file).map_err(read_error)?;
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        thread::sleep(time_to_settle(copy.stamp.modified, now.unwrap_or_default()));
        Ok(Self {
            copy,
            directory,
            file,
            stamp,
            attributes,
        })
    }

    /// Writes the content to the disk. Otherwise a power failure could lose a new
    /// file together with the old copy whose place it takes.
    pub(crate) fn synced(self) -> Result<Self, Problem> {
        match rustix::fs::fsync(&self.file) {
            Ok(()) => Ok(self),
            Err(error) => Err(self.link_error(error)),
        }
    }

    pub(crate) fn is_untouched(&self) -> bool {
        current_stamp(&self.file).is_ok_and(|stamp| stamp == self.stamp)
    }

    /// A new or removed link and a new attribute both show as a new change time, so
    /// the attributes are read again to tell them apart.
    pub(crate) fn is_untouched_except_links(&self) -> bool {
        self.stamp_after_links().is_some()
    }

    /// Accepts the change time that a new or removed link caused. Returns false
    /// when something else changed as well.
    pub(crate) fn accept_links(&mut self) -> bool {
        let stamp = self.stamp_after_links();
        self.stamp = stamp.unwrap_or(self.stamp);
        stamp.is_some()
    }

    pub(crate) fn has_same_content(&self) -> bool {
        current_stamp(&self.file).is_ok_and(|stamp| {
            (stamp.size, stamp.modified) == (self.stamp.size, self.stamp.modified)
        })
    }

    fn stamp_after_links(&self) -> Option<Stamp> {
        let stamp = current_stamp(&self.file).ok()?;
        let attributes = Attributes::read(&self.file).ok()?;
        let is_same = stamp.is_same_except_links(&self.stamp) && attributes == self.attributes;
        is_same.then_some(stamp)
    }

    /// How many links the file has now.
    pub(crate) fn links(&self) -> Result<u64, Errno> {
        Ok(widen(fstat(&self.file)?.st_nlink))
    }

    /// Whether `name` in `directory` is this file.
    pub(crate) fn is_named(&self, directory: &OwnedFd, name: &OsStr) -> bool {
        statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|stat| Stamp::from(&stat).is_same_file(&self.stamp))
    }

    fn link_error(&self, error: Errno) -> Problem {
        Problem::Link {
            path: self.copy.paths[0].to_path_buf(),
            source: error.into(),
        }
    }

    /// Fills `buffer` as far as the file goes.
    fn read_block(&self, offset: u64, buffer: &mut [u8]) -> Result<usize, Problem> {
        let mut filled = 0;
        while filled < buffer.len() {
            match rustix::io::pread(&self.file, &mut buffer[filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(Errno::INTR) => {}
                Err(error) => {
                    return Err(Problem::Read {
                        path: self.copy.paths[0].to_path_buf(),
                        source: error.into(),
                    });
                }
            }
        }
        Ok(filled)
    }
}

/// The type of the count differs per platform.
fn widen(links: impl Into<u64>) -> u64 {
    links.into()
}

/// Compares files byte by byte.
pub(crate) struct Comparer {
    left: Vec<u8>,
    right: Vec<u8>,
}

impl Comparer {
    pub(crate) fn new() -> Self {
        Self {
            left: vec![0; BLOCK],
            right: vec![0; BLOCK],
        }
    }

    /// Whether two files have the same bytes and attributes. Returns nothing when it
    /// was asked to stop. The answer holds for as long as both are untouched.
    pub(crate) fn is_equal(
        &mut self,
        a: &Opened,
        b: &Opened,
        progress: &Progress,
        should_stop: &impl Fn() -> bool,
    ) -> Result<Option<bool>, Problem> {
        if a.stamp.size != b.stamp.size || a.attributes != b.attributes {
            return Ok(Some(false));
        }
        let mut offset = 0;
        while offset < b.stamp.size {
            if should_stop() {
                return Ok(None);
            }
            let left = a.read_block(offset, &mut self.left)?;
            let right = b.read_block(offset, &mut self.right)?;
            if left == 0 || self.left[..left] != self.right[..right] {
                return Ok(Some(false));
            }
            offset += left as u64;
            progress.add_bytes(left + right);
        }
        Ok(Some(true))
    }
}

/// How long to wait until a further change of a file is certain to get another
/// modification time.
///
/// The clock that file systems use is coarser than its unit: up to 10 ms on
/// Linux, and up to 2 seconds where only whole seconds are stored. A file that
/// was written twice within one step looks as if it was written once.
fn time_to_settle((seconds, nanoseconds): (i64, i64), now: Duration) -> Duration {
    let step = if nanoseconds == 0 {
        Duration::from_secs(2)
    } else {
        Duration::from_millis(20)
    };
    let (Ok(seconds), Ok(nanoseconds)) = (u64::try_from(seconds), u32::try_from(nanoseconds))
    else {
        return Duration::ZERO;
    };
    let modified = Duration::new(seconds, nanoseconds);
    match now.checked_sub(modified) {
        Some(age) => step.saturating_sub(age),
        None => Duration::ZERO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_until_a_later_change_would_show() {
        let modified = |seconds, nanoseconds| (seconds, nanoseconds);
        let at = |milliseconds| Duration::from_millis(milliseconds);
        assert_eq!(time_to_settle(modified(10, 5_000_000), at(10_010)), at(15));
        assert_eq!(time_to_settle(modified(10, 5_000_000), at(10_025)), at(0));
        assert_eq!(time_to_settle(modified(10, 0), at(10_500)), at(1500));
        assert_eq!(time_to_settle(modified(10, 0), at(12_000)), at(0));
        assert_eq!(time_to_settle(modified(99, 1), at(10_000)), at(0));
        assert_eq!(time_to_settle(modified(-5, 1), at(10_000)), at(0));
    }
}
