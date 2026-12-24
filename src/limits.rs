use std::num::NonZeroUsize;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// Enough for the most threads that can be asked for.
const WANTED: u64 = 2048;

/// Streams, directories being listed and what libraries open.
const RESERVED: u64 = 24;

/// What one thread holds open while it links: both files, the directories of
/// both, and that of the name being replaced.
const PER_THREAD: u64 = 5;

/// Raises the limit on open files of this process where it is low, and returns
/// how many of the `wanted` threads fit into it.
pub(crate) fn threads_within_open_files(wanted: NonZeroUsize) -> NonZeroUsize {
    let limit = getrlimit(Resource::Nofile);
    let current = limit.current.unwrap_or(u64::MAX);
    let raised = limit.maximum.unwrap_or(WANTED).min(WANTED);
    let new = Rlimit {
        current: Some(raised),
        maximum: limit.maximum,
    };
    let is_raised = current < raised && setrlimit(Resource::Nofile, new).is_ok();
    let available = if is_raised { raised } else { current };
    let fitting = available.saturating_sub(RESERVED) / PER_THREAD;
    let fitting = usize::try_from(fitting).unwrap_or(usize::MAX);
    NonZeroUsize::new(fitting).map_or(NonZeroUsize::MIN, |fitting| fitting.min(wanted))
}
