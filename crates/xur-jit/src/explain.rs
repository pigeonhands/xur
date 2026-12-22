//! Saying what the JIT would do with a function, without compiling it.

use std::collections::HashSet;

use crate::reject::Reject;
use crate::{EntryInputs, FnSource, Jit, analysis, devirtualize, group};

impl Jit {
    /// What compiling `entry` would do, compiling nothing: the verdict on
    /// `entry` and on each function it reaches through direct calls, in the
    /// order they are found. `Ok` is a function that would be compiled;
    /// `Err` gives why one would be left to the interpreter (a function
    /// called from one that is left out is not looked at). A function with
    /// no body to compile (a native one) is not listed.
    ///
    /// The verdicts are for the functions as written: a closure, or a
    /// function whose inputs the VM observes before compiling, can come out
    /// differently when it is compiled.
    pub fn explain(&self, entry: u32, source: &dyn FnSource) -> Vec<(u32, Result<(), Reject>)> {
        let mut verdicts: Vec<(u32, Result<(), Reject>)> = Vec::new();
        let mut members = Vec::new();
        let mut seen = HashSet::new();
        let mut work = vec![entry];
        while let Some(def) = work.pop() {
            if !seen.insert(def) {
                continue;
            }
            let Some(function) = source.get(def) else {
                continue;
            };
            let inputs = EntryInputs::NONE;
            let function = devirtualize::prepare(function, source, inputs.capture_types);
            let analyzed = analysis::analyze_with_captures(
                &function,
                source,
                inputs.capture_types,
                inputs.untyped_ints,
            );
            match analyzed {
                Ok(analysis) => {
                    work.extend(
                        analysis::direct_callees(&function)
                            .into_iter()
                            .filter(|callee| !seen.contains(callee)),
                    );
                    verdicts.push((def, Ok(())));
                    members.push(group::Member {
                        def,
                        function,
                        analysis,
                        direct_calls: HashSet::new(),
                    });
                }
                Err(reason) => verdicts.push((def, Err(reason))),
            }
        }
        // The group must also agree on its calls: `entry` is turned down
        // when it holds a callee's result as another type than that returns.
        if let Err(reason) = group::settle(entry, &mut members, &|def| source.name(def))
            && let Some((_, verdict)) = verdicts.iter_mut().find(|(def, _)| *def == entry)
        {
            *verdict = Err(reason);
        }
        verdicts
    }
}
