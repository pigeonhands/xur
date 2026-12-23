#![cfg(all(feature = "mono", target_arch = "x86_64", target_os = "linux"))]

//! [`original_once`] on Mono. Passes without running anything where Mono is
//! not installed.

mod original_once;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::{MonoOptions, Runtime};
use original_once::Frontend;

const MONO: Frontend = Frontend {
    module: "mono",
    object: "mono::Object",
    code: "",
    target: TargetRuntime::NetFramework,
    test: "one_case_in_this_process",
    start: || Runtime::mono(&MonoOptions::default()).unwrap(),
};

#[test]
fn one_case_in_this_process() {
    original_once::run_case_in_this_process(&MONO);
}

#[test]
fn the_original_a_callback_runs_runs_once_and_its_exception_reaches_the_caller() {
    if let Err(error) = Runtime::mono(&MonoOptions::default()) {
        eprintln!("skipping: {error}");
        return;
    }
    original_once::run_every_case(&MONO);
}

#[test]
fn two_hooks_on_a_method_both_run_and_the_last_one_comes_off_first() {
    if let Err(error) = Runtime::mono(&MonoOptions::default()) {
        eprintln!("skipping: {error}");
        return;
    }
    original_once::run_every_stack(&MONO);
}
