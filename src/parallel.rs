use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Applies `work` to every item on up to `threads` threads and returns the
/// results in the order of the items.
///
/// Each thread makes one `state` and reuses it, for example as a buffer.
pub(crate) fn map<T: Sync, S, R: Send>(
    threads: NonZeroUsize,
    items: &[T],
    state: impl Fn() -> S + Sync,
    work: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let run = || {
        let mut state = state();
        let mut results = Vec::new();
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return results;
            };
            results.push((index, work(&mut state, item)));
        }
    };
    let mut results = thread::scope(|scope| {
        let workers: Vec<_> = (0..threads.get().min(items.len()))
            .map(|_| scope.spawn(run))
            .collect();
        let mut results = Vec::with_capacity(items.len());
        for worker in workers {
            match worker.join() {
                Ok(part) => results.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        results
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_order_for_any_number_of_threads() {
        let items: Vec<u32> = (0..1000).collect();
        for threads in [1, 3, 64] {
            let threads = NonZeroUsize::new(threads).unwrap();
            let doubled = map(threads, &items, || (), |(), item| item * 2);
            assert!(doubled.iter().copied().eq((0..1000).map(|item| item * 2)));
            let nothing: Vec<u32> = map(threads, &[], || (), |(), item: &u32| *item);
            assert_eq!(nothing, [0; 0]);
        }
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn passes_a_panic_on() {
        map(NonZeroUsize::MIN, &[1], || (), |(), _| panic!("boom"));
    }
}
