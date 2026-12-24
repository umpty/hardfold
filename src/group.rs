//! Finds the files with equal content.

use std::collections::HashSet;
use std::io;
use std::num::NonZeroUsize;
use std::os::fd::OwnedFd;

use blake3::{Hash, Hasher};

use crate::file::{Copy, current_stamp};
use crate::parallel;
use crate::problem::Problem;
use crate::progress::Progress;
use crate::scan::Entry;

/// How much of each file is compared before the whole content is.
const PREFIX: u64 = 16 * 1024;
pub(crate) const BLOCK: usize = 128 * 1024;

/// How often a file is read when others keep adding links to it.
const ATTEMPTS: usize = 5;

/// Two or more files with equal content.
#[derive(Debug, Clone)]
pub struct Group {
    /// The best one to keep comes first: one that also has names outside the
    /// scanned paths, then the oldest, then the first by path.
    pub copies: Vec<Copy>,
}

impl Group {
    pub fn size(&self) -> u64 {
        self.copies[0].stamp.size
    }

    /// The space that is free once every copy shares the storage of the first.
    /// A copy that keeps a name outside the scanned paths frees nothing.
    pub fn reclaimable(&self) -> u64 {
        self.copies[1..].iter().map(Copy::freed).sum()
    }
}

/// Equal files, with the most reclaimable space first.
#[derive(Debug, Default)]
pub struct Groups {
    pub groups: Vec<Group>,
    pub problems: Vec<Problem>,
}

/// The content of one file as far as it is known. Equal files have equal keys.
type Key = (u64, [u8; blake3::OUT_LEN]);

/// Groups `entries` by content. Files that cannot be read or that changed
/// since the scan are left out and reported.
pub fn group(entries: Vec<Entry>, threads: NonZeroUsize, progress: &Progress) -> Groups {
    let copies = copies(entries);
    let mut problems = Vec::new();

    let sizes = copies.iter().enumerate();
    let equal_size = repeated(
        sizes
            .map(|(index, copy)| (copy.stamp.size, index))
            .collect(),
    );
    let indices: Vec<_> = equal_size.into_iter().map(|(_, index)| index).collect();
    let equal_prefix = repeated(hashed(
        &copies,
        &indices,
        threads,
        Some(PREFIX),
        progress,
        &mut problems,
    ));
    let (mut equal, long): (Vec<_>, Vec<_>) = equal_prefix
        .into_iter()
        .partition(|((size, _), _)| *size <= PREFIX);
    let indices: Vec<_> = long.into_iter().map(|(_, index)| index).collect();
    equal.extend(repeated(hashed(
        &copies,
        &indices,
        threads,
        None,
        progress,
        &mut problems,
    )));

    let mut copies: Vec<Option<Copy>> = copies.into_iter().map(Some).collect();
    let mut groups: Vec<Group> = equal
        .chunk_by(|(a, _), (b, _)| a == b)
        .map(|equal| {
            let mut copies: Vec<Copy> = equal
                .iter()
                .filter_map(|(_, index)| copies[*index].take())
                .collect();
            copies.sort_by(|a, b| preference(a).cmp(&preference(b)));
            Group { copies }
        })
        .collect();
    groups.sort_by(|a, b| {
        (b.reclaimable(), &a.copies[0].paths).cmp(&(a.reclaimable(), &b.copies[0].paths))
    });
    Groups { groups, problems }
}

fn preference(copy: &Copy) -> impl Ord + '_ {
    (
        !copy.has_names_elsewhere(),
        copy.stamp.modified,
        &copy.paths,
    )
}

/// Brings the names of one file together.
fn copies(mut entries: Vec<Entry>) -> Vec<Copy> {
    entries.sort_unstable_by(|a, b| (a.stamp.id(), &a.path).cmp(&(b.stamp.id(), &b.path)));
    let mut copies: Vec<Copy> = Vec::new();
    for entry in entries {
        match copies.last_mut() {
            Some(last) if last.stamp.is_same_file(&entry.stamp) => last.paths.push(entry.path),
            _ => copies.push(entry.into()),
        }
    }
    copies.iter_mut().for_each(drop_repeated_names);
    copies
}

/// On a file system that ignores case, one name can be given twice. The file then
/// seems to have more names than it has links.
fn drop_repeated_names(copy: &mut Copy) {
    let links = usize::try_from(copy.lasting_links())
        .unwrap_or(usize::MAX)
        .max(1);
    if copy.paths.len() > links {
        let mut seen = HashSet::new();
        copy.paths.retain(|path| {
            let path = path.to_path_buf();
            seen.insert(path.to_string_lossy().to_lowercase())
        });
        copy.paths.truncate(links);
    }
}

