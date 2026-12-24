use std::io::{self, IsTerminal, Write};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use crate::progress::Progress;
use crate::size;

const FIRST: Duration = Duration::from_millis(500);
const EVERY: Duration = Duration::from_millis(100);

/// What the line counts.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Work {
    Examining,
    Linking,
}

/// A line on stderr that shows how far the work is, while stderr is a terminal.
pub(crate) struct Status {
    shared: Arc<Shared>,
    ticker: Option<(Sender<()>, JoinHandle<()>)>,
}

#[derive(Default)]
struct Shared {
    progress: Progress,
    /// Whether the line is on the screen. Held while anything else is printed.
    is_drawn: Mutex<bool>,
}

impl Status {
    pub(crate) fn start(work: Work, is_wanted: bool) -> Self {
        let shared = Arc::new(Shared::default());
        let is_dumb = std::env::var_os("TERM").is_none_or(|term| term == "dumb");
        let ticker = (is_wanted && !is_dumb && io::stderr().is_terminal()).then(|| {
            let shared = Arc::clone(&shared);
            let (sender, receiver) = mpsc::channel();
            let thread = Builder::new().spawn(move || {
                let mut pause = FIRST;
                while receiver.recv_timeout(pause) == Err(RecvTimeoutError::Timeout) {
                    shared.draw(work);
                    pause = EVERY;
                }
            });
            // The line is a convenience, and the work goes on without it.
            Some((sender, thread.ok()?))
        });
        let ticker = ticker.flatten();
        Self { shared, ticker }
    }

    pub(crate) fn progress(&self) -> &Progress {
        &self.shared.progress
    }

    /// Takes the line off the screen until the returned guard is dropped.
    pub(crate) fn pause(&self) -> impl Drop + '_ {
        self.shared.erase()
    }
}

impl Drop for Status {
    fn drop(&mut self) {
        if let Some((sender, thread)) = self.ticker.take() {
            drop(sender);
            // The thread cannot fail in a way that matters after the work is done.
            let _ = thread.join();
        }
        drop(self.shared.erase());
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, bool> {
        self.is_drawn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn draw(&self, work: Work) {
        let mut is_drawn = self.lock();
        let read = size::format(self.progress.bytes());
        let line = match work {
            Work::Examining => format!(
                "{} found, {read} read",
                size::count(self.progress.files(), "file")
            ),
            Work::Linking => format!("linking, {read} compared"),
        };
        let line = format!("\r\x1b[K{line}");
        *is_drawn = io::stderr().write_all(line.as_bytes()).is_ok();
    }

    fn erase(&self) -> MutexGuard<'_, bool> {
        let mut is_drawn = self.lock();
        if *is_drawn {
            // Without a working stderr there is nothing to clean.
            let _ = io::stderr().write_all(b"\r\x1b[K");
            *is_drawn = false;
        }
        is_drawn
    }
}
