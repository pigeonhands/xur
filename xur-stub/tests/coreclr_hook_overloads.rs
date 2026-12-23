#![cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]

//! [`hook_overloads`] on CoreCLR. Passes without running anything where .NET
//! is not installed.

mod hook_overloads;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::Runtime;
use hook_overloads::Frontend;

#[test]
fn each_overload_is_hooked_with_its_own_signature() {
    if hao_runtime::find_dotnet_root().is_none() {
        eprintln!("skipping: .NET is not installed");
        return;
    }
    let frontend = Frontend {
        module: "coreclr",
        code: ".resolve_jit_body().unwrap()",
        target: TargetRuntime::NetCoreImplementation(9),
    };
    hook_overloads::hook_both(&frontend, Runtime::coreclr().unwrap());
}
