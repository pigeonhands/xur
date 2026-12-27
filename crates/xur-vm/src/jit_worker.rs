//! Compiling hot functions and closures on a thread of their own.
//!
//! By default a function that gets hot is compiled by the call that made it
//! hot, which waits for the compiler. With
//! [`JitThread::Background`] that call hands the function to a [`JitWorker`]
//! instead and goes on interpreting; later calls run the compiled code once
//! the worker has it. The work is the same, but no call pauses for it, which
//! matters to a host that runs scripts on a thread with a deadline, such as
//! one frame of a game.
//!
//! Functions marked `#[jit(always)]` or `#[jit(eager)]` are still compiled by
//! their first call: they promise compiled code from the start.
//!
//! The worker is started by the first request and stopped when the
//! [`Vm`](crate::Vm) is dropped, which waits for the compile in progress.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;

use xur_bytecode::Function;
use xur_resolve::DefId;

use crate::Shared;
use crate::interp::closure_jit::InputTypes;

/// The thread that compiles a function or closure once it is hot. Set with
/// [`Vm::set_jit_thread`](crate::Vm::set_jit_thread), before the program
/// runs. (Requires the `jit-background` feature.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum JitThread {
    /// The thread that made the call which got it hot. That call waits for
    /// the compiler and is the first to run the compiled code. The default.
    #[default]
    Calling,
    /// A thread the VM starts for compiling. The call that got the function
    /// hot, and the calls after it, are interpreted until the compiled code
    /// is ready. A hot loop changes over to its own while it is running.
    Background,
}

impl JitThread {
    /// The thread the `XUR_JIT` environment variable names: `sync` is
    /// [`Calling`](Self::Calling) and `background` is
    /// [`Background`](Self::Background). Any other value, or none, gives
    /// `default`.
    ///
    /// ```
    /// # use xur_vm::{JitThread, Vm};
    /// fn compile_off_the_script_thread(vm: &Vm) {
    ///     vm.set_jit_thread(JitThread::from_env_or(JitThread::Background));
    /// }
    /// ```
    pub fn from_env_or(default: Self) -> Self {
        Self::from_setting(std::env::var("XUR_JIT").ok().as_deref()).unwrap_or(default)
    }

    /// The thread a value of `XUR_JIT` names, if it names one.
    fn from_setting(setting: Option<&str>) -> Option<Self> {
        match setting? {
            "sync" => Some(Self::Calling),
            "background" => Some(Self::Background),
            _ => None,
        }
    }
}

/// Something for the worker to compile.
pub(crate) enum Job {
    /// A function, with the functions it calls.
    Function(DefId),
    /// A closure's code, for the inputs it had when it got hot.
    Closure {
        body: Arc<Function>,
        inputs: InputTypes,
    },
}

/// A VM's compile thread and the functions waiting for it.
pub(crate) struct JitWorker {
    /// Whether hot code is compiled by the worker (see [`JitThread`]).
    background: AtomicBool,
    /// The functions queued or being compiled, so each is queued once
    /// however many interpreters find it hot.
    pending: Mutex<HashSet<DefId>>,
    thread: Mutex<WorkerThread>,
}

enum WorkerThread {
    NotStarted,
    Running {
        jobs: Sender<Job>,
        handle: JoinHandle<()>,
    },
    /// Stopped with its VM, or it could not be started: hot code is compiled
    /// by the calling thread.
    Unavailable,
}

impl JitWorker {
    pub(crate) fn new() -> Self {
        Self {
            background: AtomicBool::new(false),
            pending: Mutex::new(HashSet::new()),
            thread: Mutex::new(WorkerThread::NotStarted),
        }
    }

    pub(crate) fn set_thread(&self, thread: JitThread) {
        self.background
            .store(thread == JitThread::Background, Ordering::Relaxed);
    }

    #[inline]
    fn is_background(&self) -> bool {
        self.background.load(Ordering::Relaxed)
    }

