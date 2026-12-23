#![cfg(all(feature = "mono", target_arch = "x86_64", target_os = "linux"))]

//! [`hook_collects`] on Mono. Passes without running anything where Mono is
//! not installed.

mod hook_collects;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::{MonoOptions, Runtime};
use hook_collects::Frontend;

const MONO: Frontend = Frontend {
    module: "mono",
    object: "mono::Object",
    code: "",
    target: TargetRuntime::NetFramework,
    test: "one_case_in_this_process",
    start: || Runtime::mono(&MonoOptions::default()).unwrap(),
    moves: false,
};

#[test]
fn one_case_in_this_process() {
    hook_collects::run_case_in_this_process(&MONO);
}

#[test]
fn a_collection_in_a_callback_keeps_what_the_methods_above_hold() {
    if let Err(error) = Runtime::mono(&MonoOptions::default()) {
        eprintln!("skipping: {error}");
        return;
    }
    hook_collects::run_every_case(&MONO);
}
