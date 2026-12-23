#![cfg(all(feature = "hao-runtime", target_arch = "x86_64", target_os = "linux"))]

//! [`hook_collects`] on CoreCLR, whose collector moves objects and finds the
//! ones a managed method holds only by walking the stack, past the hook.
//! Passes without running anything where .NET is not installed.

mod hook_collects;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::Runtime;
use hook_collects::Frontend;

const CORECLR: Frontend = Frontend {
    module: "coreclr",
    object: "coreclr::ManagedObject",
    code: ".resolve_jit_body().unwrap()",
    target: TargetRuntime::NetCoreImplementation(9),
    test: "one_case_in_this_process",
    start: || Runtime::coreclr().unwrap(),
    moves: true,
};

#[test]
fn one_case_in_this_process() {
    hook_collects::run_case_in_this_process(&CORECLR);
}

#[test]
fn a_collection_in_a_callback_keeps_what_the_methods_above_hold() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    hook_collects::run_every_case(&CORECLR);
}