    /// Hands `job` to the worker of `shared`, starting it if need be. Gives
    /// the job back if there is no worker to take it.
    fn submit(&self, shared: &Arc<Shared>, job: Job) -> Result<(), Job> {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        if let WorkerThread::NotStarted = *thread {
            let (jobs, queue) = mpsc::channel();
            let weak = Arc::downgrade(shared);
            *thread = match std::thread::Builder::new()
                .name("xur-jit".to_owned())
                .stack_size(WORKER_STACK_SIZE)
                .spawn(move || run(&weak, &queue))
            {
                Ok(handle) => WorkerThread::Running { jobs, handle },
                Err(_) => WorkerThread::Unavailable,
            };
        }
        match &*thread {
            WorkerThread::Running { jobs, .. } => jobs.send(job).map_err(|refused| refused.0),
            WorkerThread::NotStarted | WorkerThread::Unavailable => Err(job),
        }
    }

    /// Stops the worker and waits for the compile it is doing, if any; what
    /// is still queued is dropped. Hot code is compiled by the calling
    /// thread from here on.
    pub(crate) fn stop(&self) {
        let thread = std::mem::replace(
            &mut *self.thread.lock().unwrap_or_else(PoisonError::into_inner),
            WorkerThread::Unavailable,
        );
        if let WorkerThread::Running { jobs, handle } = thread {
            // Closing the queue is what ends the worker's loop.
            drop(jobs);
            // A worker that panicked has nothing left to wait for.
            let _ = handle.join();
        }
    }
}

/// The worker's stack. Compiling recurses over the code's structure, so it
/// gets more than a thread's default.
const WORKER_STACK_SIZE: usize = 8 << 20;

/// The worker's loop: compiles each job as it arrives, until the queue is
/// closed or the VM is gone. The VM's state is held only while a job is
/// compiled, so the worker never keeps a dropped VM alive.
fn run(shared: &Weak<Shared>, queue: &Receiver<Job>) {
    while let Ok(job) = queue.recv() {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        match job {
            Job::Function(def) => {
                // Caches the outcome for every function of the group.
                shared.jit_compiled(def);
                shared
                    .jit_worker
                    .pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&def);
            }
            Job::Closure { body, inputs } => {
                shared.add_closure_version(&body, inputs);
            }
        }
    }
}

impl Shared {
    /// The decision for the hot function `def`: compiled code, or `None` to
    /// interpret it for good. With [`JitThread::Background`] the outer
    /// `None` means it is queued or being compiled: the caller interprets
    /// this call and asks again later.
    pub(crate) fn jit_compiled_when_hot(
        self: &Arc<Self>,
        def: DefId,
    ) -> Option<Option<Arc<xur_jit::CompiledFn>>> {
        if !self.jit_worker.is_background() {
            return Some(self.jit_compiled(def));
        }
        if let Some(decided) = self.jit_decided(def) {
            return Some(decided);
        }
        let newly_pending = self
            .jit_worker
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(def);
        if newly_pending && self.jit_worker.submit(self, Job::Function(def)).is_err() {
            // No worker: compile it here, as without one.
            self.jit_worker
                .pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&def);
            return Some(self.jit_compiled(def));
        }
        None
    }

    /// Hands the hot closure code `body` to the worker to compile for
    /// `inputs`. Gives them back if hot code is compiled by the calling
    /// thread, or there is no worker.
    pub(crate) fn compile_closure_in_background(
        self: &Arc<Self>,
        body: &Arc<Function>,
        inputs: InputTypes,
    ) -> Result<(), InputTypes> {
        if !self.jit_worker.is_background() {
            return Err(inputs);
        }
        let job = Job::Closure {
            body: Arc::clone(body),
            inputs,
        };
        self.jit_worker.submit(self, job).map_err(|job| match job {
            Job::Closure { inputs, .. } => inputs,
            Job::Function(_) => unreachable!("the job handed back is the one submitted"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_setting_names_a_thread_or_leaves_the_default() {
        assert_eq!(
            JitThread::from_setting(Some("sync")),
            Some(JitThread::Calling)
        );
        assert_eq!(
            JitThread::from_setting(Some("background")),
            Some(JitThread::Background)
        );
        // `off` is the adaptive JIT's switch, not a thread.
        assert_eq!(JitThread::from_setting(Some("off")), None);
        assert_eq!(JitThread::from_setting(Some("")), None);
        assert_eq!(JitThread::from_setting(None), None);
        assert_eq!(JitThread::default(), JitThread::Calling);
    }
}
