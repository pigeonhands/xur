//! `xur check`: type-checking a program without running it.

use anyhow::Result;
use xur_errors::{Diag, Level};
use xur_resolve::{ItemIndex, Program};
use xur_runtime::Registry;
use xur_types::Options;

use crate::load::{fail_on_errors, load_program};
use crate::source::ProgramSource;

/// Checks the program `source` is the root of, failing if it has type
/// errors.
pub fn check(source: &ProgramSource, strict: bool) -> Result<()> {
    let (program, registry, diags) = load_program(source)?;
    let root = source.name();
    let source_map = &program.krate.source_map;
    fail_on_errors(source_map, &root, diags, "compile")?;
    let mut errors = type_diagnostics(&program, &registry, Options { strict }, Level::Error);
    let lowering_errors = lowering_diagnostics(&program, &errors);
    errors.extend(lowering_errors);
    fail_on_errors(source_map, &root, errors, "type-check")?;
    println!("no type errors in `{root}`");
    Ok(())
}

/// The mistakes in `program` that are only found when its code is lowered
/// to bytecode (a struct literal missing a field, `break` outside a loop,
/// ...), which would otherwise show up when the code runs. Those at a place
/// one of `reported` already covers are left out.
pub fn lowering_diagnostics(program: &Program, reported: &[Diag]) -> Vec<Diag> {
    let items = ItemIndex::new(program);
    let mut diags = xur_bytecode::lower_program(program, &items).diags;
    diags.retain(|diag| {
        reported
            .iter()
            .all(|other| diag.span.end <= other.span.start || other.span.end <= diag.span.start)
    });
    diags
}

/// The type errors in `program`, as diagnostics of `level`.
pub fn type_diagnostics(
    program: &Program,
    registry: &Registry,
    options: Options,
    level: Level,
) -> Vec<Diag> {
    let items = ItemIndex::new(program);
    xur_types::check_program_with(program, &items, registry, options)
        .diagnostics(program, registry, level)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use xur_span::MemoryFileLoader;

    use super::*;

    fn errors(src: &str) -> Vec<String> {
        let registry = Arc::new(xur_std::registry());
        let (program, diags) = Program::load(
            Path::new("main.xur"),
            Box::new(MemoryFileLoader::new([("main.xur", src)])),
            Box::new(Arc::clone(&registry)),
            Some(xur_std::PRELUDE),
        )
        .unwrap();
        assert!(diags.is_empty(), "{diags:?}");
        let mut errors = type_diagnostics(&program, &registry, Options::default(), Level::Error);
        let lowering_errors = lowering_diagnostics(&program, &errors);
        errors.extend(lowering_errors);
        errors.into_iter().map(|diag| diag.message).collect()
    }

    #[test]
    fn a_mistake_found_by_lowering_is_reported() {
        let src = "
            struct P { a: i64, b: i64 }
            fn unused() { let p = P { a: 1 }; }
            fn main() {}";
        assert_eq!(errors(src), ["missing field(s) `b`"]);
    }

    #[test]
    fn a_mistake_both_find_is_reported_once() {
        let src = "
            enum E { T(i64) }
            fn main() { let t = E::T(1, 2); }";
        assert_eq!(errors(src), ["`E::T` takes 1 argument but 2 were given"]);
    }
}
