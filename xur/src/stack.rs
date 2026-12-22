//! The thread programs are interpreted on.

use std::thread;

use anyhow::{Result, bail};

/// The interpreter's stack. Deep recursion in a Xur program recurses in the
/// interpreter too.
const STACK_SIZE: usize = 256 << 20;

/// Runs `work` on a thread with the interpreter's stack and waits for it.
/// Every command that runs Xur code does it there, so a program recurses
/// as deeply however it is started.
pub fn on_interpreter_stack<T: Send>(work: impl FnOnce() -> T + Send) -> Result<T> {
    let result = thread::scope(|scope| {
        thread::Builder::new()
            .name("main".to_owned())
            .stack_size(STACK_SIZE)
            .spawn_scoped(scope, work)
            .map(|handle| handle.join())
    });
    match result {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(_)) => bail!("the interpreter panicked"),
        Err(error) => bail!("couldn't start the interpreter: {error}"),
    }
}
