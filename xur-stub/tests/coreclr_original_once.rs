#![cfg(all(feature = "hao-runtime", target_arch = "x86_64", target_os = "linux"))]

//! [`original_once`] on CoreCLR. Passes without running anything where .NET
//! is not installed.

mod original_once;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::Runtime;
use original_once::Frontend;

const CORECLR: Frontend = Frontend {
    module: "coreclr",
    object: "coreclr::ManagedObject",
    code: ".resolve_jit_body().unwrap()",
    target: TargetRuntime::NetCoreImplementation(9),
    test: "one_case_in_this_process",
    start: || Runtime::coreclr().unwrap(),
};

#[test]
fn one_case_in_this_process() {
    original_once::run_case_in_this_process(&CORECLR);
}

#[test]
fn the_original_a_callback_runs_runs_once_and_its_exception_reaches_the_caller() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    original_once::run_every_case(&CORECLR);
}

#[test]
fn two_hooks_on_a_method_both_run_and_the_last_one_comes_off_first() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    original_once::run_every_stack(&CORECLR);
}
