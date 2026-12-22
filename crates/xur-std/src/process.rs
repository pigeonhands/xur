//! `std::process`: spawning and controlling OS child processes.
//!
//! ```text
//! let child = std::process::spawn("sleep", ["5"]).unwrap();
//! io::println("pid {}", child.pid());
//! child.kill().unwrap();
//! child.wait().unwrap();
//! ```

use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::RawSig;
use xur_runtime::{Registry, RunResult, RuntimeError, TypeDesc, Value};

use crate::{error_text, result};
use xur_runtime::lock;

/// A spawned child process.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Process(Arc<Mutex<Child>>);

/// Waits for `process` to exit, giving its exit code. It asks again and
/// again instead of blocking in the OS with the child locked, so another
/// thread can still `kill` the process being waited for.
fn wait(process: &Process) -> Result<i32, String> {
    let mut pause = Duration::from_micros(200);
    loop {
        if let Some(status) = lock(&process.0).try_wait().map_err(error_text)? {
            return Ok(status.code().unwrap_or(-1));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(10));
    }
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::process", |module| {
        module
            .raw_function_sig(
                "spawn",
                RawSig::new()
                    .param("program", TypeDesc::STR)
                    .param("args", TypeDesc::list(TypeDesc::STR))
                    .returns(TypeDesc::of::<Result<Process, String>>()),
                |cx, args| {
                    let [Value::Str(program), Value::List(args_list)] = args else {
                        return Err(RuntimeError::new(
                            "`spawn` takes a program path and a list of arguments",
                        ));
                    };
                    let program_args: Vec<String> = xur_runtime::lock(args_list)
                        .iter()
                        .map(|value| match value {
                            Value::Str(s) => Ok(s.to_string()),
                            other => Err(RuntimeError::new(format!(
                                "expected a string argument, found {}",
                                other.kind()
                            ))),
                        })
                        .collect::<RunResult<_>>()?;
                    match std::process::Command::new(&**program)
                        .args(&program_args)
                        .spawn()
                    {
                        Ok(child) => {
                            let value = into_value(cx, Process(Arc::new(Mutex::new(child))))?;
                            Ok(result(cx, Ok(value)))
                        }
                        Err(error) => Ok(result(cx, Err(error_text(error)))),
                    }
                },
            )
            .ty::<Process>()
            .method("pid", |p: &Process| lock(&p.0).id())
            .method("kill", |p: &Process| lock(&p.0).kill().map_err(error_text))
            // By value: the handle is not held while this waits.
            .named_function("wait", &["self"], |p: Process| wait(&p))
            .method("try_wait", |p: &Process| {
                lock(&p.0)
                    .try_wait()
                    .map(|status| status.map(|s| s.code().unwrap_or(-1)))
                    .map_err(error_text)
            });
    });
}
