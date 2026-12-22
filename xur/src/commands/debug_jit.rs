//! `xur debug jit`: what the JIT would do with each function of a program.

use anyhow::Result;

use crate::source::ProgramSource;

/// Prints, for each function of the program's root file (or the one known by
/// `only`), whether the JIT would compile it or why it would not, and the
/// same for the functions it calls directly. With `ir`, also compiles each
/// and prints the code generator's IR. Runs nothing of the program.
#[cfg(feature = "jit")]
pub fn jit(source: &ProgramSource, only: Option<&str>, ir: bool) -> Result<()> {
    use std::io::{self, Write};

    use xur_bytecode::{ItemIndex, ItemRef};
    use xur_vm::Vm;

    use crate::load::{fail_on_errors, load_program};

    let (program, registry, diags) = load_program(source)?;
    let root = source.name();
    fail_on_errors(&program.krate.source_map, &root, diags, "compile")?;

    // The root file's functions, in the order they are written.
    let mut functions: Vec<_> = ItemIndex::new(&program)
        .iter()
        .filter_map(|(def, item)| match item {
            ItemRef::Fn { item, module, .. } if module == program.krate.root => {
                Some((item.body.span.start, def))
            }
            _ => None,
        })
        .collect();
    functions.sort_by_key(|(start, _)| *start);
    let functions: Vec<_> = functions
        .into_iter()
        .map(|(_, def)| (def, program.resolutions().def_path(def)))
        .filter(|(_, name)| only.is_none_or(|only| name == only))
        .collect();
    if let (Some(only), true) = (only, functions.is_empty()) {
        anyhow::bail!("`{root}` has no function `{only}`");
    }

    let vm = Vm::new(program, registry, Box::new(io::sink()));
    vm.jit_available()
        .map_err(|why| anyhow::anyhow!("nothing is compiled: {why}"))?;
    if ir {
        vm.set_jit_ir_sink(Box::new(|name, ir| println!("--- {name}\n{ir}")));
    }
    let mut out = io::stdout().lock();
    for (def, name) in functions {
        let verdicts = vm.jit_explain(def).map_err(anyhow::Error::msg)?;
        if verdicts.is_empty() {
            writeln!(
                out,
                "{name}: stays interpreted: it is marked `#[jit(never)]`"
            )?;
            continue;
        }
        for (index, verdict) in verdicts.iter().enumerate() {
            let indent = if index == 0 { "" } else { "  calls " };
            match &verdict.verdict {
                Ok(()) => writeln!(out, "{indent}{}: compiles", verdict.name)?,
                Err(why) => writeln!(out, "{indent}{}: stays interpreted: {why}", verdict.name)?,
            }
        }
        if ir && verdicts[0].verdict.is_ok() {
            out.flush()?;
            vm.jit_compile(def);
        }
    }
    Ok(())
}

#[cfg(not(feature = "jit"))]
pub fn jit(_source: &ProgramSource, _only: Option<&str>, _ir: bool) -> Result<()> {
    anyhow::bail!("this build of xur has no JIT; build it with `--features jit`")
}
