//! Frames handed from a render thread to a script's draw loop.
//!
//! An overlay's render thread gets an egui context once a frame; the script
//! draws on its own thread, in a loop it entered with `egui::run`. A
//! [`FrameBridge`] joins the two: the render thread [`offer`]s each frame's
//! context and waits while the script's loop ([`run`]) draws on it, so what
//! the script paints lands in that frame.
//!
//! The render thread is the game's, so it never waits without bound:
//!
//! - a frame offered while no loop is running is not waited for;
//! - a loop that ends, however it ends (its draw function panicking
//!   included), releases a render thread waiting on it;
//! - a draw that takes longer than the wait [`offer`] is given is left to
//!   finish on its own, and until it has, later frames are not waited for.
//!
//! [`offer`]: FrameBridge::offer
//! [`run`]: FrameBridge::run

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest a render thread waits for the script to draw one frame.
pub(crate) const FRAME_WAIT: Duration = Duration::from_secs(5);

/// What became of a frame the render thread offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Offered {
    /// The script drew on it.
    Drawn,
    /// No script loop is running, so nothing would draw on it.
    NotRunning,
    /// The script is still drawing an earlier frame that timed out.
    StillDrawing,
    /// The script didn't finish drawing in time; it was left to.
    TimedOut,
    /// The bridge is shut down.
    ShutDown,
}

/// A second draw loop was started while one was running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AlreadyRunning;

struct State<C> {
    /// A frame the render thread offered that the loop hasn't taken yet.
    offered: Option<C>,
    /// A script's draw loop is running.
    running: bool,
    /// The loop took a frame and is drawing on it.
    drawing: bool,
    shut_down: bool,
}

/// One overlay's hand-over of frames (each a context `C`) from its render
/// thread to the script's draw loop. See the [module docs](self).
pub(crate) struct FrameBridge<C> {
    state: Mutex<State<C>>,
    changed: Condvar,
    frames: AtomicU64,
}

impl<C> FrameBridge<C> {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                offered: None,
                running: false,
                drawing: false,
                shut_down: false,
            }),
            changed: Condvar::new(),
            frames: AtomicU64::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, State<C>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many frames the render thread has offered.
    pub(crate) fn frame_count(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Ends the draw loop and stops frames being waited for, for good.
    // Only the Unity overlay is told of a shutdown and runs a queue.
    #[cfg_attr(not(feature = "egui"), allow(dead_code))]
    pub(crate) fn shut_down(&self) {
        self.state().shut_down = true;
        self.changed.notify_all();
    }

    /// Wakes a render thread waiting in [`offer`](Self::offer), so it runs
    /// its `while_waiting` again.
    // Only the Unity overlay is told of a shutdown and runs a queue.
    #[cfg_attr(not(feature = "egui"), allow(dead_code))]
    pub(crate) fn wake(&self) {
        // Taken so the wake can't fall between the waiter's check and its wait.
        let _state = self.state();
        self.changed.notify_all();
    }

    /// The render thread's call, once a frame: hands `frame` to the script's
    /// draw loop and waits, at most `wait`, until the script has drawn on it.
    /// `while_waiting` runs each time the wait is woken with the frame not
    /// yet drawn, for work the script may be waiting on this thread to do.
    pub(crate) fn offer(
        &self,
        frame: C,
        wait: Duration,
        mut while_waiting: impl FnMut(),
    ) -> Offered {
        self.frames.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state();
        if state.shut_down {
            return Offered::ShutDown;
        }
        if !state.running {
            return Offered::NotRunning;
        }
        if state.drawing {
            return Offered::StillDrawing;
        }
        state.offered = Some(frame);
        self.changed.notify_all();

        let deadline = Instant::now() + wait;
        loop {
            if state.offered.is_none() && !state.drawing {
                return Offered::Drawn;
            }
            let ended = if state.shut_down {
                Some(Offered::ShutDown)
            } else if !state.running {
                Some(Offered::NotRunning)
            } else if Instant::now() >= deadline {
                Some(Offered::TimedOut)
            } else {
                None
            };
            if let Some(ended) = ended {
                // A frame the loop took stays the script's to finish.
                state.offered = None;
                return ended;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            state = self
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if state.offered.is_some() || state.drawing {
                drop(state);
                while_waiting();
                state = self.state();
            }
        }
    }

    /// The script's draw loop: calls `draw` with each frame the render thread
    /// offers, until the bridge is shut down.
    ///
    /// # Errors
    /// [`AlreadyRunning`] when a loop is running already: a frame goes to one
    /// draw function.
    pub(crate) fn run(&self, mut draw: impl FnMut(&C)) -> Result<(), AlreadyRunning> {
        {
            let mut state = self.state();
            if state.running {
                return Err(AlreadyRunning);
            }
            state.running = true;
        }
        let _running = Running(self);
        loop {
            let frame = {
                let mut state = self.state();
                loop {
                    if state.shut_down {
                        return Ok(());
                    }
                    if let Some(frame) = state.offered.take() {
                        state.drawing = true;
                        break frame;
                    }
                    state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            };
            let _drawing = Drawing(self);
            draw(&frame);
        }
    }
}

/// Marks the draw loop ended when dropped, so no render thread waits on a
/// loop that is gone.
struct Running<'a, C>(&'a FrameBridge<C>);

impl<C> Drop for Running<'_, C> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.running = false;
        state.offered = None;
        drop(state);
        self.0.changed.notify_all();
    }
}

/// Marks the frame drawn when dropped: also when the draw function panicked.
struct Drawing<'a, C>(&'a FrameBridge<C>);

