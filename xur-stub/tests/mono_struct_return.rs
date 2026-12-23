#![cfg(all(feature = "mono", target_arch = "x86_64", target_os = "linux"))]

//! [`struct_return`] on Mono. Passes without running anything where Mono is
//! not installed.

mod struct_return;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::{MonoOptions, Runtime};
use struct_return::Frontend;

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
    struct_return::run_case_in_this_process(&MONO);
}

#[test]
fn a_hook_on_a_method_returning_a_large_struct_keeps_its_arguments_and_result() {
    if let Err(error) = Runtime::mono(&MonoOptions::default()) {
        eprintln!("skipping: {error}");
        return;
    }
    struct_return::run_every_case(&MONO);
}
