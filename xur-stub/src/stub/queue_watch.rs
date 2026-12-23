//! Tells a script when nothing runs a main-thread queue.
//!
//! A queue takes closures as soon as something is set up to run it once a
//! frame. Whether the game ever gets there is another matter: the method the
//! queue is run from may be one this game never calls. The closures are then
//! held for good, and all a script sees is that nothing happens. The log
//! says so, once, a few seconds after the first closure was handed over
//! ([`MainThreadQueue::on_stall`]), with what the engine at hand runs its
//! queue from.

use std::time::Duration;

use hao_runtime::dispatch::{MainThreadQueue, Stall};

/// How long the first closure may wait before that is worth a line in the
/// log. Longer than a hitch, short enough to be there when someone looks.
const PATIENCE: Duration = Duration::from_secs(5);

/// Has the log say so when nothing runs `queue`. `engine` names the queue's
/// module, and `run_by` says what runs the queue, and so what to look at when
/// nothing does. Called once per queue, before work is queued.
pub(crate) fn watch(queue: &MainThreadQueue, engine: &'static str, run_by: &'static str) {
    watch_for(PATIENCE, queue, engine, run_by);
}

fn watch_for(
    patience: Duration,
    queue: &MainThreadQueue,
    engine: &'static str,
    run_by: &'static str,
) {
    queue.on_stall(patience, move |stall| match stall {
        Stall::NothingRuns { waited } => crate::log_error(format_args!(
            "{engine} dispatch: a closure has waited {} seconds for the main thread and none has \
             run yet, so nothing is running the queue. {run_by} Closures stay queued until \
             something does.",
            waited.as_secs(),
        )),
        Stall::RunsAfterAll { waited } => crate::log(format_args!(
            "{engine} dispatch: the queue is running after all: its first closure waited {:.1} s",
            waited.as_secs_f64(),
        )),
        other => crate::log(format_args!("{engine} dispatch: {other:?}")),
    });
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn log_mentions(text: &str) -> usize {
        std::fs::read_to_string(crate::LOG_FILE_PATH)
            .unwrap_or_default()
            .matches(text)
            .count()
    }

    #[test]
    fn a_queue_nothing_runs_is_logged_with_what_should_run_it() {
        let queue = MainThreadQueue::new();
        queue.mark_pump_installed();
        // The log file may hold what an earlier run of this test wrote.
        let name = format!("unrun-test-{}", std::process::id()).leak();
        let advice = format!("The test {name} runs it.").leak();
        let has_waited = format!("{name} dispatch: a closure has waited");
        watch_for(Duration::from_millis(1), &queue, name, advice);
        for _ in 0..3 {
            queue.queue(|| ()).unwrap();
        }
        let started = Instant::now();
        while log_mentions(&has_waited) == 0 && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(log_mentions(&has_waited), 1);
        assert_eq!(log_mentions(advice), 1);
        // That it runs after that is worth a line too.
        queue.run_pending();
        assert_eq!(
            log_mentions(&format!("{name} dispatch: the queue is running")),
            1
        );
    }
}