impl<C> Drop for Drawing<'_, C> {
    fn drop(&mut self) {
        self.0.state().drawing = false;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::thread;

    const LONG: Duration = Duration::from_secs(30);

    /// Offers frames until one is taken by a running loop, so a test needn't
    /// race the loop's start.
    fn offer_once_running(bridge: &FrameBridge<u32>, frame: u32, wait: Duration) -> Offered {
        loop {
            match bridge.offer(frame, wait, || {}) {
                Offered::NotRunning => thread::yield_now(),
                offered => return offered,
            }
        }
    }

    #[test]
    fn a_frame_is_drawn_before_the_render_thread_goes_on() {
        let bridge = Arc::new(FrameBridge::<u32>::new());
        let drawn = Arc::new(Mutex::new(Vec::new()));
        let script = {
            let (bridge, drawn) = (Arc::clone(&bridge), Arc::clone(&drawn));
            thread::spawn(move || bridge.run(|frame| drawn.lock().unwrap().push(*frame)))
        };
        assert_eq!(offer_once_running(&bridge, 1, LONG), Offered::Drawn);
        assert_eq!(*drawn.lock().unwrap(), [1]);
        assert_eq!(bridge.offer(2, LONG, || {}), Offered::Drawn);
        assert_eq!(*drawn.lock().unwrap(), [1, 2]);

        bridge.shut_down();
        assert_eq!(script.join().unwrap(), Ok(()));
        assert_eq!(bridge.offer(3, LONG, || {}), Offered::ShutDown);
    }

    #[test]
    fn a_frame_with_no_loop_running_is_not_waited_for() {
        let bridge = FrameBridge::<u32>::new();
        let started = Instant::now();
        assert_eq!(bridge.offer(1, LONG, || {}), Offered::NotRunning);
        assert!(started.elapsed() < LONG);
        assert_eq!(bridge.frame_count(), 1);
    }

    #[test]
    fn a_second_loop_is_refused_while_one_runs() {
        let bridge = Arc::new(FrameBridge::<u32>::new());
        let script = {
            let bridge = Arc::clone(&bridge);
            thread::spawn(move || bridge.run(|_| {}))
        };
        assert_eq!(offer_once_running(&bridge, 1, LONG), Offered::Drawn);
        assert_eq!(bridge.run(|_| {}), Err(AlreadyRunning));
        // The refused loop didn't end the one that is running.
        assert_eq!(bridge.offer(2, LONG, || {}), Offered::Drawn);
        bridge.shut_down();
        script.join().unwrap().unwrap();
    }

    #[test]
    fn a_draw_that_panics_releases_the_render_thread() {
        let bridge = Arc::new(FrameBridge::<u32>::new());
        let script = {
            let bridge = Arc::clone(&bridge);
            thread::spawn(move || bridge.run(|_| panic!("the draw function failed")))
        };
        // The frame ends with the draw function, drawn or not.
        let started = Instant::now();
        let offered = offer_once_running(&bridge, 1, LONG);
        assert!(started.elapsed() < LONG);
        assert!(matches!(offered, Offered::Drawn | Offered::NotRunning));
        // The loop is gone with it: no later frame is waited for.
        assert!(script.join().is_err());
        assert_eq!(bridge.offer(2, LONG, || {}), Offered::NotRunning);
        // And another loop can start.
        bridge.shut_down();
        assert_eq!(bridge.run(|_| {}), Ok(()));
    }

    #[test]
    fn a_slow_draw_is_left_to_finish_and_not_waited_for_again() {
        let bridge = Arc::new(FrameBridge::<u32>::new());
        let release = Arc::new(AtomicBool::new(false));
        let script = {
            let (bridge, release) = (Arc::clone(&bridge), Arc::clone(&release));
            thread::spawn(move || {
                bridge.run(|_| {
                    while !release.load(Ordering::Relaxed) {
                        thread::yield_now();
                    }
                })
            })
        };
        let short = Duration::from_millis(50);
        assert_eq!(offer_once_running(&bridge, 1, short), Offered::TimedOut);
        // The script is still on frame 1: frame 2 costs the game nothing.
        let started = Instant::now();
        assert_eq!(bridge.offer(2, LONG, || {}), Offered::StillDrawing);
        assert!(started.elapsed() < LONG);

        release.store(true, Ordering::Relaxed);
        // Once it has finished, frames are drawn again.
        loop {
            match bridge.offer(3, LONG, || {}) {
                Offered::StillDrawing => thread::yield_now(),
                offered => {
                    assert_eq!(offered, Offered::Drawn);
                    break;
                }
            }
        }
        bridge.shut_down();
        script.join().unwrap().unwrap();
    }

    #[test]
    fn a_waiting_render_thread_does_the_work_it_is_woken_for() {
        let bridge = Arc::new(FrameBridge::<u32>::new());
        let work_done = Arc::new(AtomicBool::new(false));
        let script = {
            let (bridge, work_done) = (Arc::clone(&bridge), Arc::clone(&work_done));
            thread::spawn(move || {
                let waker = Arc::clone(&bridge);
                bridge.run(|_| {
                    // The draw waits on work only the render thread can do.
                    while !work_done.load(Ordering::Relaxed) {
                        waker.wake();
                        thread::yield_now();
                    }
                })
            })
        };
        let offered = loop {
            let work_done = Arc::clone(&work_done);
            match bridge.offer(1, LONG, move || work_done.store(true, Ordering::Relaxed)) {
                Offered::NotRunning => thread::yield_now(),
                offered => break offered,
            }
        };
        assert_eq!(offered, Offered::Drawn);
        bridge.shut_down();
        script.join().unwrap().unwrap();
    }
}
