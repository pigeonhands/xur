#![cfg(all(feature = "mono", target_arch = "x86_64"))]

//! [`hook_overloads`] on Mono. Passes without running anything where Mono is
//! not installed.

mod hook_overloads;

use hao::dotnet::module::TargetRuntime;
use hao_runtime::{MonoOptions, Runtime};
use hook_overloads::Frontend;

#[test]
fn each_overload_is_hooked_with_its_own_signature() {
    let runtime = match Runtime::mono(&MonoOptions::default()) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("skipping: {error}");
            return;
        }
    };
    let frontend = Frontend {
        module: "mono",
        code: "",
        target: TargetRuntime::NetFramework,
    };
    hook_overloads::hook_both(&frontend, runtime);
}
