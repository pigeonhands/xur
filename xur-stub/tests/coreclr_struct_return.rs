#![cfg(all(feature = "hao-runtime", target_arch = "x86_64", target_os = "linux"))]

//! [`struct_return`] on CoreCLR. Passes without running anything where .NET
//! is not installed.

mod struct_return;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::Runtime;
use struct_return::Frontend;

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
    struct_return::run_case_in_this_process(&CORECLR);
}

#[test]
fn a_hook_on_a_method_returning_a_large_struct_keeps_its_arguments_and_result() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    struct_return::run_every_case(&CORECLR);
}
