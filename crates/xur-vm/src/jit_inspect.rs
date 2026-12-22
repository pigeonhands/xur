//! Asking a [`Vm`] what its JIT makes of a function.

use xur_resolve::DefId;

use crate::{JitFns, Vm};

/// What the JIT would do with one function (see [`Vm::jit_explain`]).
#[derive(Clone, Debug, PartialEq)]
pub struct JitVerdict {
    pub function: DefId,
    /// The path the function is known by, such as `math::div`.
    pub name: String,
    /// `Ok` if it would be compiled, or why it is left to the interpreter.
    pub verdict: Result<(), xur_jit::Reject>,
}

impl Vm {
    /// What the JIT would do with `function` and with each function it
    /// reaches through direct calls, compiling nothing; `function` comes
    /// first. `Err` says why this VM cannot compile at all (see
    /// [`jit_available`](Self::jit_available)). A function that is native,
    /// or marked `#[jit(never)]`, is not listed.
    pub fn jit_explain(&self, function: DefId) -> Result<Vec<JitVerdict>, String> {
        self.jit_available()?;
        let source = JitFns(&self.shared);
        let verdicts = self
            .shared
            .jit
            .with(|jit| jit.explain(function.as_u32(), &source))?;
        let program = self.shared.program();
        let resolutions = program.resolutions();
        Ok(verdicts
            .into_iter()
            .map(|(def, verdict)| {
                let function = DefId::from_u32(def);
                JitVerdict {
                    function,
                    name: resolutions.def_path(function),
                    verdict,
                }
            })
            .collect())
    }

    /// Compiles `function` now, with the functions it calls directly, as its
    /// first call would in a VM that compiles it; says whether it now has
    /// compiled code. The [JIT events](Self::set_jit_events) say why not.
    pub fn jit_compile(&self, function: DefId) -> bool {
        !self.shared.jit_switches.is_off() && self.shared.jit_compiled(function).is_some()
    }

    /// Installs a sink given the code generator's IR of each function as it
    /// is compiled: `sink(name, ir)`. A debugging view; does nothing in a VM
    /// whose compiler cannot be built.
    pub fn set_jit_ir_sink(&self, sink: xur_jit::IrSink) {
        // A compiler that could not be built compiles nothing to show.
        let _ = self.shared.jit.with(|jit| jit.set_ir_sink(sink));
    }
}
