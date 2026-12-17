//! `xur check`: type-checking a program without running it.

use std::path::Path;

use anyhow::Result;
use xur_errors::{Diag, Level};
use xur_resolve::{ItemIndex, Program};
use xur_runtime::Registry;
use xur_types::Options;

use crate::load::{fail_on_errors, load_program};

/// Checks the program rooted at `path`, failing if it has type errors.
pub fn check(path: &Path, strict: bool) -> Result<()> {
    let (program, registry, diags) = load_program(path)?;
    let root = path.display().to_string();
    let source_map = &program.krate.source_map;
    fail_on_errors(source_map, &root, diags, "compile")?;
    let errors = type_diagnostics(&program, &registry, Options { strict }, Level::Error);
    fail_on_errors(source_map, &root, errors, "type-check")?;
    println!("no type errors in `{root}`");
    Ok(())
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
