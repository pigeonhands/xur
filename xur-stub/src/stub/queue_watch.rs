//! Tells when nothing runs a main-thread queue.
//!
//! A queue takes closures as soon as something is set up to run it once a
//! frame. Whether the game ever gets there is another matter: the method the
//! queue is run from may be one this game never calls. The closures are then
//! held for good, and all a script sees is that nothing happens. A
//! [`QueueWatch`] says so in the log, once, a few seconds after the first
//! closure was handed over.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long the first closure may wait before that is worth a line in the
/// log. Longer than a hitch, short enough to be there when someone looks.
const PATIENCE: Duration = Duration::from_secs(5);

/// Watches one engine's queue until it has run a closure.
pub(crate) struct QueueWatch {
    engine: &'static str,
    /// What runs the queue, and so what to look at when nothing does.
    run_by: &'static str,
    /// When the first closure still held was handed over; a thread waits
    /// for it to run from then.
    first_queued: Mutex<Option<Instant>>,
    has_run: AtomicBool,
    was_reported: AtomicBool,
}

impl QueueWatch {
    pub(crate) const fn new(engine: &'static str, run_by: &'static str) -> Self {
        Self {
            engine,
            run_by,
            first_queued: Mutex::new(None),
            has_run: AtomicBool::new(false),
            was_reported: AtomicBool::new(false),
        }
    }

    /// `job`, noting that the queue ran it when it does.
    pub(crate) fn watched<R>(
        &'static self,
        job: impl FnOnce() -> R + Send + 'static,
    ) -> impl FnOnce() -> R + Send + 'static {
        move || {
            self.ran_one();
            job()
        }
    }

    /// Notes that the queue took a closure: from the first on, waits for one
    /// to run. Called before a caller that waits for its closure does.
    pub(crate) fn took_one(&'static self) {
        self.took_one_with(PATIENCE);
    }

    fn took_one_with(&'static self, patience: Duration) {
        if self.has_run.load(Ordering::Relaxed) {
            return;
        }
        let queued = {
            let mut first = self.first_queued.lock().unwrap_or_else(|e| e.into_inner());
            if first.is_some() {
                return;
            }
            *first.insert(Instant::now())
        };
        let waiter = std::thread::Builder::new()
            .name(format!("{} dispatch watch", self.engine))
            .spawn(move || {
                std::thread::sleep(patience);
                if let Some(report) = self.report(queued, patience) {
                    crate::log_error(format_args!("{report}"));
                }
            });
        if let Err(error) = waiter {
            tracing::debug!("{} dispatch is not watched: {error}", self.engine);
        }
    }

    /// Notes that the closure of the last [`took_one`](Self::took_one) was
    /// refused after all.
    #[cfg_attr(
        not(any(feature = "godot", feature = "il2cpp-unity")),
        allow(dead_code)
    )]
    pub(crate) fn refused_one(&self) {
        *self.first_queued.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// What to log if no closure has run `patience` after the one handed
    /// over at `queued`, which nothing refused.
    fn report(&self, queued: Instant, patience: Duration) -> Option<String> {
        let first = *self.first_queued.lock().unwrap_or_else(|e| e.into_inner());
        if self.has_run.load(Ordering::SeqCst) || first != Some(queued) {
            return None;
        }
        self.was_reported.store(true, Ordering::SeqCst);
        Some(format!(
            "{} dispatch: a closure has waited {} seconds for the main thread and none has run \
             yet, so nothing is running the queue. {} Closures stay queued until something does.",
            self.engine,
            patience.as_secs(),
            self.run_by,
        ))
    }

    fn ran_one(&self) {
        if self.has_run.swap(true, Ordering::SeqCst) {
            return;
        }
        let waited = self
            .first_queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(Duration::ZERO, |queued| queued.elapsed());
        let thread = std::thread::current().id();
        if self.was_reported.load(Ordering::SeqCst) {
            crate::log(format_args!(
                "{} dispatch: the queue is running after all: its first closure waited {:.1} s",
                self.engine,
                waited.as_secs_f64(),
            ));
        }
        tracing::info!(
            "{} dispatch: the first closure ran, on {thread:?}, {} ms after it was queued",
            self.engine,
            waited.as_millis(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_mentions(text: &str) -> usize {
        std::fs::read_to_string(crate::LOG_FILE_PATH)
            .unwrap_or_default()
            .matches(text)
            .count()
    }

    fn wait_for_log(text: &str) {
        let started = Instant::now();
        while log_mentions(text) == 0 && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_queue_nothing_runs_is_reported_once_with_what_should_run_it() {
        static WATCH: QueueWatch = QueueWatch::new("unrun-test", "A test runs it.");
        for _ in 0..3 {
            WATCH.took_one_with(Duration::from_millis(1));
        }
        wait_for_log("unrun-test dispatch: a closure has waited");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(log_mentions("unrun-test dispatch: a closure has waited"), 1);
        assert_eq!(log_mentions("A test runs it."), 1);
        // A closure that runs after that is worth a line too.
        assert_eq!(WATCH.watched(|| 7)(), 7);
        WATCH.watched(|| ())();
        assert_eq!(log_mentions("unrun-test dispatch: the queue is running"), 1);
    }

    #[test]
    fn a_closure_the_queue_refused_is_not_waited_for() {
        static WATCH: QueueWatch = QueueWatch::new("refused-test", "A test runs it.");
        WATCH.took_one_with(Duration::from_millis(50));
        WATCH.refused_one();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(log_mentions("refused-test dispatch"), 0);
        // The next one it takes is.
        WATCH.took_one_with(Duration::from_millis(1));
        wait_for_log("refused-test dispatch: a closure has waited");
        assert_eq!(log_mentions("refused-test dispatch"), 1);
    }

    #[test]
    fn a_queue_that_runs_is_not_reported() {
        static WATCH: QueueWatch = QueueWatch::new("pumped-test", "A test runs it.");
        WATCH.took_one_with(Duration::from_millis(100));
        WATCH.watched(|| ())();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(log_mentions("pumped-test dispatch"), 0);
    }
}