/// Sorts by key and drops every item whose key no other item has.
fn repeated<K: Ord + Send>(mut items: Vec<(K, usize)>) -> Vec<(K, usize)> {
    items.sort_unstable();
    let is_repeated: Vec<bool> = items
        .chunk_by(|(a, _), (b, _)| a == b)
        .flat_map(|equal| std::iter::repeat_n(equal.len() > 1, equal.len()))
        .collect();
    let mut is_repeated = is_repeated.into_iter();
    items.retain(|_| is_repeated.next() == Some(true));
    items
}

fn hashed(
    copies: &[Copy],
    indices: &[usize],
    threads: NonZeroUsize,
    limit: Option<u64>,
    progress: &Progress,
    problems: &mut Vec<Problem>,
) -> Vec<(Key, usize)> {
    let buffer = || vec![0; BLOCK];
    let results = parallel::map(threads, indices, buffer, |buffer, &index| {
        let copy = &copies[index];
        let hash = hash(copy, limit, buffer, progress)?;
        Ok(((copy.stamp.size, hash.into()), index))
    });
    let mut keys = Vec::with_capacity(results.len());
    for result in results {
        match result {
            Ok(key) => keys.push(key),
            Err(problem) => problems.push(problem),
        }
    }
    keys
}

/// Only the change time shows an edit that leaves the modification time as it was,
/// and a new or removed link changes it too. So the file is read once more when
/// that is all that changed.
fn hash(
    copy: &Copy,
    limit: Option<u64>,
    buffer: &mut [u8],
    progress: &Progress,
) -> Result<Hash, Problem> {
    for _ in 0..ATTEMPTS {
        if let Some(hash) = hash_once(copy, limit, buffer, progress)? {
            return Ok(hash);
        }
    }
    Err(copy.changed())
}

/// Returns nothing when the file was touched meanwhile.
fn hash_once(
    copy: &Copy,
    limit: Option<u64>,
    buffer: &mut [u8],
    progress: &Progress,
) -> Result<Option<Hash>, Problem> {
    let file = copy.open()?;
    let read_error = |source| Problem::Read {
        path: copy.paths[0].to_path_buf(),
        source,
    };
    let stamp = current_stamp(&file).map_err(read_error)?;
    let mut hasher = Hasher::new();
    let mut left = limit.unwrap_or(u64::MAX).min(copy.stamp.size);
    while left > 0 {
        let wanted = usize::try_from(left).map_or(buffer.len(), |left| left.min(buffer.len()));
        let count = read(&file, &mut buffer[..wanted]).map_err(read_error)?;
        if count == 0 {
            return Err(copy.changed());
        }
        hasher.update(&buffer[..count]);
        progress.add_bytes(count);
        left -= count as u64;
    }
    let is_untouched = current_stamp(&file).map_err(read_error)? == stamp;
    Ok(is_untouched.then(|| hasher.finalize()))
}

pub(crate) fn read(file: &OwnedFd, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match rustix::io::read(file, &mut *buffer) {
            Err(rustix::io::Errno::INTR) => {}
            result => return Ok(result?),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::*;
    use crate::file::FilePath;

    #[test]
    fn keeps_only_what_is_there_more_than_once() {
        let items = vec![(3, 0), (1, 1), (3, 2), (2, 3), (3, 4), (1, 5)];
        assert_eq!(repeated(items), [(1, 1), (1, 5), (3, 0), (3, 2), (3, 4)]);
        assert_eq!(repeated::<u8>(Vec::new()), []);
        assert_eq!(repeated(vec![(1, 0)]), []);
    }

    /// Only the change time shows such an edit. The first and the last byte are never
    /// both an x.
    #[test]
    fn never_mixes_two_states_of_a_file() {
        const SIZE: usize = 1 << 20;
        let directory = tempfile::TempDir::new().unwrap();
        let mut content = vec![b'x'; SIZE];
        let mixed = blake3::hash(&content);
        content[0] = b'z';
        std::fs::write(directory.path().join("file"), &content).unwrap();
        let path = FilePath::new(directory.path().into(), "file".into());
        let file = File::options()
            .write(true)
            .open(path.to_path_buf())
            .unwrap();
        let copy = path.copy().unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let is_done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let last = SIZE as u64 - 1;
                let edits = [[(b"y", last), (b"x", 0)], [(b"z", 0), (b"x", last)]];
                for edit in edits.into_iter().cycle() {
                    for (byte, offset) in edit {
                        file.write_all_at(byte, offset).unwrap();
                    }
                    file.set_modified(modified).unwrap();
                    if is_done.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            });
            let is_mixed = (0..30).any(|_| {
                let hash = hash(&copy, None, &mut [0; 64], &Progress::default());
                hash.is_ok_and(|hash| hash == mixed)
            });
            is_done.store(true, Ordering::Relaxed);
            assert!(!is_mixed);
        });
    }
}
